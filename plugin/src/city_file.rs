//! Is this file one whole city? As `snapshot_validate.py` and `city_saver.count_units`, but read as
//! a stream: unpacked a city can have many MB, and the game around us needs its memory.

use flate2::bufread::GzDecoder;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

/// The limits of a server with 8 km cities (`MAX_CITYBOX_STATE_BYTES` in `sc-store`): unpacked, and as
/// sent. An empty 8 km city has 35 MB unpacked. An older server takes 32 MB and answers a bigger city
/// with a 400, which looks like damage: raise the server first.
pub const MAX_RAW: u64 = 100 << 20;
pub const MAX_FILE: u64 = 100 << 20;
const VERSION: u32 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct City {
    pub ticks: u32,
    /// Unpacked size, and how many units (buildings, vehicles and so on) are in it.
    pub raw: u64,
    pub units: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Fault {
    /// Windows does not let us read it now, which says nothing about the file.
    Unread,
    TooLarge,
    Bad,
}

/// Counts what comes out, and stops at the limit.
struct Limited<R> {
    from: R,
    count: u64,
    limit: u64,
    over: bool,
}

impl<R: Read> Read for Limited<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.from.read(out)?;
        self.count += n as u64;
        if self.count > self.limit {
            self.over = true;
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(n)
    }
}

fn word(from: &mut impl Read) -> io::Result<u32> {
    let mut four = [0; 4];
    from.read_exact(&mut four)?;
    Ok(u32::from_be_bytes(four))
}

fn skip(from: &mut impl Read, size: u64) -> io::Result<()> {
    let got = io::copy(&mut from.take(size), &mut io::sink())?;
    if got == size { Ok(()) } else { Err(io::ErrorKind::UnexpectedEof.into()) }
}

/// The clock and the number of units; the header, the maps and the head of the unit table.
fn walk(from: &mut impl Read) -> io::Result<(u32, u32)> {
    let check = |good: bool| if good { Ok(()) } else { Err(io::Error::from(io::ErrorKind::InvalidData)) };
    check(word(from)? == VERSION)?;
    skip(from, 8)?;
    let addons = word(from)?;
    check(addons <= 4096)?;
    skip(from, 8 * u64::from(addons) + 4)?; // add-ons, environment
    let skills = word(from)?;
    check(skills <= 16384)?;
    skip(from, 8 * u64::from(skills))?;
    let ticks = word(from)?;
    check(ticks != 0)?;
    word(from)?; // next uid
    let (maps, version) = (word(from)?, word(from)?);
    check(maps <= 4096 && (version == 3 || version == 4))?;
    for _ in 0..maps {
        word(from)?; // map id
        let cells = u64::from(word(from)?);
        skip(from, 4 * cells + if version == 4 { 8 } else { 4 })?; // cells, their sum
    }
    let (count, capacity, version) = (word(from)?, word(from)?, word(from)?);
    check(count <= capacity && version == 13)?;
    Ok((ticks, count))
}

/// One gzip member and nothing after it; its own checksum covers every byte.
pub fn check(from: impl BufRead, limit: u64) -> Result<City, Fault> {
    let mut raw = Limited { from: GzDecoder::new(from), count: 0, limit, over: false };
    let result = walk(&mut raw).and_then(|found| io::copy(&mut raw, &mut io::sink()).map(|_| found));
    // An error of Windows says nothing about the file, which a bad one would be deleted for.
    let fault = |e: io::Error| if e.raw_os_error().is_some() { Fault::Unread } else { Fault::Bad };
    let (ticks, units) = result.map_err(|e| if raw.over { Fault::TooLarge } else { fault(e) })?;
    let count = raw.count;
    let end = raw.from.into_inner().fill_buf().map(<[u8]>::is_empty).map_err(fault)?;
    if count < 64 || !end {
        return Err(Fault::Bad);
    }
    Ok(City { ticks, raw: count, units })
}

