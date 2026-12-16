#![no_std]

//! LegacyOS HDMI / DisplayPort & EDID 1.4 Driver (`drv_hdmi.kl`).
//! Supports VESA EDID 1.3/1.4 checksum verification, preferred Detailed Timing Descriptor
//! decoding (resolution, pixel clock kHz, refresh rate), CTA-861 HDMI VSDB detection,
//! and AMD Radeon RX 5500 XT / Renoir Vega HDMI Audio HDA (`1002:AB38`, `1002:1637`) matching.

pub const PCI_VENDOR_AMD: u16 = 0x1002;
pub const PCI_DEV_POLARIS_HDMI_AUDIO: u16 = 0xAAF0;
pub const PCI_DEV_BAFFIN_HDMI_AUDIO: u16 = 0xAAE8;
pub const PCI_DEV_VEGA10_HDMI_AUDIO: u16 = 0xAAF8;
pub const PCI_DEV_RAVEN_HDMI_AUDIO: u16 = 0x15DE;
pub const PCI_DEV_RENOIR_HDMI_AUDIO: u16 = 0x1637;
pub const PCI_DEV_REMBRANDT_HDMI_AUDIO: u16 = 0x1640;
pub const PCI_DEV_NAVI2X_HDMI_AUDIO: u16 = 0xAB28;
pub const PCI_DEV_NAVI3X_HDMI_AUDIO: u16 = 0xAB30;
pub const PCI_DEV_NAVI10_HDMI_AUDIO: u16 = 0xAB38;

pub fn hdmi_audio_name(device: u16) -> &'static str {
    match device {
        PCI_DEV_POLARIS_HDMI_AUDIO => "AMD Ellesmere/Polaris HDMI Audio",
        PCI_DEV_BAFFIN_HDMI_AUDIO => "AMD Baffin/Polaris 11 HDMI Audio",
        PCI_DEV_VEGA10_HDMI_AUDIO => "AMD Vega 10 HDMI/DP Audio",
        PCI_DEV_RAVEN_HDMI_AUDIO => "AMD Raven/Picasso HDMI/DP Audio",
        PCI_DEV_RENOIR_HDMI_AUDIO => "AMD Renoir/Cezanne HDMI/DP Audio",
        PCI_DEV_REMBRANDT_HDMI_AUDIO => "AMD Rembrandt/Raphael/Phoenix HDMI/DP Audio",
        PCI_DEV_NAVI2X_HDMI_AUDIO => "AMD Navi 21/22/23 HDMI/DP Audio",
        PCI_DEV_NAVI3X_HDMI_AUDIO => "AMD Navi 31/32/33 HDMI/DP Audio",
        PCI_DEV_NAVI10_HDMI_AUDIO => "AMD Navi 10/14 HDMI/DP Audio",
        _ => "AMD Radeon HDMI/DP Audio",
    }
}

pub const EDID_HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];

// AMD DCN 2.0 / 2.1 (Navi 14 / Renoir) HDMI register byte offsets (documentation/MMIO hooks)
pub const DCN_HDMI_CONTROL: usize = 0x1200;
pub const DCN_AFMT_INFOFRAME_CONTROL0: usize = 0x1240;
pub const DCN_HDMI_AUDIO_PACKET_CONTROL: usize = 0x1280;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdidTimingSummary {
    pub edid_version: u8,
    pub edid_revision: u8,
    pub width_px: u16,
    pub height_px: u16,
    pub pixel_clock_khz: u32,
    pub refresh_hz: u16,
    pub hdmi_extension_blocks: u8,
    pub checksum_valid: bool,
}

pub fn validate_edid_checksum(block: &[u8]) -> bool {
    if block.len() < 128 || block[0..8] != EDID_HEADER {
        return false;
    }
    let sum: u8 = block[..128].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    sum == 0
}

/// Parses a 128-byte VESA EDID 1.3/1.4 block and its primary Detailed Timing Descriptor (bytes 54..72).
pub fn parse_edid_block(block: &[u8]) -> Option<EdidTimingSummary> {
    if block.len() < 128 || block[0..8] != EDID_HEADER {
        return None;
    }
    let checksum_valid = validate_edid_checksum(block);
    let edid_version = block[18];
    let edid_revision = block[19];
    let hdmi_extension_blocks = block[126];

    // DTD 1 starts at offset 54
    let dtd = &block[54..72];
    let pclk_10khz = u16::from_le_bytes([dtd[0], dtd[1]]) as u32;
    let pixel_clock_khz = pclk_10khz * 10;

    let h_active = ((dtd[4] as u16 & 0xF0) << 4) | (dtd[2] as u16);
    let h_blank = ((dtd[4] as u16 & 0x0F) << 8) | (dtd[3] as u16);
    let v_active = ((dtd[7] as u16 & 0xF0) << 4) | (dtd[5] as u16);
    let v_blank = ((dtd[7] as u16 & 0x0F) << 8) | (dtd[6] as u16);

    let h_total = (h_active as u32) + (h_blank as u32);
    let v_total = (v_active as u32) + (v_blank as u32);
    let refresh_hz = if h_total > 0 && v_total > 0 && pixel_clock_khz > 0 {
        ((pixel_clock_khz * 1000) / (h_total * v_total)) as u16
    } else {
        0
    };

    Some(EdidTimingSummary {
        edid_version,
        edid_revision,
        width_px: h_active,
        height_px: v_active,
        pixel_clock_khz,
        refresh_hz,
        hdmi_extension_blocks,
        checksum_valid,
    })
}

