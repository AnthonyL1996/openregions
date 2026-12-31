//! The player's login while the game runs: the access token, its renewal and the game session behind
//! it. The file is in `store.rs`, the first login in the browser in `sign_in.rs`. No token ever leaves
//! these three except towards the server.

use crate::config::{Config, Server};
use crate::http::{Head, Refuse};
use crate::lock;
use crate::log;
use crate::sign_in::SignIn;
use crate::store::{Store, Tokens, now, tokens_from};
use crate::upstream::Upstream;
use serde_json::{Value, json};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

pub const API: &str = "/openscp/v1";
/// A renewal uses up the stored refresh token. When its answer is lost, the server takes the same
/// one again for less than a minute, and later ends the login for it. So one try is short, and with
/// these waits the next two come inside that minute (0, at most 20 and 45 seconds).
const RENEW_TIME: Duration = Duration::from_secs(15);
const RETRY: (Duration, Duration) = (Duration::from_secs(5), Duration::from_secs(20));
/// A stop leaves a renewal this long to end, or the new token would be lost.
const RENEW_GRACE: Duration = Duration::from_secs(5);
const ASK_TIME: Duration = Duration::from_secs(20);

/// After a browser login ended, in whatever way, the game's next question opens no new one for this long.
const SIGN_IN_AGAIN: Duration = Duration::from_secs(60);

/// The player has to log in with the browser. Not 401: that would tell the game that its own
/// session has ended.
pub const NO_LOGIN: Refuse = Refuse(503, "login_needed");

#[derive(Default)]
struct Held {
    tokens: Option<Tokens>,
    stamp: Option<(SystemTime, u64)>,
    /// Renewed, but not on disk yet: the refresh token in the file is used up.
    unsaved: bool,
    /// When, and how long to wait after it.
    failed: Option<(Instant, Duration, Refuse)>,
}

/// Which of the two the server did not accept.
pub enum Refused {
    Token,
    Session,
}

pub fn refused(head: &Head) -> Option<Refused> {
    (head.status == 401).then(|| {
        let bearer = head.all("www-authenticate").any(|v| {
            v.get(..6).is_some_and(|start| start.eq_ignore_ascii_case("bearer"))
        });
        if bearer { Refused::Token } else { Refused::Session }
    })
}

/// What a game session needs besides the login, with limits on how often one is asked for.
#[derive(Default)]
struct Game {
    session: Option<(String, u64)>,
    asked: Vec<Instant>,
    failed: Option<(Instant, Duration, Refuse)>,
}

/// Without the player's own click the browser opens this often in one start of the game.
const BY_ITSELF: u8 = 3;
const SIGN_OUT_TIME: Duration = Duration::from_secs(8);

/// The browser login: asked for, under way, and how the last one ended.
#[derive(Default)]
struct Asked {
    wanted: bool,
    running: bool,
    ended: Option<Instant>,
    why: &'static str,
    by_itself: u8,
    /// The player logged out: only they start the next login.
    left: bool,
}

/// For the button and the note in the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    In,
    /// The browser has the login page.
    Busy,
    /// And why the last try failed.
    Out(&'static str),
}

pub struct Login {
    server: Server,
    store: Store,
    upstream: Arc<Upstream>,
    held: Mutex<Held>,
    /// Which login `held` has.
    number: AtomicU64,
    /// One renewal at a time; the others wait for its result.
    flight: Mutex<()>,
    game: Mutex<Game>,
    ws: Mutex<Option<(Server, String)>>,
    sign_in: Box<dyn SignIn>,
    asked: Mutex<Asked>,
}

impl Login {
    /// `folder`: the plugin's own folder.
    pub fn new(config: &Config, folder: &Path, upstream: Arc<Upstream>, sign_in: Box<dyn SignIn>) -> Login {
        Login {
            store: Store::new(folder, &config.server),
            server: config.server.clone(),
            upstream,
            held: Mutex::default(),
            number: AtomicU64::new(0),
            flight: Mutex::default(),
            game: Mutex::default(),
            ws: Mutex::new(config.ws.clone()),
            sign_in,
            asked: Mutex::default(),
        }
    }

