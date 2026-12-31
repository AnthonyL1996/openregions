//! New names of cities that did not reach the server. A city's name is not in its save, and the
//! game sends it only once: so the last one is kept here and sent when the server is back. Only
//! for the same player, and only over a name that this PC knew: never over a newer one.

use crate::city_api::{Fail, ServerApi};
use crate::{disk, http, lock, log};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

/// As sc-server cuts them (`PLACE_NAME_MAX_CHARS`).
const LONGEST: usize = 96;
const MOST: usize = 64;
const MOST_BEFORE: usize = 20;
const SOON: Duration = Duration::from_secs(10);
const PAUSE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq)]
struct Kept {
    server: String,
    player: String,
    box_id: u64,
    name: String,
    /// What the server may still call the city. Another name there is a newer one.
    before: Vec<String>,
}

impl Kept {
    fn read(doc: &Value) -> Option<Kept> {
        let text = |name: &str| doc[name].as_str().map(str::to_string);
        Some(Kept {
            server: text("server")?, player: text("player")?, box_id: doc["box"].as_u64()?,
            name: text("name").and_then(|name| tidy(&name))?,
            before: doc["before"].as_array()?.iter().filter_map(|b| b.as_str().map(str::to_string)).collect(),
        })
    }

    fn write(&self) -> Value {
        json!({"server": self.server, "player": self.player, "box": self.box_id, "name": self.name, "before": self.before})
    }
}

#[derive(Default)]
struct State {
    kept: Vec<Kept>,
    /// Names that the server got from this game; it may have them now.
    given: HashMap<u64, Vec<String>>,
    not_before: Option<Instant>,
}

pub struct Names {
    file: PathBuf,
    server: String,
    say: Box<dyn Fn(&str) + Send + Sync>,
    state: Mutex<State>,
    /// One name at a time is on its way, so an old one never arrives after a new one.
    turn: Mutex<()>,
}

/// The name as the server stores it; `None` when nothing of it is left.
fn tidy(name: &str) -> Option<String> {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    let name: String = name.trim().chars().take(LONGEST).collect();
    Some(name.trim_end().to_string()).filter(|name| !name.is_empty())
}

fn add(names: &mut Vec<String>, name: String) {
    if !names.contains(&name) {
        names.push(name);
    }
    if names.len() > MOST_BEFORE {
        names.remove(1); // the first is the one that the server surely had
    }
}

impl Names {
    pub fn open(file: PathBuf, server: String, say: Box<dyn Fn(&str) + Send + Sync>) -> Names {
        let mut data = std::fs::read(&file);
        for _ in 0..20 {
            if data.as_ref().map_or_else(|e| e.kind() == ErrorKind::NotFound, |_| true) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50)); // a virus scanner
            data = std::fs::read(&file);
        }
        let kept = match data {
            Ok(data) => {
                let doc: Value = serde_json::from_slice(&data).unwrap_or(Value::Null);
                let rows = doc["names"].as_array().cloned().unwrap_or_default();
                let kept: Vec<Kept> = rows.iter().filter_map(Kept::read).take(MOST).collect();
                if !doc["names"].is_array() || kept.len() != rows.len() {
                    log::event("names_damaged", format_args!("{} of {}", kept.len(), rows.len()));
                }
                kept
            }
            Err(e) => {
                if e.kind() != ErrorKind::NotFound {
                    log::event("names_unread", e.raw_os_error().unwrap_or(0));
                }
                Vec::new()
            }
        };
        Names { file, server, say, state: Mutex::new(State { kept, ..State::default() }), turn: Mutex::default() }
    }

    /// Held while the game's own new name is on its way.
    pub fn turn(&self) -> MutexGuard<'_, ()> {
        lock(&self.turn)
    }

    /// `false`: it is only in memory.
    fn save(&self, state: &State) -> bool {
        let rows: Vec<Value> = state.kept.iter().map(Kept::write).collect();
        let good = disk::write(&self.file, json!({"v": 1, "names": rows}).to_string().as_bytes()).is_ok();
        if !good {
            log::event("names_not_written", "");
        }
        good
    }

    fn drop_kept(&self, box_id: u64) {
        let mut state = lock(&self.state);
        let before = state.kept.len();
        state.kept.retain(|k| k.box_id != box_id || k.server != self.server);
        if state.kept.len() != before {
            self.save(&state);
        }
    }

    /// The server answered the game's own request: whatever was kept is older than this.
    pub fn answered(&self, box_id: u64, name: &str) {
        if let Some(name) = tidy(name) {
            add(lock(&self.state).given.entry(box_id).or_default(), name);
        }
        self.drop_kept(box_id);
    }

    /// The game's new name did not reach the server, or nobody knows whether it did. `now`: what
    /// the server called the city when it was last asked.
    pub fn missed(&self, box_id: u64, name: &str, player: &str, now: Option<String>) {
        let Some(name) = tidy(name) else { return };
        let mut state = lock(&self.state);
        let mut before = Vec::new();
        let earlier = state.kept.iter().find(|k| k.box_id == box_id && k.server == self.server && k.player == player);
        match earlier {
            Some(kept) => {
                before.clone_from(&kept.before);
                add(&mut before, kept.name.clone()); // it may have arrived after all
            }
            None => now.into_iter().chain(state.given.get(&box_id).into_iter().flatten().cloned()).for_each(|n| add(&mut before, n)),
        }
        let good = if before.is_empty() || player.is_empty() { false } else {
            state.kept.retain(|k| k.box_id != box_id || k.server != self.server);
            if state.kept.len() >= MOST {
                state.kept.remove(0);
            }
            state.kept.push(Kept { server: self.server.clone(), player: player.into(), box_id, name: name.clone(), before });
            state.not_before = Some(Instant::now() + SOON);
            self.save(&state)
        };
        drop(state);
        log::event("city_name", format_args!("box={box_id} {}", if good { "kept" } else { "not_kept" }));
        (self.say)(&if good {
            format!("The new name \"{name}\" of your city is not on the server yet. It is kept on this PC and sent later.")
        } else {
            format!("WARNING: the new name \"{name}\" of your city did not reach the server. Give it again when the server is back.")
        });
    }

    /// Send what waits. On the thread that talks to the server; never waits for the game.
    pub fn send(&self, api: &ServerApi) {
        let due = |state: &State| !state.kept.is_empty() && state.not_before.is_none_or(|at| Instant::now() >= at);
        if !due(&lock(&self.state)) {
            return;
        }
        let _one = match self.turn.try_lock() {
            Ok(turn) => turn,
            Err(TryLockError::Poisoned(turn)) => turn.into_inner(),
            Err(TryLockError::WouldBlock) => return, // a newer one is on its way
        };
        lock(&self.state).not_before = Some(Instant::now() + PAUSE);
        if api.login.token(None).is_err() {
            return;
        }
        let (player, number) = api.login.who();
        let mine: Vec<Kept> = lock(&self.state).kept.iter().filter(|k| k.server == self.server && k.player == player).cloned().collect();
        if mine.is_empty() {
            return;
        }
        if let Err(Fail::Offline { wait, .. }) = self.send_all(&api.only_with(number), &mine) {
            lock(&self.state).not_before = Some(Instant::now() + PAUSE.max(Duration::from_secs_f64(wait)));
        }
    }

    fn send_all(&self, api: &ServerApi, mine: &[Kept]) -> Result<(), Fail> {
        let own = api.own_boxes()?;
        for kept in mine {
            let name = &kept.name;
            let (how, text) = match own.get(&kept.box_id) {
                None => ("not_yours", format!("The new name \"{name}\" was not sent: that city is not yours any more.")),
                // It did arrive, only the answer was lost.
                Some(city) if city.name == *name => ("there", format!("The server has the new name \"{name}\" of your city.")),
                Some(city) if !kept.before.contains(&city.name) => {
                    ("newer", format!("The kept name \"{name}\" was not sent: your city got another name since."))
                }
                Some(_) if api.rename(&target(kept.box_id, name))? => {
                    ("sent", format!("The server has the new name \"{name}\" of your city."))
                }
                Some(_) => ("refused", format!("The server did not take the new name \"{name}\". Your city keeps the name before.")),
            };
            self.drop_kept(kept.box_id);
            log::event("city_name", format_args!("box={} {how}", kept.box_id));
            (self.say)(&text);
        }
        Ok(())
    }
}

