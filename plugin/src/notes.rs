//! `saves.txt`: what the player should know about the saving, in plain sentences. The newest part
//! of it, and on top how things are now.

use crate::{disk, lock, log};
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const KEEP: usize = 100;
/// Somebody has the file open: do not wait for that in every turn.
const AGAIN: Duration = Duration::from_secs(5);

struct Text {
    now: String,
    /// When `now` became true.
    since: String,
    lines: VecDeque<String>,
    /// The file is older than this.
    late: bool,
    not_before: Option<Instant>,
    /// The start failed: nothing better can become true any more.
    failed: bool,
}

pub struct Notes {
    path: PathBuf,
    text: Mutex<Text>,
    writing: Mutex<()>,
}

fn time() -> String {
    log::local_time(log::now_ms())
}

impl Notes {
    pub fn open(path: PathBuf) -> Notes {
        let mut old = std::fs::read(&path);
        for _ in 0..20 {
            if old.as_ref().is_ok() || old.as_ref().is_err_and(|e| e.kind() == ErrorKind::NotFound) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50)); // somebody has it open
            old = std::fs::read(&path);
        }
        let old = String::from_utf8_lossy(&old.unwrap_or_default()).into_owned();
        let mut lines: VecDeque<String> = old.lines().skip(2).map(str::to_string).collect();
        lines.push_back(format!("{} The game started.", time()));
        // Nothing is known yet, and this stays there when the start fails.
        let now = "it is not known yet whether every save is on the server".into();
        let text = Text { now, since: time(), lines, late: true, not_before: None, failed: false };
        let notes = Notes { path, text: Mutex::new(text), writing: Mutex::default() };
        notes.write();
        notes
    }

    /// Bring the file up to date. Only here is the disk touched, and `say` never waits for it.
    pub fn write(&self) {
        let _one = lock(&self.writing);
        let all: String = {
            let mut text = lock(&self.text);
            if !text.late || text.not_before.is_some_and(|at| Instant::now() < at) {
                return;
            }
            text.late = false;
            while text.lines.len() > KEEP {
                text.lines.pop_front();
            }
            let now = format!("NOW, since {}: {}.", text.since, text.now);
            [&now, ""].into_iter().chain(text.lines.iter().map(String::as_str)).flat_map(|l| [l, "\r\n"]).collect()
        };
        if disk::write(&self.path, all.as_bytes()).is_err() {
            let mut text = lock(&self.text);
            (text.late, text.not_before) = (true, Some(Instant::now() + AGAIN));
        }
    }

    pub fn say(&self, line: &str) {
        let mut text = lock(&self.text);
        text.lines.push_back(format!("{} {line}", time()));
        text.late = true;
    }

    /// How things stay until the game is closed.
    pub fn fail(&self, problem: &str) {
        {
            let mut text = lock(&self.text);
            if !text.failed {
                (text.now, text.since, text.late, text.failed) = (problem.into(), time(), true, true);
            }
        }
        self.write();
    }

    /// How things are now; "" is good.
    pub fn now(&self, problem: &str) {
        let now = if problem.is_empty() { "no save is waiting to be sent" } else { problem };
        let mut text = lock(&self.text);
        if text.now != now && !text.failed {
            (text.now, text.since, text.late) = (now.into(), time(), true);
        }
    }
}
