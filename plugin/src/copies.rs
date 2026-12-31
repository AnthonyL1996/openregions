//! Copies of saved cities on this PC: `<box>-<number>.egb` with a `.json` record next to each. One
//! that the server still has to get is never removed. (`Copies` in `city_saver.py`.)

use crate::city_file::{is_sha, sha_of};
use crate::disk;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub const WAITING: &str = "waiting";
pub const SENT: &str = "sent";
/// The server has another city than the one this save was made from.
pub const CONFLICT: &str = "conflict";
pub const REFUSED: &str = "refused";
/// The game ended inside this save: it may be half written, so it is never sent.
pub const UNCONFIRMED: &str = "unconfirmed";
/// Over the size limit, or much smaller than the save before it: kept here, never sent.
pub const TOO_LARGE: &str = "too_large";
pub const DOUBTFUL: &str = "doubtful";
/// The server has it, but serves the state before it.
pub const UNUSED: &str = "unused";
/// A later copy of the same stay is on the server, so nothing is lost with it.
pub const SUPERSEDED: &str = "superseded";
const ALL: [&str; 9] = [WAITING, SENT, CONFLICT, REFUSED, UNCONFIRMED, TOO_LARGE, DOUBTFUL, UNUSED, SUPERSEDED];

/// Kept for each city and server.
const KEEP: usize = 5;
/// The server's name for a city that got none.
const UNNAMED: &str = "Player's City";

#[derive(Debug, Clone, Default)]
pub struct Copy {
    pub server: String,
    pub box_id: u64,
    /// What the server had when this stay was loaded or last saved; "" = nothing.
    pub base: String,
    pub ticks: u32,
    pub sha: String,
    /// Only for the player to read.
    pub saved_ms: u64,
    pub state: &'static str,
    pub name: String,
    /// The order of the saves on this PC. Never the clock, which can go back.
    pub seq: u64,
    /// One stay in the city, from the load on.
    pub line: String,
    /// What the server served right after it took this copy.
    pub served: String,
    /// Who was logged in. Another player's login cannot send it.
    pub player: String,
    /// The mods the server was told of when it was made; "" when it was not told.
    pub mods: String,
    pub path: PathBuf,
    /// How often it did not arrive as it was sent.
    pub damaged: u32,
    /// The server could not be reached with it, or did not take it yet.
    pub tried: bool,
    /// This login cannot send it, and nobody knows its name. Not on disk: the next login may.
    pub away: bool,
    /// The server refused it because of the mods, when it was told of these; `Some(None)`: before it
    /// was told of any in this start. Not on disk: the next start asks again.
    pub mods_refused: Option<Option<String>>,
    /// It was made with just the mods that the server was told of. The server knows one list for each
    /// player, so another PC of theirs can be in the way: `Some(true)` waits until the mods are told
    /// again, `Some(false)` had that chance. Not on disk.
    pub mods_again: Option<bool>,
    /// Found damaged at this start: what is wrong, for the player. "" is good.
    pub broken: &'static str,
}

impl Copy {
    pub fn same_line(&self, other: &Copy) -> bool {
        self.line == other.line && (!self.line.is_empty() || self.base == other.base)
    }

    fn record(&self) -> Value {
        json!({"v": 1, "server": self.server, "box": self.box_id, "base": self.base, "ticks": self.ticks,
               "sha256": self.sha, "saved_ms": self.saved_ms, "state": self.state, "name": self.name, "seq": self.seq,
               "line": self.line, "served": self.served, "player": self.player, "mods": self.mods})
    }

    fn write(&self) -> std::io::Result<()> {
        disk::write(&self.path.with_extension("json"), format!("{:#}", self.record()).as_bytes())
    }

