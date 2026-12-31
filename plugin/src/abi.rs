//! Simoder ABI v2 wire types (`Simoder-SDK/Native/abi_v1.h` and `native.h`), as in
//! `tools/retail-tls/t5trust-plugin`. That crate exports the same symbol names, so the types are
//! repeated here instead of linking to it.

pub const HOST_VERSION: u32 = 2;
pub const BASE_CONTRACT_VERSION: u32 = 1;

/// The normative contract bundle this plugin was written against.
pub const CONTRACT_SHA256: [u8; 32] = [
    0x00, 0xc9, 0x8e, 0x36, 0xf6, 0x69, 0xc6, 0xc4, 0xf1, 0x6f, 0x7f, 0xfd, 0x90, 0x73, 0x13, 0x0a,
    0xe9, 0x79, 0x85, 0x43, 0xb3, 0xd0, 0x75, 0x9d, 0x7c, 0x19, 0x37, 0xf4, 0x43, 0xe6, 0xe2, 0x36,
];

/// The `SdResult` codes this plugin uses.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdResult {
    Ok = 0,
    Invalid = 1,
    Version = 2,
    Stale = 3,
    Busy = 6,
    Conflict = 7,
    RestartRequired = 10,
    OperationFailed = 14,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SdHandle {
    pub slot: u32,
    pub generation: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SdHeader {
    pub size: u32,
    pub version: u32,
}

/// Only the header, the owner and the last facet (Simoder's semantic table, `page.rs`) are read.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SdHostApiV2 {
    pub header: SdHeader,
    pub owner: SdHandle,
    pub facets: [usize; 4],
}

impl SdHostApiV2 {
    pub const fn new(owner: SdHandle) -> Self {
        Self {
            header: SdHeader { size: size_of::<Self>() as u32, version: HOST_VERSION },
            owner,
            facets: [0; 4],
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SdModuleDescriptorV2 {
    pub header: SdHeader,
    pub host_version: u32,
    pub base_contract_version: u32,
    pub reserved: [u32; 2],
    pub contract_sha256: [u8; 32],
}

impl SdModuleDescriptorV2 {
    pub const fn for_query() -> Self {
        Self {
            header: SdHeader { size: size_of::<Self>() as u32, version: HOST_VERSION },
            host_version: 0,
            base_contract_version: 0,
            reserved: [0; 2],
            contract_sha256: [0; 32],
        }
    }
}

#[cfg(target_arch = "x86")]
const _: () = {
    assert!(size_of::<SdHostApiV2>() == 32);
    assert!(size_of::<SdModuleDescriptorV2>() == 56);
};
