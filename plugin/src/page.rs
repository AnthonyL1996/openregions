//! OpenRegions in SimCity's own start window (`mods/openscp-start-window`): the login with Discord, the server's name
//! and alerts with "Try again".
//!
//! Simoder gives every plugin a function that runs a script in the page that the game shows (`eval_ui_js` of its
//! semantic table, the way its own "Mods" button gets there). With it this puts our script into the start window, and
//! then looks several times a second for what the script wants to know. So the page needs no request of its own, and no
//! file of the game is changed.
//!
//! A call waits for the game's own thread, 0.3 seconds at most. One that took too long may still run later. So nothing
//! here counts on a call being heard once: the script names every open question each time, and it is answered until it is
//! no longer named.
//!
//! Only in the start window: this ends for good when the game shows its menu or opens a city.

use crate::login::Login;
use crate::{lock, log};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SCRIPT: &str = include_str!("../../mods/openscp-start-window/start_window.js");
/// The table of Simoder 0.4: this version and size, or we do not touch it.
const TABLE_VERSION: u32 = 7;
const TABLE_SIZE: u32 = (2 * size_of::<u32>() + 9 * size_of::<usize>()) as u32;
const CALL_MS: u32 = 300;
const ANSWER: usize = 64 * 1024;
/// Not a code of Simoder: its answer was no text.
const NO_TEXT: u32 = 1000;

const PAUSE: Duration = Duration::from_millis(300);
/// While the player waits for an answer.
const SOON: Duration = Duration::from_millis(100);
/// The page is not there, or the game's thread is busy.
const LONG: Duration = Duration::from_millis(1000);
/// Until a button that nobody hears of any more counts as gone.
const LOST: Duration = Duration::from_secs(6);
/// A start window that never comes, or that is gone.
const GIVE_UP: Duration = Duration::from_secs(300);
const LEFT: Duration = Duration::from_secs(60);
/// So many calls without an answer as well: the PC may have slept.
const MISSES: u32 = 4;
const INSTALLS: u8 = 3;
const QUESTIONS: usize = 8;
const WORDS: usize = 60;

/// Which page it is, or what our script there has to say.
const EXCHANGE: &str = "(function(p){try{var w=window,s=w.simcity;if(w.openRegionsWindow)return w.openRegionsWindow.exchange(p);\
    if(!s||!w.Client)return 'other';if(s.gGlobalUIHandler)return 'game';if(s.cLauncher3D)return 'menu';\
    return s.gUpdater&&s.gUpdater.StartWorldSelectionFlow?'start':'other';}catch(e){return 'error';}})";
/// Is a text that is put into this page really laid out there? The player does not see it.
const PROBE: &str = "(function(p){try{var d=document,e=d.createElement('div'),r,ok;e.appendChild(d.createTextNode('OpenRegions'));\
    e.style.cssText='position:absolute;left:0;top:0;opacity:0';d.body.appendChild(e);r=e.getBoundingClientRect();\
    ok=r.width>0&&r.height>0;d.body.removeChild(e);return ok?'text_yes':'text_no';}catch(e){return 'text_failed';}})";

type Eval = extern "C" fn(*const u8, usize, *const u8, usize, *mut u8, usize, *mut usize, u32) -> u32;

/// The start of Simoder's table; the other functions in it are never used.
#[repr(C)]
pub struct Table {
    pub size: u32,
    pub version: u32,
    pub eval_ui_js: Option<Eval>,
    pub others: [usize; 8],
}

#[derive(Clone, Copy)]
pub struct Host(Eval);

impl Host {
    /// # Safety
    /// `address` is 0 or what Simoder gave as its semantic table, which stays as long as the game runs.
    pub unsafe fn from_table(address: usize) -> Result<Host, &'static str> {
        if address == 0 || address % align_of::<Table>() != 0 {
            return Err("no_table");
        }
        // SAFETY: every version of the table begins with its size and its version.
        let [size, version] = unsafe { *(address as *const [u32; 2]) };
        if (size, version) != (TABLE_SIZE, TABLE_VERSION) || size as usize != size_of::<Table>() {
            return Err("other_table");
        }
        // SAFETY: it has the size of ours.
        unsafe { (*(address as *const Table)).eval_ui_js }.map(Host).ok_or("no_function")
    }

    /// Run a function of the page with a text, and get its text. `Err`: the code of Simoder.
    fn eval(self, script: &str, text: &str) -> Result<String, u32> {
        let (mut out, mut size) = (vec![0_u8; ANSWER], 0_usize);
        let code = (self.0)(script.as_ptr(), script.len(), text.as_ptr(), text.len(), out.as_mut_ptr(), out.len(), &mut size, CALL_MS);
        if code != 0 {
            return Err(code);
        }
        out.truncate(size);
        String::from_utf8(out).map_err(|_| NO_TEXT)
    }
}

