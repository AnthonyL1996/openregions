//! The few changes on disk that saving a city makes. Each can be made to fail or to be the last
//! one in tests, because every order of "written, moved, crashed" has to keep the city.

use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

type Hook = Box<dyn Fn(&str, &Path, bool) -> io::Result<()> + Send + Sync>;

/// Tests only: called before (`false`) and after (`true`) each change.
pub static HOOK: OnceLock<Hook> = OnceLock::new();

fn step(what: &str, path: &Path, change: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    if let Some(hook) = HOOK.get() {
        hook(what, path, false)?;
    }
    change()?;
    HOOK.get().map_or(Ok(()), |hook| hook(what, path, true))
}

/// A virus scanner may hold a file for a moment.
fn patiently(mut change: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    for _ in 0..9 {
        match change() {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(32) => {
                std::thread::sleep(Duration::from_millis(50));
            }
            done => return done,
        }
    }
    change()
}

/// The whole new file or the whole old one, and on the disk itself.
pub fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    step("write", path, || {
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(".tmp");
        let result = File::create(&temporary)
            .and_then(|mut file| file.write_all(data).and_then(|()| file.sync_all()))
            .and_then(|()| patiently(|| std::fs::rename(&temporary, path)));
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    })
}

/// Bytes of a finished file from Windows' memory to the disk: the slow part of `rename`.
pub fn settle(path: &Path) -> io::Result<()> {
    patiently(|| OpenOptions::new().write(true).open(path)?.sync_all())
}

/// Give a finished file another name in the same folder tree, with its bytes on the disk first.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    step("rename", to, || {
        settle(from)?;
        patiently(|| std::fs::rename(from, to))
    })
}

/// `true`: it is gone.
pub fn remove(path: &Path) -> bool {
    step("remove", path, || match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }).is_ok()
}

/// Free bytes for this user; `None` when Windows does not say.
pub fn free(folder: &Path) -> Option<u64> {
    let wide: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0_u64;
    // SAFETY: a text with its end mark, and one out-pointer.
    let good = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    (good != 0).then_some(free)
}
