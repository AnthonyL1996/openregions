//! Tells the server which expansions the EA app gave this player and which are installed, so that a
//! city of an online region gets them (`wiki/re/addon-ownership-20261226.md` has the reasons and the
//! evidence for every address). **Looking only:** the game's memory is read and never written, and
//! nothing here can give a player a pack that EA's own answer does not have.
//!
//! The game changes its list on its main thread without a lock. So the list is read there: a hook
//! for the next message, one bounded read, a copy, and the hook goes away again. No disk, no
//! network and no log inside it. So that there is a message, an empty one is sent (`WM_NULL`, which
//! Windows has for this): whatever becomes of our hook, the game never gets anything it does not know. The rest happens on the thread that calls [`Packs::tick`].
//!
//! The same place in memory also has the player's name, mail address and account ids. They are
//! never read; only the numbers of [`look`] are, and only pack ids and one word leave this PC.

use crate::http::Refuse;
use crate::login::Login;
use crate::{game, lock, log};
use serde_json::{Value, json};
use std::panic::catch_unwind;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumWindows, GetWindowThreadProcessId, HC_ACTION, InternalGetWindowText, IsWindow, IsWindowVisible,
    PM_REMOVE, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_GETMESSAGE, WM_NULL,
};

const ROUTE: &str = "/launcher/packs";
/// How often to look; a login in the EA app empties the list and asks again.
const LOOK: Duration = Duration::from_secs(10);
/// A new answer must be there twice, this far apart: the game fills its list in steps.
const AGAIN: Duration = Duration::from_secs(1);
/// The server forgets a report after five minutes, and at once when it starts again.
const REPEAT: Duration = Duration::from_secs(120);
const LONGEST: Duration = REPEAT;

/// The game's object with EA's answer, and the first words of the real one.
const USER: u32 = 0x00FD_9210;
const USER_TYPE: [u32; 3] = [0x00D2_34CC, 0x00D2_34BC, 0x00D2_34B4];
const USER_BUSY: u32 = 0x10;
const USER_ROWS: u32 = 0x40;
const USER_LOADED: u32 = 0x50;
const ROW: u32 = 12;
const ROW_TAG: u32 = 8;
const MAX_ROWS: u32 = 256;
/// The type of a row that is a pack.
const PACK: u32 = 4;
/// The table of the installed scripts, by pack id.
const SCRIPTS: u32 = 0x00FD_CD08;
const SCRIPT_VERSION: u32 = 0x2C;
const SCRIPT_NEXT: u32 = 0x44;
const MAX_BUCKETS: u32 = 1 << 16;
const MAX_CHAIN: usize = 64;

const TOMORROW: &str = "SimCityDataEP1.package";
const PARK: &str = "SimCity_DLC0.package";
/// (tag of EA's answer, pack, the file with its buildings). The scripts are on every PC, the
/// buildings need not be.
const PACKS: [(u32, u32, &str); 4] = [
    (0xCD8D_E645, 0x05AF_D67D, TOMORROW),
    (0x0935_736C, 0x0BA0_350E, PARK),
    (0x7794_D183, 0xAC1B_3E61, PARK),
    (0x65C5_9CA6, 0x5035_C9B6, PARK),
];

/// What the game's memory says; one place in the lists for each of [`PACKS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen {
    /// Of EA's answer: "finished", "busy" or "failed" (also: never asked).
    state: &'static str,
    owned: [bool; PACKS.len()],
    scripts: [bool; PACKS.len()],
}