/// Where a name goes, always written in the same way.
pub fn target(box_id: u64, name: &str) -> String {
    let mut out = format!("/simcity/rest/box/{box_id}/updateName/");
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_".contains(&byte) { out.push(byte as char) } else { out += &format!("%{byte:02X}") }
    }
    out
}

/// The city and the name in the game's own request. Strict: anything else is no such request.
pub fn asked(method: &str, target: &str) -> Option<(u64, String)> {
    let path = target.split('?').next()?;
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let ["simcity", "rest", "box", number, "updateName", name] = parts[..] else { return None };
    let (box_id, _) = http::city_path(&format!("/box/{number}"))?;
    let raw = name.as_bytes();
    let (mut bytes, mut at) = (Vec::new(), 0);
    while at < raw.len() {
        if raw[at] == b'%' {
            let digits = raw.get(at + 1..at + 3).filter(|d| d.iter().all(u8::is_ascii_hexdigit))?;
            bytes.push(u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?);
            at += 3;
        } else {
            bytes.push(raw[at]);
            at += 1;
        }
    }
    let name = String::from_utf8(bytes).ok()?;
    let name = name.strip_suffix(".json").unwrap_or(&name).to_string();
    // A name of dots alone could be read as a step in the path.
    let good = matches!(method, "POST" | "PUT") && name.chars().any(|c| c != '.' && !c.is_whitespace());
    good.then_some((box_id, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_with_a_name() {
        let ask = |target: &str| asked("POST", target);
        assert_eq!(ask("/simcity/rest//box/1002/updateName/Temple%20Street"), Some((1002, "Temple Street".into())));
        assert_eq!(ask("/simcity/rest/box/7/updateName/a.json?sessionid=x"), Some((7, "a".into())));
        for name in ["100% / what?", "Zürich \"№\" 東京", "a.b..c", "../../admin", "%2e%2e", "a\\b", "+&=#;"] {
            let made = target(7, name);
            assert!(made.is_ascii() && made.matches('/').count() == 6 && !made.contains(['.', '?', '#', ' ']), "{made}");
            assert_eq!(ask(&made), Some((7, name.into())));
        }
        for bad in ["/simcity/rest/box/7/updateName/", "/simcity/rest/box/7/updateName/a/b", "/simcity/rest/box/7/updateName/%2e%2E",
                    "/simcity/rest/box/7/updateName/%zz", "/simcity/rest/box/7/updateName/%C3", "/simcity/rest/box/x/updateName/a",
                    "/simcity/rest/box/07/updateName/a", "/simcity/rest/region/7/updateName/a", "/simcity/rest/box/7/updateName/%20"] {
            assert_eq!(ask(bad), None, "{bad}");
        }
        assert_eq!(asked("GET", "/simcity/rest/box/7/updateName/a"), None);
    }

    #[test]
    fn names_are_cut_as_the_server_does() {
        assert_eq!(tidy(&format!("  {}\n", "é".repeat(200))), Some("é".repeat(96)));
        assert_eq!(tidy(" \t\n"), None);
    }
}
