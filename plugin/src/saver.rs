//! Keeps the player's open city on the server: follows what the game does, has it write the city
//! every two minutes, keeps that file, and sends it. All rules are those of `city_saver.py`;
//! `wiki/flows/15-player-city-save.md` says why each is there.
//!
//! Two threads: `turn` follows the game and asks for saves, `talk` speaks with the server, so a slow
//! upload never delays what has to happen when the player leaves or opens a city. The door only
//! touches `gate`, which nobody holds during a wait. Order of the locks: `inner`, then `gate`.

use crate::city_api::{Away, Fail, Own, ServerApi, Upload, busy};
use crate::city_file::{self, Fault, hex, is_sha, sha_of};
use crate::copies::{CONFLICT, Copies, Copy, DOUBTFUL, REFUSED, SENT, SUPERSEDED, TOO_LARGE, UNCONFIRMED, UNUSED, WAITING};
use crate::game_save::{Answer, PLACE, Saves};
use crate::{disk, lock, log};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Real, or made up in tests.
pub trait Clock: Send + Sync {
    /// Seconds that only go forward.
    fn now(&self) -> f64;
    fn wall_ms(&self) -> u64;
    fn sleep(&self, seconds: f64);
}

pub struct RealClock(pub std::time::Instant);

impl Clock for RealClock {
    fn now(&self) -> f64 {
        self.0.elapsed().as_secs_f64()
    }
    fn wall_ms(&self) -> u64 {
        log::now_ms()
    }
    fn sleep(&self, seconds: f64) {
        std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub interval: f64,
    /// The first save comes this long after the city was seen running (a play log arrived),
    pub first_played: f64,
    /// or this long after the opened city read its own graphs: its screen is up by then.
    pub first_shown: f64,
    /// Without any sign it may still be loading: never. Tests save at once.
    pub first_quiet: f64,
    /// A save below this part of the size of the one before it is not trusted.
    pub shrink: f64,
    pub answer_wait: f64,
    pub retry: Vec<f64>,
    pub overdue: f64,
    /// The server's allowance: this many saves in a row, then one more every `period`.
    pub burst: f64,
    pub period: f64,
    pub min_free: u64,
    pub max_file: u64,
    pub max_raw: u64,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            interval: 120.0, first_played: 30.0, first_shown: 15.0, first_quiet: f64::INFINITY, shrink: 0.5,
            answer_wait: 15.0, retry: vec![10.0, 30.0, 60.0, 120.0], overdue: 600.0, burst: 5.0, period: 120.0,
            min_free: 200 << 20, max_file: city_file::MAX_FILE, max_raw: city_file::MAX_RAW,
        }
    }
}

/// What the door sees the game do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The city entry starts.
    Enter,
    /// The state the game got, by its SHA-256; "" for a city that was never saved.
    Load(String),
    /// The open city reads its own graphs.
    Shown,
    /// The server took a play log.
    Play,
    /// Back to the main menu.
    Exit,
    /// It stayed closed, because its last save is not on the server.
    Held,
}

/// Between the door and the saver.
#[derive(Default)]
struct Gate {
    queue: Vec<(Event, u64)>,
    last: Option<(Event, u64, f64)>,
    /// The city the game runs; it may read it again.
    open: Option<u64>,
    /// The city that the player is opening, and the one that was opened and loaded last.
    entering: Option<u64>,
    here: Option<u64>,
    /// Cities with a save that is not on the server yet: opening one now would give the older city.
    held: HashSet<u64>,
    /// The game is being asked for a save.
    saving: bool,
    /// Both threads of the saver run, and it is known which saves still wait. Before that no city
    /// opens: it could be an older one, or one that nobody saves.
    started: bool,
    known: bool,
}

const HOLD_SECONDS: f64 = 15.0;
const EXIT_SECONDS: f64 = 3.0;
/// The same event again within this time is left out.
const REPEAT_SECONDS: f64 = 60.0;
/// A save on its way holds a log out no longer than this.
const LEAVE_SECONDS: f64 = 60.0;
/// The button waits ten seconds for its answer.
const FOLLOW_SECONDS: f64 = 2.0;
const ENTRY_SECONDS: f64 = 120.0;
/// How long after `Exit` a play log does not mean that the city still runs.
const LATE_SECONDS: f64 = 50.0;
/// A stay this long without a sign of the city running is worth a word.
const QUIET_SECONDS: f64 = 120.0;
/// Waiting saves go before the report of the mods, but a server that does not take them must not
/// keep all regions closed.
const MODS_SECONDS: f64 = 120.0;
/// How often a file that could not be read is tried again.
const UNREAD_SECONDS: f64 = 5.0;
/// The Options window: nobody took the request, a save has no end, a save counts as "kept".
const TAKE_SECONDS: f64 = 30.0;
const END_SECONDS: f64 = 240.0;
const KEPT_SECONDS: f64 = 60.0;

/// Words for "no save now" besides those of `game_save.rs`. The file cannot be read or moved now.
const UNREAD: &str = "unread";
const OLDER: &str = "older";
/// Another city is open than we thought, and now we know which.
const MOVED: &str = "moved";
const FILE_FAULTS: [&str; 4] = ["save_failed", "bad_file", "no_file", OLDER];
const UNMATCHED: [&str; 9] = ["other_city", "no_city", "not_a_city", "no_box", "no_game_list", "not_in_list",
                              "not_loaded", "two_records", "no_manager"];
const NORMAL: [&str; 3] = ["left", "too_soon", "stopping"];

/// What was asked of the game, on disk before it is asked, so that no crash orphans a file.
#[derive(Debug, Clone)]
struct Entry {
    id: String,
    box_id: u64,
    base: String,
    asked_ms: u64,
    expires_ms: u64,
    server: String,
    line: String,
    seq: u64,
    player: String,
    mods: String,
    answer: Option<Answer>,
}

impl Entry {
    fn record(&self) -> Value {
        let answer = self.answer.as_ref().map(|a| json!({"why": a.why, "tick": a.tick, "code": a.code, "box": a.box_id}));
        json!({"id": self.id, "box": self.box_id, "base": self.base, "asked_ms": self.asked_ms,
               "expires_ms": self.expires_ms, "server": self.server, "line": self.line, "seq": self.seq,
               "player": self.player, "mods": self.mods, "answer": answer})
    }

    fn read(doc: &Value) -> Option<Entry> {
        let text = |name: &str| Some(doc[name].as_str()?.to_string());
        let answer = &doc["answer"];
        Some(Entry {
            id: text("id")?, box_id: doc["box"].as_u64()?, base: text("base")?, asked_ms: doc["asked_ms"].as_u64()?,
            expires_ms: doc["expires_ms"].as_u64()?, server: text("server")?, line: text("line")?,
            seq: doc["seq"].as_u64()?, player: text("player")?, mods: text("mods")?,
            answer: if answer.is_null() { None } else {
                Some(Answer { why: answer["why"].as_str()?.into(), tick: answer["tick"].as_u64()?,
                              code: u32::try_from(answer["code"].as_u64()?).ok()?, box_id: answer["box"].as_u64()? })
            },
        })
    }
}

/// One stay in a city, from its load on.
#[derive(Debug, Clone, Default)]
struct City {
    /// `None`: not known, so nothing may be sent.
    base: Option<String>,
    loaded: f64,
    entered: Option<f64>,
    played: Option<f64>,
    shown: Option<f64>,
    left: Option<f64>,
    /// When another city was opened, or this one again.
    ended: Option<f64>,
    due: f64,
    mine: Option<bool>,
    /// The server was asked about it after the load; or that was not possible yet.
    looked: bool,
    tried: bool,
    look_at: f64,
    /// Not saved any more until it is opened again.
    frozen: bool,
    /// Because somebody else logged in.
    other: bool,
    line: String,
    /// Of the last good save; and size and units of the one that was not trusted.
    ticks: u32,
    raw: u64,
    units: u32,
    doubt: Option<(u64, u32)>,
    last_ok: f64,
    overdue_said: bool,
    /// Who was logged in when it was loaded.
    player: String,
    /// The player opened it; not a load of a city next door.
    opened: bool,
    /// A save was asked for in this stay.
    asked: bool,
}

impl City {
    fn may_be_own(&self) -> bool {
        self.mine == Some(true) || (self.mine.is_none() && self.tried)
    }

    /// Whose city it is may stay open while the server is away: it is asked before sending.
    fn may_save(&self) -> bool {
        self.base.is_some() && !self.frozen && self.left.is_none() && self.may_be_own()
    }

    /// The player's own city was open, but no save was made in this stay.
    fn without_save(&self, now: f64) -> bool {
        if self.raw > 0 || !self.may_be_own() {
            return false;
        }
        if self.asked {
            return true;
        }
        if self.base.is_none() || self.played.is_some() || self.line.is_empty() || !self.opened {
            return false;
        }
        let until = [self.left, self.ended].into_iter().flatten().fold(now, f64::min);
        until - self.loaded > QUIET_SECONDS
    }
}

/// The save that the Options window asked for.
struct Request {
    id: String,
    menu: bool,
    at: f64,
    state: &'static str,
    why: String,
    wait: u64,
    /// The copy it waits for, and the latest time.
    copy: Option<(u64, f64)>,
}

struct Inner {
    copies: Copies,
    journal: Vec<Entry>,
    /// `asked.json` was read. Until then it must not be written.
    journal_known: bool,
    /// The first log out that was refused for a save on its way.
    /// The first refused log out, and the newest save that it waited for.
    leaving_since: Option<(f64, u64)>,
    unread_at: f64,
    cities: HashMap<u64, City>,
    active: Option<u64>,
    /// A city that is being opened.
    loading: Option<u64>,
    /// The city of the save that is being made.
    asking: Option<u64>,
    names: HashMap<u64, String>,
    last_saved: String,
    silent: u32,
    /// Requests in a row for which our city was not found.
    unmatched: u32,
    /// Why the game made no save the last time, and the city that it said is open.
    refused: (String, u64),
    /// An earlier stay ended without any save.
    missed: bool,
    /// Cities whose last changes were not saved, until a save is.
    bad: HashSet<u64>,
    /// The game asked for these and did not get them.
    turned_away: HashMap<u64, u32>,
    /// The last save of a city that went wrong, by number.
    lost: HashMap<u64, u64>,
    conflicts: HashSet<u64>,
    /// Cities whose last save was given up, and the warning.
    spoilt: HashMap<u64, &'static str>,
    warned: HashSet<&'static str>,
    failures: usize,
    retry_at: f64,
    /// The server named this time; nothing is sent earlier.
    not_before: f64,
    allowed: f64,
    allowed_at: f64,
    /// When to try again with a file that could not be read or moved.
    file_at: f64,
    /// Who the copies were last looked through for.
    known: Option<String>,
    adopt_at: f64,
    request: Option<Request>,
    /// The mods that the server was told of in this start of the game.
    told: Option<String>,
    mods_since: Option<f64>,
    /// The player was told that these cities wait for other mods, and up to which save.
    mods_said: HashMap<u64, u64>,
    /// At the last try the server was there and knew the login.
    reached: bool,
}

