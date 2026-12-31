//! The first state of a city or region that was never saved, from the player's own game files. The
//! server only names a template and a site; this reads that state (port of
//! `tools/retail-tls/frontdoor/template_states.py`, contract: `wiki/re/local-template-states-20261222.md`).
//!
//! Read only, one fixed file below the game folder, and everything in it is checked: what is not
//! understood is refused and the server's own answer goes to the game. Memory for big parts is asked
//! for first, because this runs inside a 32-bit game.

use crate::bins::{LENT_BINS, MAP_BINS, STOP_BINS};
use crate::http::Head;
use crate::{lock, log};
use flate2::bufread::GzDecoder;
use flate2::write::GzEncoder;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

pub const CAPABILITY: &str = "X-OpenSCP-Local-States";
const REFERENCE: &str = "x-openscp-template-state";
const FIGURES: &str = "x-openscp-region-figures";
const MAPS: &str = "x-openscp-region-maps";

const TYPE_BINDING: u32 = 0x00B1_B104;
const GROUP_BINDING: u32 = 0x95F4_AEF0;
const TYPE_STATE: u32 = 0x0806_8AED;
const TYPE_STATE_TABLE: u32 = 0x0806_8AEE;
const PROP_STATE_KEYS: u32 = 0x4606_6280;
const PROP_SITE_UIDS: u32 = 0x4606_6281;
const PROP_METADATA_KEY: u32 = 0xF240_A8CA;
const PROP_STATE_TABLE: u32 = 0x19F5_C77C;
const FIGURE_BINS: [u32; 3] = [0x2D34_BD82, 0x0AF6_4287, 0xFA30_7909];

const GAME_ID: u32 = 0x622B_9CD7;
const STATE_VERSIONS: [u32; 3] = [17, 18, 20];
const REGION_SITE: u32 = 0;

const MAX_ENTRIES: usize = 1_000_000;
const MAX_INDEX: usize = 64 << 20;
const MAX_SMALL: usize = 4 << 20;
const MAX_STATE: usize = 100 << 20;
/// A region state unpacked; the game's own are far below 1 MB.
const MAX_REGION: usize = 32 << 20;
const MAX_ADDONS: u32 = 4096;
const MAX_SAVED: usize = 4096;
/// Of a map in the folder `maps`: files as the server takes them for a save, and few enough to look at all of them.
const MAX_MAP_FILE: u64 = 16 << 20; // the first state of an 8 km city has 2 MB
const MAX_MAPS: usize = 32;
const MAX_MAP_SITES: usize = 64;

/// A stable word for the log; never game data.
type Why = &'static str;
type Key = (u32, u32, u32);

fn be32(data: &[u8], at: usize) -> Result<u32, Why> {
    let part = at.checked_add(4).and_then(|end| data.get(at..end)).ok_or("cut_off")?;
    Ok(u32::from_be_bytes([part[0], part[1], part[2], part[3]]))
}

fn le32(data: &[u8], at: usize) -> Result<u32, Why> {
    be32(data, at).map(u32::swap_bytes)
}

fn le64(data: &[u8], at: usize) -> Result<u64, Why> {
    Ok(u64::from(le32(data, at)?) | u64::from(le32(data, at + 4)?) << 32)
}

fn room(size: usize) -> Result<Vec<u8>, Why> {
    let mut out = Vec::new();
    out.try_reserve_exact(size).map_err(|_| "no_memory")?;
    Ok(out)
}

fn read_at(file: &mut File, at: u64, size: usize) -> Result<Vec<u8>, Why> {
    let mut out = room(size)?;
    file.seek(SeekFrom::Start(at)).map_err(|_| "package_unreadable")?;
    let got = file.take(size as u64).read_to_end(&mut out).map_err(|_| "package_unreadable")?;
    if got == size { Ok(out) } else { Err("cut_off") }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    at: u64,
    stored: usize,
    size: usize,
    packed: bool,
}

/// The package's index. It is walked for what is wanted and then dropped: nothing of a million
/// entries stays in the game's memory.
struct Index {
    data: Vec<u8>,
    start: usize,
    shared: [Option<u32>; 3],
    wide: bool,
    file_size: u64,
}

