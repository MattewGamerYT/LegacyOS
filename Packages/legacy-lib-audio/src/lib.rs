#![no_std]

//! LegacyOS Audio Synthesizer & Tone Sequencing Library (`liblegacy_audio.kl`).
//! Parses human durations (`5s`, `500ms`, `1.5s`), frequency strings (`440Hz`),
//! and provides note frequencies for boot chimes and speaker testing.

pub const AUDIO_ABI_VERSION: u32 = 0x0001_0000;

pub const NOTE_C4: u32 = 262;
pub const NOTE_E4: u32 = 330;
pub const NOTE_G4: u32 = 392;
pub const NOTE_A4: u32 = 440;
pub const NOTE_C5: u32 = 523;
pub const NOTE_E5: u32 = 659;
pub const NOTE_G5: u32 = 784;
pub const NOTE_A5: u32 = 880;

pub const BOOT_CHIME: &[(u32, u32)] = &[(NOTE_C5, 90), (NOTE_E5, 90), (NOTE_G5, 140)];

pub fn has_time_unit(raw: &str) -> bool {
    let s = raw.trim().trim_matches('"').trim_matches('\'');
    s.ends_with("ms") || s.ends_with("sec") || s.ends_with('s')
}

pub fn parse_hz(raw: &str) -> Option<u32> {
    let s = raw.trim().trim_matches('"').trim_matches('\'');
    let clean = s
        .strip_suffix("hz")
        .or_else(|| s.strip_suffix("Hz"))
        .or_else(|| s.strip_suffix("HZ"))
        .unwrap_or(s);
    clean.trim().parse::<u32>().ok().map(|v| v.clamp(60, 8000))
}

pub fn parse_duration_ms(raw: &str) -> Option<u32> {
    let s = raw.trim().trim_matches('"').trim_matches('\'');
    if let Some(ms_str) = s.strip_suffix("ms") {
        return ms_str.trim().parse::<u32>().ok().map(|v| v.clamp(10, 30_000));
    }
    let sec_str = s.strip_suffix("sec").or_else(|| s.strip_suffix('s'));
    if let Some(sec_part) = sec_str {
        if let Some((whole, frac)) = sec_part.split_once('.') {
            let w = whole.trim().parse::<u32>().ok()?;
            let mut f = frac.trim();
            if f.len() > 3 {
                f = &f[..3];
            }
            let f_val = f.parse::<u32>().unwrap_or(0);
            let frac_ms = match f.len() {
                1 => f_val * 100,
                2 => f_val * 10,
                _ => f_val,
            };
            return Some((w.saturating_mul(1000).saturating_add(frac_ms)).clamp(10, 30_000));
        }
        return sec_part
            .trim()
            .parse::<u32>()
            .ok()
            .map(|v| v.saturating_mul(1000).clamp(10, 30_000));
    }
    if let Ok(n) = s.parse::<u32>() {
        let ms = if n <= 60 { n.saturating_mul(1000) } else { n };
        return Some(ms.clamp(10, 30_000));
    }
    None
}

#[no_mangle]
pub extern "C" fn audio_abi_version() -> u32 {
    AUDIO_ABI_VERSION
}
