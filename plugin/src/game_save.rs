//! Have the game write its open city to a file of ours: one call of its own save function, on its
//! own thread. The addresses, their checks and the reasons are those of `t5trust-plugin`
//! (`save_request.rs`, `game_thread.rs`); `wiki/flows/15-player-city-save.md` has the evidence.
//!
//! Only this one call runs on the game's thread: no disk, no network and no waiting of ours. All
//! reads of the game's memory are checked before, and a panic ends the save and not the game.

use crate::{game, lock, log};
use std::os::windows::ffi::OsStrExt as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumWindows, GetWindowThreadProcessId, HC_ACTION, InternalGetWindowText, IsWindow, IsWindowVisible,
    MSG, PM_REMOVE, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_GETMESSAGE, WM_APP, WM_NULL,
};

/// How a request for a save ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// "": the game's function ran; else a word that says why not.
    pub why: String,
    /// The file is `state_file_0_<tick>.egb`.
    pub tick: u64,
    /// What the function returned; 0 is good.
    pub code: u32,
    /// The city that was open afterwards, 0 when that is not known.
    pub box_id: u64,
}

impl Answer {
    pub fn no(why: &str) -> Answer {
        Answer { why: why.into(), tick: 0, code: 0, box_id: 0 }
    }
}

/// Where saves come from: the game, or a made-up one in tests.
pub trait Saves: Send + Sync {
    /// Ask for one save of this city below `folder`. The answer to `id` comes later.
    fn ask(&self, id: &str, box_id: u64, expires_ms: u64, folder: &Path);
    /// `true`: it had not begun, and will not.
    fn withdraw(&self) -> bool;
    fn answer(&self, id: &str) -> Option<Answer>;
    fn forget(&self, id: &str);
    /// The thread that asks is about to end.
    fn end(&self) {}
}

/// Below the folder of a request: the numbers that are passed to the game's function.
pub const PLACE: [&str; 2] = ["1", "1026"];
/// The game copies at most 260 characters of the path; the part after our folder has 36.
const MAX_FOLDER: usize = 200;
const MIN_GAP_MS: u64 = 5_000;
/// A save that the game's thread did not begin this long after its time is answered.
const LOST_AFTER_MS: u64 = 2_000;

const MANAGER: u32 = 0x0104_2D60;
const MANAGER_TYPE: u32 = 0x00D2_7D34;
const GRAPH: u32 = 0x00FE_13F0;
const CITY_TYPE: u32 = 0x00D2_0888;
/// The game's list of cities in the open region. The city object does not know its own box.
const GAMES: u32 = 0x00FD_9208;
const GAMES_TYPE: u32 = 0x00DA_66C4;
const RECORD: u32 = 0x140;
const RECORD_CITY: u32 = 0x04;
const RECORD_LOADING: u32 = 0x60;
const RECORD_STEP: u32 = 0x74;
const RECORD_BOX: u32 = 0x120;
const STEP_OPEN: u32 = 0x0E;
const MAX_RECORDS: u32 = 64;
const WRITER: u32 = 0x00C1_93A0;
/// The function and the three it calls: (place in the manager's table, address, first 16 bytes).
/// Of the manager they use only its type and the folder, so ours can take its place.
const CODE: [(Option<u32>, u32, [u32; 4]); 4] = [
    (None, WRITER, [0x5610_EC83, 0x247C_8B57, 0x85F1_8B30, 0xDB84_0FFF]),
    (Some(0x10C), 0x00C1_8B00, [0x6A00_6A56, 0x6A00_6A00, 0x6800_6A00, 0x0000_022C]),
    (Some(0x110), 0x00C1_B410, [0x8B14_418B, 0x8B56_1049, 0x500C_2474, 0xE8CE_8B51]),
    (Some(0x114), 0x00C1_B440, [0x548B_018B, 0x808B_0424, 0x0000_0110, 0x2474_8B56]),
];

