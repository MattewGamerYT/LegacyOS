#![no_std]

//! EDID decoder (`liblegacy_edid.kl`): reads what a monitor says about itself.
//!
//! Parses the 128-byte base block of EDID 1.x (VESA E-EDID): identity, the detailed timing
//! descriptors, and from those the exact refresh rate of each mode, `pixel clock / (htotal * vtotal)`.
//! Nothing is invented: a field the monitor does not provide is `None`.

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

pub const EDID_BLOCK: usize = 128;
const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];

/// One video mode from a detailed timing descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    pub pixel_clock_khz: u32,
    pub h_active: u32,
    pub h_total: u32,
    pub v_active: u32,
    pub v_total: u32,
    pub interlaced: bool,
}

impl Mode {
    /// Refresh rate in millihertz (59940 = 59.94 Hz), rounded to nearest.
    pub fn refresh_mhz(&self) -> u32 {
        let total = self.h_total as u64 * self.v_total as u64;
        if total == 0 {
            return 0;
        }
        // Interlaced modes send two fields per frame; the descriptor counts lines per field.
        let hz_x1000 = (self.pixel_clock_khz as u64 * 1_000_000 + total / 2) / total;
        hz_x1000 as u32
    }
    /// Refresh rate as text with up to two decimals, e.g. `59.94` or `144`.
    pub fn refresh_text(&self) -> String {
        let m = self.refresh_mhz();
        let (whole, frac) = (m / 1000, (m % 1000 + 5) / 10);
        let (whole, frac) = if frac == 100 { (whole + 1, 0) } else { (whole, frac) };
        if frac == 0 { alloc::format!("{}", whole) } else if frac % 10 == 0 { alloc::format!("{}.{}", whole, frac / 10) } else { alloc::format!("{}.{:02}", whole, frac) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edid {
    /// Three-letter PNP manufacturer id, e.g. `DEL`.
    pub manufacturer: [u8; 3],
    pub product_code: u16,
    pub week: u8,
    pub year: u16,
    pub version: (u8, u8),
    pub width_cm: u8,
    pub height_cm: u8,
    pub name: Option<String>,
    pub modes: Vec<Mode>,
    /// Range limits descriptor: `(min_v_hz, max_v_hz, min_h_khz, max_h_khz, max_pixel_clock_mhz)`.
    pub range: Option<(u16, u16, u16, u16, u16)>,
    pub extension_blocks: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdidError {
    TooShort,
    BadHeader,
    BadChecksum,
}

pub fn checksum_ok(block: &[u8]) -> bool {
    block.len() >= EDID_BLOCK && block[..EDID_BLOCK].iter().fold(0u8, |a, &b| a.wrapping_add(b)) == 0
}

fn parse_manufacturer(b0: u8, b1: u8) -> [u8; 3] {
    let v = u16::from_be_bytes([b0, b1]);
    let c = |n: u16| b'A' - 1 + (n & 0x1F) as u8;
    [c(v >> 10), c(v >> 5), c(v)]
}

fn parse_text(d: &[u8]) -> Option<String> {
    // 13 bytes of ASCII, terminated by a line feed and padded with spaces.
    let raw = &d[5..18];
    let end = raw.iter().position(|&c| c == 0x0A).unwrap_or(raw.len());
    let s: String = raw[..end].iter().filter(|&&c| (0x20..0x7F).contains(&c)).map(|&c| c as char).collect();
    let s = s.trim();
    if s.is_empty() { None } else { Some(String::from(s)) }
}

fn parse_detailed(d: &[u8]) -> Option<Mode> {
    let clock = u16::from_le_bytes([d[0], d[1]]) as u32 * 10; // units of 10 kHz
    if clock == 0 {
        return None;
    }
    let h_active = d[2] as u32 | ((d[4] as u32 >> 4) << 8);
    let h_blank = d[3] as u32 | ((d[4] as u32 & 0x0F) << 8);
    let v_active = d[5] as u32 | ((d[7] as u32 >> 4) << 8);
    let v_blank = d[6] as u32 | ((d[7] as u32 & 0x0F) << 8);
    if h_active == 0 || v_active == 0 {
        return None;
    }
    Some(Mode { pixel_clock_khz: clock, h_active, h_total: h_active + h_blank, v_active, v_total: v_active + v_blank, interlaced: d[17] & 0x80 != 0 })
}

pub fn parse(block: &[u8]) -> Result<Edid, EdidError> {
    if block.len() < EDID_BLOCK {
        return Err(EdidError::TooShort);
    }
    if block[..8] != HEADER {
        return Err(EdidError::BadHeader);
    }
    if !checksum_ok(block) {
        return Err(EdidError::BadChecksum);
    }
    let mut e = Edid {
        manufacturer: parse_manufacturer(block[8], block[9]),
        product_code: u16::from_le_bytes([block[10], block[11]]),
        week: block[16],
        year: 1990 + block[17] as u16,
        version: (block[18], block[19]),
        width_cm: block[21],
        height_cm: block[22],
        name: None,
        modes: Vec::new(),
        range: None,
        extension_blocks: block[126],
    };
    for off in [54usize, 72, 90, 108] {
        let d = &block[off..off + 18];
        if d[0] != 0 || d[1] != 0 {
            if let Some(m) = parse_detailed(d) {
                e.modes.push(m);
            }
            continue;
        }
        // Display descriptor: bytes 0-2 are zero, byte 3 is the tag.
        match d[3] {
            0xFC => e.name = parse_text(d),
            0xFD => {
                // Byte 4 holds EDID 1.4 offset flags. Bits 1:0 extend the vertical rate limits by 255
                // (`10b`: maximum only, `11b`: minimum and maximum); bits 3:2 do the same for horizontal.
                let (vo, ho) = (d[4] & 0x03, (d[4] >> 2) & 0x03);
                let add = |flag: u8, is_max: bool| -> u16 { if flag == 3 || (flag == 2 && is_max) { 255 } else { 0 } };
                e.range = Some((
                    d[5] as u16 + add(vo, false),
                    d[6] as u16 + add(vo, true),
                    d[7] as u16 + add(ho, false),
                    d[8] as u16 + add(ho, true),
                    d[9] as u16 * 10,
                ));
            }
            _ => {}
        }
    }
    Ok(e)
}

impl Edid {
    pub fn manufacturer_str(&self) -> String {
        self.manufacturer.iter().map(|&b| b as char).collect()
    }
    /// The monitor's preferred mode: by the standard, the first detailed timing descriptor.
    pub fn preferred(&self) -> Option<&Mode> {
        self.modes.first()
    }
    /// Highest refresh the monitor advertises through its detailed timings.
    pub fn best_refresh_mhz(&self) -> Option<u32> {
        self.modes.iter().map(|m| m.refresh_mhz()).max()
    }
}

#[no_mangle]
pub extern "C" fn edid_abi_version() -> u32 {
    0x0001_0000
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests;
