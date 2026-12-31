//! The four requests a save needs, as the logged-in player (`ServerApi` in `city_saver.py`).

use crate::city_file::{hex, is_sha};
use crate::config::Server;
use crate::http::{Body, Framing, Head, Refuse};
use crate::login::{Login, NO_LOGIN, Refused, refused};
use crate::net::Wire;
use crate::upstream::{Upstream, read_answer};
use openssl::hash::{Hasher, MessageDigest};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const BOXES: &str = "/user/0/boxes.json";
/// A server that takes less than this does not exist.
const SURELY_ACCEPTED: u64 = 1024 * 1024;
const WHOLE: Duration = Duration::from_secs(600);
/// An upload may take as long as it needs, while every part of it moves on (`net::STEP`).
const UPLOAD: Duration = Duration::from_secs(3600);
const SHORT: Duration = Duration::from_secs(60);
const BLOCK: usize = 64 * 1024;
const FRONT: [u8; 16] = [0xA5; 16];
const BACK: [u8; 16] = [0x5A; 16];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Away {
    /// Not reached.
    Gone,
    /// It answered that it cannot take it now.
    Busy,
    Login,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Fail {
    /// Try again later, and not before `wait` seconds when the server named a time.
    Offline { text: String, wait: f64, kind: Away },
    /// The connection ended without an answer.
    Dropped(String),
    /// The server could not read the save. It was good here, so it was damaged on its way; after
    /// three times the server will never take it.
    Damaged,
    /// The server keeps this save, but goes on serving the state before it.
    NotUsed,
    /// Of a city that the logged-in player does not have, made by nobody knows whom.
    NotMine,
    /// The server will never take this save.
    Refused(String),
    /// The region has a list of mods, and the server was told of other ones.
    OtherMods,
    /// And so will be every later save of this city.
    TooLarge(String),
    /// The server has a state of this city that this PC did not load or save.
    Conflict,
    /// The server has no save of the city at all.
    Lost,
}

pub fn busy(text: impl Into<String>) -> Fail {
    Fail::Offline { text: text.into(), wait: 0.0, kind: Away::Busy }
}

fn no_login(why: Refuse) -> Fail {
    let (text, kind) = match why {
        NO_LOGIN => ("the login has ended", Away::Login),
        Refuse(_, "server_unreachable" | "stopping") => ("the server could not be reached", Away::Gone),
        _ => ("the server did not open a session", Away::Busy),
    };
    Fail::Offline { text: text.into(), wait: 0.0, kind }
}

fn wait_of(head: &Head) -> f64 {
    let text = head.get("retry-after").unwrap_or("").trim();
    if text.len() > 9 || !text.bytes().all(|b| b.is_ascii_digit()) { return 0.0 }
    text.parse::<u32>().map_or(0.0, |s| f64::from(s.min(3600)))
}

/// One of the player's own cities.
#[derive(Debug, Clone, Default)]
pub struct Own {
    pub name: String,
    pub tick: u64,
}

/// A city file with its marks, ready to go.
pub struct Upload {
    pub path: PathBuf,
    size: u64,
    md5: String,
}

impl Upload {
    /// Reads all of it: `Refused` when it is not what was saved.
    pub fn open(path: &Path, sha: &str) -> Result<Upload, Fail> {
        let failed = |e: std::io::Error| match e.kind() {
            ErrorKind::NotFound => Fail::Refused("the copy on this PC is gone".into()),
            _ => busy("the copy on this PC cannot be read now"), // a virus scanner
        };
        let mut file = File::open(path).map_err(failed)?;
        let make = || Hasher::new(MessageDigest::md5()).map_err(|_| busy("this PC has no memory"));
        let (mut md5, mut own, mut part, mut size) = (make()?, openssl::sha::Sha256::new(), vec![0_u8; BLOCK], 0);
        let _ = md5.update(&FRONT);
        loop {
            match file.read(&mut part).map_err(failed)? {
                0 => break,
                n => {
                    let _ = md5.update(&part[..n]);
                    own.update(&part[..n]);
                    size += n as u64;
                }
            }
        }
        let _ = md5.update(&BACK);
        if hex(&own.finish()) != sha {
            return Err(Fail::Refused("the copy on this PC is damaged".into()));
        }
        Ok(Upload { path: path.into(), size, md5: hex(&md5.finish().map_err(|_| busy("this PC has no memory"))?) })
    }

    fn length(&self) -> u64 {
        self.size + 32
    }

    fn send(&self, wire: &mut Wire) -> std::io::Result<()> {
        wire.conn.write_all(&FRONT)?;
        // Exactly the promised size, whatever happens to the file meanwhile.
        let sent = std::io::copy(&mut File::open(&self.path)?.take(self.size), &mut wire.conn)?;
        if sent != self.size {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        wire.conn.write_all(&BACK)
    }
}

enum Send<'a> {
    Nothing,
    All(&'a Upload),
    /// Only say how much follows, and send none.
    Size(u64),
}

/// The answer of an upload: is it what the server serves now, and what does it serve?
pub struct Stored {
    pub promoted: bool,
    pub sha: String,
}

#[derive(Clone)]
pub struct ServerApi {
    /// Only with this login: another player can log in between two requests.
    pub only: Option<u64>,
    pub server: Server,
    pub login: Arc<Login>,
    pub upstream: Arc<Upstream>,
}

impl ServerApi {
    pub fn only_with(&self, login: u64) -> ServerApi {
        ServerApi { only: Some(login), ..self.clone() }
    }

    /// `token`, or the newer one of the same login. An error when somebody else logged in.
    fn of_same_login(&self, token: String) -> Result<String, Fail> {
        match self.only {
            Some(only) => self.login.token_of(only).ok_or_else(|| busy("another player logged in")),
            None => Ok(token),
        }
    }

    fn once(&self, method: &str, path: &str, more: &str, send: &Send, token: &str, session: &str) -> Result<(Head, Wire), Fail> {
        let time = match send {
            Send::All(_) => UPLOAD,
            _ if method == "GET" => WHOLE,
            _ => SHORT,
        };
        let mut wire = self.upstream.open(&self.server, time, Duration::ZERO).map_err(no_login)?;
        let mut ask = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: openregions-plugin\r\nConnection: close\r\n\
             Authorization: Bearer {token}\r\nX-SimCity-Ajax-Cookie: sessionid={session}\r\n{more}",
            self.server.authority());
        match send {
            Send::Nothing => {}
            Send::All(upload) => ask += &format!("Content-Length: {}\r\n", upload.length()),
            Send::Size(size) => ask += &format!("Content-Length: {size}\r\n"),
        }
        ask += "\r\n";
        // It may answer and close before it has read everything (413): so always listen.
        let _ = wire.conn.write_all(ask.as_bytes()).and_then(|()| match send {
            Send::All(upload) => upload.send(&mut wire),
            _ => Ok(()),
        });
        let head = read_answer(&mut wire).map_err(|_| Fail::Dropped("the connection to the server was lost".into()))?;
        Ok((head, wire))
    }

    /// With a new login or session when the server wants one. Only answers that say something
    /// about the save itself come back as `Ok`.
    fn request(&self, method: &str, path: &str, more: &str, send: &Send) -> Result<(Head, Wire), Fail> {
        let mut token = self.login.token(None).map_err(no_login)?;
        let mut session = self.login.session(None).map_err(no_login)?;
        for last in [false, false, true] {
            token = self.of_same_login(token)?;
            let (head, wire) = self.once(method, path, more, send, &token, &session)?;
            if head.status >= 400 {
                self.of_same_login(String::new())?; // a "no" to somebody else's session says nothing
            }
            match refused(&head) {
                Some(Refused::Token) if !last => token = self.login.token(Some(&token)).map_err(no_login)?,
                Some(Refused::Session) if !last => session = self.login.session(Some(&session)).map_err(no_login)?,
                _ => return checked(head).map(|head| (head, wire)),
            }
        }
        Err(busy("the server did not accept the login"))
    }

    fn json(&self, path: &str) -> Result<(u16, Value), Fail> {
        let (head, mut wire) = self.request("GET", path, "", &Send::Nothing)?;
        Ok((head.status, small_json(&head, &mut wire)))
    }

    /// This player's claimed cities.
    pub fn own_boxes(&self) -> Result<HashMap<u64, Own>, Fail> {
        let (status, doc) = self.json(BOXES)?;
        let rows = doc["boxes"].as_array().filter(|_| status == 200);
        let rows = rows.ok_or_else(|| Fail::Offline { text: format!("the list of your cities was not understood ({status})"),
                                                      wait: 0.0, kind: Away::Gone })?;
        Ok(rows.iter().filter(|row| row["isClaimed"].as_bool() != Some(false)).filter_map(|row| {
            let name = row["name"].as_str().unwrap_or("").to_string();
            Some((row["id"].as_u64()?, Own { name, tick: row["headTick"].as_u64().unwrap_or(0) }))
        }).collect())
    }

    /// Give a city another name; `false`: the server says no.
    pub fn rename(&self, target: &str) -> Result<bool, Fail> {
        let (head, mut wire) = self.request("POST", target, "", &Send::Size(0))?;
        match head.status {
            200 => small_json(&head, &mut wire)["success"].as_bool().ok_or_else(|| busy("the answer to the new name was not understood")),
            400..=499 => Ok(false),
            status => Err(busy(format!("the server did not take the new name ({status})"))),
        }
    }

    /// SHA-256 of the state the server has; "" when the city was never saved, `None` when the
    /// server has lost the file of its state.
    pub fn served(&self, box_id: u64) -> Result<Option<String>, Fail> {
        let (head, _) = self.request("HEAD", &format!("/simcity/box/{box_id}/state"), "", &Send::Nothing)?;
        if head.status == 404 || head.get("x-openscp-founding-seed").is_some_and(|v| !v.is_empty()) {
            return Ok(Some(String::new()));
        }
        let sha = head.get("etag").unwrap_or("").trim_matches('"');
        match head.status {
            200 if is_sha(sha) => Ok(Some(sha.into())),
            409 => Ok(None),
            403 => Err(Fail::Refused("the server says this city is not yours".into())),
            status => Err(Fail::Offline { text: format!("the server did not say which state it has ({status})"),
                                          wait: 0.0, kind: Away::Gone }),
        }
    }

    /// Compare what the server serves with files of this PC: its SHA-256, and for each file whether
    /// the served state begins with it. The server adds a mark at the end.
    pub fn compare(&self, box_id: u64, files: &[PathBuf]) -> Result<(String, Vec<bool>), Fail> {
        let (head, mut wire) = self.request("GET", &format!("/simcity/box/{box_id}/state"), "", &Send::Nothing)?;
        if head.status != 200 {
            return Err(busy(format!("the server did not send its state ({})", head.status)));
        }
        let lost = Refuse(502, "");
        let broken = |_| Fail::Dropped("the connection to the server was lost".into());
        let framing = head.response_framing("GET").map_err(broken)?;
        let mut body = Body::new(framing, 101 << 20, lost, lost).map_err(broken)?;
        // Only other bytes are a difference. A file that cannot be read now says nothing.
        let unread = |_| busy("the copy on this PC cannot be read now");
        let mut open = Vec::new();
        for path in files {
            open.push(match File::open(path) {
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                file => Some(file.map_err(unread)?),
            });
        }
        let (mut hash, mut part, mut mine) = (openssl::sha::Sha256::new(), vec![0_u8; BLOCK], vec![0_u8; BLOCK]);
        loop {
            let n = body.read(&mut wire, &mut part).map_err(broken)?;
            if n == 0 {
                break;
            }
            hash.update(&part[..n]);
            for slot in &mut open {
                let Some(file) = slot else { continue };
                let m = read_up_to(file, &mut mine[..n]).map_err(unread)?;
                if mine[..m] != part[..m] {
                    *slot = None;
                }
            }
        }
        // All of the file has to be in it.
        let mut whole = Vec::new();
        for file in open {
            whole.push(match file {
                None => false,
                Some(mut f) => f.metadata().map_err(unread)?.len() > 0 && f.read(&mut [0]).map_err(unread)? == 0,
            });
        }
        Ok((hex(&hash.finish()), whole))
    }

    /// `base`: what this save was made from, "" for nothing.
    pub fn put(&self, box_id: u64, tick: u64, upload: &Upload, base: &str) -> Result<Stored, Fail> {
        let condition = if base.is_empty() { "If-None-Match: *".to_string() } else { format!("If-Match: \"{base}\"") };
        let path = format!("/simcity/box/{box_id}/state/{tick}");
        let more = format!("Content-Type: application/octet-stream\r\nContent-MD5: {}\r\n{condition}\r\n", upload.md5);
        let answer = self.request("PUT", &path, &more, &Send::All(upload));
        let (head, mut wire) = match answer {
            // A server that refuses the size closes the connection, and its answer can get lost.
            Err(Fail::Dropped(text)) if upload.length() > SURELY_ACCEPTED => {
                let again = self.request("PUT", &path, &more, &Send::Size(upload.length()));
                again.ok().filter(|(head, _)| head.status == 413).ok_or(Fail::Dropped(text))?
            }
            other => other?,
        };
        match head.status {
            200 => {}
            412 => return Err(Fail::Conflict),
            // A stored file is missing there, or it does not know our mods yet.
            409 => return Err(busy("the server cannot take it now (409)")),
            400 => return Err(Fail::Damaged),
            413 => return Err(Fail::TooLarge(format!("The save is {} MB packed, and the server takes less",
                                                     (upload.size >> 20).max(1)))),
            403 if head.get("x-openscp-refused") == Some("other_mods") => {
                return Err(Fail::OtherMods);
            }
            status => return Err(Fail::Refused(format!("the server refused the save ({status})"))),
        }
        let doc = small_json(&head, &mut wire);
        let sha = doc["blobKey"].as_str().and_then(|key| key.rsplit('/').next()).filter(|sha| is_sha(sha));
        Ok(Stored { promoted: head.get("x-openscp-state-promoted") == Some("true"), sha: sha.unwrap_or("").into() })
    }
}

fn read_up_to(file: &mut File, out: &mut [u8]) -> std::io::Result<usize> {
    let mut at = 0;
    while at < out.len() {
        match file.read(&mut out[at..])? {
            0 => break,
            n => at += n,
        }
    }
    Ok(at)
}

/// `Null` when it is not there or not whole.
fn small_json(head: &Head, wire: &mut Wire) -> Value {
    let lost = Refuse(502, "");
    let mut read = || -> Result<Vec<u8>, Refuse> {
        let framing = head.response_framing("GET")?;
        if framing == Framing::None {
            return Ok(Vec::new());
        }
        let (mut body, mut data, mut part) = (Body::new(framing, 1 << 20, lost, lost)?, Vec::new(), [0_u8; 4096]);
        loop {
            match body.read(wire, &mut part)? {
                0 => return Ok(data),
                n => data.extend_from_slice(&part[..n]),
            }
        }
    };
    read().ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or(Value::Null)
}

fn checked(head: Head) -> Result<Head, Fail> {
    let wait = wait_of(&head);
    let offline = |text: String| Err(Fail::Offline { text, wait, kind: Away::Busy });
    let web_page = head.get("content-type").is_some_and(|kind| kind.starts_with("text/html"));
    match head.status {
        // Our server never refuses with a web page. This is one of something in between.
        403 | 404 if web_page => offline(format!("something between this PC and the server stopped it ({})", head.status)),
        429 => offline("the server takes no more saves for a moment".into()),
        status if matches!(status, 401 | 408) || status >= 500 => offline(format!("the server answered {status}")),
        _ => Ok(head),
    }
}
