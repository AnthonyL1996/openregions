//! The live connection after its upgrade: bytes both ways on one thread, without looking inside.

use crate::net::{Conn, Pieces, Step, poll};
use std::time::{Duration, Instant};
use windows_sys::Win32::Networking::WinSock::{POLLRDNORM, POLLWRNORM};

/// Stop reading from one side while this much still waits for the other. Only then does a side that
/// takes nothing count as stuck: a busy game may leave its connection alone for a while.
const FULL: usize = 4 * 1024 * 1024;
const STALL: Duration = Duration::from_secs(30);
const DRAIN: Duration = Duration::from_secs(5);
const LONGEST: Duration = Duration::from_secs(3600);

struct Side<'a> {
    conn: &'a mut Conn,
    /// Waiting to be written to this side.
    out: Pieces,
    /// Since when `out` is full and nothing of it could be written.
    stuck: Option<Instant>,
    ended: bool,
    events: i16,
}

impl Side<'_> {
    fn write(&mut self) -> Result<bool, &'static str> {
        let mut moved = false;
        while !self.out.is_empty() {
            match self.conn.try_write(self.out.front()) {
                Step::Moved(n) => {
                    self.out.advance(n);
                    moved = true;
                }
                Step::WantRead => {
                    self.events |= POLLRDNORM;
                    break;
                }
                Step::WantWrite => {
                    self.events |= POLLWRNORM;
                    break;
                }
                Step::Closed => return Err("write"),
            }
        }
        if self.out.len() < FULL {
            self.stuck = None;
        } else if moved || self.stuck.is_none() {
            self.stuck = Some(Instant::now());
        } else if self.stuck.is_some_and(|since| since.elapsed() > STALL) {
            return Err("stalled");
        }
        Ok(moved)
    }

    fn read(&mut self, into: &mut Pieces, part: &mut [u8]) -> Result<bool, &'static str> {
        let mut moved = false;
        while !self.ended && into.len() < FULL {
            match self.conn.try_read(part) {
                Step::Moved(n) => {
                    if !into.push(&part[..n]) {
                        return Err("no_memory");
                    }
                    moved = true;
                }
                Step::WantRead => {
                    self.events |= POLLRDNORM;
                    break;
                }
                Step::WantWrite => {
                    self.events |= POLLWRNORM;
                    break;
                }
                Step::Closed => self.ended = true,
            }
        }
        Ok(moved)
    }
}

/// Runs until one side ends and the rest is delivered. Returns (to server, to game, why).
/// `over`: this connection belongs to a login that is not used any more.
pub fn run(game: &mut Conn, server: &mut Conn, to_server: Vec<u8>, to_game: Vec<u8>, over: impl Fn() -> bool) -> (u64, u64, &'static str) {
    game.never_wait();
    server.never_wait();
    let mut sent = (to_server.len() as u64, to_game.len() as u64);
    let side = |conn, first: Vec<u8>| {
        let mut out = Pieces::default();
        out.push(&first);
        Side { conn, out, stuck: None, ended: false, events: 0 }
    };
    let (mut game, mut server) = (side(game, to_game), side(server, to_server));
    let mut part = vec![0_u8; 32 * 1024];
    let started = Instant::now();
    let mut ending: Option<Instant> = None;
    let why = loop {
        game.events = 0;
        server.events = 0;
        let before = (server.out.len(), game.out.len());
        let (up, down) = (game.read(&mut server.out, &mut part), server.read(&mut game.out, &mut part));
        let mut moved = match (up, down) {
            (Ok(up), Ok(down)) => up | down,
            (Err(why), _) | (_, Err(why)) => break why,
        };
        sent.0 += (server.out.len() - before.0) as u64;
        sent.1 += (game.out.len() - before.1) as u64;
        // A side that is gone cannot take what is left for it; the other one still can.
        for side in [&mut game, &mut server] {
            match side.write() {
                Ok(some) => moved |= some,
                Err("stalled") => return (sent.0, sent.1, "stalled"),
                Err(_) => {
                    side.ended = true;
                    side.out = Pieces::default();
                }
            }
        }
        if game.ended || server.ended {
            let since = *ending.get_or_insert_with(Instant::now);
            let done = (game.ended || game.out.is_empty()) && (server.ended || server.out.is_empty());
            if done || since.elapsed() > DRAIN {
                break if game.ended { "game_closed" } else { "server_closed" };
            }
        }
        if game.conn.stopped() {
            break "stopping";
        }
        if over() {
            break "other_login";
        }
        if started.elapsed() > LONGEST {
            break "one_hour";
        }
        if !moved {
            // A side with nothing to wait for is left out: a closed socket is always "ready".
            let wanted: Vec<(usize, i16)> = [&game, &server]
                .iter()
                .filter(|s| s.events != 0)
                .map(|s| (s.conn.raw(), s.events))
                .collect();
            if wanted.is_empty() {
                std::thread::sleep(Duration::from_millis(20));
            } else {
                poll(&wanted, Duration::from_millis(100));
            }
        }
    };
    game.conn.close();
    server.conn.close();
    (sent.0, sent.1, why)
}
