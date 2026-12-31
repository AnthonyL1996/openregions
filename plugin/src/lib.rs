//! `openregions.plugin`: a Simoder plugin that does inside the game what the player's
//! `OpenRegions.exe` does beside it. This proof serves the server list, accepts the game's
//! TLS 1.0, passes game requests and the live WebSocket on to the server, and adds the login.
//! `README.md` has the design, the limits and the next steps.
//!
//! Rules for this code: nothing happens in `DllMain`; the exports only change a state and start or
//! stop a thread, because Simoder calls them under a lock; a panic never leaves an export or a
//! thread; tokens, queries and bodies are never logged.

#[cfg(all(not(test), not(debug_assertions), not(all(target_arch = "x86", windows))))]
compile_error!("Simoder plugins are 32-bit: build for i686-pc-windows-msvc");

pub mod abi;
pub mod about;
pub mod address;
pub mod bins;
pub mod city_api;
pub mod city_file;
pub mod config;
pub mod copies;
pub mod disk;
pub mod door;
pub mod game;
pub mod game_save;
pub mod http;
pub mod list;
pub mod log;
pub mod login;
pub mod mods;
pub mod names;
pub mod net;
pub mod packs;
pub mod page;
pub mod notes;
pub mod peer;
pub mod relay;
pub mod saver;
pub mod service;
pub mod sign_in;
pub mod start_window;
pub mod states;
pub mod store;
pub mod tls;
pub mod trust;
pub mod upstream;

use abi::{SdHandle, SdHostApiV2, SdModuleDescriptorV2, SdResult};
use page::Host;
use service::Service;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// The id in `mod.toml`: Simoder and the report of the mods know the plugin by it.
pub const MODULE_ID: &str = "openregions.plugin";

/// Generations this process may stage (the host has the same budget).
const MAX_GENERATIONS: usize = 128;
/// How long `DrainV2` waits for the threads before it answers "busy". Simoder may hold a lock
/// meanwhile. All waits here end in 0.1 to 0.2 seconds, except a login renewal, a new connection
/// to the server and a name lookup.
const DRAIN_WAIT: Duration = Duration::from_millis(500);

/// Take a lock also after a panic in another thread: the data here stays usable.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Prepared,
    Active,
    Stopping,
    Drained,
}

struct Generation {
    owner: SdHandle,
    state: State,
    /// The way into the game's page, or why there is none.
    page: Result<Host, &'static str>,
    service: Option<Service>,
}

static GENERATIONS: Mutex<Vec<Generation>> = Mutex::new(Vec::new());

fn guarded(call: impl FnOnce() -> SdResult) -> SdResult {
    catch_unwind(AssertUnwindSafe(call)).unwrap_or(SdResult::OperationFailed)
}

fn prepare(host: &SdHostApiV2) -> SdResult {
    if host.header.version != abi::HOST_VERSION
        || host.header.size as usize != size_of::<SdHostApiV2>()
        || host.owner.generation == 0
    {
        return SdResult::Invalid;
    }
    let mut all = lock(&GENERATIONS);
    if all.len() >= MAX_GENERATIONS {
        return SdResult::RestartRequired;
    }
    if all.iter().any(|g| g.owner == host.owner || g.state != State::Drained) {
        return SdResult::Conflict;
    }
    log::mark_loaded();
    // SAFETY: Simoder's own table, which it never takes away while the game runs.
    let page = unsafe { Host::from_table(host.facets[3]) };
    all.push(Generation { owner: host.owner, state: State::Prepared, page, service: None });
    SdResult::Ok
}

fn admit(owner: SdHandle) -> SdResult {
    let mut all = lock(&GENERATIONS);
    let Some(generation) = all.iter_mut().find(|g| g.owner == owner) else {
        return SdResult::Stale;
    };
    if generation.state != State::Prepared {
        return SdResult::Invalid;
    }
    // Everything else, also reading the settings, happens on the service's own thread.
    match Service::start(generation.page) {
        Some(service) => generation.service = Some(service),
        None => return SdResult::OperationFailed,
    }
    generation.state = State::Active;
    SdResult::Ok
}

fn quiesce(owner: SdHandle) -> SdResult {
    let mut all = lock(&GENERATIONS);
    let Some(generation) = all.iter_mut().find(|g| g.owner == owner) else {
        return SdResult::Stale;
    };
    if generation.state != State::Drained {
        generation.state = State::Stopping;
        if let Some(service) = &generation.service {
            service.stop();
        }
    }
    SdResult::Ok
}

fn drain(owner: SdHandle) -> SdResult {
    let service = {
        let mut all = lock(&GENERATIONS);
        let Some(generation) = all.iter_mut().find(|g| g.owner == owner) else {
            return SdResult::Stale;
        };
        match generation.state {
            State::Drained => return SdResult::Ok,
            State::Prepared | State::Active => generation.state = State::Stopping,
            State::Stopping => {}
        }
        generation.service.take()
    };
    let left = service.and_then(|service| service.join(DRAIN_WAIT));
    let mut all = lock(&GENERATIONS);
    if let Some(generation) = all.iter_mut().find(|g| g.owner == owner) {
        if left.is_some() {
            generation.service = left;
            return SdResult::Busy;
        }
        generation.state = State::Drained;
    }
    SdResult::Ok
}

/// # Safety
/// `descriptor` is null or a caller-owned descriptor with a filled header.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SimoderModule_QueryV2(
    host_version: u32,
    descriptor: *mut SdModuleDescriptorV2,
) -> SdResult {
    guarded(|| {
        if descriptor.is_null() {
            return SdResult::Invalid;
        }
        // SAFETY: not null, and the host owns it for the length of this call.
        let out = unsafe { &mut *descriptor };
        if host_version != abi::HOST_VERSION
            || out.header.size as usize != size_of::<SdModuleDescriptorV2>()
            || out.header.version != abi::HOST_VERSION
        {
            return SdResult::Version;
        }
        out.host_version = abi::HOST_VERSION;
        out.base_contract_version = abi::BASE_CONTRACT_VERSION;
        out.reserved = [0; 2];
        out.contract_sha256 = abi::CONTRACT_SHA256;
        SdResult::Ok
    })
}

/// # Safety
/// `host` is null or the host's table, valid during this call. Only the function for the game's page is kept.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn SimoderModule_PrepareV2(host: *const SdHostApiV2) -> SdResult {
    guarded(|| {
        if host.is_null() {
            return SdResult::Invalid;
        }
        // SAFETY: not null, and valid during this call.
        prepare(unsafe { &*host })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn SimoderModule_AdmitV2(owner: SdHandle) -> SdResult {
    guarded(|| admit(owner))
}

#[unsafe(no_mangle)]
pub extern "C" fn SimoderModule_QuiesceV2(owner: SdHandle) -> SdResult {
    guarded(|| quiesce(owner))
}

#[unsafe(no_mangle)]
pub extern "C" fn SimoderModule_DrainV2(owner: SdHandle) -> SdResult {
    guarded(|| drain(owner))
}
