use super::*;
use std::vec::Vec;

fn put_checksum(b: &mut [u8; 128]) {
    b[127] = 0;
    let s = b[..127].iter().fold(0u8, |a, &x| a.wrapping_add(x));
    b[127] = 0u8.wrapping_sub(s);
}

/// Builds a detailed timing descriptor from explicit timings.
fn dtd(clock_khz: u32, ha: u32, hb: u32, va: u32, vb: u32, interlaced: bool) -> [u8; 18] {
    let c = (clock_khz / 10) as u16;
    let mut d = [0u8; 18];
    d[0..2].copy_from_slice(&c.to_le_bytes());
    d[2] = ha as u8;
    d[3] = hb as u8;
    d[4] = (((ha >> 8) as u8) << 4) | ((hb >> 8) as u8 & 0x0F);
    d[5] = va as u8;
    d[6] = vb as u8;
    d[7] = (((va >> 8) as u8) << 4) | ((vb >> 8) as u8 & 0x0F);
    d[17] = if interlaced { 0x80 } else { 0 };
    d
}

fn text_desc(tag: u8, text: &str) -> [u8; 18] {
    let mut d = [0u8; 18];
    d[3] = tag;
    let mut t = [0x20u8; 13];
    let b = text.as_bytes();
    t[..b.len()].copy_from_slice(b);
    t[b.len()] = 0x0A;
    d[5..18].copy_from_slice(&t);
    d
}

fn base() -> [u8; 128] {
    let mut b = [0u8; 128];
    b[..8].copy_from_slice(&[0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0]);
    // "DEL" = D(4) E(5) L(12): 00100 00101 01100 -> 0x10AC
    b[8] = 0x10;
    b[9] = 0xAC;
    b[10] = 0x34;
    b[11] = 0x12; // product 0x1234
    b[16] = 12;
    b[17] = 31; // week 12 of 2021
    b[18] = 1;
    b[19] = 4;
    b[21] = 53;
    b[22] = 30;
    b
}

fn monitor(modes: &[[u8; 18]]) -> [u8; 128] {
    let mut b = base();
    for (i, m) in modes.iter().enumerate() {
        b[54 + 18 * i..72 + 18 * i].copy_from_slice(m);
    }
    put_checksum(&mut b);
    b
}

#[test]
fn identity_fields() {
    let e = parse(&monitor(&[dtd(148_500, 1920, 280, 1080, 45, false)])).unwrap();
    assert_eq!(e.manufacturer_str(), "DEL");
    assert_eq!(e.product_code, 0x1234);
    assert_eq!((e.week, e.year), (12, 2021));
    assert_eq!(e.version, (1, 4));
    assert_eq!((e.width_cm, e.height_cm), (53, 30));
}

#[test]
fn refresh_of_standard_timings_matches_independent_arithmetic() {
    // 1080p60 CEA: 2200 x 1125 total, 148.5 MHz
    let m = parse(&monitor(&[dtd(148_500, 1920, 280, 1080, 45, false)])).unwrap();
    let m = m.preferred().unwrap();
    assert_eq!((m.h_active, m.h_total, m.v_active, m.v_total), (1920, 2200, 1080, 1125));
    assert_eq!(m.refresh_mhz(), 60_000);
    assert_eq!(m.refresh_text(), "60");
    // 1080p59.94: 148.352 MHz
    let m = parse(&monitor(&[dtd(148_350, 1920, 280, 1080, 45, false)])).unwrap();
    assert_eq!(m.preferred().unwrap().refresh_text(), "59.94");
    // 720p60: 74.25 MHz, 1650 x 750
    let m = parse(&monitor(&[dtd(74_250, 1280, 370, 720, 30, false)])).unwrap();
    assert_eq!(m.preferred().unwrap().refresh_mhz(), 60_000);
    // 4K30: 297 MHz, 4400 x 2250 (needs the upper nibbles of the 12-bit fields)
    let m = parse(&monitor(&[dtd(297_000, 3840, 560, 2160, 90, false)])).unwrap();
    let m = m.preferred().unwrap();
    assert_eq!((m.h_active, m.h_total, m.v_active, m.v_total), (3840, 4400, 2160, 2250));
    assert_eq!(m.refresh_mhz(), 30_000);
}

#[test]
fn vertical_blanking_above_255_lines_uses_the_upper_nibble() {
    // 1080 active + 300 blanking = 1380 total lines; 300 does not fit in one byte (0x12C).
    let e = parse(&monitor(&[dtd(148_500, 1920, 280, 1080, 300, false)])).unwrap();
    let m = e.preferred().unwrap();
    assert_eq!((m.v_active, m.v_total), (1080, 1380));
    // 148.5 MHz / (2200 * 1380) = 48.91304 Hz, computed independently.
    assert_eq!(m.refresh_mhz(), 48_913);
    assert_eq!(m.refresh_text(), "48.91");
    // Likewise a horizontal blanking above 255 pixels (already exercised by 1080p: 280).
    assert_eq!(m.h_total, 2200);
}

#[test]
fn high_refresh_gaming_timing() {
    // 1920x1080@144 with reduced blanking: 2000 x 1129 total at 325.08 MHz is 143.98 Hz.
    let e = parse(&monitor(&[dtd(325_080, 1920, 80, 1080, 49, false), dtd(148_500, 1920, 280, 1080, 45, false)])).unwrap();
    assert_eq!(e.preferred().unwrap().refresh_text(), "143.97");
    assert_eq!(e.best_refresh_mhz(), Some(e.modes[0].refresh_mhz()));
    assert_eq!(e.modes.len(), 2);
    assert!(e.best_refresh_mhz().unwrap() > 143_000);
}