/// The open city's object and box, or why there is none.
fn find_city(read: impl Fn(u32) -> Option<u32>) -> Result<(u32, u32), &'static str> {
    let field = |base: u32, offset: u32| base.checked_add(offset).and_then(&read);
    let filled = |base: u32, offset: u32| field(base, offset).filter(|value| *value != 0);
    let manager = filled(MANAGER, 0).ok_or("no_manager")?;
    if field(manager, 0) != Some(MANAGER_TYPE) {
        return Err("no_manager");
    }
    for (slot, address, code) in CODE {
        let same = (0_u32..).zip(code).all(|(i, word)| read(address + 4 * i) == Some(word));
        if !same || slot.is_some_and(|slot| read(MANAGER_TYPE + slot) != Some(address)) {
            return Err("writer_changed");
        }
    }
    let graph = filled(GRAPH, 0).ok_or("no_city")?;
    let city = filled(graph, 0x0C).ok_or("no_city")?;
    if field(city, 0) != Some(CITY_TYPE) {
        return Err("not_a_city");
    }
    let bad = "no_game_list";
    let games = filled(GAMES, 0).ok_or(bad)?;
    if field(games, 0) != Some(GAMES_TYPE) {
        return Err(bad);
    }
    let begin = filled(games, 0x10).ok_or(bad)?;
    let size = field(games, 0x14).and_then(|end| end.checked_sub(begin)).ok_or(bad)?;
    if size % RECORD != 0 || size / RECORD > MAX_RECORDS {
        return Err(bad);
    }
    let mut found = None;
    for offset in (0..size).step_by(RECORD as usize) {
        let record = begin.checked_add(offset).ok_or(bad)?;
        // A record that cannot be read could be a second one for this city.
        if field(record, RECORD_CITY).ok_or(bad)? != city {
            continue;
        }
        let box_id = filled(record, RECORD_BOX).filter(|id| *id <= i32::MAX as u32).ok_or("no_box")?;
        let loading = field(record, RECORD_LOADING).ok_or("no_box")?;
        // A save of a half-loaded city would replace a good one.
        if field(record, RECORD_STEP) != Some(STEP_OPEN) || (loading != 0 && loading != box_id) {
            return Err("not_loaded");
        }
        if found.replace(box_id).is_some() {
            return Err("two_records");
        }
    }
    found.map(|box_id| (city, box_id)).ok_or("not_in_list")
}

/// The numbers behind a refusal, for the log: no addresses, no names. One refused save must be
/// enough to see which assumption was wrong.
fn describe(read: impl Fn(u32) -> Option<u32>) -> String {
    let field = |base: u32, offset: u32| base.checked_add(offset).and_then(&read);
    let number = |value: Option<u32>| value.map_or("?".to_string(), |v| v.to_string());
    let city = field(GRAPH, 0).and_then(|graph| field(graph, 0x0C));
    let games = field(GAMES, 0);
    let begin = games.and_then(|games| field(games, 0x10));
    let size = begin.zip(games.and_then(|games| field(games, 0x14))).and_then(|(begin, end)| end.checked_sub(begin));
    let mut text = format!("city={} type={} games={} size={}", city.is_some_and(|c| c != 0),
                           city.and_then(|c| field(c, 0)) == Some(CITY_TYPE),
                           games.and_then(|g| field(g, 0)) == Some(GAMES_TYPE), number(size));
    for index in 0..(size.unwrap_or(0) / RECORD).min(16) {
        let Some(at) = begin.and_then(|begin| begin.checked_add(index * RECORD)) else { break };
        text += &format!(" r{index}={}:{}:{}:{}", if city.is_some() && field(at, RECORD_CITY) == city { "open" } else { "-" },
                         number(field(at, RECORD_BOX)), number(field(at, RECORD_LOADING)), number(field(at, RECORD_STEP)));
    }
    text
}

/// The city, when it is the wanted one; else the answer, and what was seen, for the log.
fn wanted_city(box_id: u64) -> Result<u32, (Answer, String)> {
    let why = match find_city(game::word) {
        Ok((city, found)) if u64::from(found) == box_id => return Ok(city),
        Ok((_, found)) => Answer { box_id: found.into(), ..Answer::no("other_city") },
        Err(why) => Answer::no(why),
    };
    Err((why, describe(game::word)))
}

/// What the function takes for the game's save manager: the real type, and our folder instead of
/// `Documents\SimCity\Games\<account>\`. The game never works next to the player's own cities.
#[repr(C)]
struct Manager {
    kind: u32,
    _unused: [u32; 3],
    folder: *const u16,
    folder_end: *const u16,
    _rest: [u32; 0x40],
}

fn write_city(folder: &[u16], tick: u64, city: u32) -> u32 {
    let range = folder.as_ptr_range();
    let manager = Manager { kind: MANAGER_TYPE, _unused: [0; 3], folder: range.start, folder_end: range.end, _rest: [0; 0x40] };
    // SAFETY: on the game's thread, after `find_city` compared the function, those it calls and the
    // city. The numbers only become the file's name. `manager` and `folder` outlive the call.
    #[cfg(target_arch = "x86")]
    unsafe {
        type Writer = unsafe extern "thiscall" fn(*const Manager, u32, u32, u32, u32, u32, u32) -> u32;
        let writer: Writer = std::mem::transmute(WRITER as usize);
        writer(&raw const manager, 1, 1026, 0, tick as u32, (tick >> 32) as u32, city)
    }
    #[cfg(not(target_arch = "x86"))]
    {
        let _ = (manager, tick, city);
        u32::MAX
    }
}