    /// `Err`: Windows does not let us read it now, which says nothing about it. `None`: a file that
    /// is gone, and was not waiting.
    fn read(path: &Path) -> std::io::Result<Option<Copy>> {
        let raw = match std::fs::read(path.with_extension("json")) {
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            raw => raw?,
        };
        let there = path.try_exists()?;
        let Some(mut copy) = Copy::parse(&raw, path) else {
            // Nobody knows whether the server has it.
            let (box_id, seq) = numbers(path).unwrap_or_default();
            return Ok(Some(Copy { box_id, seq, state: UNCONFIRMED, broken: "has a damaged record on this PC", path: path.into(),
                                  ..Copy::default() }));
        };
        if copy.state == WAITING {
            // Kept, never sent.
            copy.broken = match sha_of(path) {
                Err(e) if e.kind() == ErrorKind::NotFound => "is gone from this PC (a virus scanner?)",
                Err(e) => return Err(e),
                Ok(sha) if sha != copy.sha => "is damaged on this PC",
                Ok(_) => return Ok(Some(copy)),
            };
            copy.state = UNCONFIRMED;
        }
        Ok((there || !copy.broken.is_empty()).then_some(copy))
    }

    /// Only a record: its file never came, or is gone.
    pub fn is_gone(&self) -> bool {
        !self.broken.is_empty() && !self.path.exists()
    }

    fn parse(raw: &[u8], path: &Path) -> Option<Copy> {
        let doc: Value = serde_json::from_slice(raw).ok()?;
        let text = |name: &str| Some(doc[name].as_str()?.to_string());
        Some(Copy {
            server: text("server")?,
            box_id: doc["box"].as_u64()?,
            base: text("base").filter(|base| base.is_empty() || is_sha(base))?,
            ticks: u32::try_from(doc["ticks"].as_u64()?).ok()?,
            sha: text("sha256")?,
            saved_ms: doc["saved_ms"].as_u64()?,
            state: ALL.into_iter().find(|state| doc["state"] == *state)?,
            name: text("name")?,
            seq: doc["seq"].as_u64()?,
            line: text("line")?,
            served: text("served")?,
            player: text("player")?,
            mods: text("mods")?,
            path: path.into(),
            ..Copy::default()
        })
    }
}

pub struct Copies {
    folder: PathBuf,
    /// Who is logged in; "": not known, so every copy may be theirs.
    pub player: String,
    pub items: Vec<Copy>,
    /// Files that could not be read yet, with their city: each can be a save that has to go first.
    pub unread: Vec<(u64, PathBuf)>,
    /// The folder could be listed. If not, nothing is known, and no number may be given out.
    pub listed: bool,
    last: u64,
}

/// The city and the number in a file's name.
fn numbers(path: &Path) -> Option<(u64, u64)> {
    let (box_id, seq) = path.file_stem()?.to_str()?.split_once('-')?;
    Some((box_id.parse().ok()?, seq.parse().ok()?))
}

impl Copies {
    pub fn open(folder: &Path) -> Copies {
        let mut copies = Copies { folder: folder.into(), player: String::new(), items: Vec::new(), unread: Vec::new(), listed: false,
                                  last: 0 };
        let list = || std::fs::read_dir(folder)?.map(|entry| Ok(entry?.path())).collect::<std::io::Result<Vec<PathBuf>>>();
        let Ok(names) = list() else { return copies };
        copies.listed = true;
        // A file, its record, or both.
        let files: BTreeSet<PathBuf> = names.into_iter().filter(|path| path.extension().is_some_and(|e| e == "egb" || e == "json"))
            .map(|path| path.with_extension("egb")).collect();
        for path in files {
            let Some((box_id, number)) = numbers(&path) else { continue };
            // Also of one without a good record: no other copy may ever take its name.
            copies.last = copies.last.max(number.min(u64::MAX / 2));
            match Copy::read(&path) {
                Ok(Some(copy)) => copies.add(copy),
                Ok(None) => {}
                Err(_) => copies.unread.push((box_id, path)),
            }
        }
        copies
    }

    fn add(&mut self, copy: Copy) {
        self.last = self.last.max(copy.seq);
        self.items.retain(|old| old.seq != copy.seq);
        let place = self.items.partition_point(|old| old.seq < copy.seq);
        self.items.insert(place, copy);
    }

    /// Try the unread files again; not under a lock, as it can read whole cities.
    pub fn read_again(unread: &[(u64, PathBuf)]) -> Vec<(PathBuf, Option<Copy>)> {
        unread.iter().filter_map(|(_, path)| Some((path.clone(), Copy::read(path).ok()?))).collect()
    }

    pub fn found(&mut self, found: Vec<(PathBuf, Option<Copy>)>) {
        for (path, copy) in found {
            self.unread.retain(|(_, other)| *other != path);
            copy.into_iter().for_each(|copy| self.add(copy));
        }
    }

