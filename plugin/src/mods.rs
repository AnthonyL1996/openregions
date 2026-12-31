//! Tells the server which mods the game has on: in a region with a list of mods everybody needs the
//! same ones, and without a word the server opens no city there. A region without a list is not
//! checked. Looking only (port of `GameMods.active` in `tools/player-helper/region_mods.py`, but
//! with Simoder's own word on mods with a program); nothing in the game folder is changed.

use crate::about::About;
use crate::http::Refuse;
use crate::log;
use crate::login::Login;
use crate::net::Stop;
use crate::saver::Saver;
use openssl::sha::Sha256;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{ErrorKind, Read as _};
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const ROUTE: &str = "/launcher/game-mods";
/// The id in this plugin's own `mod.toml`.
const OWN_ID: &str = crate::MODULE_ID;
/// What OpenSCP and Simoder need themselves: folders, and the ids among them.
const OURS: [&str; 5] = ["openscp.t5trust", "openscp.halfcoast8k", "openscp.openflats8k", "simoder.base", "cache"];

const MAX_PACKED: u64 = 12 << 20;
const MAX_FILES: usize = 500;
const MAX_PATH: usize = 120;
const ENDINGS: [&str; 17] = ["toml", "toon", "json", "lua", "luau", "js", "ts", "tsx", "jsx", "png", "dds", "css",
                             "md", "txt", "bin", "prop", "glb"];
/// Reads are a multiple of three bytes long, so that the parts in base64 can follow each other.
const PART: usize = 48 * 1024;
/// Simoder does not load a bigger program.
const MAX_PROGRAM: u64 = 16 << 20;

/// How often to look, and to repeat an unchanged answer: the server forgets it after 30 minutes.
const LOOK: Duration = Duration::from_secs(10);
const REPEAT: Duration = Duration::from_secs(120);
const LONGEST: Duration = Duration::from_secs(300);
/// A report that does not work for this long is told to the player.
const TROUBLE: Duration = Duration::from_secs(30);

type Files = Vec<(String, u64, SystemTime)>;

pub(crate) fn is_link(path: &Path) -> bool {
    const REPARSE_POINT: u32 = 0x400;
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_attributes() & REPARSE_POINT != 0)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Names that Windows reads as something else: opening "con.txt" would wait for a keyboard.
fn is_device(name: &str) -> bool {
    let first = name.split('.').next().unwrap_or("").to_ascii_lowercase();
    let port = first.strip_prefix("com").or(first.strip_prefix("lpt")).is_some_and(|n| n.chars().count() == 1);
    port || ["con", "prn", "aux", "nul"].contains(&first.as_str())
}

