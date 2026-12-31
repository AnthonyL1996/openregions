//! Makes the game trust the certificate of this one start, and no other. The game's own
//! OpenSSL 0.9.8g gets it through its own functions, as `tools/retail-tls/t5trust-plugin` does;
//! where that has the addresses from: `wiki/re/retail-tls-injector-hardening-20261209.md`.
//!
//! One thread does all of it: the game's OpenSSL keeps error memory for every thread that calls it.

use crate::{game, lock, log};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const D2I_X509: u32 = 0x00B8_0390;
const ADD_CERT: u32 = 0x00B9_8160;
const CLEAR_ERROR: u32 = 0x00B8_5620;
/// The first bytes of these three in the running game.
const CODE: [(u32, [u8; 16]); 3] = [
    (D2I_X509, [0x8b, 0x44, 0x24, 0x0c, 0x8b, 0x4c, 0x24, 0x08, 0x8b, 0x54, 0x24, 0x04, 0x68, 0x88, 0xce, 0xd8]),
    (ADD_CERT, [0x53, 0x57, 0x8b, 0x7c, 0x24, 0x10, 0xbb, 0x01, 0x00, 0x00, 0x00, 0x85, 0xff, 0x75, 0x05, 0x5f]),
    (CLEAR_ERROR, [0x51, 0x55, 0x56, 0x57, 0xe8, 0x87, 0xfa, 0xff, 0xff, 0x8b, 0xc8, 0x89, 0x4c, 0x24, 0x0c, 0x8d]),
];

/// The game's list of TLS contexts: pairs of words, the second is the `SSL_CTX`.
const MANAGER: u32 = 0x00FF_A3BC;
const MAX_CONTEXTS: u32 = 64;
const CTX_STORE: u32 = 0x0C;
const STORE_OBJECTS: u32 = 0x04;
const STORE_REFERENCES: u32 = 0x3C;
/// More certificates than this in one store: not what we know, hands off.
const MAX_OBJECTS: u32 = 1024;
/// A store that still does not show our certificate is left alone after this many tries.
const MAX_ADDS: usize = 3;

type D2iX509 = unsafe extern "C" fn(*mut u32, *mut *const u8, i32) -> u32;
type AddCert = unsafe extern "C" fn(u32, u32) -> i32;
type ClearError = unsafe extern "C" fn();

fn contexts() -> Option<Vec<u32>> {
    let manager = game::word(MANAGER).filter(|m| *m != 0)?;
    let ends = || Some((game::field(manager, 0x14)?, game::field(manager, 0x18)?));
    let (begin, end) = ends()?;
    // The same twice: the game is not changing the list right now.
    if begin == 0 || ends()? != (begin, end) {
        return None;
    }
    let size = end.checked_sub(begin).filter(|s| *s > 0 && s % 8 == 0 && s / 8 <= MAX_CONTEXTS)?;
    (0..size / 8).map(|i| game::field(begin, i * 8 + 4)).collect()
}

/// Is `cert` in this store? `None`: this is not a store as we know it.
fn holds(store: u32, cert: u32) -> Option<bool> {
    if game::field(store, STORE_REFERENCES)? == 0 {
        return None;
    }
    let stack = game::field(store, STORE_OBJECTS)?;
    let count = game::word(stack).filter(|n| *n <= MAX_OBJECTS)?;
    let objects = game::field(stack, 4)?;
    for i in 0..count {
        let object = game::field(objects, i * 4)?;
        // X509_OBJECT: the kind (1: a certificate) and the pointer.
        if game::word(object)? == 1 && game::field(object, 4)? == cert {
            return Some(true);
        }
    }
    Some(false)
}

struct Adder {
    cert: u32,
    adds: Vec<u32>,
}