impl Index {
    fn read(file: &mut File, file_size: u64) -> Result<Index, Why> {
        let head = read_at(file, 0, 120)?;
        let (wide, size, marker, at) = match &head[..4] {
            b"DBPF" => (false, u64::from(le32(&head, 0x2C)?), le32(&head, 0x3C)?, u64::from(le32(&head, 0x40)?)),
            b"DBBF" => (true, le64(&head, 0x28)?, le32(&head, 0x34)?, le64(&head, 0x38)?),
            _ => return Err("no_package"),
        };
        let count = le32(&head, 0x24)? as usize;
        let fits = at > 0 && at.checked_add(size).is_some_and(|end| end <= file_size);
        if marker != 3 || count == 0 || count > MAX_ENTRIES || !(4..=MAX_INDEX as u64).contains(&size) || !fits {
            return Err("index_header");
        }
        let data = read_at(file, at, size as usize)?;
        let flags = le32(&data, 0)?;
        if !(4..=7).contains(&flags) {
            return Err("index_flags");
        }
        let (mut start, mut shared) = (4, [None; 3]);
        for (bit, value) in shared.iter_mut().enumerate() {
            if flags >> bit & 1 == 1 {
                *value = Some(le32(&data, start)?);
                start += 4;
            }
        }
        let index = Index { data, start, shared, wide, file_size };
        if index.start + index.row() * count != index.data.len() {
            return Err("index_size");
        }
        Ok(index)
    }

    fn row(&self) -> usize {
        4 * self.shared.iter().filter(|s| s.is_none()).count() + 4 + if self.wide { 8 } else { 4 } + 12
    }

    /// Every entry that `wanted` says yes to.
    fn find(&self, mut wanted: impl FnMut(&Key) -> bool) -> Result<Vec<(Key, Entry)>, Why> {
        let (mut found, mut keys) = (Vec::new(), HashSet::new());
        for row in self.data[self.start..].chunks_exact(self.row()) {
            let mut pos = 0;
            let mut next = || -> Result<u32, Why> {
                pos += 4;
                le32(row, pos - 4)
            };
            let mut part = |shared: Option<u32>| shared.map_or_else(&mut next, Ok);
            let (kind, group, _) = (part(self.shared[0])?, part(self.shared[1])?, part(self.shared[2])?);
            let key = (kind, group, next()?);
            if !wanted(&key) {
                continue;
            }
            let low = next()?;
            let at = if self.wide { u64::from(low) | u64::from(next()?) << 32 } else { u64::from(low) };
            let (stored, size, tail) = (next()? & 0x7FFF_FFFF, next()?, next()?);
            let packed = match tail as u16 {
                0 => false,
                0xFFFF => true,
                _ => continue, // another compression: as if it was not there
            };
            let stored = if packed { stored } else { size };
            if at.checked_add(u64::from(stored)).is_none_or(|end| end > self.file_size) {
                return Err("entry_outside");
            }
            if !keys.insert(key) {
                return Err("entry_twice");
            }
            found.push((key, Entry { at, stored: stored as usize, size: size as usize, packed }));
        }
        Ok(found)
    }
}

/// The game's own packing, bounded by `size`.
fn unpack(data: &[u8], size: usize) -> Result<Vec<u8>, Why> {
    let bad = "packed_data";
    let byte = |at: usize| data.get(at).map(|b| *b as usize).ok_or(bad);
    if byte(0)? & 0x3E != 0x10 || byte(1)? != 0xFB {
        return Err(bad);
    }
    let width = if byte(0)? & 0x80 != 0 { 4 } else { 3 };
    let mut pos = 2 + if byte(0)? & 1 != 0 { width } else { 0 };
    let mut said = 0;
    for _ in 0..width {
        said = said << 8 | byte(pos)?;
        pos += 1;
    }
    if said != size {
        return Err(bad);
    }
    let mut out = room(size)?;
    loop {
        let lead = byte(pos)?;
        pos += 1;
        let (mut copy, mut back) = (0, 0);
        let plain = match lead {
            0xFC.. => lead & 3,
            0xE0.. => ((lead & 0x1F) + 1) * 4,
            0xC0.. => {
                copy = ((lead & 0x0C) << 6 | byte(pos + 2)?) + 5;
                back = ((lead & 0x10) << 12 | byte(pos)? << 8 | byte(pos + 1)?) + 1;
                pos += 3;
                lead & 3
            }
            0x80.. => {
                let first = byte(pos)?;
                copy = (lead & 0x3F) + 4;
                back = ((first & 0x3F) << 8 | byte(pos + 1)?) + 1;
                pos += 2;
                first >> 6
            }
            _ => {
                copy = ((lead & 0x1C) >> 2) + 3;
                back = ((lead & 0x60) << 3 | byte(pos)?) + 1;
                pos += 1;
                lead & 3
            }
        };
        if out.len() + plain + copy > size {
            return Err(bad);
        }
        out.extend_from_slice(data.get(pos..pos + plain).ok_or(bad)?);
        pos += plain;
        if copy > 0 {
            let start = out.len().checked_sub(back).ok_or(bad)?;
            // May overlap what is being written.
            for at in start..start + copy {
                out.push(out[at]);
            }
        }
        if lead >= 0xFC {
            break;
        }
    }
    if out.len() == size { Ok(out) } else { Err(bad) }
}

