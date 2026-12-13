#![no_std]

//! LegacyOS IDE / ATA PIO & IDENTIFY Sector Driver (`drv_ata.kl`).
//! Decodes 512-byte ATA/ATAPI IDENTIFY DEVICE buffers and probes Primary/Secondary IDE I/O ports.

extern crate alloc;

use alloc::string::String;

pub const ATA_CLASS: u8 = 0x01;
pub const ATA_SUBCLASS: u8 = 0x01;

pub const ATA_PRIMARY_IO: u16 = 0x1F0;
pub const ATA_SECONDARY_IO: u16 = 0x170;

pub const ATA_CMD_IDENTIFY: u8 = 0xEC;
pub const ATA_CMD_IDENTIFY_PACKET: u8 = 0xA1;
pub const ATA_STATUS_ERR: u8 = 1 << 0;
pub const ATA_STATUS_DRQ: u8 = 1 << 3;
pub const ATA_STATUS_DRDY: u8 = 1 << 6;
pub const ATA_STATUS_BSY: u8 = 1 << 7;

#[derive(Debug, Clone)]
pub struct AtaIdentifyInfo {
    pub model: String,
    pub serial: String,
    pub is_atapi: bool,
    pub lba48_supported: bool,
    pub sectors: u64,
    pub size_mib: u64,
}

fn decode_ata_ascii(words: &[u16], start: usize, len_words: usize) -> String {
    let mut s = String::new();
    for &w in words.iter().skip(start).take(len_words) {
        let hi = ((w >> 8) & 0xFF) as u8;
        let lo = (w & 0xFF) as u8;
        for b in [hi, lo] {
            if (0x20..=0x7E).contains(&b) {
                s.push(b as char);
            }
        }
    }
    String::from(s.trim())
}

/// Parses a 512-byte (`256 x u16`) ATA IDENTIFY / ATAPI IDENTIFY PACKET response.
pub fn parse_ata_identify(sector: &[u8]) -> Option<AtaIdentifyInfo> {
    if sector.len() < 512 {
        return None;
    }
    let mut words = [0u16; 256];
    for (i, w) in words.iter_mut().enumerate() {
        *w = u16::from_le_bytes([sector[i * 2], sector[i * 2 + 1]]);
    }

    let is_atapi = (words[0] & 0x8000) != 0;
    let model = decode_ata_ascii(&words, 27, 20);
    let serial = decode_ata_ascii(&words, 10, 10);
    let lba48_supported = (words[83] & (1 << 10)) != 0;

    let sectors = if lba48_supported {
        (words[100] as u64)
            | ((words[101] as u64) << 16)
            | ((words[102] as u64) << 32)
            | ((words[103] as u64) << 48)
    } else {
        (words[60] as u64) | ((words[61] as u64) << 16)
    };
    let size_mib = (sectors * 512) / (1024 * 1024);

    Some(AtaIdentifyInfo {
        model,
        serial,
        is_atapi,
        lba48_supported,
        sectors,
        size_mib,
    })
}

#[no_mangle]
pub extern "C" fn drv_ata_match(class_code: u8, subclass: u8) -> bool {
    class_code == ATA_CLASS && subclass == ATA_SUBCLASS
}
