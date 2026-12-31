//! The threads: one that owns both ports, one that keeps the login fresh, one per connection.

use crate::config::{self, Config};
use crate::door::{self, Door};
use crate::game_save::Live;
use crate::login::{Login, NO_LOGIN};
use crate::sign_in::Browser;
use crate::net::{self, Conn, Stop, Stream, Wire};
use crate::upstream::Upstream;
use crate::city_api::ServerApi;
use crate::mods::{self, Mods};
use crate::names::Names;
use crate::notes::Notes;
use crate::packs::Packs;
use crate::saver::{RealClock, Saver, Settings};
use crate::page::{Host, Page};
use crate::start_window;
use crate::states::States;
use crate::trust::Trust;
use crate::{address, list, lock, log, peer, tls};
use openssl::ssl::SslContext;
use std::net::{TcpListener, TcpStream};
use std::os::windows::io::AsRawSocket as _;
use std::path::Path;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{Builder, JoinHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::Networking::WinSock::POLLRDNORM;

/// Small stacks: this is a 32-bit process and the game needs the address space.
const STACK: usize = 256 * 1024;
/// Opening a browser runs code of Windows and of other programs, which expects a normal stack.
const SIGN_IN_STACK: usize = 1024 * 1024;

struct Shared {
    stop: Arc<Stop>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    connections: AtomicUsize,
    first_list: AtomicBool,
    first_tls: AtomicBool,
    trust: Trust,
    /// The way into the game's page, or why there is none.
    page: Result<Host, &'static str>,
    /// Set once the certificate and the login are ready; the ports are open before that.
    ready: OnceLock<Option<(SslContext, Door)>>,
}

pub struct Service(Arc<Shared>);

fn spawn(shared: &Arc<Shared>, name: &str, work: impl FnOnce() + Send + 'static) -> bool {
    spawn_with(shared, name, STACK, work)
}

fn spawn_with(shared: &Arc<Shared>, name: &str, stack: usize, work: impl FnOnce() + Send + 'static) -> bool {
    let thread = Builder::new().name(format!("openregions-{name}")).stack_size(stack).spawn(move || {
        if catch_unwind(AssertUnwindSafe(work)).is_err() {
            log::event("bug", "a thread stopped");
        }
        tls::thread_done();
    });
    match thread {
        Ok(handle) => {
            let mut threads = lock(&shared.threads);
            let (done, running) = threads.drain(..).partition(JoinHandle::is_finished);
            *threads = running;
            threads.push(handle);
            drop(threads);
            done.into_iter().for_each(|t: JoinHandle<()>| drop(t.join()));
            true
        }
        Err(_) => false,
    }
}

impl Service {
    pub fn start(page: Result<Host, &'static str>) -> Option<Service> {
        let shared = Arc::new(Shared {
            stop: Arc::default(),
            threads: Mutex::default(),
            connections: AtomicUsize::new(0),
            first_list: AtomicBool::new(false),
            first_tls: AtomicBool::new(false),
            trust: Trust::default(),
            page,
            ready: OnceLock::new(),
        });
        let own = shared.clone();
        spawn(&shared, "main", move || run(&own)).then_some(Service(shared))
    }

    /// Never waits. The address last: `run` looks at the stop after it has set one.
    pub fn stop(&self) {
        self.0.stop.stop();
        address::restore();
        self.0.trust.wake();
    }

    /// Wait for the threads; the service again when some are still busy.
    pub fn join(self, wait: Duration) -> Option<Service> {
        self.stop();
        let until = Instant::now() + wait;
        loop {
            let next = lock(&self.0.threads).pop();
            let Some(thread) = next else {
                log::event("stopped", "");
                return None;
            };
            while !thread.is_finished() {
                if Instant::now() >= until {
                    lock(&self.0.threads).push(thread);
                    return Some(self);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = thread.join();
        }
    }
}

/// Simoder reached the page 3.4 seconds after the plugin in the real game, and our button needs about one more.
const WINDOW_COMES: Duration = Duration::from_secs(8);

const UNKNOWN_GAME: &str = "OpenRegions does not know this version of SimCity, or another mod changed the same place in the game, so \
                            no city is opened or saved. Tell the server operator";

fn run(shared: &Arc<Shared>) {
    let Some(dir) = config::data_dir() else { return };
    // No settings: this player has not been set up. Leave no trace.
    let config = match config::load(&dir) {
        Ok(None) => return,
        Ok(Some(config)) => config,
        Err(why) => {
            log::open(&dir);
            log::event("settings_bad", &why);
            return Notes::open(dir.join("saves.txt")).fail(&format!(
                "OpenRegions cannot read its settings (plugin.conf, {why}), so no city is opened or saved in this game"));
        }
    };
    log::open(&dir);
    // First of all: the game may be about to load its files.
    let old_file = || if let Some(game) = config.game_dir.clone().or_else(mods::game_dir) { start_window::remove(&game) };
    old_file();
    let open = |port| net::listen_loopback(port).inspect_err(|e| {
        log::event("port_failed", format_args!("{port} {}", e.raw_os_error().unwrap_or(0)));
    });
    let (Ok(lists), Ok(games)) = (open(config.list_port), open(config.tls_port)) else {
        return Notes::open(dir.join("saves.txt")).fail(&format!(
            "another program uses a port that OpenRegions needs ({}) on this PC, so OpenRegions could not start and no city is opened or saved in this game. \
             Close that program (OpenRegions.exe is one), then close the game and start it again", config.tls_port));
    };
    let list_port = lists.local_addr().map_or(config.list_port, |a| a.port());
    log::event("listeners_up", format_args!("list={list_port} tls={}", config.tls_port));
    let pointed = address::point_to(list_port); // now that somebody answers there
    if shared.stop.stopped() {
        address::restore(); // the stop came first
    }
    let (own, settings, notes_file) = (shared.clone(), config.clone(), dir.join("saves.txt"));
    if !spawn(shared, "login", move || prepare_and_renew(&own, settings, &dir, pointed)) {
        address::restore();
        Notes::open(notes_file).fail("OpenRegions could not start, so no city is opened or saved in this game. Close the game and start it again");
        return log::event("no_thread", "");
    }
    accept_loop(shared, &config, &lists, &games);
    old_file(); // the game may have closed it by now
}

/// The slow parts of starting, beside the list that is served at once; then the renewals.
fn prepare_and_renew(shared: &Arc<Shared>, config: Config, dir: &Path, pointed: bool) {
    tls::init();
    let notes = Arc::new(Notes::open(dir.join("saves.txt")));
    if !pointed {
        notes.fail(UNKNOWN_GAME);
    }
    let (own_notes, trust_notes) = (notes.clone(), notes.clone());
    let make = || -> Result<(SslContext, Door), String> {
        let context = tls::server_side(config.ca_file.as_deref())?;
        let upstream = Arc::new(Upstream { context, stop: shared.stop.clone() });
        let login_notes = notes.clone();
        let browser = Browser::new(config.browser_file.clone(), Box::new(move |text| login_notes.say(text)));
        let login = Arc::new(Login::new(&config, dir, upstream.clone(), Box::new(browser)));
        let api = ServerApi { only: None, server: config.server.clone(), login: login.clone(), upstream: upstream.clone() };
        let name_notes = notes.clone();
        let names = Names::open(dir.join("names.json"), config.server.url(), Box::new(move |text| name_notes.say(text)));
        let saver = Saver::new(api, Box::new(Live), Box::new(RealClock(Instant::now())), dir.join("cities"), dir.join("game"),
                               Settings::default(), Box::new(move |text| own_notes.say(text)));
        let (context, authority) = tls::game_side()?;
        let own = shared.clone();
        if !spawn(shared, "trust", move || if !own.trust.run(&authority, || own.stop.stopped()) { trust_notes.fail(UNKNOWN_GAME) }) {
            return Err("no thread".into());
        }
        let states = config.game_dir.clone().or_else(mods::game_dir).and_then(|game| States::open(&game, &dir.join("maps")));
        Ok((context, Door { config, upstream, login, states, saver, names }))
    };
    let failed = || {
        notes.fail("OpenRegions could not start, so no city is opened or saved in this game. Close the game and start it again. If that \
                    does not help, tell the server operator");
    };
    let made = catch_unwind(AssertUnwindSafe(make)).unwrap_or_else(|_| Err("bug".into()));
    match &made {
        Ok(_) => log::event("tls_ready", ""),
        Err(why) => {
            log::event("tls_failed", why);
            failed();
        }
    }
    // Before the first request can be refused: that one waits for our button.
    if let Ok((_, door)) = &made && door.config.start_window && shared.page.is_ok() {
        door.login.window_comes(WINDOW_COMES);
    }
    let _ = shared.ready.set(made.ok());
    let Some(Some((_, door))) = shared.ready.get() else { return };
    let mut both = true;
    for (name, work) in [("city", follow as fn(&Door, &Notes)), ("city-sender", send)] {
        let (own, notes) = (shared.clone(), notes.clone());
        let started = spawn(shared, name, move || {
            repeat(&own, &notes, work);
            if let (true, Some(Some((_, door)))) = (name == "city", own.ready.get()) {
                door.saver.end();
            }
        });
        if !started {
            log::event("no_thread", name);
            both = false;
        }
    }
    if both { door.saver.start() } else {
        door.saver.cannot_start();
        failed();
    }
    // With our button in the start window the player opens the browser there. Should the window not show it, then the
    // browser opens after the first request of the game that is refused (`without_window`).
    let way = if door.config.start_window { shared.page } else { Err("off") }.and_then(|host| {
        let own = shared.clone();
        spawn(shared, "page", move || start_page(&own, host)).then_some(()).ok_or("no_thread")
    });
    if let Err(why) = way {
        log::event("page_script", why);
        door.login.window_left();
    }
    if door.login.token(None) == Err(NO_LOGIN) && way.is_err() {
        door.login.want_sign_in();
    }
    let mut mods = door.config.game_dir.clone().or_else(mods::game_dir).map(Mods::new);
    let wanted = door.config.expansions;
    let mut packs = door.config.game_dir.clone().or_else(mods::game_dir).filter(|_| wanted).map(|game| Packs::new(game, crate::game_save::is_busy));
    while !shared.stop.stopped() {
        if door.login.without_window() {
            log::event("start_window_silent", "");
        }
        if door.login.take_wish() {
            let own = shared.clone();
            let started = spawn_with(shared, "sign-in", SIGN_IN_STACK, move || {
                if let Some(Some((_, door))) = own.ready.get() {
                    door.login.run_sign_in();
                }
            });
            if !started {
                log::event("no_thread", "sign-in");
                door.login.sign_in_not_started();
            }
        }
        if let Some(mods) = &mut mods {
            mods.tick(&door.login, &door.saver, &shared.stop);
        }
        if let Some(packs) = &mut packs {
            packs.tick(&door.login);
        }
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(100));
            if shared.stop.stopped() {
                return;
            }
        }
        door.login.tick();
    }
}

/// Our login in the game's start window, until that is over.
fn start_page(shared: &Arc<Shared>, host: Host) {
    let Some(Some((_, door))) = shared.ready.get() else { return };
    let own = shared.clone();
    let answer = move |method: &str, query: &str| match own.ready.get() {
        Some(Some((_, door))) => door.login_answer(method, query).unwrap_or(serde_json::Value::Null),
        _ => serde_json::Value::Null,
    };
    let work = || Page {
        host,
        login: &door.login,
        answer: Arc::new(answer.clone()),
        beside: &|work| spawn(shared, "page-answer", work),
        stopped: &|| shared.stop.stopped(),
    }.run();
    if catch_unwind(AssertUnwindSafe(work)).is_err() {
        log::event("bug", "in the start window");
        door.login.window_gone();
    }
}

/// One turn of the saving, on the thread that follows the game.
fn follow(door: &Door, notes: &Notes) {
    door.saver.turn_events();
    door.saver.turn_saves();
    notes.now(&door.saver.problem());
    notes.write();
}

fn send(door: &Door, notes: &Notes) {
    door.saver.talk();
    door.names.send(&door.saver.api);
    notes.write();
}

/// Do it again and again until the stop. One bad turn does not end the saving.
fn repeat(shared: &Arc<Shared>, notes: &Notes, work: fn(&Door, &Notes)) {
    let Some(Some((_, door))) = shared.ready.get() else { return };
    let mut pause = 2;
    while !shared.stop.stopped() {
        if catch_unwind(AssertUnwindSafe(|| work(door, notes))).is_err() {
            log::event("bug", "in the saving");
            pause = 50;
        }
        for _ in 0..std::mem::replace(&mut pause, 2) {
            if shared.stop.stopped() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn accept_loop(shared: &Arc<Shared>, config: &Config, lists: &TcpListener, games: &TcpListener) {
    let sockets = [(lists.as_raw_socket() as usize, POLLRDNORM), (games.as_raw_socket() as usize, POLLRDNORM)];
    while !shared.stop.stopped() {
        let ready = net::poll(&sockets, Duration::from_millis(200));
        for (listener, secure) in [(lists, false), (games, true)].into_iter().zip(ready).filter(|(_, r)| *r != 0).map(|(l, _)| l) {
            let Ok((stream, _)) = net::accept(listener) else { continue };
            if shared.connections.fetch_add(1, Ordering::AcqRel) >= config.max_connections {
                shared.connections.fetch_sub(1, Ordering::AcqRel);
                log::event("too_many_connections", "");
                continue;
            }
            let (own, port) = (shared.clone(), config.tls_port);
            let started = spawn(shared, "connection", move || {
                let _count = Count(&own);
                connection(&own, stream, secure, port);
            });
            if !started {
                shared.connections.fetch_sub(1, Ordering::AcqRel);
                log::event("no_thread", "");
            }
        }
    }
}

struct Count<'a>(&'a Shared);

impl Drop for Count<'_> {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::AcqRel);
    }
}

fn connection(shared: &Arc<Shared>, stream: TcpStream, secure: bool, tls_port: u16) {
    let (Ok(peer), Ok(own)) = (stream.peer_addr(), stream.local_addr()) else { return };
    if !peer::is_this_process(peer, own) {
        return log::event("refused", "another_program");
    }
    let Ok(stream) = Stream::new(stream, shared.stop.clone(), net::STEP, Duration::ZERO) else { return };
    if !secure {
        let status = list::serve(&mut Wire::new(Conn::Plain(stream)), tls_port);
        if status == Some(200) && !shared.first_list.swap(true, Ordering::Relaxed) {
            log::event("first_list_request", "");
        }
        return;
    }
    // The game may be faster than the certificate.
    let until = Instant::now() + Duration::from_secs(20);
    let ready = loop {
        match shared.ready.get() {
            Some(ready) => break ready,
            None if Instant::now() >= until || shared.stop.stopped() => return,
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    let Some((context, door)) = ready else { return };
    // The game checks the certificate during the handshake: it has to trust it before.
    shared.trust.refresh(Duration::from_secs(10));
    let mut stream = stream;
    stream.allow(Duration::from_secs(10));
    let Some(stream) = tls::accept(context, stream) else {
        return log::event("tls_refused", "");
    };
    if !shared.first_tls.swap(true, Ordering::Relaxed) {
        let cipher = stream.ssl().current_cipher().map_or("?", |c| c.name());
        log::event("first_secure_connection", format_args!("{} {cipher}", stream.ssl().version_str()));
    }
    door::serve(door, Conn::Tls(Box::new(stream)));
}