/// Checks a CTA-861 128-byte extension block for HDMI 1.4 (`0x000C03`) or HDMI 2.0 Forum (`0xC45DD8`) VSDB.
pub fn cta861_has_hdmi_vsdb(ext_block: &[u8]) -> bool {
    if ext_block.len() < 128 || ext_block[0] != 0x02 {
        return false;
    }
    let dtd_offset = (ext_block[2] as usize).min(127);
    let mut i = 4usize;
    while i < dtd_offset {
        let hdr = ext_block[i];
        let tag = (hdr >> 5) & 0x07;
        let len = (hdr & 0x1F) as usize;
        if tag == 3 && len >= 3 && i + 3 < ext_block.len() {
            // Vendor-Specific Data Block IEEE OUI little-endian
            let oui = [ext_block[i + 1], ext_block[i + 2], ext_block[i + 3]];
            if oui == [0x03, 0x0C, 0x00] || oui == [0xD8, 0x5D, 0xC4] {
                return true;
            }
        }
        i += 1 + len;
    }
    false
}

const fn build_sample_hdmi_edid() -> [u8; 128] {
    let mut b = [0u8; 128];
    b[0] = 0x00; b[1] = 0xFF; b[2] = 0xFF; b[3] = 0xFF;
    b[4] = 0xFF; b[5] = 0xFF; b[6] = 0xFF; b[7] = 0x00;
    // Manufacturer "LOS", EDID 1.4
    b[8] = 0x31; b[9] = 0xF3;
    b[18] = 1; b[19] = 4;
    b[20] = 0xA5; // Digital input, 8-bit, HDMI/DP
    // 1920x1080 @ 60Hz CEA timing (148.50 MHz -> 14850 * 10kHz = 0x3A02)
    b[54] = 0x02; b[55] = 0x3A;
    b[56] = 0x80; // H active low (1920 = 0x780)
    b[57] = 0x18; // H blank low (280 = 0x118)
    b[58] = 0x71; // H active high=7, H blank high=1
    b[59] = 0x38; // V active low (1080 = 0x438)
    b[60] = 0x2D; // V blank low (45 = 0x02D)
    b[61] = 0x40; // V active high=4, V blank high=0
    b[126] = 1;   // 1 CTA-861 extension block
    let mut sum: u8 = 0;
    let mut i = 0;
    while i < 127 {
        sum = sum.wrapping_add(b[i]);
        i += 1;
    }
    b[127] = 0u8.wrapping_sub(sum);
    b
}

pub const SAMPLE_HDMI_EDID_128: [u8; 128] = build_sample_hdmi_edid();

#[no_mangle]
pub extern "C" fn drv_hdmi_audio_match(vendor: u16, device: u16) -> bool {
    vendor == PCI_VENDOR_AMD
        && matches!(
            device,
            PCI_DEV_POLARIS_HDMI_AUDIO
                | PCI_DEV_BAFFIN_HDMI_AUDIO
                | PCI_DEV_VEGA10_HDMI_AUDIO
                | PCI_DEV_RAVEN_HDMI_AUDIO
                | PCI_DEV_RENOIR_HDMI_AUDIO
                | PCI_DEV_REMBRANDT_HDMI_AUDIO
                | PCI_DEV_NAVI2X_HDMI_AUDIO
                | PCI_DEV_NAVI3X_HDMI_AUDIO
                | PCI_DEV_NAVI10_HDMI_AUDIO
        )
}

#[no_mangle]
pub extern "C" fn drv_hdmi_edid_valid_ptr(ptr: *const u8, len: usize) -> bool {
    if ptr.is_null() || len < 128 {
        return false;
    }
    let slice = unsafe { core::slice::from_raw_parts(ptr, len) };
    validate_edid_checksum(slice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amd_hdmi_audio_ids_match() {
        assert!(drv_hdmi_audio_match(PCI_VENDOR_AMD, 0xAB38));
        assert!(drv_hdmi_audio_match(PCI_VENDOR_AMD, 0xAB28));
        assert!(drv_hdmi_audio_match(PCI_VENDOR_AMD, 0xAB30));
        assert!(drv_hdmi_audio_match(PCI_VENDOR_AMD, 0xAAF0));
        assert!(drv_hdmi_audio_match(PCI_VENDOR_AMD, 0x1637));
        assert!(drv_hdmi_audio_match(PCI_VENDOR_AMD, 0x1640));
        assert!(!drv_hdmi_audio_match(PCI_VENDOR_AMD, 0x7340));
        assert!(!drv_hdmi_audio_match(0x8086, 0xAB38));
    }

    #[test]
    fn sample_edid_parses_1080p60() {
        let edid = parse_edid_block(&SAMPLE_HDMI_EDID_128).unwrap();
        assert!(edid.checksum_valid);
        assert_eq!((edid.width_px, edid.height_px, edid.refresh_hz), (1920, 1080, 60));
    }
}
