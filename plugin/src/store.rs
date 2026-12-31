//! The stored login: one small file for each server, encrypted by Windows for this user (DPAPI).
//! The format is that of `openscp_login.py`, so its tests and tools can read it. The place is ours.

use crate::config::Server;
use crate::http::Refuse;
use crate::log;
use crate::net::Stop;
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::os::windows::io::AsRawHandle as _;
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::{Duration, Instant, SystemTime};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows_sys::Win32::Storage::FileSystem::LockFile;

const MAGIC: &[u8] = b"OPENSCP-LOGIN-1\n";
/// Renew this long before the end, and never use a token in its last seconds.
const MARGIN: f64 = 300.0;
const SKEW: f64 = 15.0;
const LOCK_WAIT: Duration = Duration::from_secs(45);

pub fn now() -> f64 {
    log::now_ms() as f64 / 1000.0
}

pub fn is_token(text: &str) -> bool {
    (16..=8192).contains(&text.len()) && text.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

fn dpapi(data: &[u8], entropy: &[u8], protect: bool) -> Option<Vec<u8>> {
    let blob = |bytes: &[u8]| CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr().cast_mut() };
    let (source, salt) = (blob(data), blob(entropy));
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: ptr::null_mut() };
    // SAFETY: the blobs describe live slices that the call only reads; the output is copied and
    // then freed the way Windows asks.
    unsafe {
        let call = if protect {
            CryptProtectData(&source, ptr::null(), &salt, ptr::null(), ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&source, ptr::null_mut(), &salt, ptr::null(), ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        if call == 0 || out.pbData.is_null() {
            return None;
        }
        let copy = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData.cast());
        Some(copy)
    }
}

/// No `Debug` on purpose: tokens must not get into a log or a panic text.
#[derive(Clone, PartialEq)]
pub struct Tokens {
    pub access: String,
    pub refresh: String,
    pub player: String,
    pub issued: f64,
    pub lifetime: f64,
}

impl Tokens {
    pub fn renew_at(&self) -> f64 {
        self.issued + self.lifetime - MARGIN.min(self.lifetime / 3.0)
    }

    pub fn usable(&self) -> bool {
        !self.access.is_empty() && now() < self.issued + self.lifetime - SKEW
    }
}

pub struct Store {
    path: PathBuf,
    base: String,
}

impl Store {
    /// `folder`: the plugin's own, never the launcher's. The two must not renew the same login.
    pub fn new(folder: &Path, server: &Server) -> Store {
        let base = server.url();
        let name: String = openssl::sha::sha256(base.as_bytes())[..8].iter().map(|b| format!("{b:02x}")).collect();
        Store { path: folder.join("login").join(format!("{name}.login")), base }
    }

    fn entropy(&self) -> Vec<u8> {
        format!("openscp-login:{}", self.base).into_bytes()
    }