    /// The player's name as the server gave it; "" while there is no login.
    pub fn player(&self) -> String {
        lock(&self.held).tokens.as_ref().map_or(String::new(), |t| t.player.clone())
    }

    /// The player and a number for this login. A renewal keeps the number, also under a new name.
    pub fn who(&self) -> (String, u64) {
        let held = lock(&self.held);
        (held.tokens.as_ref().map_or(String::new(), |t| t.player.clone()), self.number.load(Ordering::Acquire))
    }

    /// The token of this login now, after a renewal too; `None` when another one is in use.
    pub fn token_of(&self, number: u64) -> Option<String> {
        let held = lock(&self.held);
        let same = self.number.load(Ordering::Acquire) == number;
        held.tokens.as_ref().filter(|_| same).map(|t| t.access.clone())
    }

    /// Only while `held` is locked: another login comes in its place.
    fn other_login(&self) {
        self.number.fetch_add(1, Ordering::AcqRel);
    }

    /// The game wants to log in and there is no login. Never waits.
    pub fn want_sign_in(&self) {
        let mut asked = lock(&self.asked);
        let busy = asked.running || asked.wanted;
        if !busy && !asked.left && asked.by_itself < BY_ITSELF && asked.ended.is_none_or(|at| at.elapsed() >= SIGN_IN_AGAIN) {
            asked.wanted = true;
            asked.by_itself += 1;
        }
    }

    /// The player clicked "Log in". While the page is open already, open it once more.
    pub fn sign_in_now(&self) {
        if self.state() == State::In {
            return;
        }
        let mut asked = lock(&self.asked);
        asked.left = false;
        if asked.running { self.sign_in.again() } else { asked.wanted = true }
    }

    pub fn state(&self) -> State {
        let last = {
            let asked = lock(&self.asked);
            if asked.running || asked.wanted {
                return State::Busy;
            }
            asked.why
        };
        // A stored one that could not be renewed yet, because the server is away, is a login too. One that this Windows
        // user cannot open is none.
        if lock(&self.held).tokens.is_some() || !matches!(self.store.load(), Ok(None)) { State::In } else { State::Out(last) }
    }