    /// A number above every earlier one, also those of the starts before.
    pub fn next_seq(&mut self, at_least: u64) -> u64 {
        self.last = (self.last + 1).max(at_least);
        self.last
    }

    /// Take the file that the game wrote. On an error it is still where it was, and may be taken
    /// again: the record comes first, the file last.
    pub fn take(&mut self, mut copy: Copy, file: &Path) -> std::io::Result<()> {
        copy.path = self.folder.join(format!("{}-{}.egb", copy.box_id, copy.seq));
        if copy.path.try_exists()? {
            return Err(ErrorKind::AlreadyExists.into()); // never over another save
        }
        copy.write()?;
        disk::rename(file, &copy.path)?;
        let (server, box_id) = (copy.server.clone(), copy.box_id);
        self.add(copy);
        self.prune(&server, box_id);
        Ok(())
    }

    pub fn get(&self, seq: u64) -> Option<&Copy> {
        self.items.iter().find(|copy| copy.seq == seq)
    }

    /// Change a copy and its record. When the disk does not take that, it is sent again next time,
    /// and the server then says that it has it.
    pub fn change(&mut self, seq: u64, change: impl FnOnce(&mut Copy)) {
        if let Some(copy) = self.items.iter_mut().find(|copy| copy.seq == seq) {
            change(copy);
            let _ = copy.write();
        }
    }

    pub fn mark(&mut self, seq: u64, state: &'static str) {
        self.change(seq, |copy| copy.state = state);
    }

    /// Oldest first.
    pub fn of<'a>(&'a self, box_id: u64, server: &'a str) -> impl DoubleEndedIterator<Item = &'a Copy> {
        self.items.iter().filter(move |copy| copy.box_id == box_id && copy.server == server)
    }

    /// Made while another player was logged in on this PC.
    fn theirs(&self, copy: &Copy) -> bool {
        copy.away || (!copy.player.is_empty() && !self.player.is_empty() && copy.player != self.player)
    }

    pub fn waiting<'a>(&'a self, server: &'a str) -> impl Iterator<Item = &'a Copy> {
        self.items.iter().filter(move |copy| copy.state == WAITING && copy.server == server && !self.theirs(copy))
    }

    pub fn waiting_for_others<'a>(&'a self, server: &'a str) -> impl Iterator<Item = &'a Copy> {
        self.items.iter().filter(move |copy| copy.state == WAITING && copy.server == server && self.theirs(copy))
    }

    /// Waiting copies of the logged-in player's own cities (`name_of`) were made under an earlier
    /// name. A copy that builds on a save the server had is compared with that one. The first save
    /// of a city must have its name, one the player chose, and be the only save of that place here:
    /// it could be of somebody who had the place before.
    pub fn adopt(&mut self, server: &str, name_of: impl Fn(u64) -> Option<String>) {
        if self.player.is_empty() {
            return;
        }
        // First all answers, then the changes: the copies of one stay go together.
        let ours: Vec<u64> = self.waiting_for_others(server).filter(|copy| {
            name_of(copy.box_id).is_some_and(|name| !copy.base.is_empty() || (
                !["", UNNAMED].contains(&copy.name.as_str()) && copy.name == name
                    && self.of(copy.box_id, server).all(|other| other.player == copy.player)))
        }).map(|copy| copy.seq).collect();
        for seq in ours {
            let player = self.player.clone();
            self.change(seq, |copy| copy.player = player);
        }
    }

    fn prune(&mut self, server: &str, box_id: u64) {
        let mut mine: Vec<(bool, u64)> = self.of(box_id, server)
            .map(|copy| (![SENT, SUPERSEDED].contains(&copy.state), copy.seq)).collect();
        let mut extra = mine.len().saturating_sub(KEEP);
        mine.pop(); // the newest stays
        // What the server has is the least worth keeping; what it never got goes last.
        mine.sort_unstable();
        for (_, seq) in mine {
            let Some(copy) = self.get(seq).filter(|copy| extra > 0 && copy.state != WAITING) else { continue };
            if disk::remove(&copy.path) && disk::remove(&copy.path.with_extension("json")) {
                self.items.retain(|copy| copy.seq != seq);
                extra -= 1;
            }
        }
    }
}