/// Read EA's answer. An error is the word for the log: something is not as in the known game, and
/// then nothing is reported.
fn look(read: impl Fn(u32) -> Option<u32>) -> Result<Seen, &'static str> {
    let field = |base: u32, offset: u32| base.checked_add(offset).and_then(&read);
    let user = read(USER).filter(|user| *user != 0).ok_or("not_ready")?;
    if !(0_u32..).zip(USER_TYPE).all(|(i, word)| field(user, 4 * i) == Some(word)) {
        return Err("other_object");
    }
    let flag = |offset| field(user, offset).map(|word| word & 0xFF).filter(|flag| *flag <= 1).ok_or("other_flags");
    let (loaded, busy) = (flag(USER_LOADED)?, flag(USER_BUSY)?);
    let state = match (loaded, busy) {
        (1, 0) => "finished",
        (0, 0) => "failed",
        _ => "busy",
    };
    let mut seen = Seen { state, owned: [false; PACKS.len()], scripts: [false; PACKS.len()] };
    if state == "finished" {
        let edge = |i: u32| field(user, USER_ROWS + 4 * i).ok_or("other_list");
        let (begin, end, room) = (edge(0)?, edge(1)?, edge(2)?);
        let size = end.checked_sub(begin).filter(|size| size % ROW == 0 && size / ROW <= MAX_ROWS && end <= room);
        for offset in (0..size.ok_or("other_list")?).step_by(ROW as usize) {
            let row = begin.checked_add(offset).ok_or("other_list")?;
            if read(row).ok_or("other_list")? != PACK {
                continue;
            }
            let tag = field(row, ROW_TAG).ok_or("other_list")?;
            for (owned, (of, ..)) in seen.owned.iter_mut().zip(PACKS) {
                *owned |= tag == of;
            }
        }
    }
    let buckets = field(SCRIPTS, 4).filter(|at| *at != 0).ok_or("no_scripts")?;
    let count = field(SCRIPTS, 8).filter(|count| (1..=MAX_BUCKETS).contains(count)).ok_or("no_scripts")?;
    for (there, (_, pack, _)) in seen.scripts.iter_mut().zip(PACKS) {
        let mut entry = field(buckets, pack % count * 4).ok_or("other_scripts")?;
        for length in 0.. {
            if entry == 0 {
                break;
            }
            if length == MAX_CHAIN {
                return Err("other_scripts"); // no end: not the list we know
            }
            if read(entry).ok_or("other_scripts")? == pack {
                let version = field(entry, SCRIPT_VERSION).ok_or("other_scripts")?;
                *there = version != 0 && version != u32::MAX;
                break;
            }
            entry = field(entry, SCRIPT_NEXT).ok_or("other_scripts")?;
        }
    }
    Ok(seen)
}

/// The report for the server. `has_file` says whether the game has this file.
fn report(seen: &Seen, has_file: impl Fn(&str) -> bool) -> Value {
    let ids = |on: &dyn Fn(usize, &str) -> bool| -> Vec<String> {
        PACKS.iter().enumerate().filter(|(i, (.., file))| on(*i, file)).map(|(_, (_, pack, _))| format!("{pack:08X}")).collect()
    };
    json!({
        "state": seen.state,
        "owned": ids(&|i, _| seen.owned[i]),
        "installed": ids(&|i, file| seen.scripts[i] && has_file(file)),
    })
}

/// Whether the game is being saved now; see [`Packs::new`].
type Busy = fn() -> bool;

/// Between our thread and the game's.
struct Desk {
    /// Counts the looks that were asked for. An answer to an earlier one is thrown away.
    number: u32,
    /// Our hook as a number, and the window whose thread has it. There until the look.
    hook: Option<(usize, usize)>,
    busy: Option<Busy>,
    seen: Option<Result<Seen, &'static str>>,
}

static DESK: Mutex<Desk> = Mutex::new(Desk { number: 0, hook: None, busy: None, seen: None });

impl Desk {
    fn unhook(&mut self) {
        if let Some((hook, _)) = self.hook.take() {
            // SAFETY: a handle Windows gave us, given back once.
            unsafe { UnhookWindowsHookEx(hook as _) };
        }
    }
}

/// Windows calls this for every message that the game's thread takes from its queue. The message
/// itself is not looked at: it can be any.
unsafe extern "system" fn on_message(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && wp as u32 & PM_REMOVE != 0 {
        let _ = catch_unwind(on_game_thread);
    }
    // SAFETY: passes the call on; Windows ignores the first argument.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wp, lp) }
}

fn on_game_thread() {
    let (busy, number) = {
        let mut desk = lock(&DESK);
        if desk.hook.is_none() {
            return; // answered already, or the plugin was stopped
        }
        desk.unhook();
        (desk.busy, desk.number)
    };
    // A save lets other messages run: this can be in the middle of one.
    let seen = catch_unwind(|| match busy {
        Some(busy) if !busy() => look(game::word),
        _ => Err("saving"),
    });
    let mut desk = lock(&DESK);
    if desk.number == number {
        desk.seen = Some(seen.unwrap_or(Err("bug")));
    }
}

/// The windows of the game and the thread they belong to.
#[derive(Default)]
struct Windows {
    found: Option<(usize, u32)>,
    several: bool,
}