fn resource(file: &mut File, entry: Entry, cap: usize) -> Result<Vec<u8>, Why> {
    if entry.size > cap || entry.stored > cap {
        return Err("too_large");
    }
    let raw = read_at(file, entry.at, entry.stored)?;
    if entry.packed { unpack(&raw, entry.size) } else { Ok(raw) }
}

/// One resource of a package of the game, which has to be there exactly once.
pub fn one_resource(package: &Path, key: Key, cap: usize) -> Result<Vec<u8>, Why> {
    let mut file = File::open(package).map_err(|_| "no_package_file")?;
    let size = file.metadata().map_err(|_| "package_unreadable")?.len();
    let found = Index::read(&mut file, size)?.find(|k| *k == key)?;
    let [(_, entry)] = found[..] else { return Err("not_in_package") };
    resource(&mut file, entry, cap)
}

#[derive(Debug, Clone, PartialEq)]
enum Property {
    Numbers(Vec<u32>, bool),
    Keys(Vec<Key>, bool),
}

/// The values of the four properties used here. The walk stops with an error at a type it does not
/// know: its length would be a guess.
fn properties(data: &[u8]) -> Result<HashMap<u32, Property>, Why> {
    const WANTED: [u32; 4] = [PROP_STATE_KEYS, PROP_SITE_UIDS, PROP_METADATA_KEY, PROP_STATE_TABLE];
    let mut found = HashMap::new();
    let mut pos = 4;
    for _ in 0..be32(data, 0)? {
        let (name, both) = (be32(data, pos)?, be32(data, pos + 4)?);
        let (kind, flags) = (both >> 16, both & 0xFFFF);
        pos += 8;
        let (mut items, mut many) = (1, false);
        if flags & 0x30 != 0 {
            if flags & 0x40 != 0 {
                continue;
            }
            items = be32(data, pos)? as usize;
            be32(data, pos + 4)?;
            pos += 8;
            many = true;
            if items > data.len() {
                return Err("property_list");
            }
        }
        let (mut numbers, mut keys) = (Vec::new(), Vec::new());
        for _ in 0..items {
            let size = match kind {
                18 if flags & 0x100 != 0 => 5 + *data.get(pos + 4).ok_or("cut_off")? as usize,
                18 => 4 + be32(data, pos)? as usize,
                19 => 4 + (be32(data, pos)? as usize).checked_mul(2).ok_or("cut_off")?,
                1 => 1,
                9 | 10 | 13 => 4,
                32 => 12,
                34 => 8,
                _ => return Err("property_type"),
            };
            let end = pos.checked_add(size).filter(|end| *end <= data.len()).ok_or("cut_off")?;
            if WANTED.contains(&name) {
                match kind {
                    32 => keys.push((be32(data, pos + 4)?, be32(data, pos + 8)?, be32(data, pos)?)),
                    9 | 10 | 13 => numbers.push(be32(data, pos)?),
                    _ => {}
                }
            }
            pos = end;
        }
        if WANTED.contains(&name) {
            found.insert(name, if kind == 32 { Property::Keys(keys, many) } else { Property::Numbers(numbers, many) });
        }
    }
    Ok(found)
}

#[derive(Debug)]
struct Template {
    key: String,
    name: String,
    /// Only these a player can start a region with.
    active: bool,
    sites: BTreeMap<u32, Entry>,
    table: Option<Entry>,
}

struct Binding {
    states: Vec<(u32, Key)>,
    meta: Key,
    table: Option<Key>,
}

impl Binding {
    fn read(data: &[u8]) -> Result<Binding, Why> {
        let mut found = properties(data)?;
        let bad = "template_binding";
        let Some(Property::Keys(keys, true)) = found.remove(&PROP_STATE_KEYS) else { return Err(bad) };
        let Some(Property::Numbers(sites, true)) = found.remove(&PROP_SITE_UIDS) else { return Err(bad) };
        let Some(Property::Keys(meta, false)) = found.remove(&PROP_METADATA_KEY) else { return Err(bad) };
        let different: HashSet<u32> = sites.iter().copied().collect();
        if keys.len() != sites.len() || different.len() != sites.len() || !different.contains(&REGION_SITE)
            || keys.iter().any(|key| key.0 != TYPE_STATE)
        {
            return Err("template_sites");
        }
        // Only the figures of the region view need the table: without it is no error here.
        let table = match found.remove(&PROP_STATE_TABLE) {
            Some(Property::Keys(table, false)) => table.first().copied().filter(|key| key.0 == TYPE_STATE_TABLE),
            _ => None,
        };
        Ok(Binding { states: sites.into_iter().zip(keys).collect(), meta: *meta.first().ok_or(bad)?, table })
    }

