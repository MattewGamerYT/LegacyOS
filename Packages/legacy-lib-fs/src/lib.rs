#![no_std]

//! LegacyOS Storage Partition & Filesystem Library (`liblegacy_fs.kl`).
//! Implements GPT (`EFI PART`) header validation, partition entry parsing,
//! and FAT32 BPB geometry calculation for AHCI SATA & NVMe block devices.

pub const GPT_SIGNATURE: [u8; 8] = *b"EFI PART";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GptHeaderSummary {
    pub revision: u32,
    pub my_lba: u64,
    pub first_usable_lba: u64,
    pub last_usable_lba: u64,
    pub partition_entry_lba: u64,
    pub num_partition_entries: u32,
    pub partition_entry_size: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fat32VolumeInfo {
    pub bytes_per_sector: u16,
    pub sectors_per_cluster: u8,
    pub reserved_sectors: u16,
    pub num_fats: u8,
    pub sectors_per_fat: u32,
    pub root_cluster: u32,
    pub first_data_sector: u32,
}

/// Parses a 512-byte GPT LBA-1 sector buffer.
pub fn parse_gpt_header(sector_lba1: &[u8]) -> Option<GptHeaderSummary> {
    if sector_lba1.len() < 92 || &sector_lba1[0..8] != &GPT_SIGNATURE {
        return None;
    }
    let u32_le = |off: usize| {
        u32::from_le_bytes([
            sector_lba1[off],
            sector_lba1[off + 1],
            sector_lba1[off + 2],
            sector_lba1[off + 3],
        ])
    };
    let u64_le = |off: usize| {
        u64::from_le_bytes([
            sector_lba1[off],
            sector_lba1[off + 1],
            sector_lba1[off + 2],
            sector_lba1[off + 3],
            sector_lba1[off + 4],
            sector_lba1[off + 5],
            sector_lba1[off + 6],
            sector_lba1[off + 7],
        ])
    };

    Some(GptHeaderSummary {
        revision: u32_le(8),
        my_lba: u64_le(24),
        first_usable_lba: u64_le(40),
        last_usable_lba: u64_le(48),
        partition_entry_lba: u64_le(72),
        num_partition_entries: u32_le(80),
        partition_entry_size: u32_le(84),
    })
}

/// Parses a FAT32 BIOS Parameter Block (sector 0 of an EFI System Partition).
pub fn parse_fat32_bpb(bpb: &[u8]) -> Option<Fat32VolumeInfo> {
    if bpb.len() < 512 || bpb[510] != 0x55 || bpb[511] != 0xAA {
        return None;
    }
    let bytes_per_sector = u16::from_le_bytes([bpb[11], bpb[12]]);
    let sectors_per_cluster = bpb[13];
    let reserved_sectors = u16::from_le_bytes([bpb[14], bpb[15]]);
    let num_fats = bpb[16];
    let sectors_per_fat = u32::from_le_bytes([bpb[36], bpb[37], bpb[38], bpb[39]]);
    let root_cluster = u32::from_le_bytes([bpb[44], bpb[45], bpb[46], bpb[47]]);
    if bytes_per_sector == 0 || sectors_per_cluster == 0 || sectors_per_fat == 0 {
        return None;
    }
    let first_data_sector = (reserved_sectors as u32) + (num_fats as u32) * sectors_per_fat;
    Some(Fat32VolumeInfo {
        bytes_per_sector,
        sectors_per_cluster,
        reserved_sectors,
        num_fats,
        sectors_per_fat,
        root_cluster,
        first_data_sector,
    })
}

#[no_mangle]
pub extern "C" fn fs_abi_version() -> u32 {
    0x0001_0000
}

#[no_mangle]
pub extern "C" fn fs_gpt_validate_ptr(ptr: *const u8, len: usize) -> bool {
    if ptr.is_null() || len < 92 {
        return false;
    }
    let slice = unsafe { core::slice::from_raw_parts(ptr, len) };
    parse_gpt_header(slice).is_some()
}