unsafe extern "system" fn note_window(window: HWND, found: LPARAM) -> i32 {
    let (mut process, mut title) = (0_u32, [0_u16; 128]);
    // SAFETY: Windows passes a valid handle; the buffers are ours; `found` is the address of the
    // caller's variable, which outlives this search. No call here waits for the game's thread.
    unsafe {
        let thread = GetWindowThreadProcessId(window, &mut process);
        if thread == 0 || process != std::process::id() || IsWindowVisible(window) == 0 {
            return 1;
        }
        let length = InternalGetWindowText(window, title.as_mut_ptr(), title.len() as i32).max(0) as usize;
        if String::from_utf16_lossy(&title[..length.min(title.len())]).contains("SimCity") {
            let found = &mut *(found as *mut Windows);
            found.several |= found.found.is_some_and(|(_, other)| other != thread);
            found.found.get_or_insert((window as usize, thread));
        }
    }
    1
}

/// Have the game's thread look once. The answer comes later, in [`DESK`].
fn ask_game(busy: Busy) -> Result<(), &'static str> {
    if !game::is_known_build() {
        return Err("other_game_version");
    }
    let mut windows = Windows::default();
    // SAFETY: a search that ends before this returns and only writes `windows`.
    unsafe { EnumWindows(Some(note_window), &raw mut windows as LPARAM) };
    let Some((window, thread)) = windows.found.filter(|_| !windows.several) else {
        return Err("no_window");
    };
    // Windows must never call code that is gone: this DLL stays until the game ends.
    let mut module = std::ptr::null_mut();
    // SAFETY: asks about the module that holds our own function.
    let pinned = unsafe {
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                           on_message as *const () as *const u16, &mut module)
    };
    if pinned == 0 {
        return Err("not_pinned");
    }
    let mut desk = lock(&DESK); // the game's thread waits for this before it answers
    // SAFETY: a thread of this process, not 0. Windows drops the hook when the calling thread ends.
    let hook = unsafe { SetWindowsHookExW(WH_GETMESSAGE, Some(on_message), std::ptr::null_mut(), thread) };
    if hook.is_null() {
        return Err("not_posted");
    }
    desk.unhook(); // there should be none
    *desk = Desk { number: desk.number.wrapping_add(1), hook: Some((hook as usize, window)), busy: Some(busy), seen: None };
    // SAFETY: a plain call about a window of this process.
    if unsafe { PostMessageW(window as HWND, WM_NULL, 0, 0) } == 0 {
        desk.unhook();
        return Err("not_posted");
    }
    Ok(())
}

/// What became of the look: `None` while the game's thread has not come to it. A loading game
/// can take long; the hook waits with it.
fn answer() -> Option<Result<Seen, &'static str>> {
    let mut desk = lock(&DESK);
    // SAFETY: a question about a handle.
    if desk.hook.is_some_and(|(_, window)| unsafe { IsWindow(window as HWND) } == 0) {
        desk.unhook();
        return Some(Err("window_closed"));
    }
    desk.seen.take()
}

/// One for each start of the plugin; called about once a second from one thread that lives on.
pub struct Packs {
    game: PathBuf,
    busy: Busy,
    /// The game's thread was asked.
    asked: bool,
    next: Instant,
    /// The last look, and the last word why there was none.
    seen: Option<Seen>,
    why: &'static str,
    /// What the server knows, for which game session, and since when. It counts for that one only.
    told: Option<(Value, String, Instant)>,
    /// There was trouble since the log said last what the server knows.
    say: bool,
    /// No report before this, and how long to wait after another failure.
    tell: Instant,
    wait: Duration,
    /// This server does not send expansions.
    off: bool,
}

impl Packs {
    /// `game`: the folder with `SimCityData`. `busy`: whether a save waits or runs; it is also asked
    /// on the game's thread, so it must not wait for anything.
    pub fn new(game: PathBuf, busy: Busy) -> Packs {
        let now = Instant::now();
        Packs { game, busy, asked: false, next: now, seen: None, why: "", told: None, say: false, tell: now, wait: LOOK, off: false }
    }

    pub fn tick(&mut self, login: &Login) {
        if self.off {
            return;
        }
        if !self.asked {
            // Without a login there is nobody to report for.
            if Instant::now() < self.next || login.player().is_empty() || (self.busy)() {
                return;
            }
            self.next = Instant::now() + LOOK;
            match ask_game(self.busy) {
                Ok(()) => self.asked = true,
                Err(why) => self.nothing(why),
            }
            return;
        }
        let Some(answer) = answer() else { return };
        self.asked = false;
        match answer {
            Ok(seen) if self.seen == Some(seen) => self.tell(login, &seen),
            Ok(seen) => {
                self.seen = Some(seen);
                self.next = Instant::now() + AGAIN;
            }
            Err(why) => self.nothing(why),
        }
    }