    fn template(&self, file: &mut File, entries: &HashMap<Key, Entry>) -> Result<Template, Why> {
        let meta = resource(file, *entries.get(&self.meta).ok_or("no_description")?, MAX_SMALL)?;
        let meta: Value = serde_json::from_slice(&meta).map_err(|_| "description")?;
        let text = |name: &str| meta[name].as_str().filter(|t| !t.is_empty()).map(str::to_string).ok_or("description");
        let (key, name, status) = (text("key")?, text("name")?, text("status")?);
        let site = |(uid, key): &(u32, Key)| entries.get(key).map(|entry| (*uid, *entry)).ok_or("no_state");
        let sites = self.states.iter().map(site).collect::<Result<_, _>>()?;
        Ok(Template { key, name, active: status == "ACTIVE", sites, table: self.table.and_then(|t| entries.get(&t).copied()) })
    }
}

/// `raw` must be exactly one packed state that the server knows too. Nothing of it is kept.
fn check_state(raw: &[u8]) -> Result<(), Why> {
    let bad = "state_data";
    let mut unzip = GzDecoder::new(raw);
    let (mut part, mut head, mut size) = ([0_u8; 16 * 1024], Vec::with_capacity(16), 0);
    loop {
        let n = unzip.read(&mut part).map_err(|_| bad)?;
        if n == 0 {
            break;
        }
        size += n;
        if size > MAX_STATE {
            return Err(bad);
        }
        head.extend_from_slice(&part[..n.min(16 - head.len())]);
    }
    if !unzip.into_inner().is_empty() || size < 20 {
        return Err(bad);
    }
    if !STATE_VERSIONS.contains(&be32(&head, 0)?) {
        return Err("unknown_state_version");
    }
    if be32(&head, 4)? != GAME_ID || be32(&head, 8)? == 0 || be32(&head, 12)? > MAX_ADDONS {
        return Err("state_header");
    }
    Ok(())
}

/// The game reads one block of changes after the state: an empty one.
fn empty_changes(now_ms: u64) -> Vec<u8> {
    let mut out = vec![0x69_u8; 16];
    out.extend(4_u32.to_be_bytes());
    out.extend(now_ms.to_be_bytes());
    out.extend([0_u8; 20]);
    out.extend([0x96_u8; 16]);
    out
}

// ------------------------------------------------------------------- what the server's headers say

/// Decimal without leading zeros.
fn number(text: &str, digits: usize, zero: bool) -> Option<u64> {
    let good = (1..=digits).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())
        && (!text.starts_with('0') || (zero && text == "0"));
    text.parse().ok().filter(|_| good)
}

fn site_of(text: &str) -> Option<u32> {
    number(text, 9, false).map(|n| n as u32)
}

