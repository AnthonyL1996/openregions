//! What the game tells the server about itself besides its mods, so that differences between players
//! can be found: Simoder's own two parts, the maps that are on, and `.package` files that are not
//! the game's. Names and SHA-256 fingerprints only. The server writes it down and refuses nobody
//! for it, so what cannot be read or is too big is left empty. Looking only.

use crate::log;
use crate::mods::{enabled, hex, is_link};
use crate::net::Stop;
use openssl::sha::{Sha256, sha256};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The server writes down no more of each.
const MOST: usize = 50;
/// Bigger files are only named.
const MAX_FILE: u64 = 256 << 20;
const MAX_FILES: usize = 5000;
const MAX_RECEIPT: u64 = 4 << 20;
/// The end of Simoder's log that is looked at: it names the map's receipt when the game starts.
const LOG_END: u64 = 4 << 20;
/// How often the log is looked through for the same receipts: Simoder names them early.
const TRIES: u32 = 12;
/// After so many tries a file that cannot be read has no fingerprint until it changes.
const TRIES_TO_READ: u32 = 3;
/// Read in one look, or one bigger thing alone; the rest follows at the next look.
const ONE_LOOK: u64 = 64 << 20;

/// Why there is no fingerprint now. Only `Never` is an answer.
enum Not {
    Never,
    Later,
}

type Stamp = Vec<(String, u64, SystemTime)>;

pub struct About {
    game: PathBuf,
    known: HashMap<PathBuf, (Stamp, String)>,
    /// What could not be read, and how often that was tried.
    failed: HashMap<PathBuf, (Stamp, u32)>,
    left: u64,
    /// For whom, and what.
    told: Option<(String, Value)>,
    player: String,
    /// Map -> its receipts when they were last looked through, how often, and what came out.
    states: HashMap<String, (Vec<String>, u32, Option<String>)>,
}

fn never(_: std::io::Error) -> Not {
    Not::Never
}