pub struct Saver {
    pub api: ServerApi,
    server: String,
    saves: Box<dyn Saves>,
    clock: Box<dyn Clock>,
    say: Box<dyn Fn(&str) + Send + Sync>,
    pub set: Settings,
    /// Our copies, and where the game writes.
    folder: PathBuf,
    game: PathBuf,
    gate: Mutex<Gate>,
    inner: Mutex<Inner>,
    /// One upload at a time.
    sending: Mutex<()>,
    kicked: AtomicBool,
    swept: AtomicBool,
    broken: AtomicBool,
}

fn random_text(bytes: usize) -> String {
    let mut out = vec![0; bytes];
    openssl::rand::rand_bytes(&mut out).expect("OpenSSL has random numbers");
    hex(&out)
}

impl Saver {
    /// `folder` for the copies, `game` for the files that the game writes: the same disk.
    pub fn new(api: ServerApi, saves: Box<dyn Saves>, clock: Box<dyn Clock>, folder: PathBuf, game: PathBuf,
               set: Settings, say: Box<dyn Fn(&str) + Send + Sync>) -> Saver {
        let _ = std::fs::create_dir_all(&folder);
        let (now, server) = (clock.now(), api.server.url());
        let copies = Copies::open(&folder);
        // Before the game can ask for anything. Whose they are is found out after the login.
        let held = copies.waiting(&server).map(|copy| copy.box_id).chain(copies.unread.iter().map(|u| u.0)).collect();
        let inner = Inner {
            refused: Default::default(),
            copies, journal: Vec::new(), journal_known: false, leaving_since: None, unread_at: now + UNREAD_SECONDS,
            cities: HashMap::new(), active: None, loading: None, asking: None, names: HashMap::new(),
            last_saved: String::new(), silent: 0, unmatched: 0, missed: false, bad: HashSet::new(), turned_away: HashMap::new(), lost: HashMap::new(),
            conflicts: HashSet::new(), spoilt: HashMap::new(), warned: HashSet::new(), failures: 0, retry_at: 0.0,
            not_before: 0.0, allowed: set.burst, allowed_at: now, file_at: 0.0, known: None, adopt_at: 0.0,
            request: None, told: None, mods_since: None, mods_said: HashMap::new(), reached: false,
        };
        Saver {
            api, server, saves, clock, say, set, folder, game, inner: Mutex::new(inner),
            gate: Mutex::new(Gate { held, ..Gate::default() }), sending: Mutex::default(),
            kicked: AtomicBool::new(true), swept: AtomicBool::new(false), broken: AtomicBool::new(false),
        }
    }

    fn city_folder(&self) -> PathBuf {
        self.game.join(PLACE[0]).join(PLACE[1])
    }

    fn stopped(&self) -> bool {
        self.api.upstream.stop.stopped()
    }

    // -- for the door

    /// Both threads run now.
    pub fn start(&self) {
        lock(&self.gate).started = true;
    }

    /// They will not run in this start of the game.
    pub fn cannot_start(&self) {
        self.broken.store(true, Ordering::Release);
    }

    /// Something the game did, in the order it did it.
    pub fn event(&self, event: Event, box_id: u64) {
        let now = self.clock.now();
        let mut gate = lock(&self.gate);
        if matches!(event, Event::Shown | Event::Play | Event::Held)
            && gate.last.as_ref().is_some_and(|(e, b, at)| *e == event && *b == box_id && now - at < REPEAT_SECONDS)
        {
            return;
        }
        match event {
            // The game also sends the play logs that were left from another city.
            Event::Play if gate.entering == Some(box_id) || gate.here.is_none_or(|here| here == box_id) => gate.open = Some(box_id),
            Event::Enter => (gate.open, gate.entering) = (None, Some(box_id)),
            Event::Load(_) if gate.entering == Some(box_id) => (gate.here, gate.entering) = (Some(box_id), None),
            Event::Exit => (gate.open, gate.entering, gate.here) = (None, None, None),
            _ => {}
        }
        gate.last = Some((event.clone(), box_id, now));
        gate.queue.push((event, box_id));
    }

    fn wait(&self, seconds: f64, done: impl Fn(&Gate) -> bool) -> bool {
        let until = self.clock.now() + seconds;
        loop {
            if done(&lock(&self.gate)) {
                return true;
            }
            if self.clock.now() >= until || self.stopped() {
                return false;
            }
            self.clock.sleep(0.05);
        }
    }

    /// The game asks for a city. A save of it that is on its way reaches the server first. `false`:
    /// it did not, and the city has to stay closed.
    pub fn may_load(&self, box_id: u64) -> bool {
        let free = |gate: &Gate| gate.started && gate.known && (!gate.held.contains(&box_id) || gate.open == Some(box_id));
        if self.wait(0.0, free) {
            return true;
        }
        self.kick();
        let free = self.wait(HOLD_SECONDS, free);
        log::event("city_waited", format_args!("box={box_id} free={free}"));
        if !free {
            self.event(Event::Held, box_id);
        }
        free
    }