fn is_template(text: &str) -> bool {
    (1..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// (box, template, site); only the exact form counts.
fn reference(value: &str) -> Option<(u64, &str, u32)> {
    let mut parts = value.split("; ");
    let mut next = |start: &str| parts.next()?.strip_prefix(start);
    next("v1").filter(|rest| rest.is_empty())?;
    let box_id = number(next("box=")?, 18, false)?;
    let template = next("template=").filter(|t| is_template(t))?;
    let site = number(next("site=")?, 9, true)? as u32;
    parts.next().is_none().then_some((box_id, template, site))
}

/// Population, money and rating of each city, where known.
type Figures = HashMap<u32, [Option<u32>; 3]>;
/// Bins by city, or by (lender, neighbour).
type Maps = HashMap<(u32, Option<u32>), HashMap<u32, u32>>;

fn figures(value: &str) -> Option<Figures> {
    let mut found = Figures::new();
    let mut parts = value.split("; ");
    if parts.next() != Some("v1") {
        return None;
    }
    for part in parts {
        let (site, list) = part.split_once('=')?;
        let mut numbers = [None; 3];
        let mut list = list.split(',');
        for number in &mut numbers {
            let text = list.next()?;
            if text != "-" {
                let good = (1..=10).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
                *number = Some(text.parse().ok().filter(|n| good && *n <= 0x7FFF_FFFF)?);
            }
        }
        if list.next().is_some() || found.insert(site_of(site)?, numbers).is_some() {
            return None;
        }
    }
    (!found.is_empty()).then_some(found)
}

/// The short form of numbers: 5 bits a character, lowest first; the second half of the digits says
/// that another character follows.
fn short_numbers(text: &str) -> Option<Vec<u64>> {
    let (mut found, mut value, mut shift) = (Vec::new(), 0_u64, 0_u32);
    for c in text.bytes() {
        let digit = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        if shift > 35 {
            return None; // more than any number here
        }
        value |= u64::from(digit & 31) << shift;
        shift += 5;
        if digit < 32 {
            found.push(value);
            (value, shift) = (0, 0);
        }
    }
    (shift == 0).then_some(found)
}

fn maps(value: &str) -> Option<Maps> {
    let mut parts = value.split("; ");
    let new = match parts.next()? {
        "v1" => false,
        "v2" => true,
        _ => return None,
    };
    let mut bins = Vec::new();
    if new {
        let mut last = 0;
        for step in short_numbers(parts.next()?)? {
            last += step;
            if step == 0 || last > 0xFFFF_FFFF {
                return None;
            }
            bins.push(last as u32);
        }
    }
    let mut found = Maps::new();
    for part in parts {
        let (place, list) = part.split_once('=')?;
        let ends = match place.split_once('>') {
            Some((from, to)) if new => (site_of(from)?, Some(site_of(to)?)),
            _ => (site_of(place)?, None),
        };
        let allowed: &[u32] = match ends {
            (_, None) => &MAP_BINS,
            (from, Some(to)) if from == to => &STOP_BINS,
            _ => &LENT_BINS,
        };
        let numbers: Vec<(u32, u64)> = if new && ends.1.is_none() {
            let list = short_numbers(list).filter(|l| !l.is_empty() && l.len() == bins.len())?;
            bins.iter().copied().zip(list).collect()
        } else {
            let pair = |pair: &str| {
                let (bin, n) = pair.split_once(':')?;
                let hex = bin.len() == 8 && bin.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'));
                Some((u32::from_str_radix(bin, 16).ok().filter(|_| hex)?, number(n, 10, false)?))
            };
            list.split(',').map(pair).collect::<Option<_>>()?
        };
        let different: HashSet<u32> = numbers.iter().map(|(bin, _)| *bin).collect();
        if different.len() != numbers.len() || numbers.iter().any(|(_, n)| *n > 0x7FFF_FFFF) || found.contains_key(&ends) {
            return None;
        }
        let kept = numbers.into_iter().filter(|(bin, n)| *n > 0 && allowed.binary_search(bin).is_ok());
        found.insert(ends, kept.map(|(bin, n)| (bin, n as u32)).collect());
    }
    (!found.is_empty()).then_some(found)
}

// ------------------------------------------------------------------- the region with its figures

/// Unit -> the cities whose link it stands for, and unit -> the cities it stands at.
type Links = HashMap<u32, HashSet<u32>>;

fn links(table: &[u8]) -> Result<(Links, Links), Why> {
    let bad = "region_table";
    let (mut owners, mut ends) = (Links::new(), Links::new());
    let count = be32(table, 4).map_err(|_| bad)? as usize;
    let rows_at = count.checked_mul(16).and_then(|n| n.checked_add(8)).ok_or(bad)?;
    let rows = be32(table, rows_at).map_err(|_| bad)? as usize;
    if rows.checked_mul(20).and_then(|n| n.checked_add(rows_at + 4)) != Some(table.len()) {
        return Err(bad);
    }
    for i in 0..rows {
        let at = rows_at + 4 + 20 * i;
        owners.entry(be32(table, at + 8)?).or_default().insert(be32(table, at)?);
    }
    for i in 0..count {
        let at = 8 + 16 * i;
        ends.entry(be32(table, at)?).or_default().insert(be32(table, at + 12)?);
    }
    Ok((owners, ends))
}

/// Unit -> bin -> where its value is, for the list of units at `start`.
fn unit_bins(inner: &[u8], start: usize) -> Result<HashMap<u32, HashMap<u32, usize>>, Why> {
    let bad = "region_units";
    let (count, cap) = (be32(inner, start)?, be32(inner, start + 4)?);
    if count == 0 || count > cap || cap as usize > MAX_ENTRIES || be32(inner, start + 8)? != 13 {
        return Err(bad);
    }
    let (mut units, mut pos) = (HashMap::new(), start + 12);
    for _ in 0..count {
        let (slot, uid, flags) = (be32(inner, pos)?, be32(inner, pos + 8)?, be32(inner, pos + 26)? & 0xFFFF);
        if slot >= cap || units.contains_key(&uid) {
            return Err(bad);
        }
        let more = |bit: u32, size: usize| if flags & bit != 0 { size } else { 0 };
        pos += 30 + more(1, 4) + more(2, 36) + more(4, 12) + 16;
        let size = be32(inner, pos)? as usize;
        if size > 4096 {
            return Err(bad);
        }
        let mut bins = HashMap::new();
        for i in 0..size {
            be32(inner, pos + 8 + 8 * i)?;
            bins.insert(be32(inner, pos + 4 + 8 * i)?, pos + 8 + 8 * i);
        }
        units.insert(uid, bins);
        pos += 4 + 8 * size;
        let extra = be32(inner, pos)? as usize;
        pos = extra.checked_mul(4).and_then(|n| n.checked_add(pos + 4)).filter(|end| *end <= inner.len()).ok_or(bad)?;
    }
    Ok(units)
}

/// The region state with each city's figures on its links, and how many links got them. Only values
/// of bins that are there change.
fn with_figures(raw: &[u8], table: &[u8], figures: &Figures, maps: &Maps) -> Result<Option<(Vec<u8>, usize)>, Why> {
    let (owners, ends) = links(table)?;
    let owners: Vec<(u32, u32)> = owners.into_iter().filter(|(_, sites)| sites.len() == 1)
        .flat_map(|(uid, sites)| sites.into_iter().map(move |site| (uid, site))).collect();
    let mut inner = Vec::new();
    let (mut unzip, mut part) = (GzDecoder::new(raw), [0_u8; 16 * 1024]);
    loop {
        let n = unzip.read(&mut part).map_err(|_| "state_data")?;
        if n == 0 {
            break;
        }
        if inner.len() + n > MAX_REGION {
            return Err("too_large");
        }
        inner.try_reserve(n).map_err(|_| "no_memory")?;
        inner.extend_from_slice(&part[..n]);
    }
    let mut found = None;
    for at in 8..inner.len().saturating_sub(3) {
        if inner[at..at + 4] != [0, 0, 0, 13] {
            continue;
        }
        let Ok(units) = unit_bins(&inner, at - 8) else { continue };
        if !owners.is_empty() && owners.iter().all(|(uid, _)| units.contains_key(uid))
            && found.replace(units).is_some()
        {
            return Err("region_units");
        }
    }
    let units = found.ok_or("region_units")?;
    let mut changed = 0;
    for (uid, site) in owners {
        let bins = &units[&uid];
        let neighbour = ends.get(&uid).filter(|ends| ends.len() == 1).and_then(|ends| ends.iter().next());
        // Later ones win: the city's maps, its stops, what it lends to this neighbour, its figures.
        let sources = [maps.get(&(site, None)), maps.get(&(site, Some(site))),
                       neighbour.and_then(|to| maps.get(&(site, Some(*to))))];
        let own = figures.get(&site);
        let any = own.is_some() || sources[0].is_some() || sources[1..].iter().flatten().any(|bins| !bins.is_empty());
        if !any || FIGURE_BINS.iter().any(|bin| !bins.contains_key(bin)) {
            continue;
        }
        let shown = sources.into_iter().flatten().flatten().map(|(bin, value)| (*bin, *value));
        let own = own.into_iter().flat_map(|three| FIGURE_BINS.into_iter().zip(*three))
            .filter_map(|(bin, value)| value.map(|value| (bin, value)));
        for (bin, value) in shown.chain(own) {
            if let Some(at) = bins.get(&bin) {
                inner[*at..at + 4].copy_from_slice(&value.to_be_bytes());
            }
        }
        changed += 1;
    }
    if changed == 0 {
        return Ok(None);
    }
    let mut packer = GzEncoder::new(room(raw.len() * 2)?, flate2::Compression::default());
    packer.write_all(&inner).map_err(|_| "no_memory")?;
    Ok(Some((packer.finish().map_err(|_| "no_memory")?, changed)))
}

// ------------------------------------------------------------------- maps that are not of the game

/// The first states of a map that a mod brings, one file per site: `maps/<key>/<site>.egb`, 0 is the region.
#[derive(Debug)]
struct ExtraMap {
    key: String,
    sites: BTreeMap<u32, PathBuf>,
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    meta.file_attributes() & 0x400 != 0
}

fn map_file(path: &Path) -> Result<Vec<u8>, Why> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| "map_file_unreadable")?;
    if !meta.is_file() || is_link(&meta) {
        return Err("map_file_kind");
    }
    if meta.len() == 0 || meta.len() > MAX_MAP_FILE {
        return Err("map_file_size");
    }
    let mut file = File::open(path).map_err(|_| "map_file_unreadable")?;
    let raw = read_at(&mut file, 0, meta.len() as usize)?;
    check_state(&raw)?;
    Ok(raw)
}