/// Every file below the folder with its path, in the order of the paths.
fn tree(folder: &Path) -> Result<Stamp, Not> {
    if is_link(folder) {
        return Err(Not::Never);
    }
    let (mut found, mut todo) = (Stamp::new(), vec![(folder.to_path_buf(), String::new())]);
    while let Some((place, before)) = todo.pop() {
        for entry in std::fs::read_dir(place).map_err(never)? {
            let entry = entry.map_err(never)?;
            let name = entry.file_name().into_string().map_err(|_| Not::Never)?;
            let (path, meta) = (format!("{before}{name}"), entry.metadata().map_err(never)?);
            if is_link(&entry.path()) || found.len() + todo.len() >= MAX_FILES {
                return Err(Not::Never);
            }
            if meta.is_dir() {
                todo.push((entry.path(), format!("{path}/")));
            } else {
                found.push((path, meta.len(), meta.modified().map_err(never)?));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// A `.package` that came with the game or that OpenRegions made: by its name, because the game's
/// own files are far too big to read.
fn is_known_package(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("simcity") || name.starts_with("openscp_")
}

fn small_file(path: &Path, most: u64) -> Option<String> {
    let mut text = String::new();
    File::open(path).ok()?.take(most + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= most).then_some(text)
}

/// One fingerprint of the first states in a receipt of Simoder: of the region and each city by name.
fn states_in(receipt: &Value) -> Option<String> {
    let mut lines: Vec<String> = receipt["entries"].as_array()?.iter().filter(|e| e["delivery"] == "overlay")
        .map(|e| Some(format!("{} {} {}\n", e["role"].as_str()?, e["city"].as_str().unwrap_or(""), e["sha256"].as_str()?)))
        .collect::<Option<_>>()?;
    lines.sort();
    (!lines.is_empty()).then(|| hex(&sha256(lines.concat().as_bytes())))
}

/// The receipts that Simoder's log names for this map, of its last start.
fn receipts_in_use(log: &str, id: &str) -> Vec<String> {
    let start = log.rfind("Simoder runtime initialized (").unwrap_or(0);
    let mark = format!("schema4-region-mounted region={id}:");
    let mut keys: Vec<String> = log[start..].lines().filter_map(|line| line.split_once(&mark)?.1.rsplit_once(" cache="))
        .map(|(_, rest)| rest.chars().take_while(char::is_ascii_hexdigit).collect::<String>())
        .filter(|key| key.len() == 64).collect();
    keys.sort();
    keys.dedup();
    keys
}

impl About {
    pub fn new(game: PathBuf) -> About {
        About { game, known: HashMap::new(), failed: HashMap::new(), left: 0, told: None, player: String::new(), states: HashMap::new() }
    }

    pub fn told(&mut self, all: Value) {
        self.told = Some((self.player.clone(), all));
    }

    /// Everything, when it is not what the server was told last for this player. `None` too while a
    /// part is still to be read.
    pub fn news(&mut self, player: &str, stop: &Stop) -> Option<Value> {
        self.left = ONE_LOOK;
        self.player = player.into();
        let all = self.look(stop).ok()?;
        (!self.told.as_ref().is_some_and(|(who, told)| who == player && *told == all)).then_some(all)
    }

    fn look(&mut self, stop: &Stop) -> Result<Value, Not> {
        let game = self.game.clone();
        let mods = game.join("mods");
        let loader = self.one(&game.join("SimCity").join("d3d9.dll"), stop)?;
        let base = self.folder(&mods.join("simoder.base"), stop)?;
        let on = enabled(&game.join("simoder").join("state.toon")).ok_or(Not::Later)?;
        let folders = std::fs::read_dir(&mods).into_iter().flatten().filter_map(|e| Some(e.ok()?.path()));
        let mut found: Vec<(String, PathBuf, bool)> = folders.filter_map(|folder| {
            let (id, new) = map_id(&folder)?;
            on.contains(&id).then_some((id, folder, new))
        }).collect();
        found.sort();
        let total = found.len();
        let mut maps = Vec::new();
        for (id, folder, new) in found.into_iter().take(MOST) {
            let files = self.folder(&folder, stop)?;
            let states = if new { self.states(&id) } else { None };
            maps.push(json!({"id": id, "files": files, "states": states}));
        }
        let mut found = Vec::new();
        for place in [game.join("SimCityData"), game.join("SimCityUserData").join("Packages")] {
            for entry in std::fs::read_dir(place).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.to_ascii_lowercase().ends_with(".package") && !is_known_package(&name) {
                    found.push((name, entry.path()));
                }
            }
        }
        found.sort();
        let more = found.len();
        let mut packages = Vec::new();
        for (name, path) in found.into_iter().take(MOST) {
            packages.push(json!({"name": name, "sha": self.one(&path, stop)?}));
        }
        Ok(json!({"loader": loader, "base": base, "maps": maps, "maps_total": total, "packages": packages,
                  "packages_total": more}))
    }

    /// The first states that Simoder made of this map. More receipts can lie there, of other
    /// versions of Simoder or the map; then its log says which one counts.
    fn states(&mut self, id: &str) -> Option<String> {
        let place = self.game.join("mods").join("cache").join("regions").join(id);
        let mut keys: Vec<String> = std::fs::read_dir(&place).ok()?.flatten().filter_map(|e| e.file_name().into_string().ok())
            .filter(|key| place.join(key).join("manifest.json").is_file()).collect();
        keys.sort();
        let seen = keys.clone();
        let tries = match self.states.get(id) {
            Some((before, tries, found)) if *before == seen => {
                if found.is_some() || *tries >= TRIES {
                    return found.clone();
                }
                tries + 1
            }
            _ => 1,
        };
        let found = self.states_of(&place, id, keys);
        self.states.insert(id.into(), (seen, tries, found.clone()));
        found
    }

    fn states_of(&self, place: &Path, id: &str, mut keys: Vec<String>) -> Option<String> {
        if keys.len() != 1 {
            let mut file = File::open(self.game.join("simoder").join("logs").join("sc13modloader.log")).ok()?;
            let size = file.metadata().ok()?.len();
            file.seek(SeekFrom::Start(size.saturating_sub(LOG_END))).ok()?;
            let mut end = Vec::new();
            file.take(LOG_END).read_to_end(&mut end).ok()?;
            let used = receipts_in_use(&String::from_utf8_lossy(&end), id);
            keys.retain(|key| used.contains(key));
        }
        let [key] = &keys[..] else { return None };
        states_in(&serde_json::from_str(&small_file(&place.join(key).join("manifest.json"), MAX_RECEIPT)?).ok()?)
    }

    /// The SHA-256 of one file; `None` when there is none to give.
    fn one(&mut self, path: &Path, stop: &Stop) -> Result<Option<String>, Not> {
        let stamp = std::fs::metadata(path).ok().filter(|m| m.is_file() && !is_link(path))
            .and_then(|m| Some(vec![(String::new(), m.len(), m.modified().ok()?)]));
        self.settled(path, stamp.ok_or(Not::Never), stop)
    }

    /// One fingerprint of all files in a folder, with their paths.
    fn folder(&mut self, path: &Path, stop: &Stop) -> Result<Option<String>, Not> {
        self.settled(path, tree(path), stop)
    }

    fn settled(&mut self, path: &Path, stamp: Result<Stamp, Not>, stop: &Stop) -> Result<Option<String>, Not> {
        match stamp.and_then(|stamp| self.print(path, stamp, stop)) {
            Ok(print) => Ok(Some(print)),
            Err(Not::Never) => Ok(None),
            Err(Not::Later) => Err(Not::Later),
        }
    }

    fn print(&mut self, path: &Path, stamp: Stamp, stop: &Stop) -> Result<String, Not> {
        if let Some((before, print)) = self.known.get(path) {
            if *before == stamp {
                return Ok(print.clone());
            }
        }
        let size: u64 = stamp.iter().map(|(_, size, _)| size).sum();
        if size > MAX_FILE {
            return Err(Not::Never);
        }
        let failures = self.failed.get(path).filter(|(before, _)| *before == stamp).map_or(0, |(_, tries)| *tries);
        if failures >= TRIES_TO_READ {
            return Err(Not::Never);
        }
        if size > self.left && self.left < ONE_LOOK {
            return Err(Not::Later);
        }
        self.left = self.left.saturating_sub(size.max(1));
        match Self::read_through(path, &stamp, stop) {
            Ok(print) => {
                self.failed.remove(path);
                self.known.insert(path.to_path_buf(), (stamp, print.clone()));
                Ok(print)
            }
            Err(why) => {
                if matches!(why, Not::Never) {
                    self.failed.insert(path.to_path_buf(), (stamp, failures + 1));
                }
                Err(why)
            }
        }
    }

    fn read_through(path: &Path, stamp: &Stamp, stop: &Stop) -> Result<String, Not> {
        let mut all = Sha256::new();
        for (name, size, _) in stamp {
            let file = if name.is_empty() { path.to_path_buf() } else { path.join(name) };
            let mut file = File::open(file).map_err(|_| Not::Never)?.take(*size);
            let (mut hash, mut part) = (Sha256::new(), vec![0_u8; 64 * 1024]);
            loop {
                if stop.stopped() {
                    return Err(Not::Later);
                }
                match file.read(&mut part).map_err(|_| Not::Never)? {
                    0 => break,
                    n => hash.update(&part[..n]),
                }
            }
            let sha = hex(&hash.finish());
            if name.is_empty() {
                return Ok(sha);
            }
            all.update(format!("{sha} {name}\n").as_bytes());
        }
        log::event("read_through", format_args!("files={}", stamp.len()));
        Ok(hex(&all.finish()))
    }
}

/// The id of a map, and whether Simoder makes its first states: `schemaVersion = 4` has the name of
/// its folder; an older map is a mod with a `region.toon`.
fn map_id(folder: &Path) -> Option<(String, bool)> {
    let doc: toml::Table = small_file(&folder.join("mod.toml"), 1 << 20)?.parse().ok()?;
    if doc.get("schemaVersion").and_then(toml::Value::as_integer) == Some(4) {
        return Some((folder.file_name()?.to_str()?.to_string(), true));
    }
    let id = doc.get("metadata")?.get("id")?.as_str()?.to_string();
    folder.join("region.toon").is_file().then_some((id, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_big_thing_that_cannot_be_read_does_not_stop_the_rest() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let game = std::env::temp_dir().join(format!("openregions-about-{}", std::process::id()));
        for folder in ["SimCityData", "simoder", "mods/maker.town"] {
            std::fs::create_dir_all(game.join(folder)).unwrap();
        }
        std::fs::write(game.join("simoder/state.toon"), "enabled[1]: maker.town\n").unwrap();
        std::fs::write(game.join("mods/maker.town/mod.toml"), "schemaVersion = 4\n").unwrap();
        let big = |path: &str, size: u64| File::create(game.join(path)).unwrap().set_len(size).unwrap();
        big("mods/maker.town/a.bin", ONE_LOOK + 1);
        big("SimCityData/One.package", ONE_LOOK - 1);
        big("SimCityData/Two.package", 2);
        std::fs::write(game.join("mods/maker.town/z.png"), "x").unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(game.join("mods/maker.town/z.png")).unwrap();
        let (mut about, stop) = (About::new(game.clone()), Stop::default());
        for _ in 0..TRIES_TO_READ {
            assert_eq!(about.news("", &stop), None, "the big map alone");
            assert_eq!(about.left, 0);
        }
        assert_eq!(about.news("", &stop), None, "One, and Two does not fit any more");
        assert_eq!(about.left, 1);
        let all = about.news("", &stop).unwrap();
        assert_eq!((all["maps"][0]["files"].as_str(), all["packages_total"].as_u64()), (None, Some(2)));
        assert!(all["packages"].as_array().unwrap().iter().all(|p| p["sha"].is_string()));
        drop(held);
        std::fs::remove_dir_all(game).unwrap();
    }

    #[test]
    fn the_receipt_of_the_last_start_counts() {
        let (old, new) = ("a".repeat(64), "b".repeat(64));
        let line = |id: &str, key: &str| format!("[1] schema4-region-mounted region={id}:x slot=1 cities=[a] cache={key}\n");
        let start = "[1] Simoder runtime initialized (mods_dir='mods')\n";
        let log = format!("{start}{}{start}{}{}", line("m.a", &old), line("m.a", &new), line("m.ab", &old));
        assert_eq!(receipts_in_use(&log, "m.a"), [new]);
        assert_eq!(receipts_in_use(&log, "m.ab"), [old]);
        assert!(receipts_in_use(start, "m.a").is_empty());
    }

    #[test]
    fn states_do_not_depend_on_the_order_or_the_other_parts() {
        let entry = |city: Value, sha: &str, how: &str| json!({"role": "state", "city": city, "sha256": sha, "delivery": how});
        let (a, b) = (entry(json!("a"), "1", "overlay"), entry(Value::Null, "2", "overlay"));
        let one = states_in(&json!({"entries": [a, b, entry(json!("a"), "3", "package")]}));
        assert!(one.is_some());
        assert_eq!(one, states_in(&json!({"entries": [b, a]})));
        assert_ne!(one, states_in(&json!({"entries": [a]})));
        assert_eq!(states_in(&json!({"entries": []})), None);
        assert_eq!(states_in(&json!({"entries": [entry(json!("a"), "3", "package")]})), None);
    }

    #[test]
    fn packages_of_the_game() {
        assert!(is_known_package("SimCity_Game.package") && is_known_package("OpenSCP_Market.package"));
        assert!(!is_known_package("MyRoads.package"));
    }
}