fn is_part(name: &str) -> bool {
    !name.is_empty() && !name.ends_with('.') && !is_device(name)
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// The files of a mod folder; `None` when it can be no approved mod. An error says nothing about it.
fn files(folder: &Path) -> std::io::Result<Option<Files>> {
    if is_link(folder) {
        return Ok(None);
    }
    let (mut found, mut todo, mut size) = (Files::new(), vec![(folder.to_path_buf(), String::new())], 0);
    while let Some((place, before)) = todo.pop() {
        for entry in std::fs::read_dir(place)? {
            let entry = entry?;
            let Some(name) = entry.file_name().into_string().ok().filter(|name| is_part(name)) else { return Ok(None) };
            let path = format!("{before}{name}");
            if is_link(&entry.path()) {
                return Ok(None);
            }
            let meta = entry.metadata()?;
            if meta.is_dir() {
                todo.push((entry.path(), format!("{path}/")));
                if todo.len() > MAX_FILES {
                    return Ok(None);
                }
                continue;
            }
            let Some((_, ending)) = name.rsplit_once('.') else { return Ok(None) };
            let ending = ending.to_ascii_lowercase();
            let good = path.len() <= MAX_PATH && ENDINGS.contains(&ending.as_str()) && path.split('/').all(|p| !p.starts_with('.'));
            size += meta.len();
            if !good || size > MAX_PACKED * 3 / 4 || found.len() >= MAX_FILES {
                return Ok(None);
            }
            found.push((path, meta.len(), meta.modified()?));
        }
    }
    found.sort();
    let names: HashSet<String> = found.iter().map(|(name, ..)| name.to_ascii_lowercase()).collect();
    Ok((names.len() == found.len() && found.iter().any(|(name, ..)| name == "mod.toml")).then_some(found))
}

/// SHA-256 of `{"files":{"name":"base64",...}}`, made while reading: a mod can have 9 MB.
/// `None`: too much for an approved mod.
fn fingerprint(folder: &Path, files: &Files) -> std::io::Result<Option<String>> {
    let (mut hash, mut total) = (Sha256::new(), 0_u64);
    let mut add = |text: &str| {
        total += text.len() as u64;
        hash.update(text.as_bytes());
    };
    let mut part = vec![0_u8; PART];
    add("{\"files\":{");
    for (index, (name, size, _)) in files.iter().enumerate() {
        add(&format!("{}\"{name}\":\"", if index > 0 { "," } else { "" }));
        let mut file = File::open(folder.join(name))?.take(*size);
        loop {
            let mut have = 0;
            while have < PART {
                match file.read(&mut part[have..])? {
                    0 => break,
                    n => have += n,
                }
            }
            add(&openssl::base64::encode_block(&part[..have]));
            if have < PART {
                break;
            }
        }
        add("\"");
    }
    add("}}");
    Ok((total <= MAX_PACKED).then(|| hex(&hash.finish())))
}

/// What `mod.toml` says.
#[derive(Debug, Default)]
struct Manifest {
    id: String,
    /// Its program, which runs from the start of the game when the player once agreed to it,
    /// whatever Simoder's list says.
    program: Option<String>,
    /// Without it, Simoder knows this kind only as a program.
    listed: bool,
}

/// `None`: not a mod, so Simoder does not load it either. An error: it cannot be read now.
fn manifest(folder: &Path) -> std::io::Result<Option<Manifest>> {
    match std::fs::read_to_string(folder.join("mod.toml")) {
        Ok(text) => Ok(manifest_in(&text)),
        Err(e) if [ErrorKind::NotFound, ErrorKind::InvalidData].contains(&e.kind()) => Ok(None),
        Err(e) => Err(e),
    }
}

fn manifest_in(text: &str) -> Option<Manifest> {
    // As the launcher reads it: no mark in front of the text.
    let doc: toml::Table = text.parse().ok().filter(|_| !text.starts_with('\u{feff}'))?;
    let id = doc.get("metadata")?.get("id")?.as_str()?.to_string();
    let format = doc.get("format").and_then(toml::Value::as_str).unwrap_or("");
    let program = doc.get("native").and_then(|native| native.get("entry")?.as_str()).map(str::to_string);
    Some(Manifest { id, program, listed: ["simoder.authoring", "simoder.raw-resources"].contains(&format) })
}

/// What the player said about programs, by id, from Simoder's `native_trust.toon`: the SHA-256 and
/// whether it may run. Without a file, or with one that Simoder cannot read either, no program
/// runs. An error: it cannot be read now.
type Agreed = HashMap<String, (String, bool)>;

fn agreed(path: &Path) -> std::io::Result<Agreed> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if [ErrorKind::NotFound, ErrorKind::InvalidData].contains(&e.kind()) => String::new(),
        Err(e) => return Err(e),
    };
    // entries[1]{mod_id,dll,sha256,decision}:
    Ok(text.lines().filter_map(|line| {
        let parts: Vec<&str> = line.trim().split(',').map(|part| part.trim().trim_matches('"')).collect();
        let [id, .., sha, decision] = parts[..] else { return None };
        let known = ["approved", "denied"].contains(&decision) && sha.len() == 64;
        known.then(|| (id.to_string(), (sha.to_ascii_lowercase(), decision == "approved")))
    }).collect())
}