pub fn check_file(path: &Path, max_file: u64, max_raw: u64) -> Result<City, Fault> {
    let file = File::open(path).map_err(|_| Fault::Unread)?;
    let size = file.metadata().map_err(|_| Fault::Unread)?.len();
    if size > max_file {
        return Err(Fault::TooLarge);
    }
    check(BufReader::with_capacity(64 * 1024, file), max_raw)
}

/// SHA-256 of a file as text.
pub fn sha_of(path: &Path) -> io::Result<String> {
    let (mut hash, mut file, mut part) = (openssl::sha::Sha256::new(), File::open(path)?, vec![0_u8; 64 * 1024]);
    loop {
        match file.read(&mut part)? {
            0 => return Ok(hex(&hash.finish())),
            n => hash.update(&part[..n]),
        }
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Exactly the text of a SHA-256.
pub fn is_sha(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn city(units: u32, more: usize) -> Vec<u8> {
        let mut raw = Vec::new();
        for value in [20, 1, 1, 0, 0, 0, 1234, 1, 1, 4, 0x0100, 1, 7, 0, 7, units, units, 13] {
            raw.extend(u32::to_be_bytes(value));
        }
        raw.resize(raw.len() + more, 7);
        raw
    }

    fn pack(raw: &[u8]) -> Vec<u8> {
        let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        out.write_all(raw).unwrap();
        out.finish().unwrap()
    }

    /// A disk that stops halfway.
    struct Broken<'a>(&'a [u8]);

    impl Read for Broken<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() { Err(io::Error::from_raw_os_error(23)) } else { self.0.read(out) }
        }
    }

    #[test]
    fn a_read_error_does_not_make_a_city_bad() {
        let good = pack(&city(3, 500));
        for cut in 0..=good.len() {
            assert_eq!(check(BufReader::with_capacity(16, Broken(&good[..cut])), MAX_RAW), Err(Fault::Unread), "{cut}");
        }
    }

    /// An 8 km city, one at the limit and one just over it. Packed part by part: the test runs in 32 bits.
    #[test]
    fn large_cities_up_to_the_limit() {
        let packed = |size: u64| {
            let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            let (head, part) = (city(3, 0), vec![7_u8; 1 << 20]);
            out.write_all(&head).unwrap();
            let mut left = size - head.len() as u64;
            while left > 0 {
                let n = left.min(part.len() as u64);
                out.write_all(&part[..n as usize]).unwrap();
                left -= n;
            }
            out.finish().unwrap()
        };
        for size in [35 << 20, MAX_RAW - 1, MAX_RAW] {
            assert_eq!(check(&packed(size)[..], MAX_RAW), Ok(City { ticks: 1234, raw: size, units: 3 }), "{size}");
        }
        assert_eq!(check(&packed(MAX_RAW + 1)[..], MAX_RAW), Err(Fault::TooLarge));
    }

    #[test]
    fn whole_cities_only() {
        let good = pack(&city(3, 500));
        assert_eq!(check(&good[..], MAX_RAW), Ok(City { ticks: 1234, raw: 572, units: 3 }));
        assert_eq!(check(&good[..], 571), Err(Fault::TooLarge));
        for cut in 0..good.len() {
            assert_eq!(check(&good[..cut], MAX_RAW), Err(Fault::Bad), "{cut}");
        }
        assert_eq!(check(&[&good[..], b"x"].concat()[..], MAX_RAW), Err(Fault::Bad));
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 0x55;
            let _ = check(&bad[..], MAX_RAW); // no panic; the head of a gzip file has free bytes
        }
        let raw = city(3, 500);
        for at in 0..72 {
            for value in [0, 1, 0x7F, 0xFF] {
                let mut bad = raw.clone();
                bad[at] = value;
                let _ = check(&pack(&bad)[..], MAX_RAW);
            }
        }
        for (at, value) in [(3, 17), (27, 0), (71, 12), (60, 9)] {
            let mut bad = raw.clone();
            bad[at] = value;
            if at == 27 {
                bad[26] = 0;
            }
            assert_eq!(check(&pack(&bad)[..], MAX_RAW), Err(Fault::Bad), "{at}");
        }
    }
}