/// What the page asks (`GET ?for=start`), and the answer to it.
pub type Answer = dyn Fn(&str, &str) -> Value + Send + Sync;
/// Do this beside us: an answer may need the server.
pub type Beside<'a> = dyn Fn(Box<dyn FnOnce() + Send>) -> bool + 'a;

/// The open questions of one page. `None`: still being answered.
#[derive(Default)]
struct Mail {
    page: String,
    answers: HashMap<u64, Option<Value>>,
}

/// The page may have code of others too: only plain words of it reach the log.
fn word(text: &str) -> String {
    text.chars().filter(|c| c.is_ascii_lowercase() || *c == '_' || c.is_ascii_digit()).take(40).collect()
}

/// Simoder takes the text as it is; the game's page reads plain signs only.
fn plain(value: &Value) -> String {
    let mut out = String::new();
    for c in value.to_string().chars() {
        if c.is_ascii() { out.push(c) } else {
            let mut units = [0_u16; 2];
            c.encode_utf16(&mut units).iter().for_each(|unit| out.push_str(&format!("\\u{unit:04x}")));
        }
    }
    out
}

fn installer() -> String {
    let text = Value::from(SCRIPT.replace("\r\n", "\n"));
    format!("(function(p){{try{{(new Function({text}))();return window.openRegionsWindow?'ok':'nothing';}}catch(e){{return 'failed';}}}})")
}

/// Which way this start went, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Stopped,
    /// The menu of the game, or a city.
    Game,
    Never,
    Left,
    NotInstalled,
}

pub struct Page<'a> {
    pub host: Host,
    pub login: &'a Login,
    pub answer: Arc<Answer>,
    pub beside: &'a Beside<'a>,
    pub stopped: &'a dyn Fn() -> bool,
}