impl Adder {
    /// Every store of the game gets the certificate. Returns how many hold it now.
    fn pass(&mut self, der: &[u8]) -> usize {
        let Some(contexts) = contexts() else { return 0 };
        let clear = || {
            // SAFETY: the bytes of this function were compared; it only empties the error list of
            // the thread that calls it.
            unsafe { std::mem::transmute::<usize, ClearError>(CLEAR_ERROR as usize)() }
        };
        if self.cert == 0 {
            // Only now: with a list of contexts the game's OpenSSL has been started.
            let mut at = der.as_ptr();
            // SAFETY: the bytes of this function were compared; `der` lives during the call. The
            // certificate is kept for as long as the game runs.
            self.cert = unsafe {
                std::mem::transmute::<usize, D2iX509>(D2I_X509 as usize)(std::ptr::null_mut(), &mut at, der.len() as i32)
            };
            clear();
            if self.cert == 0 {
                return 0;
            }
        }
        let mut holding = 0;
        for context in contexts.into_iter().filter(|c| *c != 0) {
            let Some(store) = game::field(context, CTX_STORE).filter(|s| *s != 0) else { continue };
            match holds(store, self.cert) {
                Some(true) => holding += 1,
                Some(false) if self.adds.iter().filter(|s| **s == store).count() < MAX_ADDS => {
                    self.adds.push(store);
                    // SAFETY: the bytes of this function were compared, the store looks like one,
                    // and the certificate came from the game's own parser.
                    let added = unsafe {
                        std::mem::transmute::<usize, AddCert>(ADD_CERT as usize)(store, self.cert)
                    };
                    clear();
                    log::event("trust_added", format_args!("ok={added}"));
                    holding += usize::from(added == 1);
                }
                _ => {}
            }
        }
        holding
    }
}

#[derive(Default)]
struct State {
    /// Counts the wishes for another look, and how far they are done.
    wanted: u64,
    done: u64,
    trusted: bool,
    /// Nothing (more) will happen: another build of the game, or the end.
    over: bool,
}

#[derive(Default)]
pub struct Trust {
    state: Mutex<State>,
    changed: Condvar,
}

impl Trust {
    /// The thread's work, until `stopped`. `false`: nothing was done, this is another build of the game.
    pub fn run(&self, der: &[u8], stopped: impl Fn() -> bool) -> bool {
        let known = game::is_known_build() && CODE.iter().all(|(at, bytes)| game::has_bytes(*at, bytes));
        if known {
            self.look(der, stopped);
        } else {
            log::event("trust_off", "another build of the game");
        }
        lock(&self.state).over = true;
        self.changed.notify_all();
        known
    }

    fn look(&self, der: &[u8], stopped: impl Fn() -> bool) {
        let mut adder = Adder { cert: 0, adds: Vec::new() };
        let started = Instant::now();
        while !stopped() {
            let wanted = lock(&self.state).wanted;
            let holding = adder.pass(der);
            let mut state = lock(&self.state);
            if holding > 0 && !state.trusted {
                log::event("trust_ready", format_args!("contexts={holding}"));
            }
            state.trusted |= holding > 0;
            state.done = wanted;
            self.changed.notify_all();
            if state.wanted > wanted {
                continue;
            }
            // Often until the game has made its first contexts; later only now and then, because
            // every new connection asks for a look anyway.
            let quiet = if state.trusted { 1000 } else if started.elapsed().as_secs() < 60 { 20 } else { 250 };
            drop(self.changed.wait_timeout(state, Duration::from_millis(quiet)));
        }
    }

    /// The thread is to look at `stopped` now.
    pub fn wake(&self) {
        lock(&self.state).wanted += 1;
        self.changed.notify_all();
    }

    /// Before a handshake: look again, for a context made just now. Waits for `wait` at most.
    pub fn refresh(&self, wait: Duration) {
        let until = Instant::now() + wait;
        let mut state = lock(&self.state);
        state.wanted += 1;
        let mine = state.wanted;
        self.changed.notify_all();
        while !state.over && !(state.done >= mine && state.trusted) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            state = match self.changed.wait_timeout(state, left) {
                Ok((state, _)) => state,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }
}
