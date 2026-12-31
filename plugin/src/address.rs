//! Points the game to the plugin's server list, in memory only. The game takes the address from its
//! own settings package and gives it to one function that asks for the list. Only the target of that
//! one call changes: it goes to `ours`, which puts in our address and goes on to the same function.

use crate::{game, log};
use std::arch::{asm, naked_asm};
use std::ffi::{CString, c_void};
use std::sync::atomic::{AtomicU32, Ordering};
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// `call 0x5B5560`; its arguments are (result of 0x405C40, address text, id, id, 0).
const CALL: u32 = 0x0067_BEB6;
const ASK: u32 = 0x005B_5560;
/// What must be there: the read of the setting, everything from the text to the call and after it,
/// and the start of the function that is called.
const CODE: [(u32, &[u8]); 3] = [
    (0x0067_BE61, &[0x8d, 0x54, 0x24, 0x08, 0x52, 0x68, 0xe4, 0x1c, 0x37, 0x0f, 0x51, 0xe8, 0x7f, 0x66, 0xdb, 0xff,
                    0x83, 0xc4, 0x0c, 0x84, 0xc0, 0x75, 0x2f]),
    (0x0067_BEA7, &[0x8b, 0x44, 0x24, 0x08, 0x6a, 0x00, 0x57, 0x56, 0x50, 0xe8, 0x8b, 0x9d, 0xd8, 0xff, 0x50, 0xe8,
                    0xa5, 0x96, 0xf3, 0xff, 0x8b, 0x4c, 0x24, 0x24, 0x8b, 0x44, 0x24, 0x1c, 0x2b, 0xc8]),
    (ASK, &[0x83, 0xec, 0x20, 0x56, 0x68, 0xe9, 0x00, 0x00, 0x00, 0x68, 0x68, 0x84, 0xcf, 0x00, 0x6a, 0x00]),
];

/// Our address as C text, never freed: the game may be reading it. 0: use the game's own.
static ADDRESS: AtomicU32 = AtomicU32::new(0);

/// In the place of the function at `ASK`: swaps the second argument and goes there. EAX, ECX, EDX
/// and the flags are free here by the calling convention.
#[unsafe(naked)]
unsafe extern "C" fn ours() {
    naked_asm!(
        "mov eax, dword ptr [{address}]",
        "test eax, eax",
        "jz 2f",
        "mov dword ptr [esp + 8], eax",
        "2:",
        "mov eax, {ask}",
        "jmp eax",
        address = sym ADDRESS,
        ask = const ASK,
    )
}

/// Replace eight bytes at once, if they are what they should be. The processor does this as one
/// step also across the odd address, so the game sees the old call or the new one, nothing between.
///
/// # Safety
/// The eight bytes are writable.
unsafe fn swap(at: u32, old: u64, new: u64) -> bool {
    let place = [at, new as u32];
    let result: u32;
    // SAFETY: `cmpxchg8b` compares EDX:EAX with the memory and stores ECX:EBX there. EBX belongs
    // to the compiler, so it is kept on the stack.
    unsafe {
        asm!(
            "push ebx",
            "mov ebx, dword ptr [edi + 4]",
            "mov edi, dword ptr [edi]",
            "lock cmpxchg8b qword ptr [edi]",
            "setz al",
            "movzx eax, al",
            "pop ebx",
            inout("edi") place.as_ptr() => _,
            in("ecx") (new >> 32) as u32,
            inout("eax") old as u32 => result,
            inout("edx") (old >> 32) as u32 => _,
        );
    }
    result != 0
}

/// Send the game to `http://127.0.0.1:port`. `false`: nothing changed, as with another build of the game.
pub fn point_to(port: u16) -> bool {
    let off = |why: &str| {
        log::event("address_off", why);
        false
    };
    if !game::is_known_build() {
        return off("another build of the game");
    }
    // The game's call goes to our code from now on, so that must never go away.
    if !game::stay_loaded() {
        return off("this module cannot be kept");
    }
    let Ok(text) = CString::new(format!("http://127.0.0.1:{port}")) else { return false };
    let text = text.into_raw() as usize as u32;
    let target = (ours as unsafe extern "C" fn() as usize as u32).wrapping_sub(CALL + 5);
    // A generation before this one may have put the call in place already.
    if game::has_bytes(CALL + 1, &target.to_le_bytes()) {
        ADDRESS.store(text, Ordering::Release);
        log::event("address_set", format_args!("list={port} again"));
        return true;
    }
    if !CODE.iter().all(|(at, bytes)| game::has_bytes(*at, bytes)) {
        return off("other code at the place of the call");
    }
    let old = CODE[1].1[14..22].try_into().map(u64::from_le_bytes).unwrap_or_default(); // from 0x67BEB5
    let mut bytes = old.to_le_bytes();
    bytes[2..6].copy_from_slice(&target.to_le_bytes());
    ADDRESS.store(text, Ordering::Release);
    let page = (CALL - 1) as usize as *const c_void;
    let mut before = 0;
    // SAFETY: the page is the game's own code, compared just now; its protection is put back.
    let done = unsafe {
        if VirtualProtect(page, 8, PAGE_EXECUTE_READWRITE, &mut before) == 0 {
            false
        } else {
            let done = swap(CALL - 1, old, u64::from_le_bytes(bytes));
            VirtualProtect(page, 8, before, &mut before);
            FlushInstructionCache(GetCurrentProcess(), page, 8);
            done
        }
    };
    log::event(if done { "address_set" } else { "address_failed" }, format_args!("list={port}"));
    done
}

/// The game's own address again. The call stays as it is: a thread may be inside `ours`.
pub fn restore() {
    ADDRESS.store(0, Ordering::Release);
}