    fn nothing(&mut self, why: &'static str) {
        self.seen = None;
        self.say = true;
        if self.why != why {
            self.why = why;
            log::event("packs_not_read", why);
        }
    }

    fn tell(&mut self, login: &Login, seen: &Seen) {
        self.why = "";
        let data = self.game.join("SimCityData");
        let now = report(seen, |file| std::fs::metadata(data.join(file)).is_ok_and(|m| m.is_file() && m.len() > 0));
        if Instant::now() < self.tell {
            return;
        }
        // Taken before: when the request itself gets a new one, the next look tells that one too.
        let session = login.session(None).unwrap_or_default();
        let told = self.told.as_ref().filter(|(told, _, at)| *told == now && at.elapsed() < REPEAT);
        if told.is_some_and(|(_, of, _)| *of == session) {
            if self.say {
                self.said(seen, &now);
            }
            return;
        }
        match login.ask("POST", ROUTE, Some(&now), Duration::from_secs(20)) {
            Ok((head, _)) if head.status / 100 == 2 => {
                self.wait = LOOK;
                if self.say || self.told.as_ref().is_none_or(|(told, ..)| *told != now) {
                    self.said(seen, &now);
                }
                self.told = Some((now, session, Instant::now()));
            }
            // Another 404 can be a server that is just starting.
            Ok((head, Some(doc))) if head.status == 404 && doc["error"] == "not_here" => {
                log::event("packs_off", "this server does not send them");
                self.off = true;
            }
            Ok((head, _)) => self.failed("packs_refused", format_args!("{}", head.status)),
            Err(Refuse(_, "login_needed")) => {} // said elsewhere; asked again after the login
            Err(why) => self.failed("packs_failed", format_args!("{}", why.1)),
        }
    }

    /// The server knows this now. Also after trouble that has passed, or the log would end with the trouble.
    fn said(&mut self, seen: &Seen, now: &Value) {
        self.say = false;
        let list = |name: &str| now[name].as_array().map(Vec::as_slice).unwrap_or_default();
        let (owned, installed) = (list("owned"), list("installed"));
        let both: Vec<&str> = owned.iter().filter(|pack| installed.contains(pack)).filter_map(|pack| pack.as_str()).collect();
        let both = if both.is_empty() { "none".to_string() } else { both.join(",") };
        log::event("packs_told", format_args!("{} owned={} installed={} ready={both}", seen.state, owned.len(), installed.len()));
    }

    fn failed(&mut self, what: &str, why: std::fmt::Arguments) {
        self.say = true;
        log::event(what, why);
        self.tell = Instant::now() + self.wait;
        self.wait = (self.wait * 2).min(LONGEST);
    }
}

/// Windows drops a hook with the thread that made it, so this must not think later that it is there.
impl Drop for Packs {
    fn drop(&mut self) {
        lock(&DESK).unhook();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const AT: u32 = 0x0100_0000;
    const ROWS: u32 = 0x0200_0000;
    const BUCKETS: u32 = 0x0300_0000;
    const ENTRY: u32 = 0x0400_0000;

    /// Memory of a game with EA's answer finished, these rows, and the scripts of all packs, which
    /// share one bucket.
    fn memory(rows: &[[u32; 3]]) -> HashMap<u32, u32> {
        let mut memory = HashMap::from([
            (USER, AT), (AT + USER_BUSY, 0xABCD_EF00), (AT + USER_LOADED, 0x1234_5601),
            (AT + 0x40, ROWS), (AT + 0x44, ROWS + rows.len() as u32 * 12), (AT + 0x48, ROWS + 0x400),
            (SCRIPTS + 4, BUCKETS), (SCRIPTS + 8, 1), (BUCKETS, ENTRY),
        ]);
        memory.extend((0..).zip(USER_TYPE).map(|(i, word)| (AT + 4 * i, word)));
        memory.extend((0..).zip(rows.iter().flatten()).map(|(i, word)| (ROWS + 4 * i, *word)));
        for (i, (_, pack, _)) in (0..).zip(PACKS) {
            let entry = ENTRY + i * 0x100;
            let next = if i == 3 { 0 } else { entry + 0x100 };
            memory.extend([(entry, pack), (entry + SCRIPT_VERSION, 9), (entry + SCRIPT_NEXT, next)]);
        }
        memory
    }

    fn seen(memory: &HashMap<u32, u32>) -> Result<Seen, &'static str> {
        look(|at| memory.get(&at).copied())
    }

