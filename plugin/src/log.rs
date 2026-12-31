//! `%LOCALAPPDATA%\OpenRegions\plugin\plugin.log`: what happened and when. Callers pass event
//! names, numbers and masked paths only: never a token, a query, a header or a body.

use crate::{http, lock};
use std::fmt::Display;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

/// Then the file becomes `plugin.log.1`, in place of an older one.
const MAX_BYTES: u64 = 1024 * 1024;

struct Out {
    file: File,
    path: PathBuf,
    size: u64,
}

impl Out {
    fn open(path: PathBuf) -> Option<Out> {
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES) {
            let _ = std::fs::rename(&path, path.with_extension("log.1"));
        }
        let file = OpenOptions::new().create(true).append(true).open(&path).ok()?;
        let size = file.metadata().ok()?.len();
        Some(Out { file, path, size })
    }
}

static FILE: Mutex<Option<Out>> = Mutex::new(None);
static LOADED_AT: AtomicU64 = AtomicU64::new(0);

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// "14:05" on this PC's clock.
pub fn local_time(ms: u64) -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    // SAFETY: fills a plain structure of ours.
    let local = unsafe {
        let mut local = std::mem::zeroed();
        GetLocalTime(&mut local);
        local
    };
    let day = 24 * 60;
    let now_minutes = u64::from(local.wHour) * 60 + u64::from(local.wMinute);
    let ago = (now_ms().saturating_sub(ms) / 60_000) % day;
    let at = (now_minutes + day - ago) % day;
    format!("{:02}:{:02}", at / 60, at % 60)
}

/// When this process started, in Unix milliseconds.
fn process_start_ms() -> Option<u64> {
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut born, mut a, mut b, mut c) = (zero, zero, zero, zero);
    // SAFETY: four valid out-pointers and the pseudo handle of this process.
    if unsafe { GetProcessTimes(GetCurrentProcess(), &mut born, &mut a, &mut b, &mut c) } == 0 {
        return None;
    }
    let ticks = u64::from(born.dwHighDateTime) << 32 | u64::from(born.dwLowDateTime);
    (ticks / 10_000).checked_sub(11_644_473_600_000)
}

/// Called when Simoder stages the plugin; the later times count from the game's own start.
pub fn mark_loaded() {
    LOADED_AT.store(now_ms(), Ordering::Relaxed);
}

pub fn open(dir: &Path) {
    *lock(&FILE) = Out::open(dir.join("plugin.log"));
    write_at(LOADED_AT.load(Ordering::Relaxed), "loaded", format_args!("version={}", env!("CARGO_PKG_VERSION")));
}

pub fn event(name: &str, detail: impl Display) {
    write_at(now_ms(), name, detail);
}

fn write_at(now: u64, name: &str, detail: impl Display) {
    let mut file = lock(&FILE);
    if let Some(out) = file.as_mut() {
        let since = process_start_ms().map_or(0, |start| now.saturating_sub(start));
        let line = format!("{now} pid={} t={since}ms {name} {detail}\n", std::process::id());
        let _ = out.file.write_all(line.as_bytes());
        out.size += line.len() as u64;
        if out.size > MAX_BYTES {
            // Closed first: Windows does not rename an open file. When that fails, no log is better
            // than one that fills the disk.
            let path = std::mem::take(&mut out.path);
            *file = None;
            *file = Out::open(path).filter(|out| out.size <= MAX_BYTES);
        }
    }
}

/// A path for the log: no query, printable, long parts (ids, possible secrets) hidden.
pub fn mask(path: &str) -> String {
    let path = path.split('?').next().unwrap_or("");
    let seen = http::normalize(path);
    if http::is_ambiguous(path) || !(http::is_game_path(&seen) || http::save_window(&seen) || http::notes(&seen) || http::login_window(&seen)) {
        return "*".into();
    }
    if let Some(sent) = http::login_target(&seen) {
        return sent;
    }
    let mut out = String::new();
    for (index, part) in path.split('/').take(12).enumerate() {
        if index > 0 {
            out.push('/');
        }
        if part.len() > 24 || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
            out.push('*');
        } else {
            out.push_str(part);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn paths_are_masked() {
        assert_eq!(super::mask("/simcity/rest/box/12/state?sessionid=abc"), "/simcity/rest/box/12/state");
        assert_eq!(super::mask("/user/0123456789012345678901234567890/x y"), "/user/*/*");
        for (path, shown) in [("/simcity/REST/Verify/abc", "/simcity/rest/verify/1"), ("/%76erify/abc", "/verify/1"),
                              ("//nlogin.json//abc?x=1", "/nlogin.json"), ("/abc/nlogin.json", "*"), ("/nlogin.json%0Aabc", "*")] {
            assert_eq!(super::mask(path), shown);
        }
    }

    #[test]
    fn process_start_is_in_the_past() {
        let start = super::process_start_ms().unwrap();
        assert!(start <= super::now_ms() && super::now_ms() - start < 3_600_000);
    }

    #[test]
    fn the_log_stays_small() {
        let dir = std::env::temp_dir().join(format!("openregions-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        super::open(&dir);
        let text = "x".repeat(10_000);
        (0..350).for_each(|_| super::event("test", &text));
        *super::lock(&super::FILE) = None;
        let sizes: Vec<u64> = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().metadata().unwrap().len()).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(sizes.len() == 2 && sizes.iter().all(|s| *s < super::MAX_BYTES + 20_000), "{sizes:?}");
    }
}