/// The ids in Simoder's `state.toon`; `None` when it is not a record we understand.
pub(crate) fn enabled(path: &Path) -> Option<Vec<String>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        Err(_) => return None,
    };
    let text = text.trim();
    if text.is_empty() || text == "enabled: []" {
        return Some(Vec::new());
    }
    let (head, rest) = text.split_once(':')?;
    let count: usize = head.trim().strip_prefix("enabled[")?.strip_suffix(']')?.parse().ok()?;
    let ids: Vec<String> = rest.split(['\n', ',']).map(|part| part.trim().trim_matches('"')).filter(|part| !part.is_empty())
        .map(|part| part.strip_prefix("- ").unwrap_or(part).trim().trim_matches('"').to_string()).collect();
    (ids.len() == count).then_some(ids)
}

pub struct Mods {
    game: PathBuf,
    /// Folder -> its files when they were last read, and what came out.
    known: HashMap<PathBuf, (Option<Files>, String)>,
    /// The same for one program.
    programs: HashMap<PathBuf, (u64, SystemTime, String)>,
    /// Programs that run in this start of the game. A changed file does not stop them.
    ran: HashSet<PathBuf>,
    /// Since when the program of this mod cannot be read.
    unread: HashMap<PathBuf, Instant>,
    about: About,
    /// When to look again, and how long to wait after another failure.
    next: Instant,
    wait: Duration,
    told: Option<(Vec<String>, Instant)>,
    /// By whom: the player and the number of the login. The server keeps the report of each player apart.
    teller: (String, u64),
    /// Since when the report does not work.
    trouble_since: Option<Instant>,
    /// This server does not look at mods.
    off: bool,
}

impl Mods {
    pub fn new(game: PathBuf) -> Mods {
        let about = About::new(game.clone());
        Mods { game, about, known: HashMap::new(), programs: HashMap::new(), ran: HashSet::new(), unread: HashMap::new(), next: Instant::now(), wait: LOOK, told: None, teller: Default::default(), trouble_since: None, off: false }
    }

    /// `None`: a file cannot be read now, for example while a virus scanner has it. Never remembered.
    fn mark(&mut self, folder: &Path) -> Option<String> {
        let files = files(folder).ok()?;
        if let Some((before, mark)) = self.known.get(folder) {
            if *before == files {
                return Some(mark.clone());
            }
        }
        let made = match &files {
            Some(files) => fingerprint(folder, files).ok()?,
            None => None,
        };
        let mark = made.unwrap_or_else(|| {
            // One that no approved mod has.
            let name = folder.file_name().unwrap_or_default().to_string_lossy();
            hex(&openssl::sha::sha256(format!("not approved {name}").as_bytes()))
        });
        self.known.insert(folder.to_path_buf(), (files, mark.clone()));
        Some(mark)
    }

    /// Whether the mod's program runs in this game, as far as Simoder's files say. An error: that cannot be read now.
    fn runs(&mut self, folder: &Path, id: &str, program: &str, agreed: &Agreed) -> std::io::Result<bool> {
        let said = agreed.get(id);
        if said.is_some_and(|(_, may)| !may) {
            self.ran.remove(folder); // Simoder stops it when the player takes the word back
            return Ok(false);
        }
        if self.ran.contains(folder) {
            return Ok(true);
        }
        let Some((good, _)) = said else { return Ok(false) };
        let path = folder.join(program);
        let meta = match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_PROGRAM => meta,
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let now = (meta.len(), meta.modified()?);
        let sha = match self.programs.get(&path) {
            Some((size, time, sha)) if (*size, *time) == now => sha.clone(),
            _ => {
                let sha = hex(&openssl::sha::sha256(&std::fs::read(&path)?));
                self.programs.insert(path, (now.0, now.1, sha.clone()));
                sha
            }
        };
        let runs = *good == sha;
        if runs {
            self.ran.insert(folder.to_path_buf());
        }
        Ok(runs)
    }

    fn gives_up_on(&mut self, folder: &Path) -> bool {
        self.unread.entry(folder.to_path_buf()).or_insert_with(Instant::now).elapsed() >= TROUBLE
    }