struct Job {
    id: String,
    box_id: u64,
    expires_ms: u64,
    /// As the game wants it: UTF-16, `/` at the end.
    folder: Vec<u16>,
}

/// One for the whole process, as there is one game.
struct Desk {
    waiting: Option<Job>,
    /// The game's thread is inside a save.
    running: bool,
    last_ms: u64,
    answers: Vec<(String, Answer)>,
    /// Our hook as a number, and the window whose thread has it.
    hook: Option<(usize, usize)>,
    /// Our messages that the game's thread has not taken yet. The hook stays until it has all of
    /// them, also those of requests that were taken back: the game itself must not get one.
    posted: u32,
    /// For the log. Written by the thread that asks: the game's thread touches no disk.
    seen: Vec<String>,
}

static DESK: Mutex<Desk> = Mutex::new(Desk { waiting: None, running: false, last_ms: 0, answers: Vec::new(), hook: None, posted: 0, seen: Vec::new() });

impl Desk {
    fn answer(&mut self, id: String, answer: Answer, seen: &str) {
        self.seen.push(format!("why={} code={} box={} {seen}", answer.why, answer.code, answer.box_id));
        self.answers.push((id, answer));
        if self.answers.len() > 32 {
            self.answers.remove(0);
        }
    }

    /// Taking it away twice does no harm.
    fn unhook(&mut self) {
        self.posted = 0;
        if let Some((hook, _)) = self.hook.take() {
            // SAFETY: a handle Windows gave us, given back once.
            unsafe { UnhookWindowsHookEx(hook as _) };
        }
    }
}

/// Whether a save waits or runs. Never waits: a lock that somebody holds counts as yes.
pub fn is_busy() -> bool {
    DESK.try_lock().map_or(true, |desk| desk.waiting.is_some() || desk.running)
}

const MESSAGE: u32 = WM_APP + 0x52;
const COOKIE: WPARAM = 0x4F52_5356;

/// Windows calls this for every message that the game's thread takes from its queue. A hook, and
/// not a new window procedure: Simoder also replaces that one, and two of those can end in a loop.
unsafe extern "system" fn on_message(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && wp as u32 & PM_REMOVE != 0 {
        // SAFETY: for this hook and code `lp` is the message being taken, valid during the call.
        let message = unsafe { &mut *(lp as *mut MSG) };
        if message.message == MESSAGE && message.wParam == COOKIE {
            message.message = WM_NULL; // so that the game does not get it
            if catch_unwind(run_waiting).is_err() {
                let mut desk = lock(&DESK);
                desk.running = false;
                desk.seen.push("bug in a save".into());
            }
        }
    }
    // SAFETY: passes the call on; Windows ignores the first argument.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wp, lp) }
}

/// On the game's thread.
fn run_waiting() {
    let job = {
        let mut desk = lock(&DESK);
        desk.posted = desk.posted.saturating_sub(1);
        if desk.posted == 0 {
            desk.unhook();
        }
        let job = desk.waiting.take();
        // A left-over message during a save must not say that it is over.
        desk.running |= job.is_some();
        job
    };
    let Some(job) = job else { return };
    // The game's function may let other messages run, so no lock is held during it.
    let (answer, seen) = catch_unwind(AssertUnwindSafe(|| {
        let tick = log::now_ms();
        if tick >= job.expires_ms {
            return (Answer::no("expired"), String::new());
        }
        if !game::is_known_build() {
            return (Answer::no("other_game_version"), String::new());
        }
        match wanted_city(job.box_id) {
            Ok(city) => {
                let code = write_city(&job.folder, tick, city);
                let box_id = find_city(game::word).map_or(0, |(_, box_id)| box_id.into());
                (Answer { why: String::new(), tick, code, box_id }, String::new())
            }
            Err(refused) => refused,
        }
    })).unwrap_or_else(|_| (Answer::no("bug"), String::new()));
    let mut desk = lock(&DESK);
    desk.running = false;
    desk.last_ms = log::now_ms();
    desk.answer(job.id, answer, &seen);
}

unsafe extern "system" fn pick_window(window: HWND, found: LPARAM) -> i32 {
    let (mut process, mut title) = (0_u32, [0_u16; 128]);
    // SAFETY: Windows passes a valid handle; the buffers are ours; `found` is the address of the
    // caller's variable, which outlives this search. `InternalGetWindowText` sends no message, so
    // it cannot wait for the game's thread.
    unsafe {
        GetWindowThreadProcessId(window, &mut process);
        if process != std::process::id() || IsWindowVisible(window) == 0 {
            return 1;
        }
        let length = InternalGetWindowText(window, title.as_mut_ptr(), title.len() as i32).max(0) as usize;
        if !String::from_utf16_lossy(&title[..length.min(title.len())]).contains("SimCity") {
            return 1;
        }
        *(found as *mut usize) = window as usize;
    }
    0
}