impl ExtraMap {
    /// The whole map or nothing: with one wrong file a player would find out only after claiming that city.
    fn read(folder: &Path, key: String) -> Result<ExtraMap, Why> {
        let meta = std::fs::symlink_metadata(folder).map_err(|_| "map_unreadable")?;
        if !meta.is_dir() || is_link(&meta) {
            return Err("map_kind");
        }
        let mut sites = BTreeMap::new();
        for entry in std::fs::read_dir(folder).map_err(|_| "map_unreadable")? {
            let path = entry.map_err(|_| "map_unreadable")?.path();
            let name = path.file_name().and_then(|n| n.to_str()).ok_or("map_file_name")?;
            let site = name.strip_suffix(".egb").and_then(|n| number(n, 9, true)).ok_or("map_file_name")? as u32;
            if sites.len() == MAX_MAP_SITES {
                return Err("map_too_many_files");
            }
            map_file(&path)?;
            sites.insert(site, path);
        }
        if !sites.contains_key(&REGION_SITE) {
            return Err("map_without_region");
        }
        if sites.len() < 2 {
            return Err("map_without_city");
        }
        Ok(ExtraMap { key, sites })
    }

    /// All good maps in `folder`. The game's own go first; what is wrong gets a line in the log.
    fn all(folder: &Path, game: &Loaded) -> Vec<ExtraMap> {
        let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
        let mut names: Vec<_> = entries.filter_map(|e| e.ok().map(|e| e.file_name())).take(MAX_MAPS + 1).collect();
        names.sort();
        if names.len() > MAX_MAPS {
            log::event("extra_maps_off", "too_many");
            return Vec::new();
        }
        let mut found = Vec::new();
        for name in names {
            let Some(key) = name.to_str().filter(|n| is_template(n)).map(str::to_string) else {
                log::event("extra_map_refused", "map_name");
                continue;
            };
            let own = game.templates.iter().any(|t| t.key == key || t.name == key);
            match if own { Err("map_of_the_game") } else { ExtraMap::read(&folder.join(&key), key.clone()) } {
                Ok(map) => {
                    log::event("extra_map", format_args!("map={key} cities={}", map.sites.len() - 1));
                    found.push(map);
                }
                Err(why) => log::event("extra_map_refused", format_args!("map={key} {why}")),
            }
        }
        found
    }
}