    /// The fingerprints of what is on, in Simoder's order; after that the programs that run without
    /// being in its list.
    pub fn active(&mut self) -> Option<Vec<String>> {
        let simoder = self.game.join("simoder");
        let listed = enabled(&simoder.join("state.toon"))?;
        let agreed = agreed(&simoder.join("native_trust.toon")).ok()?;
        let ours = |id: &str| OURS[..4].contains(&id) || id == OWN_ID;
        let mut all: Vec<PathBuf> = match std::fs::read_dir(self.game.join("mods")) {
            Ok(all) => all.map(|entry| entry.map(|e| e.path())).collect::<Result<_, _>>().ok()?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(_) => return None,
        };
        let name = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        all.retain(|path| !OURS.contains(&name(path).as_str()) && (path.is_dir() || is_link(path)));
        all.sort_by_key(|path| name(path));
        let (mut folders, mut programs) = (HashMap::new(), Vec::new());
        for folder in all {
            let Some(Manifest { id, program, listed }) = manifest(&folder).ok()?.filter(|m| m.id != OWN_ID) else { continue };
            if let Some(program) = program {
                let runs = self.runs(&folder, &id, &program, &agreed);
                if runs.is_ok() {
                    self.unread.remove(&folder);
                }
                // A program that nobody can read for long may well run. As one that is on, it keeps only
                // the regions with a list closed, and the report still goes out.
                if runs.or_else(|e| self.gives_up_on(&folder).then_some(true).ok_or(e)).ok()? {
                    programs.push(folder.clone());
                }
            }
            if listed {
                folders.insert(id, folder);
            }
        }
        let mut on: Vec<String> = listed.into_iter().filter(|id| !ours(id) && folders.contains_key(id)).collect();
        // An exception for any region counts: nobody may have one here.
        let regions = std::fs::read_to_string(self.game.join("simoder").join("region_mods.toon")).unwrap_or_default();
        for line in regions.lines() {
            let mut parts = line.trim().splitn(3, ',').skip(1);
            let (id, flag) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            if flag == "true" && folders.contains_key(id) && !on.iter().any(|o| o == id) {
                on.push(id.to_string());
            } else if flag == "false" {
                on.retain(|o| o != id);
            }
        }
        let mut on: Vec<PathBuf> = on.iter().map(|id| folders[id].clone()).collect();
        programs.retain(|folder| !on.contains(folder));
        on.extend(programs);
        on.iter().map(|folder| self.mark(folder)).collect()
    }

    /// Called about once a second.
    pub fn tick(&mut self, login: &Login, saver: &Saver, stop: &Stop) {
        if self.off || Instant::now() < self.next {
            return;
        }
        self.next = Instant::now() + LOOK;
        let Some(now) = self.active() else {
            self.trouble(saver);
            return log::event("mods_unreadable", "");
        };
        let who = login.who();
        if !who.0.is_empty() && who.0 != self.teller.0 && who.1 != self.teller.1 {
            self.told = None;
        }
        // First the word on the mods, because regions wait for it. The rest is only written down there.
        let same = self.told.as_ref().is_some_and(|(told, _)| *told == now);
        let about = if same { self.about.news(&login.player(), stop) } else { None };
        if about.is_none() && !saver.wants_mods_again() && self.told.as_ref().is_some_and(|(told, at)| *told == now && at.elapsed() < REPEAT) {
            return;
        }
        // A save from last time has to reach the server first: it was made with the mods that the
        // server knows now.
        if self.told.as_ref().is_none_or(|(told, _)| *told != now) && !saver.may_tell_mods() {
            self.next = Instant::now() + Duration::from_secs(1);
            return;
        }
        // "start" once for each start of the game: the server compares saves with what a region had
        // since then.
        let mut body = json!({"mods": now, "start": self.told.is_none()});
        if let Some(about) = &about {
            body["game"] = about.clone();
        }
        match login.ask("POST", ROUTE, Some(&body), Duration::from_secs(20)) {
            Ok((head, _)) if head.status / 100 == 2 => {
                self.wait = LOOK;
                if self.told.as_ref().is_none_or(|(told, _)| *told != now) {
                    log::event("mods_told", format_args!("count={}", now.len()));
                }
                saver.mods_told(&hex(&openssl::sha::sha256(now.join(",").as_bytes())));
                if let Some(about) = about {
                    log::event("game_told", format_args!("maps={} packages={}", about["maps_total"], about["packages_total"]));
                    self.about.told(about);
                }
                self.told = Some((now, Instant::now()));
                self.teller = if who.0.is_empty() { login.who() } else { who };
                self.trouble_since = None;
            }
            // Another 404 can be a server that is just starting.
            Ok((head, Some(doc))) if head.status == 404 && doc["error"] == "no_mods_here" => {
                log::event("mods_off", "this server does not look at them");
                self.off = true;
                saver.mods_do_not_count();
            }
            Ok((head, _)) => {
                self.trouble(saver);
                self.failed("mods_refused", format_args!("{}", head.status));
            }
            Err(Refuse(_, "login_needed")) => {} // said elsewhere; asked again after the login
            Err(why) => self.failed("mods_failed", format_args!("{}", why.1)),
        }
    }