impl Page<'_> {
    /// Until the start window is over. The login page opens by itself again when our button is gone.
    pub fn run(&self) -> End {
        let end = self.follow();
        log::event("page_script_end", format_args!("{end:?}"));
        match end {
            End::Stopped => {}
            End::Game => self.login.window_left(),
            End::Never | End::Left | End::NotInstalled => self.login.window_gone(),
        }
        end
    }

    fn follow(&self) -> End {
        let mail = Arc::new(Mutex::new(Mail::default()));
        let begun = Instant::now();
        let (mut seen, mut installs, mut said, mut shown, mut missed) = (None::<Instant>, 0, 0, false, 0_u32);
        let mut faults: Vec<u32> = Vec::new();
        loop {
            if (self.stopped)() {
                return End::Stopped;
            }
            if self.login.city_opened() {
                return End::Game;
            }
            let reply = self.host.eval(EXCHANGE, &letter(&mail));
            let mut pause = LONG;
            missed += 1;
            match reply.as_deref() {
                Err(code) => {
                    if !faults.contains(code) && faults.len() < 8 {
                        faults.push(*code);
                        log::event("page_script_not_yet", code);
                    }
                }
                Ok("game") => return End::Game,
                // The page of the menu, before the game has made all of it.
                Ok("menu") if seen.is_some() => return End::Game,
                Ok("start") => {
                    if installs >= INSTALLS {
                        return End::NotInstalled;
                    }
                    if installs == 0 {
                        let text = self.host.eval(PROBE, "").map_or_else(|code| format!("text_code_{code}"), |text| word(&text));
                        log::event("page_script", format_args!("ok start {text}"));
                    }
                    if (self.stopped)() {
                        return End::Stopped;
                    }
                    match self.host.eval(&installer(), "") {
                        // It may have come too late, and the page can load again: only an answer counts as a try.
                        Err(code) => log::event("page_script_install", format_args!("code_{code}")),
                        Ok(done) => {
                            log::event("page_script_install", word(&done));
                            installs += 1;
                            pause = SOON;
                        }
                    }
                }
                Ok(text) => if let Some(open) = self.read(text, &mail, &mut said, &mut shown) {
                    seen = Some(Instant::now());
                    (missed, installs) = (0, 0);
                    pause = if open { SOON } else { PAUSE };
                },
            }
            match seen {
                Some(at) if at.elapsed() >= LEFT && missed >= 5 * MISSES => return End::Left,
                Some(at) if at.elapsed() >= LOST && missed >= MISSES && std::mem::take(&mut shown) => {
                    log::event("page_script_lost", "");
                    self.login.window_gone();
                }
                None if begun.elapsed() >= GIVE_UP => return End::Never,
                _ => {}
            }
            let until = Instant::now() + pause;
            while Instant::now() < until && !(self.stopped)() {
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }

    /// Whether the page waits for an answer; `None` when this is not from our script.
    fn read(&self, text: &str, mail: &Arc<Mutex<Mail>>, said: &mut usize, shown: &mut bool) -> Option<bool> {
        let doc: Value = serde_json::from_str(text).ok()?;
        let page = doc["page"].as_str().filter(|page| page.len() <= 40)?;
        let asks: Vec<(u64, &str)> = doc["asks"].as_array()?.iter().take(QUESTIONS)
            .filter_map(|ask| Some((ask["id"].as_u64()?, ask["ask"].as_str()?))).collect();
        let mut new = Vec::new();
        {
            let mut mail = lock(mail);
            if mail.page != page {
                // Loaded again: nothing of the old page counts, and its button is gone.
                *mail = Mail { page: page.to_string(), answers: HashMap::new() };
                *said = 0;
                if std::mem::take(shown) {
                    self.login.window_gone();
                }
            }
            mail.answers.retain(|id, _| asks.iter().any(|(ask, _)| ask == id));
            for (id, ask) in &asks {
                if !mail.answers.contains_key(id) {
                    mail.answers.insert(*id, None);
                    new.push((*id, ask.to_string()));
                }
            }
        }
        // The player sees our button there, sees it again after a silence, or not any more.
        let now = doc["shown"] == true;
        if now != std::mem::replace(shown, now) {
            if now { self.login.window_shown() } else { self.login.window_gone() }
        }
        for one in doc["said"].as_array().into_iter().flatten().take(WORDS).skip(*said) {
            log::event("start_window", word(one.as_str().unwrap_or("")));
            *said += 1;
        }
        for (id, ask) in new {
            let (own, page, answer) = (mail.clone(), page.to_string(), self.answer.clone());
            let started = (self.beside)(Box::new(move || {
                let (method, query) = ask.split_once(' ').unwrap_or((&ask, ""));
                let found = answer(method, query.strip_prefix('?').unwrap_or(query));
                let mut mail = lock(&own);
                if mail.page == page && let Some(place) = mail.answers.get_mut(&id) {
                    *place = Some(found);
                }
            }));
            if !started {
                lock(mail).answers.insert(id, Some(Value::Null));
            }
        }
        Some(!asks.is_empty())
    }
}

/// Everything that is answered; the page forgets what it has heard already.
fn letter(mail: &Mutex<Mail>) -> String {
    let mail = lock(mail);
    let ready: serde_json::Map<String, Value> =
        mail.answers.iter().filter_map(|(id, answer)| Some((id.to_string(), answer.clone()?))).collect();
    plain(&json!({"page": mail.page, "answers": ready}))
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "C" fn echo(script: *const u8, size: usize, text: *const u8, length: usize, out: *mut u8, room: usize, used: *mut usize, _ms: u32) -> u32 {
        // SAFETY: the test's own texts and buffer.
        unsafe {
            if std::slice::from_raw_parts(script, size) != b"echo" {
                return 9;
            }
            *used = length;
            if length > room {
                return 11;
            }
            std::ptr::copy_nonoverlapping(text, out, length);
        }
        0
    }

    #[test]
    fn only_the_table_we_know() {
        let table = |size, version, eval| Table { size, version, eval_ui_js: eval, others: [0; 8] };
        let of = |table: &Table| unsafe { Host::from_table(table as *const Table as usize) }.map(|_| ());
        assert_eq!(of(&table(TABLE_SIZE, 7, Some(echo))), Ok(()));
        assert_eq!(of(&table(TABLE_SIZE + 4, 7, Some(echo))), Err("other_table"));
        assert_eq!(of(&table(TABLE_SIZE, 8, Some(echo))), Err("other_table"));
        assert_eq!(of(&table(TABLE_SIZE, 7, None)), Err("no_function"));
        for address in [0, 2] {
            assert_eq!(unsafe { Host::from_table(address) }.map(|_| ()), Err("no_table"));
        }
    }

    #[test]
    fn a_call() {
        let host = Host(echo);
        assert_eq!(host.eval("echo", "ab"), Ok("ab".into()));
        assert_eq!(host.eval("echo", ""), Ok("".into()));
        assert_eq!(host.eval("other", "ab"), Err(9));
        assert_eq!(host.eval("echo", &"x".repeat(ANSWER + 1)), Err(11));
    }

    #[test]
    fn texts() {
        assert_eq!(plain(&json!({"a": "Zo\u{eb} \u{1F600} \"\u{2028}"})), r#"{"a":"Zo\u00eb \ud83d\ude00 \"\u2028"}"#);
        assert_eq!(word("button_yes <b> TOKEN=1"), "button_yesb1");
        let whole = installer();
        assert!(whole.is_ascii() && whole.len() < 128 * 1024 && !whole.contains('\0') && !SCRIPT.contains("http"));
    }
}