    /// Why the player cannot log out now: a city is open or being opened, and would get no more saves, or a save is
    /// on its way. After a log out only the same player's next login here sends that one. `none_open`: the game itself
    /// says so; a late play log can make a city look open here.
    pub fn no_log_out(&self, none_open: bool) -> Option<&'static str> {
        // What the game did just now counts too. A save that is being made can hold that up.
        self.kick();
        let behind = !self.wait(FOLLOW_SECONDS, |gate| !gate.started || gate.queue.is_empty()) && self.has_left();
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let inner = &mut *inner;
        let entered = inner.loading.and_then(|box_id| inner.cities.get(&box_id)?.entered);
        if !behind && ((inner.active.is_some() && !none_open) || entered.is_some_and(|at| now - at < ENTRY_SECONDS)) {
            return Some("city_open");
        }
        // One that failed already does not count: the server may be away for long.
        let made = inner.journal.iter().map(|entry| entry.seq);
        let kept = inner.copies.waiting(&self.server).filter(|copy| !copy.tried && !self.other_mods(inner, copy.box_id)).map(|copy| copy.seq);
        let newest = made.chain(kept).max();
        if newest.is_none() && !behind && inner.journal_known && inner.copies.unread.is_empty() {
            inner.leaving_since = None;
            return None;
        }
        // Whatever holds it up, nobody stays logged in for ever. A save that came since begins a new minute.
        let newest = newest.unwrap_or(0);
        let since = inner.leaving_since.filter(|(_, seq)| *seq >= newest).map_or(now, |(at, _)| at);
        inner.leaving_since = Some((since, newest));
        (now - since < LEAVE_SECONDS).then_some("saving")
    }

    /// The game leaves a city and waits for our answer. No save begins after this; one that the
    /// game is making ends first, because the city is gone soon after the answer.
    pub fn leaving(&self, box_id: u64) {
        self.event(Event::Exit, box_id);
        self.wait(EXIT_SECONDS, |gate| !gate.saving);
    }

    // -- for the report of the mods

    /// In a region with a list of mods the server looks at the mods it was last told of. So what is
    /// left from last time goes first.
    pub fn may_tell_mods(&self) -> bool {
        let now = self.clock.now();
        let inner = &mut *lock(&self.inner);
        let sendable = inner.copies.waiting(&self.server).any(|copy| !self.refused_for_mods(inner, copy.box_id));
        let open = !inner.journal_known || !inner.journal.is_empty() || !inner.copies.unread.is_empty();
        if !sendable && !open {
            inner.mods_since = None;
            return true;
        }
        if sendable && !inner.reached {
            // Without the server or a login the save had no chance yet.
            inner.mods_since = None;
            return false;
        }
        now - *inner.mods_since.get_or_insert(now) >= MODS_SECONDS
    }

    /// The server refused this city's last save for the mods it knows now, so asking again is of no
    /// use before it hears of other ones. Only the server knows which regions have a list: in the
    /// others every save counts. A newer save of the same stay is tried, and takes the place of it.
    fn refused_for_mods(&self, inner: &Inner, box_id: u64) -> bool {
        self.newest_of_stay(inner, box_id).is_some_and(|copy| copy.mods_refused.as_ref() == Some(&inner.told))
    }

    /// The copy that would be sent next for this city.
    fn newest_of_stay<'a>(&'a self, inner: &'a Inner, box_id: u64) -> Option<&'a Copy> {
        let mut stay = inner.copies.waiting(&self.server).filter(move |copy| copy.box_id == box_id);
        let first = stay.next()?;
        Some(stay.filter(|copy| copy.same_line(first)).last().unwrap_or(first))
    }

    /// The same, and the mods of this start are known: only a start with other ones can help.
    fn other_mods(&self, inner: &Inner, box_id: u64) -> bool {
        inner.told.is_some() && self.refused_for_mods(inner, box_id)
            && self.newest_of_stay(inner, box_id).is_some_and(|copy| copy.mods_again != Some(true))
    }

    /// A save waits for one more report, also of the same mods.
    pub fn wants_mods_again(&self) -> bool {
        let inner = lock(&self.inner);
        inner.copies.waiting(&self.server).any(|copy| copy.mods_again == Some(true))
    }

    pub fn mods_told(&self, mods: &str) {
        let mut inner = lock(&self.inner);
        inner.mods_since = None;
        inner.told = Some(mods.into());
        inner.warned.remove("no_mods");
        Self::try_again(&mut inner);
    }

    fn try_again(inner: &mut Inner) {
        for copy in inner.copies.items.iter_mut().filter(|copy| copy.mods_again == Some(true)) {
            (copy.mods_again, copy.mods_refused) = (Some(false), None);
        }
    }

    /// This server does not look at them.
    pub fn mods_do_not_count(&self) {
        let mut inner = lock(&self.inner);
        inner.warned.remove("no_mods");
        Self::try_again(&mut inner);
    }

    /// The report does not get to the server, and not for a moment only.
    pub fn mods_not_told(&self) {
        self.warn(&mut lock(&self.inner), "no_mods", "OpenRegions could not tell the server which mods you have, so a region \
                                                      with a list of mods does not open now. It is tried again. If it stays \
                                                      so, start the game again.");
    }

    // -- telling the player

    fn name(inner: &Inner, box_id: u64) -> String {
        let name: String = inner.names.get(&box_id).map_or("", String::as_str)
            .chars().filter(|c| !c.is_control()).take(40).collect();
        if name.is_empty() { "your city".into() } else { format!("\"{name}\"") }
    }

    /// What the server called the city when it was last asked.
    pub fn name_of(&self, box_id: u64) -> Option<String> {
        lock(&self.inner).names.get(&box_id).cloned()
    }

    fn warn(&self, inner: &mut Inner, kind: &'static str, text: &str) {
        if inner.warned.insert(kind) {
            log::event("city_warning", kind);
            (self.say)(&format!("WARNING: {text}"));
        }
    }

    /// This city's last save is given up. Another city's save does not make that good.
    fn spoil(&self, inner: &mut Inner, kind: &'static str, box_id: u64, text: &str) {
        if inner.spoilt.insert(box_id, kind) != Some(kind) {
            inner.warned.remove(kind); // said before, but about another city
        }
        self.warn(inner, kind, text);
    }

    fn conflict(&self, inner: &mut Inner, box_id: u64, freeze: bool, text: &str) {
        if let Some(city) = inner.cities.get_mut(&box_id).filter(|_| freeze) {
            city.frozen = true;
        }
        inner.conflicts.insert(box_id);
        log::event("city_conflict", format_args!("box={box_id}"));
        (self.say)(&format!("WARNING: {text}"));
    }

    fn stale(&self, inner: &mut Inner, box_id: u64) {
        let text = format!("the game opened an older {} than the one on the server. To protect the newer city, nothing you \
                            do in it now is saved. Go to the main menu and open the city again.", Self::name(inner, box_id));
        self.conflict(inner, box_id, true, &text);
    }

    fn kept_in(&self) -> std::path::Display<'_> {
        self.folder.display()
    }

    /// What the player should know now; "" when everything is on the server.
    pub fn problem(&self) -> String {
        let now = self.clock.now();
        let inner = lock(&self.inner);
        if !inner.copies.listed || !inner.journal_known || !inner.copies.unread.is_empty() {
            return format!("a file about a save from last time cannot be read now. Is a virus scanner or a backup program busy \
                            with {}? The city stays closed until it can be read", self.kept_in());
        }
        if inner.journal.is_empty() && inner.copies.waiting(&self.server).next().is_some()
            && inner.copies.waiting(&self.server).all(|copy| self.other_mods(&inner, copy.box_id))
        {
            return "a city stays closed, because the game has other mods now than its region. The warning says what you can do".into();
        }
        if inner.journal.is_empty() && inner.copies.waiting(&self.server)
            .any(|copy| self.refused_for_mods(&inner, copy.box_id) && !self.other_mods(&inner, copy.box_id))
        {
            return "a city stays closed until the server knows which mods the game has. Then its last save is tried again. Do not open \
                    this city on another PC before that".into();
        }
        if !inner.journal.is_empty() || inner.copies.waiting(&self.server).next().is_some() {
            let other = if inner.copies.waiting(&self.server).any(|copy| self.other_mods(&inner, copy.box_id)) {
                ". Another city waits for other mods; the warning says what you can do"
            } else { "" };
            return format!("the last save of your city is not on the server yet. It is kept on this PC, and the next start of the \
                            game sends it. Do not open this city on another PC before that{other}");
        }
        if !inner.conflicts.is_empty() {
            let kept = inner.conflicts.iter().any(|b| inner.copies.of(*b, &self.server).any(|c| c.state == CONFLICT));
            let place = if kept { format!(". The copy from this PC is in {}", self.kept_in()) } else { String::new() };
            return format!("your last changes are not on the server, because the city there is not the one you played \
                            on{place}");
        }
        if inner.warned.contains("unused") {
            return format!("the server kept the last save of your city but does not use it. The next time the city opens as \
                            it was at the save before. The copy from this PC is in {}", self.kept_in());
        }
        let lost = inner.lost.iter().any(|(b, seq)| self.not_made_good(&inner, *b, *seq));
        if lost || !inner.bad.is_empty() || ["file", "disk", "refused", "large", "doubt"].iter().any(|w| inner.warned.contains(w)) {
            let last = if inner.last_saved.is_empty() { String::new() } else { format!(". The last save was at {}", inner.last_saved) };
            return format!("your last changes may not be on the server; the warning says why{last}");
        }
        if inner.missed || inner.cities.values().any(|city| city.without_save(now)) {
            return "you were in your city without any save. What you did then is not on the server".into();
        }
        if inner.warned.contains("no_mods") {
            return "the server does not know which mods you have, so a region with a list of mods does not open now. It is tried \
                    again".into();
        }
        if let Some(copy) = inner.copies.waiting_for_others(&self.server).next() {
            return format!("a city save of {} waits on this PC, for their next login here", copy.player);
        }
        String::new()
    }

    fn explain(&self, inner: &mut Inner, word: &str, box_id: u64, first: bool) {
        let limit = |count: u32, most: u32| count >= most;
        let text = if ["silent", "expired", "not_run", "in_flight"].contains(&word) {
            inner.silent += 1;
            limit(inner.silent, 2).then(|| "the game does not answer when it is asked to save, so your city is not saved. \
                                            Close the game and start it again.".to_string())
        } else if UNMATCHED.contains(&word) {
            // Once is normal while a city loads or closes. More is a fault of ours.
            inner.unmatched += 1;
            limit(inner.unmatched, if first { 2 } else { 4 }).then(|| format!(
                "OpenRegions does not recognise the open city ({word}), so your city is not saved. What you build now can be \
                 lost. Tell the server operator."))
        } else if ["other_game_version", "writer_changed", "no_save_folder"].contains(&word) {
            Some(format!("OpenRegions cannot save this SimCity ({word}). Your city is not saved. Tell the server operator."))
        } else if FILE_FAULTS.contains(&word) {
            return self.warn(inner, "file", "the game could not write a good save of your city. It is tried again; the last \
                                             good save stays on the server.");
        } else if NORMAL.contains(&word) || word == UNREAD {
            None
        } else {
            inner.unmatched += 1;
            limit(inner.unmatched, 2).then(|| format!(
                "OpenRegions cannot make the game save ({word}), so your city is not saved. What you build now can be lost. \
                 Tell the server operator."))
        };
        if let Some(text) = text {
            inner.bad.insert(box_id);
            self.warn(inner, "game", &text);
        }
    }

    // -- the journal, and picking up what the game wrote

    /// `false`: Windows still does not say which saves are here.
    fn list_copies(&self) -> bool {
        let now = self.clock.now();
        {
            let mut inner = lock(&self.inner);
            if inner.copies.listed || now < inner.unread_at {
                return inner.copies.listed;
            }
            inner.unread_at = now + UNREAD_SECONDS;
        }
        let _ = std::fs::create_dir_all(&self.folder);
        let copies = Copies::open(&self.folder); // not under a lock: it can read whole cities
        let mut inner = lock(&self.inner);
        if !copies.listed {
            return false;
        }
        lock(&self.gate).held.extend(copies.waiting(&self.server).map(|copy| copy.box_id).chain(copies.unread.iter().map(|u| u.0)));
        // Nothing opened or was saved so far, so the old list is empty.
        inner.copies = copies;
        (inner.known, inner.adopt_at) = (None, 0.0);
        true
    }

    /// What was asked for before the game ended. `false`: it cannot be read now. Entries that make
    /// no sense are put aside, never written over.
    fn read_journal(&self) -> bool {
        let path = self.folder.join("asked.json");
        let raw = match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => b"[]".to_vec(),
            Err(_) => return false,
            Ok(raw) => raw,
        };
        let doc: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        let entries: Option<Vec<Option<Entry>>> = doc.as_array().map(|all| all.iter().map(Entry::read).collect());
        let bad = entries.as_ref().is_none_or(|all| all.iter().any(Option::is_none));
        let good: Vec<Entry> = entries.into_iter().flatten().flatten().collect();
        if bad {
            let aside = format!("asked-{}.bad", random_text(4));
            if disk::rename(&path, &self.folder.join(&aside)).is_err() {
                return false;
            }
            (self.say)(&format!("WARNING: the list of unfinished saves on this PC was damaged. If the game was closed during a save, \
                                 that save may be missing on the server. The files are in {} and {}.", self.kept_in(),
                                self.city_folder().display()));
        }
        let mut inner = lock(&self.inner);
        let inner = &mut *inner;
        for entry in &good {
            inner.copies.next_seq(entry.seq);
            // A record without its file: the game's own file is still to be taken.
            inner.copies.items.retain(|copy| copy.seq != entry.seq || !copy.is_gone());
        }
        inner.journal = good;
        inner.journal_known = true;
        if bad {
            let _ = self.write_journal(inner);
        }
        let mut gate = lock(&self.gate);
        gate.held.extend(inner.journal.iter().map(|entry| entry.box_id));
        gate.known = true;
        true
    }

    /// Copies that could not be read at the start, and those that were found damaged.
    fn look_again(&self) {
        let now = self.clock.now();
        let unread = {
            let mut inner = lock(&self.inner);
            if now < inner.unread_at { Vec::new() } else {
                inner.unread_at = now + UNREAD_SECONDS;
                inner.copies.unread.clone()
            }
        };
        let found = Copies::read_again(&unread);
        let mut inner = lock(&self.inner);
        let inner = &mut *inner;
        if !found.is_empty() {
            inner.copies.found(found);
            (inner.known, inner.adopt_at) = (None, 0.0); // whose are these?
            unread.iter().for_each(|(box_id, _)| self.release(inner, *box_id));
            self.kick();
        }
        let broken: Vec<Copy> = inner.copies.items.iter().filter(|copy| !copy.broken.is_empty()).cloned().collect();
        for copy in broken {
            if copy.sha.is_empty() {
                let record = copy.path.with_extension("json");
                let _ = std::fs::rename(&record, record.with_extension("bad"));
            }
            inner.copies.change(copy.seq, |copy| copy.broken = ""); // its record says so now
            inner.lost.insert(copy.box_id, copy.seq);
            (self.say)(&format!("WARNING: a save of {} from an earlier time {}, so it is not used. What you did after the save before it \
                                 may be missing on the server. The place is {}.", Self::name(inner, copy.box_id), copy.broken,
                                self.kept_in()));
            self.release(inner, copy.box_id);
        }
    }

    fn write_journal(&self, inner: &Inner) -> std::io::Result<()> {
        if !inner.journal_known {
            return Err(std::io::ErrorKind::ResourceBusy.into());
        }
        let path = self.folder.join("asked.json");
        if inner.journal.is_empty() {
            return if disk::remove(&path) { Ok(()) } else { Err(std::io::ErrorKind::PermissionDenied.into()) };
        }
        let doc = Value::Array(inner.journal.iter().map(Entry::record).collect());
        disk::write(&path, doc.to_string().as_bytes())
    }

    /// The city may open again, unless something of it still has to go.
    fn release(&self, inner: &Inner, box_id: u64) {
        // Under another name it can still be the player's own: `sort_out` finds out.
        let unsorted = inner.known.is_none() && inner.copies.waiting_for_others(&self.server).any(|copy| copy.box_id == box_id);
        if !unsorted && inner.asking != Some(box_id) && !inner.copies.waiting(&self.server).any(|copy| copy.box_id == box_id)
            && !inner.journal.iter().any(|entry| entry.box_id == box_id)
            && !inner.copies.unread.iter().any(|(of, _)| *of == box_id)
        {
            lock(&self.gate).held.remove(&box_id);
        }
    }

    fn kick(&self) {
        self.kicked.store(true, Ordering::Release);
    }

    fn close(&self, entry: &Entry) {
        let mut inner = lock(&self.inner);
        self.saves.forget(&entry.id);
        inner.journal.retain(|other| other.id != entry.id);
        // When this fails the entry comes back at the next start, and its copy is found then.
        let _ = self.write_journal(&inner);
        self.release(&inner, entry.box_id);
    }

    fn copy_of(entry: &Entry, state: &'static str, name: String) -> Copy {
        Copy { server: entry.server.clone(), box_id: entry.box_id, base: entry.base.clone(), state, name, seq: entry.seq,
               line: entry.line.clone(), player: entry.player.clone(), mods: entry.mods.clone(), ..Copy::default() }
    }

    /// Take a file of the game into the copies. `false`: it is still where the game wrote it.
    fn keep(&self, entry: &Entry, file: &Path, tick: u64, state: &'static str, ticks: u32) -> bool {
        let Ok(sha) = sha_of(file) else { return false };
        if disk::settle(file).is_err() {
            return false; // the slow part, before the lock
        }
        let mut inner = lock(&self.inner);
        let name = inner.names.get(&entry.box_id).cloned().unwrap_or_default();
        let copy = Copy { sha, ticks, saved_ms: tick, ..Self::copy_of(entry, state, name) };
        let other = !copy.player.is_empty() && !inner.copies.player.is_empty() && copy.player != inner.copies.player;
        let taken = inner.copies.take(copy, file).is_ok();
        if taken && other {
            (inner.known, inner.adopt_at) = (None, 0.0); // whose is it?
        }
        taken
    }

    /// Turn an answer of the game into a copy. "" or a word that says what was wrong. Only on the
    /// thread that asks for saves.
    fn take(&self, entry: &Entry, answer: &Answer) -> String {
        let close = |word: &str| {
            self.close(entry);
            word.to_string()
        };
        // Taken just before the last start of the game ended.
        if lock(&self.inner).copies.get(entry.seq).is_some_and(|c| c.box_id == entry.box_id && c.server == entry.server) {
            return close("");
        }
        if !answer.why.is_empty() {
            return close(&answer.why);
        }
        let path = self.city_folder().join(format!("state_file_0_{}.egb", answer.tick));
        if !path.try_exists().unwrap_or(true) {
            return close("no_file");
        }
        // An answer to an earlier stay is compared with nothing.
        let city = lock(&self.inner).cities.get(&entry.box_id).filter(|c| c.line == entry.line).cloned().unwrap_or_default();
        let part = |size: u64| size as f64 * self.set.shrink;
        let mut found = None;
        let problem = if answer.code != 0 {
            "save_failed"
        } else if answer.box_id != entry.box_id {
            "other_city"
        } else {
            match city_file::check_file(&path, self.set.max_file, self.set.max_raw) {
                Err(Fault::Unread) => UNREAD,
                Err(Fault::TooLarge) => TOO_LARGE,
                Err(Fault::Bad) => "bad_file",
                Ok(new) => {
                    found = Some(new);
                    if new.ticks < city.ticks {
                        OLDER // the game's clock only moves forward inside one stay
                    } else if ((city.units > 0 && new.units == 0) || (new.raw as f64) < part(city.raw))
                        && !city.doubt.is_some_and(|(raw, units)| new.raw as f64 >= part(raw) && (new.units > 0 || units == 0))
                    {
                        DOUBTFUL // a second one like it is believed
                    } else {
                        ""
                    }
                }
            }
        };
        match problem {
            "" | TOO_LARGE | DOUBTFUL => {
                let state = match problem {
                    TOO_LARGE => TOO_LARGE,
                    DOUBTFUL => DOUBTFUL,
                    _ => WAITING,
                };
                if !self.keep(entry, &path, answer.tick, state, found.map_or(0, |f| f.ticks)) {
                    // The entry stays, and with it the file, until this works.
                    let mut inner = lock(&self.inner);
                    self.warn(&mut inner, "disk", "this PC does not let OpenRegions keep the last save of your city. Is the disk \
                                                   full? It is tried again.");
                    return UNREAD.into();
                }
                let mut inner = lock(&self.inner);
                if let Some((city, new)) = inner.cities.get_mut(&entry.box_id).filter(|c| c.line == entry.line).zip(found) {
                    if state == WAITING {
                        (city.ticks, city.raw, city.units, city.doubt) = (new.ticks, new.raw, new.units, None);
                    } else {
                        city.doubt = Some((new.raw, new.units));
                    }
                }
                drop(inner);
                close(problem)
            }
            UNREAD => {
                let mut inner = lock(&self.inner);
                self.warn(&mut inner, "file", "this PC does not let OpenRegions read the last save of your city (a virus \
                                               scanner?). It is tried again.");
                UNREAD.into()
            }
            _ => {
                disk::remove(&path);
                close(problem)
            }
        }
    }

    /// Write down the answer first: with it a good file is still used after a crash.
    fn answered(&self, entry: &Entry) -> Option<Answer> {
        if entry.answer.is_some() {
            return entry.answer.clone();
        }
        let answer = self.saves.answer(&entry.id)?;
        let mut inner = lock(&self.inner);
        if let Some(entry) = inner.journal.iter_mut().find(|other| other.id == entry.id) {
            entry.answer = Some(answer.clone());
        }
        let _ = self.write_journal(&inner);
        Some(answer)
    }

    /// Pick up what earlier requests left behind: a late answer, or a file without one. `ended`:
    /// they are of an earlier start of the game, so no answer will come.
    fn sweep(&self, ended: bool) {
        let now = self.clock.now();
        let entries = {
            let inner = lock(&self.inner);
            if now < inner.file_at { Vec::new() } else { inner.journal.clone() }
        };
        for entry in entries {
            if let Some(answer) = self.answered(&entry) {
                match self.take(&entry, &answer).as_str() {
                    "" => {
                        let mut inner = lock(&self.inner);
                        (inner.silent, inner.unmatched, inner.refused) = (0, 0, <_>::default());
                        self.kick();
                    }
                    UNREAD => lock(&self.inner).file_at = now + self.set.retry[0].min(5.0),
                    OLDER => {} // a later save was taken meanwhile
                    word => self.went_wrong(&entry, word),
                }
            } else if ended || self.clock.wall_ms() >= entry.expires_ms + 60_000 {
                self.unfinished(&entry);
            }
        }
    }

    /// The game ended inside the save: the file may be half written, so it is never sent.
    fn unfinished(&self, entry: &Entry) {
        let files = std::fs::read_dir(self.city_folder()).into_iter().flatten().flatten().filter_map(|file| {
            let name = file.file_name().into_string().ok()?;
            let tick: u64 = name.strip_prefix("state_file_0_")?.strip_suffix(".egb")?.parse().ok()?;
            (entry.asked_ms..=entry.expires_ms + 5_000).contains(&tick).then_some((tick, file.path()))
        });
        let (mut some, mut all) = (false, true);
        for (tick, path) in files {
            some = true;
            all &= self.keep(entry, &path, tick, UNCONFIRMED, 0);
        }
        self.close(entry);
        if some {
            let mut inner = lock(&self.inner);
            inner.lost.insert(entry.box_id, entry.seq);
            let place = if all { self.folder.clone() } else { self.city_folder() };
            let text = format!("WARNING: the game did not finish a save of {}, so that save is not used. What you did after the \
                                save before it is not on the server. The file is in {}.", Self::name(&inner, entry.box_id),
                               place.display());
            (self.say)(&text);
        }
    }

    /// A request that ended without a save that can be sent.
    fn went_wrong(&self, entry: &Entry, word: &str) {
        let mut inner = lock(&self.inner);
        let inner = &mut *inner;
        log::event("city_not_saved", word);
        let name = Self::name(inner, entry.box_id);
        if word == TOO_LARGE {
            // It does not get smaller; do not write such a file again and again.
            if let Some(city) = inner.cities.get_mut(&entry.box_id).filter(|c| c.line == entry.line) {
                city.frozen = true;
            }
            self.spoil(inner, "large", entry.box_id, &format!(
                "{name} is too big to save on the server. The most is {} MB, or {} MB packed. Nothing you do in it now is saved, \
                 and the server keeps the last save that did fit. The file is kept in {}. Tell the server operator.",
                self.set.max_raw >> 20, self.set.max_file >> 20, self.kept_in()));
        } else if word == DOUBTFUL {
            self.spoil(inner, "doubt", entry.box_id, &format!(
                "the last save of {name} looks incomplete (much smaller than the one before, or without buildings), so it was \
                 not sent. It is kept in {}. The next save is tried as usual.", self.kept_in()));
        } else {
            let first = inner.cities.get(&entry.box_id).is_none_or(|city| city.raw == 0);
            self.explain(inner, word, entry.box_id, first);
        }
        if [TOO_LARGE, DOUBTFUL].contains(&word) || FILE_FAULTS.contains(&word) {
            let last = inner.lost.entry(entry.box_id).or_insert(0);
            *last = entry.seq.max(*last);
        }
    }

    /// The game says that another city is open than the one we asked for. Believe it only about a city
    /// that we saw being opened and loaded. This writes nothing: the next request names that city, and
    /// the game compares it again. `false`: we stay with what we have.
    fn found_elsewhere(&self, asked: u64, open: u64) -> bool {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        let inner = &mut *inner;
        if open == asked || inner.active != Some(asked) || inner.loading.is_some() || self.has_left() {
            return false;
        }
        let Some(city) = inner.cities.get_mut(&open).filter(|city| city.opened && city.may_save()) else { return false };
        // It runs, and what it did before is as good as saved until this save says otherwise.
        (city.due, city.last_ok, city.ended) = (now, now, None);
        city.played = Some(city.played.unwrap_or(now).min(now - self.set.first_played));
        inner.active = Some(open);
        let mut gate = lock(&self.gate);
        (gate.open, gate.here) = (Some(open), Some(open));
        log::event("city_found", format_args!("asked={asked} open={open}"));
        true
    }

    // -- one save

    fn has_left(&self) -> bool {
        lock(&self.gate).queue.iter().any(|(event, _)| matches!(event, Event::Exit | Event::Enter))
    }

    /// Ask for one save of the city, also with an end for a fault of ours: nothing may stay "saving".
    fn save(&self, box_id: u64) -> Result<u64, String> {
        struct End<'a>(&'a Saver, u64);
        impl Drop for End<'_> {
            fn drop(&mut self) {
                let mut inner = lock(&self.0.inner);
                inner.asking = None;
                lock(&self.0.gate).saving = false;
                self.0.release(&inner, self.1);
            }
        }
        let _end = End(self, box_id);
        self.save_now(box_id)
    }

    /// `Err`: why no new save was made.
    fn save_now(&self, box_id: u64) -> Result<u64, String> {
        let now = self.clock.now();
        let entry = {
            let mut inner = lock(&self.inner);
            let inner = &mut *inner;
            let Some(city) = inner.cities.get_mut(&box_id).filter(|city| city.may_save()) else {
                return Err("not_made".into());
            };
            city.asked = true;
            city.due = now + self.set.interval;
            let (base, line) = (city.base.clone().unwrap_or_default(), city.line.clone());
            let player = if city.player.is_empty() { inner.copies.player.clone() } else { city.player.clone() };
            let seq = inner.copies.next_seq(0);
            if disk::free(&self.folder).is_some_and(|free| free < self.set.min_free) {
                inner.lost.insert(box_id, seq);
                inner.bad.insert(box_id); // the game shows it until a save arrives
                self.warn(inner, "disk", "your disk is full, so your city is not saved. Make some space.");
                return Err("not_made".into());
            }
            let wall = self.clock.wall_ms();
            let entry = Entry {
                id: random_text(16), box_id, base, asked_ms: wall, expires_ms: wall + (self.set.answer_wait * 1000.0) as u64,
                server: self.server.clone(), line, seq, player,
                mods: inner.told.clone().unwrap_or_default(), answer: None,
            };
            inner.journal.push(entry.clone());
            if self.write_journal(inner).is_err() {
                inner.journal.pop();
                inner.lost.insert(box_id, seq);
                inner.bad.insert(box_id); // the game shows it until a save arrives
                self.warn(inner, "disk", "this PC does not let OpenRegions write its files, so your city is not saved. Check that \
                                          the disk is not full.");
                return Err("not_made".into());
            }
            inner.asking = Some(box_id);
            entry
        };
        // In one step with the look at the queue: `leaving` puts its event there before it looks at
        // `saving`. So no save begins after the game was allowed to leave.
        let left = {
            let mut gate = lock(&self.gate);
            gate.held.insert(box_id);
            gate.saving = !gate.queue.iter().any(|(event, _)| matches!(event, Event::Exit | Event::Enter));
            !gate.saving
        };
        let mut word = if left { "left" } else { "" };
        let mut answer = None;
        if !left {
            self.saves.ask(&entry.id, box_id, entry.expires_ms, &self.game);
        }
        let until = self.clock.now() + self.set.answer_wait + 1.0;
        while word.is_empty() {
            answer = self.answered(&entry);
            if answer.is_some() {
                break;
            }
            // A save that the game has begun is waited for, also when we have to stop.
            let end = if self.stopped() { "stopping" } else if self.has_left() { "left" } else { "" };
            if !end.is_empty() && self.saves.withdraw() {
                word = end;
            } else if self.clock.now() >= until {
                if self.saves.withdraw() {
                    word = "silent";
                }
                break;
            } else {
                self.clock.sleep(0.05);
            }
        }
        lock(&self.gate).saving = false;
        let word = match &answer {
            Some(answer) => self.take(&entry, answer),
            None if word.is_empty() => "silent".into(), // it may still come: `sweep` waits for it
            None => {
                self.close(&entry);
                word.into()
            }
        };
        {
            let mut inner = lock(&self.inner);
            inner.asking = None;
            self.release(&inner, box_id);
            if word.is_empty() {
                (inner.silent, inner.unmatched, inner.refused) = (0, 0, <_>::default());
                self.kick();
                return Ok(entry.seq);
            }
            if word == UNREAD {
                inner.file_at = self.clock.now() + self.set.retry[0].min(5.0);
            }
            // Not a fault: the player is elsewhere, or the city is not ready.
            if ![TOO_LARGE, DOUBTFUL].contains(&word.as_str()) {
                let due = self.clock.now() + self.set.interval.min(30.0);
                if let Some(city) = inner.cities.get_mut(&box_id) {
                    city.due = due;
                }
            }
        }
        let open = answer.map_or(0, |answer| answer.box_id);
        if word == "other_city" && self.found_elsewhere(box_id, open) {
            return Err(MOVED.into()); // no fault to tell: the right city is asked for at once
        }
        lock(&self.inner).refused = (word.clone(), if word == "other_city" { open } else { 0 });
        self.went_wrong(&entry, &word);
        Err(word)
    }

    // -- sending

    /// How many saves the server still takes in a row, as far as this PC knows.
    fn allowance(&self, inner: &mut Inner, spend: f64) -> f64 {
        let now = self.clock.now();
        inner.allowed = self.set.burst.min(inner.allowed + (now - inner.allowed_at) / self.set.period) - spend;
        inner.allowed_at = now;
        inner.allowed
    }

    fn pause(&self, inner: &Inner) -> f64 {
        self.set.retry[inner.failures.min(self.set.retry.len() - 1)]
    }

    /// Send the newest waiting copy of every city. `true`: nothing is waiting any more.
    pub fn flush(&self, force: bool) -> bool {
        let Ok(_one) = self.sending.try_lock() else { return false };
        let mut stuck: HashSet<u64> = HashSet::new(); // the server cannot take these now; the others go on
        let mut failed = false;
        let failures = lock(&self.inner).failures;
        loop {
            let line: Vec<Copy> = {
                let mut inner = lock(&self.inner);
                let inner = &mut *inner;
                let other: BTreeSet<u64> = inner.copies.waiting(&self.server).filter(|c| self.other_mods(inner, c.box_id))
                    .map(|c| c.box_id).collect();
                for &box_id in &other {
                    // Again with a newer save, because its files have to be named too.
                    let newest = inner.copies.waiting(&self.server).filter(|c| c.box_id == box_id).map(|c| c.seq).max();
                    if inner.mods_said.get(&box_id).copied() == newest {
                        continue;
                    }
                    // With their records, so that they can be put back too.
                    let files: Vec<String> = inner.copies.waiting(&self.server)
                        .filter(|c| c.box_id == box_id)
                        .filter_map(|c| Some(format!("{0}.egb and {0}.json", c.path.file_stem()?.to_string_lossy()))).collect();
                    let text = format!("the server does not take a save of {}, because the game has other mods now than its region. \
                                        It is kept on this PC, and the city stays closed. Start the game with the mods you had \
                                        then, and it is tried again. If that does not help: close the game, move {} \
                                        from {} to another folder and start the game again. The city then opens as it was at \
                                        the save before.", Self::name(inner, box_id), files.join(" and "), self.kept_in());
                    inner.mods_said.extend(newest.map(|seq| (box_id, seq)));
                    log::event("city_warning", "mods");
                    (self.say)(&format!("WARNING: {text}"));
                }
                stuck.extend(inner.copies.waiting(&self.server).filter(|c| self.refused_for_mods(inner, c.box_id)).map(|c| c.box_id));
                let waiting: Vec<&Copy> = inner.copies.waiting(&self.server).filter(|c| !stuck.contains(&c.box_id)).collect();
                // The oldest stay first: a later one builds on it.
                let Some(first) = waiting.first() else { break };
                let from = if force || failed { inner.not_before } else { inner.not_before.max(inner.retry_at) };
                if self.clock.now() < from || self.stopped() {
                    return false;
                }
                waiting.iter().filter(|c| c.box_id == first.box_id && c.same_line(first)).map(|c| (*c).clone()).collect()
            };
            match self.flush_line(&line) {
                Settled::Yes => {}
                Settled::NotThis => {
                    failed = true;
                    stuck.insert(line[0].box_id);
                }
                Settled::Nothing => return false, // no connection or no login: true for every city
            }
        }
        if stuck.is_empty() {
            return true;
        }
        if !failed {
            return false;
        }
        let mut inner = lock(&self.inner);
        // Another city that was saved does not make this one any better; once, however many there are.
        inner.failures = failures;
        inner.retry_at = self.clock.now() + self.pause(&inner);
        inner.failures += 1;
        inner.warned.insert("offline");
        false
    }

    fn supersede(&self, inner: &mut Inner, line: &[Copy]) {
        for older in line {
            inner.copies.mark(older.seq, SUPERSEDED);
            self.release(inner, older.box_id);
        }
    }

    /// Settle at least one copy of one stay, or say why not.
    fn flush_line(&self, line: &[Copy]) -> Settled {
        let item = line.last().expect("a line has a copy");
        let box_id = item.box_id;
        {
            let mut inner = lock(&self.inner);
            if inner.copies.of(box_id, &self.server).any(|c| c.state == SENT && c.seq > item.seq && c.same_line(item)) {
                // A late answer of the game: a later save of this stay went out before it.
                self.supersede(&mut inner, line);
                return Settled::Yes;
            }
        }
        let told = lock(&self.inner).told.clone();
        let mut result = self.send(item);
        let mut inner = lock(&self.inner);
        let inner = &mut *inner;
        // Another start can help, unless it was made with just what the server was told all the time. Then
        // the mods are told once more first: the server may know those of another PC of this player.
        let same_mods = told == inner.told && told.as_ref() == Some(&item.mods);
        let again = inner.copies.items.iter().find(|copy| copy.seq == item.seq).and_then(|copy| copy.mods_again);
        if result == Err(Fail::OtherMods) && same_mods && again == Some(false) {
            result = Err(Fail::Refused("it was played with other mods than its region has".into()));
        }
        let same_stay = inner.cities.get(&box_id).is_some_and(|city| city.line == item.line);
        let (name, place) = (Self::name(inner, box_id), self.kept_in());
        log::event("city_sent", format_args!("box={box_id} result={}", match &result {
            Ok(_) => "ok",
            Err(Fail::Offline { .. } | Fail::Dropped(_)) => "later",
            Err(Fail::Damaged) => "damaged",
            Err(Fail::NotUsed) => "not_used",
            Err(Fail::NotMine) => "not_mine",
            Err(Fail::Refused(_)) => "refused",
            Err(Fail::OtherMods) => "other_mods",
            Err(Fail::TooLarge(_)) => "too_large",
            Err(Fail::Conflict) => "conflict",
            Err(Fail::Lost) => "lost",
        }));
        let state = match result {
            Ok(served) => {
                inner.copies.change(item.seq, |copy| {
                    copy.state = SENT;
                    copy.served = served.clone();
                });
                self.supersede(inner, &line[..line.len() - 1]);
                self.saved(inner, item);
                // It may have been opened again during the upload, and then holds something older.
                let older = inner.cities.get(&box_id).is_some_and(|city| {
                    city.line != item.line && city.base.as_ref().is_some_and(|base| *base != served)
                });
                if inner.active == Some(box_id) && older {
                    self.stale(inner, box_id);
                }
                SENT
            }
            Err(why @ (Fail::Offline { .. } | Fail::Dropped(_) | Fail::Damaged)) => {
                let broken = why == Fail::Damaged;
                let (text, wait, kind) = match why {
                    Fail::Offline { text, wait, kind } => (text, wait, kind),
                    Fail::Dropped(text) => (text, 0.0, Away::Busy),
                    _ => ("the server could not read the save (400)".into(), 0.0, Away::Busy),
                };
                let pause = self.pause(inner);
                inner.failures += 1;
                inner.retry_at = self.clock.now() + pause;
                // The report of the mods waits for the list of cities, so do not stay away from that for long.
                inner.not_before = self.clock.now() + if inner.reached { wait } else { wait.min(MODS_SECONDS) };
                let mut damaged = 0;
                if let Some(copy) = inner.copies.items.iter_mut().find(|copy| copy.seq == item.seq) {
                    if !broken && copy.mods_again == Some(false) {
                        copy.mods_again = Some(true); // this was not the other try: another PC may speak meanwhile
                    }
                    copy.damaged += u32::from(broken);
                    copy.tried = true;
                    damaged = copy.damaged;
                }
                if !broken || damaged < 3 {
                    self.warn(inner, "offline", &format!("the last save of {name} is not on the server yet ({text}). It is kept on \
                                                          this PC and sent again."));
                    // Another city may still get through.
                    return if kind == Away::Busy { Settled::NotThis } else { Settled::Nothing };
                }
                self.spoil(inner, "refused", box_id, &format!("{name} was not saved: {text}, three times. A copy is kept in {place}."));
                REFUSED
            }
            Err(Fail::NotMine) => {
                for older in line {
                    if let Some(copy) = inner.copies.items.iter_mut().find(|copy| copy.seq == older.seq) {
                        copy.away = true;
                    }
                }
                self.release(inner, box_id);
                return Settled::Yes;
            }
            Err(Fail::OtherMods) => {
                for copy in inner.copies.items.iter_mut().filter(|copy| line.iter().any(|older| older.seq == copy.seq)) {
                    copy.mods_refused = Some(told.clone());
                    if same_mods {
                        copy.mods_again = copy.mods_again.or(Some(true));
                    }
                }
                return Settled::Yes;
            }
            Err(Fail::NotUsed) => {
                self.spoil(inner, "unused", box_id, &format!(
                    "the server kept the last save of {name}, but it does not use it. If you open the city again now, it is as it \
                     was at the save before. You can play on: the next save is tried as usual. A copy of this one is in {place}."));
                UNUSED
            }
            Err(Fail::TooLarge(text)) => {
                if let Some(city) = inner.cities.get_mut(&box_id).filter(|_| same_stay) {
                    city.frozen = true;
                }
                // Within our own limits, so this server has lower ones.
                self.spoil(inner, "large", box_id, &format!(
                    "{name} is too big for this server. {text}. Nothing you do in it now is saved, and the server keeps the last \
                     save that did fit. A copy is kept in {place}. Tell the server operator."));
                REFUSED
            }
            Err(Fail::Refused(text)) => {
                self.spoil(inner, "refused", box_id, &format!("{name} was not saved: {text}. A copy is kept in {place}."));
                REFUSED
            }
            Err(why @ (Fail::Conflict | Fail::Lost)) => {
                for older in &line[..line.len() - 1] {
                    inner.copies.mark(older.seq, CONFLICT);
                }
                let text = match (why == Fail::Lost, same_stay) {
                    (true, true) => format!("the server has no save of {name} any more. Nothing you do in it now is saved. Your copy \
                                             from this PC is kept in {place}. Tell the server operator."),
                    (true, false) => format!("the server has no save of {name} any more, and the save on this PC may be of another \
                                              city that was there before. So it is not used. It is kept in {place}; the server \
                                              operator can help."),
                    (false, true) => format!("{name} was changed somewhere else (another PC?) after you opened it here. To protect \
                                              the newer city, nothing you do in it now is saved. Go to the main menu and open the \
                                              city again. Your copy from this PC is kept in {place}."),
                    (false, false) => format!("{name} was changed somewhere else (another PC?) before its last save from this PC got \
                                               to the server. The newer city stays there, and the save from this PC is not used. It \
                                               is kept in {place}."),
                };
                self.conflict(inner, box_id, same_stay, &text);
                CONFLICT
            }
        };
        if state != SENT {
            inner.copies.mark(item.seq, state);
        }
        inner.failures = 0;
        self.release(inner, box_id);
        Settled::Yes
    }

    /// The server serves this copy now.
    fn saved(&self, inner: &mut Inner, item: &Copy) {
        inner.last_saved = log::local_time(item.saved_ms);
        inner.mods_said.remove(&item.box_id);
        inner.bad.remove(&item.box_id);
        for kind in ["offline", "game", "file", "disk", "overdue", "unseen"] {
            inner.warned.remove(kind);
        }
        if inner.copies.of(item.box_id, &self.server).next_back().is_some_and(|last| last.seq == item.seq) {
            // Not after an older copy: then the last changes are still missing there.
            inner.spoilt.remove(&item.box_id);
            for kind in ["refused", "unused", "doubt", "large"] {
                if !inner.spoilt.values().any(|other| *other == kind) {
                    inner.warned.remove(kind);
                }
            }
            inner.conflicts.remove(&item.box_id);
        }
        (self.say)(&format!("Saved on the server: {}, as it was at {}.", Self::name(inner, item.box_id), inner.last_saved));
    }

    fn own_boxes(&self, api: &ServerApi) -> Result<HashMap<u64, Own>, Fail> {
        let own = api.own_boxes()?;
        lock(&self.inner).names.extend(own.iter().map(|(id, own)| (*id, own.name.clone())));
        Ok(own)
    }

    /// Upload one copy. Returns the SHA-256 of what the server serves after it.
    fn send(&self, item: &Copy) -> Result<String, Fail> {
        // All of it with one login: another player's gets a "no" that says nothing about this save.
        let login = self.api.login.token(None);
        let (player, number) = self.api.login.who();
        let api = if login.is_ok() { self.api.only_with(number) } else { self.api.clone() };
        let own = self.own_boxes(&api);
        lock(&self.inner).reached = own.is_ok();
        let own = own?;
        let Some(mine) = own.get(&item.box_id) else {
            return Err(if !item.player.is_empty() && player != item.player { Fail::NotMine } else {
                Fail::Refused("it is not one of your cities".into())
            });
        };
        let upload = Upload::open(&item.path, &item.sha)?;
        let served = api.served(item.box_id)?;
        // What the upload names as its base; `None`: an earlier try did arrive, only its answer was
        // lost.
        let mut base = match &served {
            // Its file is lost there; the condition of the upload decides.
            None => Some(item.base.clone()),
            // The server has lost the city, and nothing newer is there: this brings it back. Under
            // another name it is a new city, on a server that was emptied and counts from 1 again.
            Some(now) if now.is_empty() && !item.base.is_empty() && mine.tick > 0 && !item.name.is_empty()
                && item.name == mine.name => Some(String::new()),
            Some(now) if *now != item.base => self.our_own(&api, item, now)?,
            Some(now) => Some(now.clone()),
        };
        let mut now_served = served.unwrap_or_default(); // not asked again: another PC can have saved since
        let mut tick = u64::from(item.ticks).max(mine.tick);
        let mut last = false;
        while let Some(from) = base.clone() {
            self.allowance(&mut lock(&self.inner), 1.0);
            match api.put(item.box_id, tick, &upload, &from) {
                Ok(stored) if stored.promoted => {
                    now_served = if stored.sha.is_empty() {
                        // The end of the answer was lost, and another PC can have saved since.
                        let (sha, same) = api.compare(item.box_id, std::slice::from_ref(&item.path))?;
                        if same != [true] {
                            return Err(Fail::Conflict);
                        }
                        sha
                    } else {
                        stored.sha
                    };
                    break;
                }
                Ok(_) => {
                    let clock = api.own_boxes()?.get(&item.box_id).map_or(0, |own| own.tick);
                    if clock <= tick {
                        return Err(Fail::NotUsed); // the same bytes would get the same answer again
                    }
                    if last {
                        return Err(busy("the city's clock on the server moved on during the save"));
                    }
                    tick = clock; // a play log moved the server's clock on in between
                }
                Err(Fail::Conflict) => {
                    // An upload of this same copy that an earlier start left running can have arrived
                    // meanwhile. Another city there is a conflict, which `our_own` says again.
                    let there = api.served(item.box_id)?.unwrap_or_default();
                    if there.is_empty() {
                        return Err(Fail::Conflict);
                    }
                    base = self.our_own(&api, item, &there)?;
                    if base.is_some() && last {
                        return Err(busy("the city changed on the server during the save"));
                    }
                    now_served = there;
                }
                Err(why) => return Err(why),
            }
            last = true;
        }
        let now = self.clock.now();
        // Only the stay it was made in. A city that was opened again meanwhile holds something older,
        // and must not count as the city the server has now.
        if let Some(city) = lock(&self.inner).cities.get_mut(&item.box_id).filter(|city| city.line == item.line) {
            city.base = Some(now_served.clone());
            city.last_ok = now;
            city.overdue_said = false;
        }
        Ok(now_served)
    }

    /// The server has something else than this copy started from. Fine only when that is an earlier
    /// copy of the same stay: then what it serves, or `None` when it is this copy.
    fn our_own(&self, api: &ServerApi, item: &Copy, served: &str) -> Result<Option<String>, Fail> {
        if served.is_empty() {
            return Err(Fail::Lost);
        }
        let earlier: Vec<Copy> = lock(&self.inner).copies.of(item.box_id, &item.server)
            .filter(|c| c.seq < item.seq && c.same_line(item)).cloned().collect();
        if earlier.iter().any(|copy| copy.served == served) {
            return Ok(Some(served.into()));
        }
        // The answer to an upload may have been lost.
        let sent = earlier.into_iter().filter(|c| [WAITING, SENT, SUPERSEDED].contains(&c.state)).map(|c| c.path);
        let files: Vec<PathBuf> = std::iter::once(item.path.clone()).chain(sent).collect();
        let (sha, same) = api.compare(item.box_id, &files)?;
        match same.iter().position(|same| *same) {
            Some(0) => Ok(None),
            Some(_) => Ok(Some(sha)),
            None => Err(Fail::Conflict),
        }
    }

    /// After a load: is the city the player's own, and is it what the server has?
    fn look_up(&self) {
        let now = self.clock.now();
        let (box_id, line) = {
            let inner = lock(&self.inner);
            let Some(box_id) = inner.active else { return };
            let Some(city) = inner.cities.get(&box_id).filter(|city| !city.looked && now >= city.look_at) else { return };
            (box_id, city.line.clone())
        };
        let found = self.own_boxes(&self.api).and_then(|own| {
            let served = if own.contains_key(&box_id) { self.api.served(box_id)? } else { None };
            Ok((own.get(&box_id).cloned(), served))
        });
        let mut inner = lock(&self.inner);
        let inner = &mut *inner;
        // Opened again meanwhile: that stay is looked up on its own.
        let Some(city) = inner.cities.get_mut(&box_id).filter(|city| city.line == line) else { return };
        let (own, served) = match found {
            Ok(found) => found,
            Err(Fail::Refused(_)) => (None, None),
            Err(_) => {
                (city.look_at, city.tried) = (now + 10.0, true);
                return;
            }
        };
        (city.mine, city.looked) = (Some(own.is_some()), true);
        let (Some(own), Some(served), Some(base)) = (own, served, city.base.clone()) else { return };
        let sent: Vec<u64> = inner.copies.of(box_id, &self.server).filter(|c| c.state == SENT).map(|c| c.seq).collect();
        if inner.copies.of(box_id, &self.server).any(|c| c.state == WAITING && c.line == line) {
            return;
        }
        if served != base {
            self.stale(inner, box_id);
        } else if served.is_empty() && !sent.is_empty() {
            if own.tick > 0 {
                let text = format!("the server opened {} as an empty city, although it was saved there before. Nothing you do in it \
                                    now is saved. Your last copies are in {}. Tell the server operator before you play on.",
                                   Self::name(inner, box_id), self.kept_in());
                self.conflict(inner, box_id, true, &text);
            } else {
                // Given up and claimed again: the copies belong to the city that was there.
                sent.into_iter().for_each(|seq| inner.copies.mark(seq, SUPERSEDED));
            }
        }
    }

    // -- what the game does

    /// The city is loaded for sure, because it runs, and no other one is being opened.
    fn ready(&self, inner: &Inner, city: &City) -> bool {
        if city.base.is_none() || city.left.is_some() || inner.loading.is_some() {
            return false;
        }
        let since = |at: f64| self.clock.now() - at;
        match (city.played, city.shown) {
            (Some(at), _) if since(at) >= self.set.first_played => true,
            (_, Some(at)) => since(at) >= self.set.first_shown,
            (Some(_), None) => false,
            (None, None) => since(city.loaded) >= self.set.first_quiet,
        }
    }

    fn follow(&self, inner: &mut Inner, event: Event, box_id: u64, player: &str) {
        let now = self.clock.now();
        inner.cities.entry(box_id).or_default();
        match event {
            Event::Enter => {
                for city in inner.cities.values_mut() {
                    city.entered = None; // only one city is being opened
                    city.ended = city.ended.or(Some(now));
                }
                inner.cities.entry(box_id).or_default().entered = Some(now);
                (inner.loading, inner.unmatched, inner.refused) = (Some(box_id), 0, <_>::default());
                self.kick(); // the load that follows waits for it
            }
            Event::Load(sha) => {
                let city = &inner.cities[&box_id];
                let entry = city.entered.is_some_and(|at| now - at < ENTRY_SECONDS);
                if (!entry && city.base.is_some() && inner.active == Some(box_id)) || !(sha.is_empty() || is_sha(&sha)) {
                    return; // a refresh next door; the open city keeps what it was loaded from
                }
                // Read by a neighbour, and it is the save that we know: the game may still have this city open behind it.
                if !entry && city.opened && city.base.as_ref() == Some(&sha) {
                    return;
                }
                inner.missed |= city.without_save(now);
                let mut city = City { base: Some(sha), loaded: now, last_ok: now, line: random_text(8),
                                      player: player.into(), ..City::default() };
                if entry {
                    (inner.active, inner.loading) = (Some(box_id), None);
                    (city.due, city.opened) = (now, true);
                    self.kick();
                }
                inner.cities.insert(box_id, city);
            }
            Event::Held => {
                *inner.turned_away.entry(box_id).or_default() += 1;
                let name = Self::name(inner, box_id);
                let waits = |mods: bool| inner.copies.waiting(&self.server)
                    .any(|copy| copy.box_id == box_id && self.other_mods(inner, copy.box_id) == mods);
                (self.say)(&if waits(false) {
                    format!("WARNING: {name} stays closed, because its last save is not on the server yet. This file says when it \
                             is saved; then open the city again. You lose nothing by waiting.")
                } else if waits(true) {
                    format!("WARNING: {name} stays closed, because the game has other mods now than its region. \
                             The warning about that in this file says what you can do.")
                } else {
                    format!("WARNING: {name} stays closed for now. The first line of this file says why.")
                });
            }
            Event::Shown => {
                // Only of the city that was just opened: the region view may read other ones.
                let good = inner.active == Some(box_id) && inner.loading.is_none();
                let city = inner.cities.entry(box_id).or_default();
                if good && city.opened && city.shown.is_none() && city.left.is_none() {
                    city.shown = Some(now);
                }
            }
            Event::Play => {
                if inner.loading.is_some_and(|other| other != box_id) && inner.active != Some(box_id) {
                    return;
                }
                // The game sends what was left of the play log of the last city after it opened this
                // one. That says nothing about where the player is: we saw this one being opened.
                if inner.loading != Some(box_id)
                    && inner.active.filter(|here| *here != box_id).and_then(|here| inner.cities.get(&here))
                        .is_some_and(|here| here.opened && here.left.is_none())
                {
                    log::event("play_log_of_another_city", format_args!("box={box_id} open={:?}", inner.active));
                    return;
                }
                let city = inner.cities.entry(box_id).or_default();
                if let Some(left) = city.left {
                    if now - left < LATE_SECONDS {
                        return; // the last play log of a city can arrive after the leaving
                    }
                    (city.left, city.played) = (None, None); // it runs on all the same
                }
                city.played = city.played.or(Some(now));
                city.ended = None;
                if inner.active != Some(box_id) {
                    city.due = city.due.max(now);
                }
                (inner.active, inner.loading) = (Some(box_id), None);
            }
            Event::Exit => {
                inner.cities.entry(box_id).or_default().left = Some(now);
                if inner.active == Some(box_id) {
                    inner.active = None;
                }
            }
        }
    }

    // -- the note on the game's screen

    /// What the player has to know while playing, as `save_menu.js` knows the words. What is solved is
    /// not in it any more. It never waits for the server.
    pub fn notes(&self) -> Value {
        if self.broken.load(Ordering::Acquire) {
            return json!({"notes": [{"what": "stopped", "box": 0, "city": ""}]});
        }
        let no_login = self.api.login.player().is_empty();
        let mut inner = lock(&self.inner);
        let inner = &mut *inner;
        let held = lock(&self.gate).held.clone();
        inner.turned_away.retain(|box_id, _| held.contains(box_id));
        let mut found: Vec<(&str, u64)> = Vec::new();
        if no_login && inner.known.as_ref().is_some_and(|player| !player.is_empty()) {
            found.push(("login", 0));
        }
        let copies = |box_id: u64| inner.copies.waiting(&self.server).filter(move |copy| copy.box_id == box_id);
        found.extend(inner.turned_away.keys().map(|b| {
            (if copies(*b).next().is_some() && copies(*b).all(|c| self.other_mods(inner, c.box_id)) { "closed_mods" } else { "closed" }, *b)
        }));
        let open = inner.active.and_then(|b| Some((b, inner.cities.get(&b)?)));
        if let Some((box_id, city)) = open {
            let what = if city.other { "other_player" }
                else if city.frozen && inner.conflicts.contains(&box_id) { "conflict" }
                else if city.base.is_none() && inner.bad.contains(&box_id) && inner.warned.contains("unseen") { "unseen" }
                // In the region view nothing is built, so there "lost" is enough.
                else if inner.bad.contains(&box_id) && inner.refused.0 != "no_city" { "not_saved" }
                else { "" };
            match inner.refused.1 {
                // The game has a city open that we did not see being opened: that is the one at risk.
                0 => {}
                _ if what != "not_saved" => {}
                other => found.push(("unseen", other)),
            }
            if !what.is_empty() && !(what == "not_saved" && inner.refused.1 != 0) {
                found.push((what, box_id));
            }
        }
        found.extend(inner.spoilt.iter().map(|(b, kind)| (if *kind == "large" { "too_large" } else { "lost" }, *b)));
        found.extend(inner.conflicts.iter().chain(&inner.bad).map(|b| ("lost", *b)));
        found.extend(inner.lost.iter().filter(|(b, seq)| self.not_made_good(inner, **b, **seq)).map(|(b, _)| ("lost", *b)));
        found.extend(inner.copies.waiting(&self.server).filter(|copy| copy.tried || no_login).map(|copy| ("kept", copy.box_id)));
        // One word for each city, the first above.
        let mut seen = HashSet::new();
        found.retain(|(_, box_id)| seen.insert(*box_id));
        let list: Vec<Value> = found.into_iter().map(|(what, box_id)| {
            // The script shows it again when the player tried again.
            json!({"what": what, "box": box_id, "tries": inner.turned_away.get(&box_id).copied().unwrap_or(0), "city": inner.names.get(&box_id).map_or("", String::as_str)})
        }).collect();
        json!({"notes": list})
    }

    /// A save that went wrong, and no later one of that city is on the server.
    fn not_made_good(&self, inner: &Inner, box_id: u64, seq: u64) -> bool {
        !inner.copies.of(box_id, &self.server).any(|copy| copy.state == SENT && copy.seq > seq)
    }

    // -- the Options window of the game

    fn describe(request: &Request) -> Value {
        json!({"id": request.id, "state": request.state, "why": request.why, "wait": request.wait})
    }

    fn end_old_request(inner: &mut Inner, now: f64) {
        if let Some(r) = inner.request.as_mut().filter(|r| matches!(r.state, "asked" | "saving")) {
            if now - r.at > if r.state == "saving" { END_SECONDS } else { TAKE_SECONDS } {
                (r.state, r.why, r.copy) = ("no", "no_answer".into(), None);
            }
        }
    }

    /// Ask for a save. While one is asked for or running, that one is the answer.
    pub fn window_ask(&self, menu: bool) -> Value {
        let now = self.clock.now();
        let mut inner = lock(&self.inner);
        Self::end_old_request(&mut inner, now);
        if let Some(request) = inner.request.as_ref().filter(|r| matches!(r.state, "asked" | "saving")) {
            return Self::describe(request);
        }
        let new = Request { id: random_text(8), menu, at: now, state: "asked", why: String::new(), wait: 0, copy: None };
        Self::describe(inner.request.insert(new))
    }

    pub fn window_state(&self, id: &str) -> Value {
        let mut inner = lock(&self.inner);
        Self::end_old_request(&mut inner, self.clock.now());
        match inner.request.as_ref().filter(|request| request.id == id) {
            Some(request) => Self::describe(request),
            None => json!({"id": id, "state": "no", "why": "unknown", "wait": 0}),
        }
    }

    /// Why the open city cannot be saved now, and the seconds until it can.
    fn why_not(&self, inner: &mut Inner, menu: bool) -> Option<(&'static str, f64)> {
        if inner.loading.is_some() {
            return Some(("loading", 0.0));
        }
        let Some(city) = inner.active.and_then(|box_id| inner.cities.get(&box_id)) else { return Some(("no_city", 0.0)) };
        if city.mine == Some(false) {
            return Some(("not_yours", 0.0));
        }
        if city.frozen {
            return Some(("frozen", 0.0));
        }
        if !city.may_save() || !self.ready(inner, city) {
            return Some(("loading", 0.0));
        }
        // Opening the window leaves one save for the click that may follow.
        let needed = if menu { 2.0 } else { 1.0 };
        let wait = ((needed - self.allowance(inner, 0.0)) * self.set.period).max(inner.not_before - self.clock.now());
        (wait > 0.0).then_some(("too_often", wait))
    }

    fn window_turn(&self) {
        let now = self.clock.now();
        let box_id = {
            let mut inner = lock(&self.inner);
            let inner = &mut *inner;
            Self::end_old_request(inner, now);
            let Some(request) = &inner.request else { return };
            if let Some((seq, until)) = request.copy {
                let end = match inner.copies.get(seq) {
                    // Superseded: a later one of this stay is there.
                    Some(copy) if [SENT, SUPERSEDED].contains(&copy.state) => ("saved", ""),
                    Some(copy) if copy.state != WAITING => ("no", copy.state),
                    Some(copy) if !copy.tried && now <= until => return,
                    _ => ("no", "kept"),
                };
                return Self::tell(inner, end.0, end.1, 0.0);
            }
            if request.state != "asked" {
                return;
            }
            let menu = request.menu;
            if let Some((why, wait)) = self.why_not(inner, menu) {
                return Self::tell(inner, "no", why, wait);
            }
            Self::tell(inner, "saving", "", 0.0);
            inner.active
        };
        let Some(box_id) = box_id else { return };
        let mut result = self.save(box_id);
        if result.as_ref().is_err_and(|word| word == MOVED) {
            let open = lock(&self.inner).active; // once: a second time is a fault
            result = open.map_or(result, |open| self.save(open));
        }
        let mut inner = lock(&self.inner);
        match result.as_ref().map_err(String::as_str) {
            Ok(seq) => {
                let until = self.clock.now() + KEPT_SECONDS;
                if let Some(request) = &mut inner.request {
                    request.copy = Some((*seq, until));
                }
            }
            Err("too_soon" | "in_flight") => Self::tell(&mut inner, "no", "too_often", 5.0), // 5 s between two saves
            Err(word) => Self::tell(&mut inner, "no", match word {
                "left" | "no_city" => "no_city",
                "other_city" => "unused", // one that we did not see being opened: only opening it again helps
                "silent" | "expired" | "not_run" => "game_silent",
                "other_game_version" | "writer_changed" | "no_save_folder" => "cannot", // trying again does not help
                TOO_LARGE => TOO_LARGE,
                _ => "not_made",
            }, 0.0),
        }
    }

    fn tell(inner: &mut Inner, state: &'static str, why: &str, wait: f64) {
        if let Some(request) = &mut inner.request {
            (request.state, request.why, request.wait) = (state, why.into(), wait.ceil() as u64);
            if state != "saving" {
                request.copy = None;
            }
        }
    }

    // -- the two threads

    /// The thread of `turn_events` and `turn_saves` is about to end.
    pub fn end(&self) {
        self.saves.end();
    }

    /// Follow the game and pick up its files.
    pub fn turn_events(&self) {
        let known = lock(&self.inner).journal_known;
        if known || (self.list_copies() && self.read_journal()) {
            // What an earlier start left behind.
            if !self.swept.load(Ordering::Acquire) {
                self.sweep(true);
                lock(&self.inner).lost.clear(); // told now; from here on it is about this start
                self.swept.store(true, Ordering::Release);
            }
            self.look_again();
        }
        {
            let player = self.api.login.player();
            let mut inner = lock(&self.inner);
            let queue = std::mem::take(&mut lock(&self.gate).queue);
            for (event, box_id) in queue {
                self.follow(&mut inner, event, box_id, &player);
            }
        }
        if self.swept.load(Ordering::Acquire) {
            self.sweep(false);
        }
    }

    /// Ask for a save when one is due.
    pub fn turn_saves(&self) {
        if !self.swept.load(Ordering::Acquire) {
            return;
        }
        self.window_turn();
        let now = self.clock.now();
        let (box_id, due) = {
            let mut inner = lock(&self.inner);
            let inner = &mut *inner;
            let Some(box_id) = inner.active else { return };
            let city = inner.cities[&box_id].clone();
            if city.base.is_none() && city.may_be_own() && city.played.is_some_and(|at| now - at > self.set.first_played) {
                inner.bad.insert(box_id);
                self.warn(inner, "unseen", "OpenRegions did not see this city load, so it is not saved. Go to the main menu and \
                                            open the city again.");
            }
            let due = self.ready(inner, &city) && now >= city.due && self.allowance(inner, 0.0) >= 1.0;
            (box_id, due)
        };
        if due && !self.stopped() {
            let _ = self.save(box_id);
        }
        let mut inner = lock(&self.inner);
        let inner = &mut *inner;
        let Some(city) = inner.cities.get_mut(&box_id) else { return };
        if city.base.is_some() && city.mine == Some(true) && !city.frozen && !city.overdue_said
            && self.clock.now() - city.last_ok > self.set.overdue
        {
            city.overdue_said = true;
            inner.bad.insert(box_id);
            let last = if inner.last_saved.is_empty() { String::new() } else { format!(" (last save: {})", inner.last_saved) };
            let text = format!("{} has not been saved on the server for {} minutes{last}.", Self::name(inner, box_id),
                               (self.set.overdue / 60.0) as u64);
            self.warn(inner, "overdue", &text);
        }
    }

    /// The open city belongs to who was logged in when it opened. `own`: the cities of who is now,
    /// which is the same player when the open one is among them: they only have another name.
    fn other_player(&self, inner: &mut Inner, player: &str, own: &HashMap<u64, Own>) {
        for (box_id, city) in &mut inner.cities {
            if city.player.is_empty() || own.contains_key(box_id) {
                city.player = player.into();
            }
        }
        let Some((box_id, city)) = inner.active.and_then(|id| Some((id, inner.cities.get_mut(&id)?))) else { return };
        if player.is_empty() || city.player == player || city.frozen || city.mine == Some(false) {
            return; // the last one: only a visit
        }
        city.other = true;
        city.frozen = true;
        inner.bad.insert(box_id);
        (self.say)(&format!("WARNING: somebody else logged in while {} was open, so nothing you do in it now is saved. Log in as the \
                             player it belongs to, go to the main menu and open the city again.", Self::name(inner, box_id)));
    }

    /// Whose copies are they? Asked after each login of another player.
    fn sort_out(&self) {
        if self.api.login.token(None).is_err() {
            return; // nobody yet; sending says why
        }
        let (now, (player, number)) = (self.clock.now(), self.api.login.who());
        {
            let mut inner = lock(&self.inner);
            let inner = &mut *inner;
            if inner.known.as_ref() == Some(&player) || now < inner.adopt_at {
                return;
            }
            inner.copies.player = player.clone();
            inner.copies.items.iter_mut().for_each(|copy| copy.away = false);
            if player.is_empty() {
                inner.known = Some(player);
                return;
            }
            inner.known = None; // until all of this is done
        }
        let others = |inner: &Inner| inner.copies.waiting_for_others(&self.server).next().is_some()
            || inner.cities.values().any(|city| !city.player.is_empty() && city.player != player);
        let ask = others(&lock(&self.inner));
        let own = if ask {
            match self.own_boxes(&self.api.only_with(number)) {
                Ok(own) => own,
                Err(_) => return lock(&self.inner).adopt_at = now + 10.0,
            }
        } else {
            HashMap::new()
        };
        let mut inner = lock(&self.inner);
        let inner = &mut *inner;
        // One that came in meanwhile is sorted out in the next turn.
        let new = !ask && inner.copies.waiting_for_others(&self.server).next().is_some();
        self.other_player(inner, &player, &own);
        if new {
            return;
        }
        inner.known = Some(player);
        inner.copies.adopt(&self.server, |box_id| own.get(&box_id).map(|own| own.name.clone()));
        let mut names: Vec<String> = inner.copies.waiting_for_others(&self.server).map(|c| c.player.clone()).collect();
        names.sort();
        names.dedup();
        for name in names {
            (self.say)(&format!("A city save of {name} waits on this PC. It is sent when {name} logs in and plays here. If that was \
                                 your own earlier name, tell the server operator: the save is kept in {}.", self.kept_in()));
        }
        let held: Vec<u64> = lock(&self.gate).held.iter().copied().collect();
        held.into_iter().for_each(|box_id| self.release(inner, box_id));
    }

    /// Everything that needs the server.
    pub fn talk(&self) {
        // First the files of an earlier start: they belong before anything newer.
        if !self.swept.load(Ordering::Acquire) {
            return;
        }
        let force = self.kicked.swap(false, Ordering::AcqRel);
        self.sort_out();
        self.look_up();
        self.flush(force);
    }

    // -- for tests

    /// What is known, as a test wants to see it.
    pub fn report(&self) -> Value {
        let problem = self.problem();
        let inner = lock(&self.inner);
        let cities: serde_json::Map<String, Value> = inner.cities.iter().map(|(id, c)| (id.to_string(), json!({
            "base": c.base, "mine": c.mine, "frozen": c.frozen, "due": c.due, "left": c.left, "played": c.played}))).collect();
        let gate = lock(&self.gate);
        json!({"problem": problem, "active": inner.active, "journal": inner.journal.len(), "cities": cities,
               "states": inner.copies.items.iter().map(|c| c.state).collect::<Vec<_>>(), "saving": gate.saving,
               "held": gate.held.iter().collect::<Vec<_>>(), "retry_at": inner.retry_at})
    }

    /// Set something as a test needs it.
    pub fn arrange(&self, what: &str, box_id: u64, value: f64) {
        let mut inner = lock(&self.inner);
        match what {
            "retry_at" => inner.retry_at = value,
            "due" => inner.cities.entry(box_id).or_default().due = value,
            "played" => inner.cities.entry(box_id).or_default().played = Some(value),
            "left" => inner.cities.entry(box_id).or_default().left = Some(value),
            "mine" => inner.cities.entry(box_id).or_default().mine = Some(value > 0.0),
            "frozen" => inner.cities.entry(box_id).or_default().frozen = value > 0.0,
            _ => {}
        }
    }
}

enum Settled {
    Yes,
    /// The server does not take this city now.
    NotThis,
    /// It takes nothing now.
    Nothing,
}
