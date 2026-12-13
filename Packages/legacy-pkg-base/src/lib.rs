#![no_std]

//! Core LegacyOS base library (`liblegacy_core.kl`) exported symbols.

use legacy_abi::{ABI_VERSION_MAJOR, ABI_VERSION_MINOR};

#[no_mangle]
pub extern "C" fn legacy_core_abi_version() -> u32 {
    ((ABI_VERSION_MAJOR as u32) << 16) | (ABI_VERSION_MINOR as u32)
}

#[no_mangle]
pub extern "C" fn legacy_core_ping() -> u64 {
    0x4C45_4741_4359_4F53 // "LEGACYOS"
}