    /// `Err`: could not be read now. `Ok(None)`: no login, or one of another user or PC.
    pub fn load(&self) -> Result<Option<Tokens>, Refuse> {
        let raw = match std::fs::read(&self.path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Refuse(503, "login_unreadable")),
        };
        Ok(self.decode(&raw))
    }

    fn decode(&self, raw: &[u8]) -> Option<Tokens> {
        let plain = dpapi(raw.strip_prefix(MAGIC)?, &self.entropy(), false)?;
        let doc: Value = serde_json::from_slice(&plain).ok()?;
        let refresh = doc["refresh_token"].as_str().filter(|t| is_token(t))?;
        if doc["base"].as_str() != Some(&self.base) {
            return None;
        }
        let access = doc["access_token"].as_str().filter(|t| is_token(t)).unwrap_or("");
        Some(Tokens {
            access: access.into(),
            refresh: refresh.into(),
            player: doc["player_name"].as_str().unwrap_or("").into(),
            issued: doc["issued"].as_f64().unwrap_or(0.0),
            lifetime: doc["expires_in"].as_f64().unwrap_or(0.0),
        })
    }

    pub fn save(&self, tokens: &Tokens) -> std::io::Result<()> {
        let plain = json!({"base": self.base, "refresh_token": tokens.refresh, "player_name": tokens.player,
                           "access_token": tokens.access, "issued": tokens.issued, "expires_in": tokens.lifetime});
        let mut raw = MAGIC.to_vec();
        raw.extend(dpapi(plain.to_string().as_bytes(), &self.entropy(), true).ok_or_else(std::io::Error::last_os_error)?);
        let folder = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(folder)?;
        let temporary = folder.join(format!(".login-{}", std::process::id()));
        let mut file = File::create(&temporary)?;
        file.write_all(&raw).and_then(|()| file.sync_all())?;
        drop(file);
        let mut result = Ok(());
        for _ in 0..10 {
            result = std::fs::rename(&temporary, &self.path);
            if result.is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100)); // a virus scanner may hold it briefly
        }
        let _ = std::fs::remove_file(&temporary);
        result
    }

    /// The server said that this login is over.
    pub fn delete(&self) {
        let _ = std::fs::remove_file(&self.path);
    }

    /// Changes with every save.
    pub fn stamp(&self) -> Option<(SystemTime, u64)> {
        let meta = std::fs::metadata(&self.path).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    }

    /// Between two games of the same player; closing the file frees it.
    pub fn lock(&self, stop: &Stop) -> Result<File, Refuse> {
        let busy = Refuse(503, "login_busy");
        let mut path = self.path.clone().into_os_string();
        path.push(".lock");
        if let Some(folder) = self.path.parent() {
            std::fs::create_dir_all(folder).map_err(|_| busy)?;
        }
        let file = OpenOptions::new().read(true).append(true).create(true).open(path).map_err(|_| busy)?;
        let until = Instant::now() + LOCK_WAIT;
        // SAFETY: a live file handle; the same first byte as `msvcrt.locking` in Python.
        while unsafe { LockFile(file.as_raw_handle(), 0, 0, 1, 0) } == 0 {
            if Instant::now() >= until || stop.stopped() {
                return Err(busy);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(file)
    }
}

/// The server's answer of `/auth/token`, for a code and for a renewal. `asked`: when it was sent.
pub fn tokens_from(status: u16, doc: Option<&Value>, asked: f64) -> Option<Tokens> {
    let doc = doc.filter(|_| status == 200)?;
    let text = |name: &str| doc[name].as_str().filter(|t| is_token(t)).map(str::to_string);
    let lifetime = doc["expires_in"].as_f64().filter(|s| *s > 0.0 && *s <= 86_400.0)?;
    let player = doc["player_name"].as_str().unwrap_or("").to_string();
    doc["token_type"].as_str()?.eq_ignore_ascii_case("bearer").then_some(())?;
    Some(Tokens { access: text("access_token")?, refresh: text("refresh_token")?, player, issued: asked, lifetime })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_names_match_the_python_launcher() {
        // sha256("https://play.example.com")[:16], as `default_store_path` names it.
        let store = Store::new(Path::new("x"), &Server::parse("https://play.example.com").unwrap());
        let name = store.path.file_name().unwrap().to_string_lossy().into_owned();
        let digest = openssl::sha::sha256(b"https://play.example.com");
        let wanted: String = digest.iter().map(|b| format!("{b:02x}")).collect::<String>()[..16].to_string();
        assert_eq!(name, format!("{wanted}.login"));
    }

    #[test]
    fn stored_login_is_bound_to_its_server() {
        let store = |url: &str| Store::new(Path::new("x"), &Server::parse(url).unwrap());
        let a = store("https://a.example");
        let plain = json!({"base": a.base, "refresh_token": "r".repeat(20)}).to_string();
        let mut raw = MAGIC.to_vec();
        raw.extend(dpapi(plain.as_bytes(), &a.entropy(), true).unwrap());
        assert_eq!(a.decode(&raw).unwrap().refresh, "r".repeat(20));
        assert!(store("https://b.example").decode(&raw).is_none());
        raw.pop();
        assert!(a.decode(&raw).is_none());
        assert!(a.decode(b"nonsense").is_none());
    }
}