    #[test]
    fn only_what_ea_says_is_owned() {
        let rows = [[1, 0, 0xCD8D_E645], [4, 7, 0x0935_736C], [4, 0, 0x1111_1111]];
        let it = seen(&memory(&rows)).unwrap();
        assert_eq!((it.state, it.owned, it.scripts), ("finished", [false, true, false, false], [true; 4]));
        assert_eq!(report(&it, |file| file == TOMORROW),
                   json!({"state": "finished", "owned": ["0BA0350E"], "installed": ["05AFD67D"]}));
        assert_eq!(seen(&memory(&[])).unwrap().owned, [false; 4]);
    }

    #[test]
    fn an_answer_that_is_not_finished_owns_nothing() {
        for (loaded, busy, state) in [(0, 0, "failed"), (0, 1, "busy"), (1, 1, "busy")] {
            let mut memory = memory(&[[4, 0, 0xCD8D_E645]]);
            memory.extend([(AT + USER_LOADED, loaded), (AT + USER_BUSY, busy), (AT + 0x44, 1)]);
            let it = seen(&memory).unwrap();
            assert_eq!((it.state, it.owned), (state, [false; 4]));
        }
    }

    #[test]
    fn scripts_that_are_not_installed() {
        let mut memory = memory(&[]);
        memory.extend([(ENTRY + SCRIPT_VERSION, 0), (ENTRY + 0x100 + SCRIPT_VERSION, u32::MAX), (ENTRY + 0x200 + SCRIPT_NEXT, 0)]);
        assert_eq!(seen(&memory).unwrap().scripts, [false, false, true, false]);
        // A chain without an end is not the list we know: then nothing is reported.
        memory.insert(ENTRY + 0x200 + SCRIPT_NEXT, ENTRY);
        assert_eq!(seen(&memory).unwrap_err(), "other_scripts");
    }

    #[test]
    fn one_look_for_one_question_and_none_during_a_save() {
        for (busy, why) in [(Some((|| true) as Busy), "saving"), (Some(|| panic!()), "bug"), (None, "saving")] {
            // No hook has the number 1; to take it away only fails.
            *lock(&DESK) = Desk { number: 1, hook: Some((1, 0)), busy, seen: None };
            on_game_thread();
            assert_eq!(lock(&DESK).seen.take(), Some(Err(why)));
            on_game_thread(); // the next message
            assert_eq!(lock(&DESK).seen, None);
        }
        // An answer that comes after the next question.
        let late: Busy = || {
            lock(&DESK).number += 1;
            true
        };
        *lock(&DESK) = Desk { number: 1, hook: Some((1, 0)), busy: Some(late), seen: None };
        on_game_thread();
        assert_eq!(lock(&DESK).seen, None);
        // A stop takes the hook away.
        lock(&DESK).hook = Some((1, 0));
        drop(Packs::new(PathBuf::new(), || false));
        assert_eq!(lock(&DESK).hook, None);
    }

    #[test]
    fn anything_unknown_gives_no_report() {
        let good = memory(&[[4, 0, 0xCD8D_E645]]);
        for (at, value, why) in [
            (USER, 0, "not_ready"), (AT + 8, 1, "other_object"), (AT + USER_LOADED, 2, "other_flags"),
            (AT + USER_BUSY, 0xFF, "other_flags"), (AT + 0x44, ROWS + 13, "other_list"), (AT + 0x44, ROWS - 12, "other_list"),
            (AT + 0x48, ROWS, "other_list"), (AT + 0x44, ROWS + 12 * 257, "other_list"), (SCRIPTS + 4, 0, "no_scripts"),
            (SCRIPTS + 8, 0, "no_scripts"), (SCRIPTS + 8, u32::MAX, "no_scripts"),
        ] {
            let mut bad = good.clone();
            bad.insert(at, value);
            assert_eq!(seen(&bad), Err(why), "{at:#x}");
        }
        // Nor does a place that cannot be read, wherever it is, except behind the last pack.
        for at in good.keys().filter(|at| **at != ROWS + 4 && **at != ENTRY + 0x300 + SCRIPT_NEXT) {
            let mut bad = good.clone();
            bad.remove(at);
            assert!(seen(&bad).is_err(), "{at:#x}");
        }
    }
}
