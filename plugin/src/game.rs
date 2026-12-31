//! The game's memory. Only the one known build (retail 10.3.6.0, image base 0x400000) is ever
//! touched: the header and the bytes at every address are compared first, and all reads ask
//! Windows about the page before, so a wrong guess gives `None` and never a crash.

use std::ffi::c_void;
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW, GetModuleHandleW,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const BASE: u32 = 0x0040_0000;
const SIZE_OF_IMAGE: u32 = 0x00C6_E000;
const CHECKSUM: u32 = 0x00A8_6746;

/// Is all of `[address, address + len)` committed and readable, in one region?
fn readable(address: u32, len: u32) -> bool {
    let Some(end) = address.checked_add(len) else { return false };
    if len == 0 || address < 0x1_0000 {
        return false;
    }
    // SAFETY: asks Windows about an address; the answer goes into our own structure.
    let info = unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        if VirtualQuery(address as usize as *const c_void, &mut info, size_of_val(&info)) != size_of_val(&info) {
            return false;
        }
        info
    };
    // Guard and no-access pages have other values in `Protect`.
    let good = matches!(info.Protect, PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READ
        | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY);
    info.State == MEM_COMMIT && good && u64::from(end) <= info.BaseAddress as u64 + info.RegionSize as u64
}

pub fn word(address: u32) -> Option<u32> {
    if address & 3 != 0 || !readable(address, 4) {
        return None;
    }
    // The game may give the page back since that look. A plain read would then end the game; this
    // call only fails.
    let (mut value, mut got) = (0_u32, 0_usize);
    // SAFETY: Windows copies four bytes of this process into our own variable.
    let good = unsafe {
        ReadProcessMemory(GetCurrentProcess(), address as usize as *const c_void, (&raw mut value).cast(), 4, &mut got)
    };
    (good != 0 && got == 4).then_some(value)
}

/// The word at `address + offset`.
pub fn field(address: u32, offset: u32) -> Option<u32> {
    word(address.checked_add(offset)?)
}

pub fn has_bytes(address: u32, wanted: &[u8]) -> bool {
    readable(address, wanted.len() as u32)
        && wanted.iter().enumerate().all(|(i, byte)| {
            // SAFETY: inside the range that was checked just now.
            unsafe { std::ptr::read_volatile((address as usize + i) as *const u8) == *byte }
        })
}

/// Keep this DLL in memory until the game ends: the game or Windows is about to call its code.
pub fn stay_loaded() -> bool {
    let mut module = std::ptr::null_mut();
    // SAFETY: asks about the module that holds this function.
    unsafe {
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                           stay_loaded as *const () as *const u16, &mut module) != 0
    }
}

/// Is this process the known build of the game?
pub fn is_known_build() -> bool {
    let check = || {
        // SAFETY: the main program's address; it is never unloaded.
        if unsafe { GetModuleHandleW(std::ptr::null()) } as usize != BASE as usize {
            return None;
        }
        let header = BASE + word(BASE + 0x3C).filter(|at| *at <= 0x1000)?;
        Some(word(header)? == 0x4550 && field(header, 0x18)? & 0xFFFF == 0x10B
            && field(header, 0x50)? == SIZE_OF_IMAGE && field(header, 0x58)? == CHECKSUM)
    };
    check() == Some(true)
}