// ------------------------------------------------------------------- the reader

#[derive(Default)]
struct Loaded {
    templates: Vec<Template>,
    skipped: usize,
    stamp: Option<(u64, SystemTime)>,
}

impl Loaded {
    fn read(file: &mut File) -> Result<Loaded, Why> {
        let stamp = stamp(file)?;
        let index = Index::read(file, stamp.0)?;
        let mut skipped = 0;
        let mut first = None;
        let mut keep = |result: Result<_, Why>| result.map_err(|why| {
            skipped += 1;
            first.get_or_insert(why);
        }).ok();
        let bindings = index.find(|key| key.0 == TYPE_BINDING && key.1 == GROUP_BINDING)?;
        let bindings: Vec<Binding> = bindings.into_iter()
            .filter_map(|(_, entry)| keep(resource(file, entry, MAX_SMALL).and_then(|data| Binding::read(&data)))).collect();
        let wanted: HashSet<Key> = bindings.iter()
            .flat_map(|b| b.states.iter().map(|(_, key)| *key).chain([b.meta]).chain(b.table)).collect();
        let entries: HashMap<Key, Entry> = index.find(|key| wanted.contains(key))?.into_iter().collect();
        drop(index);
        let mut templates = Vec::new();
        for binding in &bindings {
            match binding.template(file, &entries) {
                Ok(template) => templates.push(template),
                Err(why) => {
                    skipped += 1;
                    first.get_or_insert(why);
                }
            }
        }
        if templates.is_empty() {
            return Err(first.unwrap_or("no_templates"));
        }
        Ok(Loaded { templates, skipped, stamp: Some(stamp) })
    }

    /// By key, else by exact name.
    fn find(&self, wanted: &str) -> Result<&Template, Why> {
        for field in [|t: &Template| t.key.clone(), |t: &Template| t.name.clone()] {
            let hits: Vec<&Template> = self.templates.iter().filter(|t| t.active && field(t) == wanted).collect();
            match hits[..] {
                [] => {}
                [one] => return Ok(one),
                _ => break,
            }
        }
        Err("unknown_template")
    }
}

fn stamp(file: &File) -> Result<(u64, SystemTime), Why> {
    let meta = file.metadata().map_err(|_| "package_unreadable")?;
    Ok((meta.len(), meta.modified().map_err(|_| "package_unreadable")?))
}

pub struct States {
    package: PathBuf,
    capability: String,
    maps: Vec<ExtraMap>,
    loaded: Mutex<Loaded>,
    /// Boxes for which the server had a state: those are never answered from here again.
    saved: Mutex<HashSet<u64>>,
}

impl States {
    /// `None`, with a line in the log, when this game cannot be read; then no answer is replaced.
    /// `maps`: a folder with more maps, which need not be there.
    pub fn open(game: &Path, maps: &Path) -> Option<States> {
        let package = game.join("SimCityData").join("SimCityDataEP1.package");
        let read = || File::open(&package).map_err(|_| "no_template_package").and_then(|mut file| Loaded::read(&mut file));
        match read() {
            Ok(loaded) => {
                let maps = ExtraMap::all(maps, &loaded);
                let words: std::collections::BTreeSet<&str> =
                    loaded.templates.iter().flat_map(|t| [t.key.as_str(), t.name.as_str()])
                        .filter(|w| is_template(w) && loaded.find(w).is_ok())
                        .chain(maps.iter().map(|m| m.key.as_str())).collect();
                let words: Vec<&str> = words.into_iter().collect();
                let capability = format!("v1; templates={}", words.join(","));
                log::event("first_states", format_args!("templates={} skipped={}", loaded.templates.len(), loaded.skipped));
                Some(States { package, capability, maps, loaded: Mutex::new(loaded), saved: Mutex::default() })
            }
            Err(why) => {
                log::event("first_states_off", why);
                None
            }
        }
    }