    /// Log out: this PC forgets the login, and the server is asked to end it. `Err`: still logged in.
    /// `no`: why not now.
    pub fn sign_out(&self, no: impl Fn() -> Option<&'static str>) -> Result<(), &'static str> {
        {
            let mut asked = lock(&self.asked);
            if asked.running || asked.wanted {
                return Err("busy");
            }
            asked.left = true; // before the login is gone: the game may ask for one at any moment
            asked.why = "";
        }
        let _ = self.token(None); // a fresh one, or the server does not know who leaves
        // That can take long, and the player may have opened a city since.
        if let Some(why) = no() {
            lock(&self.asked).left = false;
            return Err(why);
        }
        let token = {
            let _one = lock(&self.flight);
            let gone = self.store.lock(&self.upstream.stop).map_err(|_| "busy").and_then(|_file| {
                self.store.delete();
                if self.store.stamp().is_some() { Err("not_deleted") } else { Ok(()) }
            });
            if let Err(why) = gone {
                lock(&self.asked).left = false;
                log::event("sign_out_failed", why);
                return Err(why);
            }
            let mut held = lock(&self.held);
            self.other_login();
            std::mem::take(&mut *held).tokens.filter(Tokens::usable).map(|t| t.access)
        };
        {
            let mut game = lock(&self.game);
            game.session = None;
            game.failed = None;
        }
        // Without an answer the server keeps a login that nobody has the keys of any more.
        let told = token.is_some_and(|token| {
            self.upstream.json(&self.server, "POST", &format!("{API}/auth/logout"), Some(&token), None, None, SIGN_OUT_TIME, RENEW_GRACE)
                .is_ok_and(|(head, _)| head.status / 100 == 2)
        });
        log::event("signed_out", if told { "" } else { "server_not_told" });
        Ok(())
    }

    /// `true` once for each wish: the caller now starts a thread with `run_sign_in`.
    pub fn take_wish(&self) -> bool {
        let mut asked = lock(&self.asked);
        let start = std::mem::take(&mut asked.wanted) && !asked.running;
        asked.running |= start;
        start
    }

    /// No thread for it: the button works again.
    pub fn sign_in_not_started(&self) {
        let mut asked = lock(&self.asked);
        (asked.running, asked.ended, asked.why) = (false, Some(Instant::now()), "no_thread");
    }

    /// Log in with the browser and use the result. On its own thread: takes minutes.
    pub fn run_sign_in(&self) {
        let result = catch_unwind(AssertUnwindSafe(|| self.sign_in.sign_in(&self.server, &self.upstream)));
        let why = match result.unwrap_or(Err(Refuse(503, "bug"))) {
            Ok(tokens) => {
                self.adopt(tokens);
                ""
            }
            Err(why) => {
                log::event("sign_in_failed", why.1);
                why.1
            }
        };
        let mut asked = lock(&self.asked);
        (asked.wanted, asked.running, asked.ended, asked.why) = (false, false, Some(Instant::now()), why);
    }

    /// Store a new login and use it from now on.
    fn adopt(&self, tokens: Tokens) {
        {
            let _one = lock(&self.flight);
            let file = self.store.lock(&self.upstream.stop);
            let saved = file.is_ok() && self.store.save(&tokens).is_ok();
            let mut held = lock(&self.held);
            self.other_login();
            *held = Held { stamp: self.store.stamp(), tokens: Some(tokens), unsaved: !saved, failed: None };
            drop(held);
            log::event("signed_in", if saved { "" } else { "not_saved" });
        }
        // Not inside the lock above: a game login holds this one while it waits for a renewal. The
        // old session can be another player's.
        let mut game = lock(&self.game);
        game.session = None;
        game.failed = None;
    }

    /// Take the token another program stored, when it is a newer and good one.
    fn look(&self, refused: Option<&str>) {
        let stamp = self.store.stamp();
        if stamp.is_none() || lock(&self.held).stamp == stamp {
            return;
        }
        let Ok(stored) = self.store.load() else { return };
        let mut held = lock(&self.held);
        held.stamp = stamp;
        let Some(stored) = stored else { return };
        let newer = held.tokens.as_ref().is_none_or(|mine| stored.issued >= mine.issued && stored.access != mine.access);
        if newer && stored.issued <= now() && now() < stored.renew_at() && !stored.access.is_empty()
            && refused != Some(&stored.access)
        {
            if held.tokens.as_ref().is_none_or(|mine| mine.player != stored.player) {
                self.other_login();
            }
            held.tokens = Some(stored);
            held.unsaved = false;
            held.failed = None;
            log::event("login_taken_from_store", "");
        }
    }

    /// The token for a request; `refused` is the one the server just did not accept.
    pub fn token(&self, refused: Option<&str>) -> Result<String, Refuse> {
        self.look(refused);
        let good = |t: &&Tokens| t.usable() && refused != Some(&t.access);
        if let Some(tokens) = lock(&self.held).tokens.as_ref().filter(good) {
            return Ok(tokens.access.clone());
        }
        self.renew(refused)
    }

    fn renew(&self, refused: Option<&str>) -> Result<String, Refuse> {
        let _one = lock(&self.flight);
        {
            // Someone else may have finished while this call waited.
            let held = lock(&self.held);
            if let Some(tokens) = held.tokens.as_ref().filter(|t| now() < t.renew_at() && refused != Some(&t.access)) {
                return Ok(tokens.access.clone());
            }
            if let Some((_, _, why)) = held.failed.filter(|(at, wait, _)| at.elapsed() < *wait) {
                return Err(why);
            }
        }
        let result = self.renew_now(refused);
        if let Err(why) = &result {
            let mut held = lock(&self.held);
            let last = held.failed.map_or(Duration::ZERO, |(_, wait, _)| wait);
            held.failed = Some((Instant::now(), (last * 2).clamp(RETRY.0, RETRY.1), *why));
            drop(held);
            log::event("login_renew_failed", why.1);
        }
        result
    }

    fn renew_now(&self, refused: Option<&str>) -> Result<String, Refuse> {
        let _file = self.store.lock(&self.upstream.stop)?;
        self.look(refused);
        let refresh = {
            let held = lock(&self.held);
            if let Some(tokens) = held.tokens.as_ref().filter(|t| now() < t.renew_at() && refused != Some(&t.access)) {
                return Ok(tokens.access.clone());
            }
            held.tokens.as_ref().filter(|_| held.unsaved).map(|t| t.refresh.clone())
        };
        let refresh = match refresh {
            Some(refresh) => refresh,
            None => {
                let stored = self.store.load()?.ok_or(NO_LOGIN)?;
                let held = lock(&self.held);
                if held.tokens.as_ref().is_none_or(|mine| mine.player != stored.player) {
                    self.other_login();
                }
                stored.refresh
            }
        };
        let issued = now();
        let ask = json!({"grant_type": "refresh_token", "refresh_token": refresh});
        let (head, doc) = self.upstream.json(&self.server, "POST", &format!("{API}/auth/token"), None, None, Some(&ask),
                                             RENEW_TIME, RENEW_GRACE)?;
        if head.status == 401 || (matches!(head.status, 400 | 403) && doc.is_some()) {
            // The server's own "no": this login is over. A proxy's page or an error keeps it.
            self.store.delete();
            *lock(&self.held) = Held::default();
            return Err(NO_LOGIN);
        }
        let tokens = tokens_from(head.status, doc.as_ref(), issued);
        let tokens = tokens.ok_or(Refuse(503, "login_service"))?;
        // On disk before first use: the old refresh token is used up now.
        let saved = self.store.save(&tokens).is_ok();
        let access = tokens.access.clone();
        *lock(&self.held) = Held { stamp: self.store.stamp(), tokens: Some(tokens), unsaved: !saved, failed: None };
        log::event("login_renewed", if saved { "" } else { "not_saved" });
        Ok(access)
    }

    /// Called about once a second: keeps the token fresh so that no request has to wait.
    pub fn tick(&self) {
        self.look(None);
        let (due, unsaved) = {
            let held = lock(&self.held);
            let waiting = held.failed.is_some_and(|(at, wait, _)| at.elapsed() < wait);
            (!waiting && held.tokens.as_ref().is_some_and(|t| now() >= t.renew_at()), held.unsaved)
        };
        if due {
            let _ = self.renew(None);
        } else if unsaved {
            let _one = lock(&self.flight);
            let Ok(_file) = self.store.lock(&self.upstream.stop) else { return };
            let tokens = lock(&self.held).tokens.clone();
            if tokens.is_some_and(|t| self.store.save(&t).is_ok()) {
                let mut held = lock(&self.held);
                held.unsaved = false;
                held.stamp = self.store.stamp();
            }
        }
    }

    /// The game session of this login; `refused` as with `token`.
    pub fn session(&self, refused: Option<&str>) -> Result<String, Refuse> {
        const HOUR: u64 = 3_600_000;
        let mut game = lock(&self.game); // held during the request: one login at a time
        if let Some((session, until)) = &game.session {
            if refused != Some(session) && log::now_ms() + 300_000 < *until {
                return Ok(session.clone());
            }
        }
        if let Some((at, wait, why)) = game.failed {
            if at.elapsed() < wait {
                return Err(why);
            }
        }
        game.asked.retain(|at| at.elapsed() < Duration::from_secs(60));
        if game.asked.len() >= 4 {
            return Err(Refuse(503, "too_many_game_logins"));
        }
        game.asked.push(Instant::now());
        match self.game_login() {
            Ok((session, until)) => {
                let until = until.clamp(log::now_ms() + 360_000, log::now_ms() + 24 * HOUR);
                game.session = Some((session.clone(), until));
                game.failed = None;
                log::event("game_session", "");
                Ok(session)
            }
            Err(why) => {
                let last = game.failed.map_or(Duration::ZERO, |(_, wait, _)| wait);
                let wait = (last * 2).clamp(Duration::from_secs(5), Duration::from_secs(60));
                game.session = None;
                game.failed = Some((Instant::now(), wait, why));
                log::event("game_session_failed", why.1);
                Err(why)
            }
        }
    }

    fn game_login(&self) -> Result<(String, u64), Refuse> {
        let mut token = self.token(None)?;
        for attempt in 0..2 {
            let (head, doc) = self.upstream.json(&self.server, "POST", "/login.json", Some(&token), None, Some(&json!({})),
                                                 ASK_TIME, Duration::ZERO)?;
            match head.status {
                200 => {
                    let doc = doc.unwrap_or_default();
                    let session = doc["sessionId"].as_str().filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
                    let good = doc["resultCode"].as_i64() == Some(0);
                    let until = doc["expiresMs"].as_u64().unwrap_or(0);
                    return session.filter(|_| good).map(|s| (s.to_string(), until)).ok_or(Refuse(502, "game_login_answer"));
                }
                401 if attempt == 0 => token = self.token(Some(&token))?,
                401 => return Err(NO_LOGIN),
                403 => return Err(Refuse(403, "not_allowed")),
                _ => return Err(Refuse(503, "game_login")),
            }
        }
        Err(NO_LOGIN)
    }

    /// One of our own requests as the logged-in player, with the game session that the server wants
    /// too. What it refuses is renewed once.
    pub fn ask(&self, method: &str, path: &str, body: Option<&Value>, time: Duration) -> Result<(Head, Option<Value>), Refuse> {
        // First: without a login no game session is asked for, or the game's own would have to wait.
        let mut token = self.token(None)?;
        let mut session = self.session(None)?;
        for last in [false, false, true] {
            let answer = self.upstream.json(&self.server, method, path, Some(&token), Some(&session), body, time, Duration::ZERO)?;
            match refused(&answer.0) {
                Some(Refused::Token) if !last => token = self.token(Some(&token))?,
                Some(Refused::Session) if !last => session = self.session(Some(&session))?,
                Some(_) => return Err(NO_LOGIN),
                None => return Ok(answer),
            }
        }
        Err(NO_LOGIN)
    }

    /// Where the live connection goes: the setting, or what the server says once.
    pub fn live_address(&self) -> Result<(Server, String), Refuse> {
        if let Some(known) = lock(&self.ws).clone() {
            return Ok(known);
        }
        let (_, doc) = self.upstream.json(&self.server, "GET", &format!("{API}/info"), None, None, None, ASK_TIME, Duration::ZERO)?;
        let url = doc.as_ref().and_then(|d| d["ws_url"].as_str()).unwrap_or("");
        let found = Server::parse_ws(url).ok().filter(|(server, _)| self.server.same_site(server));
        let found = found.ok_or(Refuse(502, "live_address"))?;
        *lock(&self.ws) = Some(found.clone());
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config, tls};

    /// A login without a browser and without a server.
    struct Known(&'static str);

    impl SignIn for Known {
        fn sign_in(&self, _: &Server, _: &Upstream) -> Result<Tokens, Refuse> {
            match self.0 {
                "" => Err(Refuse(503, "sign_in_cancelled")),
                "panic" => panic!("on purpose"),
                access => Ok(Tokens { access: access.into(), refresh: "r".repeat(20), player: "Mayor".into(),
                                      issued: now(), lifetime: 900.0 }),
            }
        }
    }

    fn login(folder: &Path, access: &'static str) -> Login {
        tls::init();
        // Nobody listens on port 1: a test that asks a server fails.
        let config = config::parse("server = http://127.0.0.1:1").unwrap();
        let upstream = Arc::new(Upstream { context: tls::server_side(None).unwrap(), stop: Arc::default() });
        Login::new(&config, folder, upstream, Box::new(Known(access)))
    }

    #[test]
    fn a_sign_in_is_stored_and_used() {
        let folder = std::env::temp_dir().join(format!("openregions-login-{}", std::process::id()));
        let first = login(&folder, "a-new-access-token");
        assert!(first.token(None) == Err(NO_LOGIN) && !first.take_wish());
        first.want_sign_in();
        assert!(first.take_wish() && !first.take_wish());
        first.want_sign_in();
        assert!(!first.take_wish(), "one at a time");
        first.run_sign_in();
        assert_eq!((first.token(None).unwrap().as_str(), first.player().as_str()), ("a-new-access-token", "Mayor"));
        first.want_sign_in();
        assert!(!first.take_wish(), "not again at once");
        // The next start of the game finds it on the disk.
        assert_eq!(login(&folder, "").token(None).unwrap(), "a-new-access-token");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_failed_sign_in_leaves_no_login() {
        let folder = std::env::temp_dir().join(format!("openregions-no-login-{}", std::process::id()));
        for kind in ["", "panic"] {
            let login = login(&folder, kind);
            login.want_sign_in();
            assert!(login.take_wish());
            login.run_sign_in();
            assert!(login.token(None) == Err(NO_LOGIN));
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }
    #[test]
    fn after_a_log_out_only_the_player_logs_in() {
        let folder = std::env::temp_dir().join(format!("openregions-log-out-{}", std::process::id()));
        let login = login(&folder, "a-new-access-token");
        assert_eq!(login.state(), State::Out(""));
        login.sign_in_now();
        assert_eq!((login.state(), login.sign_out(|| None)), (State::Busy, Err("busy")));
        assert!(login.take_wish());
        login.run_sign_in();
        let number = login.who().1;
        assert_eq!(login.state(), State::In);
        // Nobody listens there: the login is gone from this PC all the same.
        assert_eq!(login.sign_out(|| Some("city_open")), Err("city_open"));
        assert_eq!(login.sign_out(|| None), Ok(()));
        assert_eq!((login.state(), login.player().as_str()), (State::Out(""), ""));
        assert!(login.token(None) == Err(NO_LOGIN) && login.who().1 != number && login.token_of(number).is_none());
        lock(&login.asked).ended = None;
        login.want_sign_in();
        assert!(!login.take_wish(), "the game asks, not the player");
        login.sign_in_now();
        assert!(login.take_wish());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_login_nobody_can_open_is_none_and_a_missing_thread_blocks_nothing() {
        let folder = std::env::temp_dir().join(format!("openregions-damaged-{}", std::process::id()));
        let first = login(&folder, "a-new-access-token");
        first.sign_in_now();
        assert!(first.take_wish());
        first.sign_in_not_started();
        assert_eq!(first.state(), State::Out("no_thread"));
        first.sign_in_now();
        assert!(first.take_wish());
        first.run_sign_in();
        for file in std::fs::read_dir(folder.join("login")).unwrap().flatten() {
            std::fs::write(file.path(), "damaged").unwrap();
        }
        let next = login(&folder, "a-new-access-token");
        assert_eq!(next.state(), State::Out(""));
        next.sign_in_now();
        assert!(next.take_wish());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_browser_does_not_open_for_ever() {
        let folder = std::env::temp_dir().join(format!("openregions-often-{}", std::process::id()));
        let login = login(&folder, "");
        let mut times = 0;
        for _ in 0..10 {
            lock(&login.asked).ended = None; // more than a minute later
            login.want_sign_in();
            if login.take_wish() {
                login.run_sign_in();
                times += 1;
            }
        }
        assert_eq!((times, login.state()), (3, State::Out("sign_in_cancelled")));
        login.sign_in_now();
        assert!(login.take_wish());
    }
}
