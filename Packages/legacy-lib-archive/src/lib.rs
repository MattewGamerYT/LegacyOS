#![no_std]

//! LegacyOS Archive & Integrity Codec Library (`liblegacy_archive.kl`).
//! Provides IEEE 802.3 CRC-32 and POSIX `ustar` tar header checksum verification.

pub const ARCHIVE_ABI_VERSION: u32 = 0x0001_0000;

pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

pub fn ustar_header_checksum(hdr: &[u8; 512]) -> u32 {
    let mut sum = 0u32;
    for (idx, &b) in hdr.iter().enumerate() {
        if (148..156).contains(&idx) {
            sum += b' ' as u32;
        } else {
            sum += b as u32;
        }
    }
    sum
}

#[no_mangle]
pub extern "C" fn archive_abi_version() -> u32 {
    ARCHIVE_ABI_VERSION
}