    /// Tells the server which templates this PC can give the first states of.
    pub fn capability(&self) -> &str {
        &self.capability
    }

    fn state(&self, wanted: &str, site: u32, figures: &Figures, maps: &Maps) -> Result<(Vec<u8>, usize), Why> {
        let mut file = File::open(&self.package).map_err(|_| "no_template_package")?;
        let mut loaded = lock(&self.loaded);
        if loaded.stamp != Some(stamp(&file)?) {
            *loaded = Loaded::read(&mut file)?; // the game was updated meanwhile
        }
        let template = match loaded.find(wanted) {
            Ok(template) => template,
            Err(why) => {
                drop(loaded);
                let map = self.maps.iter().find(|m| m.key == wanted).ok_or(why)?;
                let raw = map_file(map.sites.get(&site).ok_or("unknown_site")?)?;
                if !(figures.is_empty() && maps.is_empty()) {
                    // As the Python: a map of a mod has no table of the links, so its region shows no figures.
                    log::event("region_figures_refused", "region_table");
                }
                return Ok((raw, 0));
            }
        };
        let raw = resource(&mut file, *template.sites.get(&site).ok_or("unknown_site")?, MAX_STATE)?;
        check_state(&raw)?;
        if site != REGION_SITE || (figures.is_empty() && maps.is_empty()) {
            return Ok((raw, 0));
        }
        let shown = template.table.ok_or("region_table").and_then(|entry| resource(&mut file, entry, MAX_SMALL))
            .and_then(|table| with_figures(&raw, &table, figures, maps))
            .and_then(|new| new.map(|(new, links)| check_state(&new).map(|()| (new, links))).transpose());
        match shown {
            Ok(new) => Ok(new.unwrap_or((raw, 0))),
            Err(why) => {
                log::event("region_figures_refused", why);
                Ok((raw, 0))
            }
        }
    }

    /// The body for the game instead of the server's `reply`, or `None` to pass that on.
    pub fn answer(&self, path: &str, reply: &Head) -> Option<Vec<u8>> {
        let box_id = box_of(path)?;
        if reply.status == 200 {
            let mut saved = lock(&self.saved);
            if saved.len() < MAX_SAVED {
                saved.insert(box_id);
            }
            return None;
        }
        if reply.status != 404 || reply.get(REFERENCE).is_none() {
            return None;
        }
        let one = |name: &str| {
            let mut all = reply.all(name);
            all.next().filter(|_| all.next().is_none()).map(str::to_string)
        };
        let made = || {
            let named = one(REFERENCE).ok_or("bad_reference")?;
            let (named_box, template, site) = reference(&named).ok_or("bad_reference")?;
            if named_box != box_id {
                return Err("wrong_box");
            }
            if lock(&self.saved).contains(&box_id) {
                return Err("had_saved_state");
            }
            let read = |name: &str| one(name).filter(|_| site == REGION_SITE);
            let shown = read(FIGURES).map(|text| figures(&text).ok_or("figures"));
            let mapped = read(MAPS).map(|text| maps(&text).ok_or("maps"));
            for why in [shown.as_ref().and_then(|r| r.as_ref().err()), mapped.as_ref().and_then(|r| r.as_ref().err())].into_iter().flatten() {
                log::event("region_figures_refused", why);
            }
            let (shown, mapped) = (shown.and_then(Result::ok).unwrap_or_default(), mapped.and_then(Result::ok).unwrap_or_default());
            let (mut body, links) = self.state(template, site, &shown, &mapped)?;
            body.try_reserve_exact(64).map_err(|_| "no_memory")?;
            body.extend(empty_changes(log::now_ms()));
            log::event("first_state", format_args!("box={box_id} site={site} bytes={} links={links}", body.len()));
            Ok(body)
        };
        made().map_err(|why| log::event("first_state_refused", format_args!("box={box_id} {why}"))).ok()
    }
}

/// The box of the two paths with which the game loads a whole state, exactly as sent.
fn box_of(path: &str) -> Option<u64> {
    let rest = ["/simcity/rest/box/", "/simcity/box/", "/box/"].iter().find_map(|start| path.strip_prefix(start))?;
    number(rest.strip_suffix("/state").unwrap_or(rest), 18, false)
}

/// Between the server and this plugin only.
pub fn is_control_header(name: &str) -> bool {
    [CAPABILITY, REFERENCE, FIGURES, MAPS].iter().any(|own| own.eq_ignore_ascii_case(name))
}