/// The real game around us.
pub struct Live;

impl Live {
    fn start(id: &str, box_id: u64, expires_ms: u64, folder: &Path) -> Result<(), (Answer, String)> {
        let no = |why: &str| Err((Answer::no(why), String::new()));
        {
            let desk = lock(&DESK);
            if desk.waiting.is_some() || desk.running {
                return no("in_flight");
            }
            if log::now_ms().checked_sub(desk.last_ms).is_some_and(|ms| ms < MIN_GAP_MS) {
                return no("too_soon");
            }
        }
        if !game::is_known_build() {
            return no("other_game_version");
        }
        wanted_city(box_id)?;
        let mut wide: Vec<u16> = folder.as_os_str().encode_wide().collect();
        wide.push(u16::from(b'/'));
        // The game does not make folders: without this one it only returns 4.
        if wide.len() > MAX_FOLDER || std::fs::create_dir_all(folder.join(PLACE[0]).join(PLACE[1])).is_err() {
            return no("no_save_folder");
        }
        let mut window = 0_usize;
        // SAFETY: a search that ends before this returns and only writes `window`.
        unsafe { EnumWindows(Some(pick_window), &raw mut window as LPARAM) };
        if window == 0 {
            return no("no_window");
        }
        // Windows must never call code that is gone: this DLL stays until the game ends.
        if !game::stay_loaded() {
            return no("not_pinned");
        }
        let mut desk = lock(&DESK);
        // The hook of a request that was taken back is used again.
        if desk.hook.is_none_or(|(_, of)| of != window) {
            desk.unhook();
            // SAFETY: plain calls about a window of this process. A thread number of 0 would hook
            // every program of the desktop. Windows drops the hook when the calling thread ends.
            let hook = unsafe {
                match GetWindowThreadProcessId(window as HWND, std::ptr::null_mut()) {
                    0 => std::ptr::null_mut(),
                    thread => SetWindowsHookExW(WH_GETMESSAGE, Some(on_message), std::ptr::null_mut(), thread),
                }
            };
            if hook.is_null() {
                return no("not_posted");
            }
            desk.hook = Some((hook as usize, window));
        }
        desk.waiting = Some(Job { id: id.into(), box_id, expires_ms, folder: wide });
        // SAFETY: as above.
        if unsafe { PostMessageW(window as HWND, MESSAGE, COOKIE, 0) } == 0 {
            desk.waiting = None;
            if desk.posted == 0 {
                desk.unhook();
            }
            return no("not_posted");
        }
        desk.posted += 1; // the game's thread waits for this lock before it counts
        Ok(())
    }
}

impl Saves for Live {
    fn ask(&self, id: &str, box_id: u64, expires_ms: u64, folder: &Path) {
        if let Err((answer, seen)) = Live::start(id, box_id, expires_ms, folder) {
            lock(&DESK).answer(id.into(), answer, &seen);
        }
    }

    fn withdraw(&self) -> bool {
        lock(&DESK).waiting.take().is_some()
    }

    fn answer(&self, id: &str) -> Option<Answer> {
        let mut desk = lock(&DESK);
        // SAFETY: a question about a handle.
        if desk.hook.is_some_and(|(_, window)| unsafe { IsWindow(window as HWND) } == 0) {
            // The game closed or replaced its window, and the message went with it.
            desk.unhook();
            if let Some(job) = desk.waiting.take() {
                desk.answer(job.id, Answer::no("window_closed"), "");
            }
        }
        if let Some(job) = desk.waiting.take_if(|job| log::now_ms() > job.expires_ms + LOST_AFTER_MS) {
            desk.unhook(); // it may be dead; the next request makes a new one
            desk.answer(job.id, Answer::no("not_run"), "");
        }
        let answer = desk.answers.iter().find(|(of, _)| of == id).map(|(_, answer)| answer.clone());
        let seen = std::mem::take(&mut desk.seen);
        drop(desk);
        seen.iter().for_each(|line| log::event("city_save", line));
        answer
    }

    fn forget(&self, id: &str) {
        lock(&DESK).answers.retain(|(of, _)| of != id);
    }

    /// Windows drops a hook with the thread that made it. Remembered, it would look alive to the
    /// next start of the plugin in this process, and no save would ever run again.
    fn end(&self) {
        lock(&DESK).unhook();
    }
}