#[test]
fn monitor_name_and_range_limits() {
    let mut name = text_desc(0xFC, "DELL U2720Q");
    let mut range = [0u8; 18];
    range[3] = 0xFD;
    range[5] = 56; // min vertical
    range[6] = 75; // max vertical
    range[7] = 30; // min horizontal kHz
    range[8] = 83; // max horizontal kHz
    range[9] = 25; // max pixel clock / 10 MHz
    let mut b = base();
    b[54..72].copy_from_slice(&dtd(148_500, 1920, 280, 1080, 45, false));
    b[72..90].copy_from_slice(&name);
    b[90..108].copy_from_slice(&range);
    put_checksum(&mut b);
    let e = parse(&b).unwrap();
    assert_eq!(e.name.as_deref(), Some("DELL U2720Q"));
    assert_eq!(e.range, Some((56, 75, 30, 83, 250)));
    name[5] = 0x0A; // empty name -> None, not an empty string
    let mut b2 = b;
    b2[72..90].copy_from_slice(&name);
    put_checksum(&mut b2);
    assert_eq!(parse(&b2).unwrap().name, None);
}

#[test]
fn range_limit_offset_flags_for_high_refresh_monitors() {
    // A 240 Hz panel: max vertical 240 does not fit a byte below 255 only via the +255 offset (e.g. 380 Hz).
    let mk = |flags: u8| {
        let mut r = [0u8; 18];
        r[3] = 0xFD;
        r[4] = flags;
        r[5] = 48;
        r[6] = 125; // 125 + 255 = 380
        r[7] = 30;
        r[8] = 200;
        r[9] = 60;
        let mut b = base();
        b[54..72].copy_from_slice(&dtd(148_500, 1920, 280, 1080, 45, false));
        b[72..90].copy_from_slice(&r);
        put_checksum(&mut b);
        parse(&b).unwrap().range.unwrap()
    };
    assert_eq!(mk(0b0000), (48, 125, 30, 200, 600));
    assert_eq!(mk(0b0010), (48, 380, 30, 200, 600)); // max only
    assert_eq!(mk(0b0011), (303, 380, 30, 200, 600)); // min and max
    assert_eq!(mk(0b1000), (48, 125, 30, 455, 600)); // horizontal max only
    assert_eq!(mk(0b1100), (48, 125, 285, 455, 600));
}

#[test]
fn interlaced_and_degenerate_modes() {
    let e = parse(&monitor(&[dtd(74_250, 1920, 280, 540, 22, true)])).unwrap();
    assert!(e.modes[0].interlaced);
    // A zero pixel clock or zero active size is not a mode and must not produce a division error.
    let e = parse(&monitor(&[dtd(0, 1920, 280, 1080, 45, false), dtd(148_500, 0, 280, 1080, 45, false)])).unwrap();
    assert!(e.modes.is_empty());
    assert_eq!(e.preferred(), None);
    assert_eq!(e.best_refresh_mhz(), None);
    let zero = Mode { pixel_clock_khz: 1, h_active: 1, h_total: 0, v_active: 1, v_total: 0, interlaced: false };
    assert_eq!(zero.refresh_mhz(), 0);
}

#[test]
fn rejects_bad_blocks() {
    assert_eq!(parse(&[0u8; 50]), Err(EdidError::TooShort));
    let mut b = monitor(&[dtd(148_500, 1920, 280, 1080, 45, false)]);
    b[3] = 0x00;
    put_checksum(&mut b);
    assert_eq!(parse(&b), Err(EdidError::BadHeader));
    let mut c = monitor(&[dtd(148_500, 1920, 280, 1080, 45, false)]);
    c[100] ^= 0x55; // corrupt without fixing the checksum
    assert_eq!(parse(&c), Err(EdidError::BadChecksum));
    assert!(checksum_ok(&monitor(&[])));
}

#[test]
fn manufacturer_codes() {
    assert_eq!(parse_manufacturer(0x10, 0xAC), *b"DEL");
    // 0x0443 = 00001 00010 00011 = A B C: three 5-bit letters, A = 1.
    assert_eq!(parse_manufacturer(0x04, 0x43), *b"ABC");
    // QEMU's virtual display reports "RHT" (Red Hat).
    let mut b = base();
    b[8] = 0x49;
    b[9] = 0x14;
    put_checksum(&mut b);
    assert_eq!(parse(&b).unwrap().manufacturer_str(), "RHT");
}

#[test]
fn refresh_text_rounding() {
    let m = |khz: u32, ht: u32, vt: u32| Mode { pixel_clock_khz: khz, h_active: 1, h_total: ht, v_active: 1, v_total: vt, interlaced: false };
    assert_eq!(m(148_500, 2200, 1125).refresh_text(), "60");
    assert_eq!(m(148_352, 2200, 1125).refresh_text(), "59.94");
    // 59.995 must round to 60, not print "59.100" or "59.1"
    assert_eq!(m(1_000_000, 1000, 16_668).refresh_text(), "60");
    let _: Vec<u8> = Vec::new();
}