    /// It does not go by itself: the player should know why a region with a list does not open.
    fn trouble(&mut self, saver: &Saver) {
        if self.trouble_since.get_or_insert_with(Instant::now).elapsed() >= TROUBLE {
            saver.mods_not_told();
        }
    }

    fn failed(&mut self, what: &str, why: std::fmt::Arguments) {
        log::event(what, why);
        self.next = Instant::now() + self.wait;
        self.wait = (self.wait * 2).min(LONGEST);
    }
}

/// The folder with `SimCityData` and `mods`: above the one with the running program.
pub fn game_dir() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.parent()?.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nobody else can open it, as while a virus scanner has it.
    fn hold(path: &Path) -> File {
        use std::os::windows::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(path).unwrap()
    }

    #[test]
    fn what_cannot_be_read_is_not_left_out() {
        let game = std::env::temp_dir().join(format!("openregions-mods-{}", std::process::id()));
        let folder = game.join("mods").join("a.tool");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(game.join("simoder")).unwrap();
        let (toml, dll) = (folder.join("mod.toml"), folder.join("a.dll"));
        std::fs::write(&toml, "format = \"simoder.native-devtool\"\n[metadata]\nid = \"a.tool\"\n[native]\nentry = \"a.dll\"\n").unwrap();
        std::fs::write(&dll, "MZ").unwrap();
        let row = format!("entries[1]{{mod_id,dll,sha256,decision}}:\n  a.tool,a.dll,{},approved\n", hex(&openssl::sha::sha256(b"MZ")));
        std::fs::write(game.join("simoder").join("native_trust.toon"), row).unwrap();
        let mut mods = Mods::new(game.clone());
        let held = hold(&toml);
        assert_eq!(mods.active(), None, "a list without this mod would be wrong");
        drop(held);
        let held = hold(&dll);
        assert_eq!(mods.active(), None);
        *mods.unread.get_mut(&folder).unwrap() = Instant::now().checked_sub(TROUBLE).unwrap();
        assert_eq!(mods.active().unwrap().len(), 1, "the report does not wait for ever");
        drop(held);
        assert_eq!(mods.active().unwrap().len(), 1);
        assert!(mods.unread.is_empty());
        std::fs::remove_dir_all(game).unwrap();
    }

    #[test]
    fn names() {
        for good in ["mod.toml", "a-b_c.png", ".x", "console.txt", "com10.txt", "nully"] {
            assert!(is_part(good), "{good}");
        }
        for bad in ["", "a.", "con", "CON.txt", "com1.txt", "lpt9", "a b", "\u{e9}.txt", "a/b"] {
            assert!(!is_part(bad), "{bad}");
        }
    }
}
