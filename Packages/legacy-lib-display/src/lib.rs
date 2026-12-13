#![no_std]

//! LegacyOS display output stage (`liblegacy_display.kl`).
//!
//! The compositor renders a scene at a *render size* and this library turns it into scanout
//! pixels: scaling (nearest or bilinear), colour grading (brightness, contrast, gamma and
//! colour-temperature via per-channel lookup tables), and the pacing arithmetic for a refresh cap.
//! Everything is integer maths so it is safe in kernel context and fully unit tested.

extern crate alloc;

use alloc::vec::Vec;

pub const DISPLAY_ABI_VERSION: u32 = 0x0001_0000;

/// Named resolution presets offered by Settings. `(width, height, label)`.
pub const PRESETS: &[(u32, u32, &str)] = &[
    (640, 480, "640 x 480 (4:3)"),
    (800, 600, "800 x 600 (4:3)"),
    (1024, 768, "1024 x 768 (4:3)"),
    (1280, 720, "1280 x 720 (16:9, HD)"),
    (1280, 800, "1280 x 800 (16:10)"),
    (1366, 768, "1366 x 768 (16:9)"),
    (1440, 900, "1440 x 900 (16:10)"),
    (1600, 900, "1600 x 900 (16:9)"),
    (1680, 1050, "1680 x 1050 (16:10)"),
    (1920, 1080, "1920 x 1080 (16:9, Full HD)"),
    (1920, 1200, "1920 x 1200 (16:10)"),
    (2560, 1080, "2560 x 1080 (21:9)"),
    (2560, 1440, "2560 x 1440 (16:9, QHD)"),
    (3440, 1440, "3440 x 1440 (21:9)"),
    (3840, 2160, "3840 x 2160 (16:9, 4K)"),
];

/// Refresh caps offered in Settings.
/// Frame-rate limit meaning "do not wait between frames".
pub const REFRESH_UNLIMITED: u32 = 0;

/// Selectable frame-rate limits; the last entry is [`REFRESH_UNLIMITED`].
pub const REFRESH_RATES: &[u32] = &[30, 48, 50, 60, 75, 90, 100, 120, 144, 165, 240, REFRESH_UNLIMITED];

/// Text for a frame-rate limit, e.g. `60 Hz` or `Unlimited`.
pub fn refresh_label(hz: u32) -> alloc::string::String {
    if hz == REFRESH_UNLIMITED { alloc::string::String::from("Unlimited") } else { alloc::format!("{} Hz", hz) }
}

/// Normalises a stored value: `0` stays unlimited, anything else is kept within 24..=360 Hz.
pub fn sanitize_refresh(hz: u32) -> u32 {
    if hz == REFRESH_UNLIMITED { REFRESH_UNLIMITED } else { hz.clamp(24, 360) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleQuality {
    /// Fastest: each output pixel copies the nearest source pixel.
    Nearest,
    /// Smooth: 2x2 bilinear filter in 8.8 fixed point.
    Bilinear,
}

impl ScaleQuality {
    pub fn from_index(i: u8) -> Self {
        if i == 0 { Self::Nearest } else { Self::Bilinear }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Nearest => "Performance (nearest)",
            Self::Bilinear => "Quality (bilinear)",
        }
    }
}

/// Validates a user supplied custom size. Rejects sizes that cannot work.
pub fn validate_size(w: u32, h: u32) -> Result<(u32, u32), &'static str> {
    if w < 640 || h < 480 {
        return Err("minimum size is 640 x 480");
    }
    if w > 7680 || h > 4320 {
        return Err("maximum size is 7680 x 4320");
    }
    if (w as u64) * (h as u64) > 8_300_000 {
        return Err("too many pixels for the available memory (max about 8.3 megapixels)");
    }
    Ok((w, h))
}

/// Largest size with the aspect ratio `rw:rh` that fits inside `(max_w, max_h)`.
pub fn fit_aspect(rw: u32, rh: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if rw == 0 || rh == 0 {
        return (max_w, max_h);
    }
    let by_w = (max_w, (max_w as u64 * rh as u64 / rw as u64) as u32);
    if by_w.1 <= max_h {
        by_w
    } else {
        ((max_h as u64 * rw as u64 / rh as u64) as u32, max_h)
    }
}

/// Where the scaled image sits inside the scanout: centred with letterbox/pillarbox bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Scale the source to fit inside the destination while preserving its aspect ratio.
pub fn letterbox(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Placement {
    let (w, h) = fit_aspect(src_w, src_h, dst_w, dst_h);
    Placement { x: (dst_w - w) / 2, y: (dst_h - h) / 2, w, h }
}

/// Colour grading parameters. All are percentages around a neutral point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grade {
    /// 20..=100 (100 = unchanged).
    pub brightness: u8,
    /// 50..=150 (100 = unchanged).
    pub contrast: u8,
    /// Gamma x100: 50..=250 (100 = unchanged, 220 = typical sRGB display response).
    pub gamma_x100: u16,
    /// Colour temperature shift: -100 (cool/blue) ..= 100 (warm/orange), 0 = neutral.
    pub temperature: i8,
    /// 0..=200 colour saturation, 100 = unchanged.
    pub saturation: u8,
}

impl Default for Grade {
    fn default() -> Self {
        Self { brightness: 100, contrast: 100, gamma_x100: 100, temperature: 0, saturation: 100 }
    }
}

impl Grade {
    pub fn is_identity(&self) -> bool {
        *self == Self::default()
    }

    pub fn clamped(mut self) -> Self {
        self.brightness = self.brightness.clamp(20, 100);
        self.contrast = self.contrast.clamp(50, 150);
        self.gamma_x100 = self.gamma_x100.clamp(50, 250);
        self.temperature = self.temperature.clamp(-100, 100);
        self.saturation = self.saturation.clamp(0, 200);
        self
    }
}

/// Built-in colour profiles. Each is just a [`Grade`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Standard,
    Warm,
    Cool,
    HighContrast,
    Vivid,
    Night,
    Grayscale,
}

pub const PROFILES: &[Profile] = &[Profile::Standard, Profile::Warm, Profile::Cool, Profile::HighContrast, Profile::Vivid, Profile::Night, Profile::Grayscale];

impl Profile {
    pub fn from_index(i: u8) -> Self {
        *PROFILES.get(i as usize).unwrap_or(&Profile::Standard)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "sRGB Standard",
            Self::Warm => "Warm (reading)",
            Self::Cool => "Cool (daylight)",
            Self::HighContrast => "High Contrast",
            Self::Vivid => "Vivid",
            Self::Night => "Night (low blue light)",
            Self::Grayscale => "Grayscale",
        }
    }
    pub fn grade(self) -> Grade {
        let d = Grade::default();
        match self {
            Self::Standard => d,
            Self::Warm => Grade { temperature: 40, ..d },
            Self::Cool => Grade { temperature: -35, ..d },
            Self::HighContrast => Grade { contrast: 140, saturation: 110, ..d },
            Self::Vivid => Grade { saturation: 150, contrast: 108, ..d },
            Self::Night => Grade { temperature: 75, brightness: 80, ..d },
            Self::Grayscale => Grade { saturation: 0, ..d },
        }
    }
}

/// Integer power curve: `(x/255)^(100/gamma_x100) * 255`, using a binary-log style table-free method.
/// Gamma greater than 1.0 darkens mid-tones (as a display's own response does), below 1.0 brightens.
fn gamma_curve(x: u32, gamma_x100: u16) -> u32 {
    if x == 0 || x == 255 || gamma_x100 == 100 {
        return x;
    }
    // Compute (x/255)^p with p = 100/gamma via exp/log in Q16 using a series; accurate to ~1 LSB.
    let ln = ln_q16(((x << 16) / 255).max(1));
    // exponent p = 100 / gamma  ->  value = exp(p * ln(x/255))
    let scaled = (ln as i64 * 100) / gamma_x100 as i64;
    let r = exp_q16(scaled as i32);
    ((r as u64 * 255 + 32768) >> 16).min(255) as u32
}

/// Natural log of a Q16 value in (0, 1], result in Q16 (negative or zero).
fn ln_q16(x: u32) -> i32 {
    // ln(x) = -ln(1/x). Normalise x into [0.5, 1) by factors of 2, then use atanh series:
    // ln(m) = 2*atanh((m-1)/(m+1)).
    let mut m = x as i64;
    let mut k = 0i64;
    while m < 32768 {
        m <<= 1;
        k += 1;
    }
    let one = 65536i64;
    let z = ((m - one) << 16) / (m + one); // Q16 in (-1/3, 0]
    let z2 = (z * z) >> 16;
    let mut term = z;
    let mut sum = z;
    for n in 1..6 {
        term = (term * z2) >> 16;
        sum += term / (2 * n + 1);
    }
    let ln_m = 2 * sum; // Q16
    const LN2_Q16: i64 = 45426;
    (ln_m - k * LN2_Q16) as i32
}

/// exp(x) for x <= 0 in Q16, result in Q16 (0..=65536).
fn exp_q16(x: i32) -> u32 {
    if x >= 0 {
        return 65536;
    }
    const LN2_Q16: i64 = 45426;
    let x = x as i64;
    // x = -k*ln2 + r with r in (-ln2, 0]
    let k = (-x + LN2_Q16 - 1) / LN2_Q16;
    if k >= 24 {
        return 0;
    }
    let r = x + k * LN2_Q16; // in (-ln2, 0]
    // Taylor: e^r
    let mut term = 65536i64;
    let mut sum = 65536i64;
    for n in 1..8 {
        term = (term * r) >> 16;
        term /= n;
        sum += term;
    }
    (sum.max(0) >> k) as u32
}

/// Per-channel 256-entry lookup tables implementing brightness, contrast, gamma and temperature.
#[derive(Clone)]
pub struct ColorLut {
    pub r: [u8; 256],
    pub g: [u8; 256],
    pub b: [u8; 256],
    saturation: u8,
}

impl ColorLut {
    pub fn new(grade: Grade) -> Self {
        let g = grade.clamped();
        // Temperature: scale red up / blue down when warm, and the reverse when cool (+-25% at the extremes).
        let t = g.temperature as i32;
        let (rs, gs, bs) = (256 + t * 64 / 100, 256 + t * 8 / 100, 256 - t * 64 / 100);
        let mut lut = Self { r: [0; 256], g: [0; 256], b: [0; 256], saturation: g.saturation };
        for i in 0..256u32 {
            // contrast about mid grey, then gamma, then brightness
            let c = ((i as i32 - 128) * g.contrast as i32 / 100 + 128).clamp(0, 255) as u32;
            let gm = gamma_curve(c, g.gamma_x100);
            let br = gm * g.brightness as u32 / 100;
            let ch = |s: i32| ((br as i32 * s) >> 8).clamp(0, 255) as u8;
            lut.r[i as usize] = ch(rs);
            lut.g[i as usize] = ch(gs);
            lut.b[i as usize] = ch(bs);
        }
        lut
    }

    #[inline]
    pub fn apply(&self, px: u32) -> u32 {
        let (mut r, mut g, mut b) = ((px >> 16) & 0xFF, (px >> 8) & 0xFF, px & 0xFF);
        if self.saturation != 100 {
            // Rec.601 luma, then interpolate between grey and the colour.
            let y = (r * 77 + g * 150 + b * 29) >> 8;
            let s = self.saturation as i32;
            let mix = |c: u32| (y as i32 + ((c as i32 - y as i32) * s) / 100).clamp(0, 255) as u32;
            r = mix(r);
            g = mix(g);
            b = mix(b);
        }
        0xFF00_0000 | ((self.r[r as usize] as u32) << 16) | ((self.g[g as usize] as u32) << 8) | self.b[b as usize] as u32
    }
}

/// Scales `src` (sw x sh, tightly packed) into `dst` (dw x dh, tightly packed).
pub fn scale(src: &[u32], sw: usize, sh: usize, dst: &mut [u32], dw: usize, dh: usize, q: ScaleQuality) {
    assert!(src.len() >= sw * sh && dst.len() >= dw * dh);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }
    if sw == dw && sh == dh {
        dst[..dw * dh].copy_from_slice(&src[..sw * sh]);
        return;
    }
    scale_rows(src, sw, sh, dst, dw, dh, 0, dh, q);
}

/// Scales only destination rows `y0..y1`; used to present a damaged band without redoing everything.
#[allow(clippy::too_many_arguments)]
pub fn scale_rows(src: &[u32], sw: usize, sh: usize, dst: &mut [u32], dw: usize, dh: usize, y0: usize, y1: usize, q: ScaleQuality) {
    for dy in y0..y1.min(dh) {
        match q {
            ScaleQuality::Nearest => {
                let sy = dy * sh / dh;
                let row = &src[sy * sw..sy * sw + sw];
                for dx in 0..dw {
                    dst[dy * dw + dx] = row[dx * sw / dw];
                }
            }
            ScaleQuality::Bilinear => {
                // Pixel-centre mapping in 8.8 fixed point.
                let fy = (((dy as u64 * 2 + 1) * sh as u64 * 256) / (dh as u64 * 2)) as i64 - 128;
                let fy = fy.max(0);
                let y_0 = ((fy >> 8) as usize).min(sh - 1);
                let y_1 = (y_0 + 1).min(sh - 1);
                let wy = (fy & 0xFF) as u32;
                for dx in 0..dw {
                    let fx = (((dx as u64 * 2 + 1) * sw as u64 * 256) / (dw as u64 * 2)) as i64 - 128;
                    let fx = fx.max(0);
                    let x_0 = ((fx >> 8) as usize).min(sw - 1);
                    let x_1 = (x_0 + 1).min(sw - 1);
                    let wx = (fx & 0xFF) as u32;
                    let p00 = src[y_0 * sw + x_0];
                    let p10 = src[y_0 * sw + x_1];
                    let p01 = src[y_1 * sw + x_0];
                    let p11 = src[y_1 * sw + x_1];
                    dst[dy * dw + dx] = bilerp(p00, p10, p01, p11, wx, wy);
                }
            }
        }
    }
}

#[inline]
fn bilerp(p00: u32, p10: u32, p01: u32, p11: u32, wx: u32, wy: u32) -> u32 {
    let ch = |shift: u32| -> u32 {
        let c = |p: u32| (p >> shift) & 0xFF;
        let top = c(p00) * (256 - wx) + c(p10) * wx;
        let bot = c(p01) * (256 - wx) + c(p11) * wx;
        ((top * (256 - wy) + bot * wy + 32768) >> 16).min(255)
    };
    0xFF00_0000 | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// Frame pacing: given a refresh cap and a TSC rate, how many TSC ticks one frame may take.
pub fn frame_budget_ticks(refresh_hz: u32, tsc_mhz: u32) -> u64 {
    if refresh_hz == 0 {
        return 0;
    }
    (tsc_mhz as u64 * 1_000_000) / refresh_hz as u64
}

/// A tiny frame-rate meter. Feed it timestamps (in TSC ticks) and read frames per second.
#[derive(Debug, Clone)]
pub struct FpsMeter {
    window_start: u64,
    frames: u32,
    last_fps: u32,
}

impl FpsMeter {
    pub const fn new() -> Self {
        Self { window_start: 0, frames: 0, last_fps: 0 }
    }
    pub fn tick(&mut self, now: u64, tsc_hz: u64) -> u32 {
        if self.window_start == 0 {
            self.window_start = now;
        }
        self.frames += 1;
        let elapsed = now.saturating_sub(self.window_start);
        if tsc_hz > 0 && elapsed >= tsc_hz {
            self.last_fps = ((self.frames as u64 * tsc_hz) / elapsed) as u32;
            self.frames = 0;
            self.window_start = now;
        }
        self.last_fps
    }
    pub fn fps(&self) -> u32 {
        self.last_fps
    }
}

impl Default for FpsMeter {
    fn default() -> Self {
        Self::new()
    }
}

/// Reusable scratch buffer for the grading pass, so presenting never allocates per frame.
#[derive(Default)]
pub struct Scratch {
    pub buf: Vec<u32>,
}

#[no_mangle]
pub extern "C" fn display_abi_version() -> u32 {
    DISPLAY_ABI_VERSION
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_validation() {
        assert!(validate_size(1920, 1080).is_ok());
        assert!(validate_size(639, 480).is_err());
        assert!(validate_size(8000, 1000).is_err());
        assert!(validate_size(7680, 4320).is_err());
        assert!(validate_size(1090, 1080).is_ok()); // the custom 1090x1080 from the request
    }

    #[test]
    fn aspect_fit_and_letterbox() {
        assert_eq!(fit_aspect(16, 9, 1280, 1024), (1280, 720));
        assert_eq!(fit_aspect(4, 3, 1920, 1080), (1440, 1080));
        let p = letterbox(1280, 720, 1920, 1200);
        assert_eq!((p.w, p.h, p.x, p.y), (1920, 1080, 0, 60));
        let p = letterbox(1024, 768, 1920, 1080);
        assert_eq!((p.w, p.h, p.x, p.y), (1440, 1080, 240, 0));
    }

    #[test]
    fn identity_grade_is_exact_noop() {
        let lut = ColorLut::new(Grade::default());
        for v in 0..=255u32 {
            let px = 0xFF00_0000 | (v << 16) | ((255 - v) << 8) | (v / 2);
            assert_eq!(lut.apply(px), px, "v={}", v);
        }
    }

    #[test]
    fn brightness_scales_linearly() {
        let lut = ColorLut::new(Grade { brightness: 50, ..Grade::default() });
        assert_eq!(lut.apply(0xFFFF_FFFF), 0xFF7F_7F7F);
        assert_eq!(lut.r[255], 127);
        assert_eq!(lut.r[0], 0);
        // brightness is clamped at 20%
        let lo = ColorLut::new(Grade { brightness: 1, ..Grade::default() });
        assert_eq!(lo.r[255], 51);
    }

    #[test]
    fn gamma_matches_float_reference() {
        for &g in &[50u16, 80, 150, 220, 250] {
            for x in (0..=255u32).step_by(5) {
                let want = ((x as f64 / 255.0).powf(100.0 / g as f64) * 255.0).round() as i32;
                let got = gamma_curve(x, g) as i32;
                assert!((want - got).abs() <= 2, "gamma {} x {} want {} got {}", g, x, want, got);
            }
        }
        assert_eq!(gamma_curve(0, 220), 0);
        assert_eq!(gamma_curve(255, 220), 255);
    }

    #[test]
    fn temperature_shifts_channels() {
        let warm = ColorLut::new(Grade { temperature: 100, ..Grade::default() });
        let cool = ColorLut::new(Grade { temperature: -100, ..Grade::default() });
        assert!(warm.r[128] > warm.b[128]);
        assert!(cool.b[128] > cool.r[128]);
    }

    #[test]
    fn saturation_zero_is_gray() {
        let lut = ColorLut::new(Profile::Grayscale.grade());
        let out = lut.apply(0xFFE0_4010);
        let (r, g, b) = ((out >> 16) & 255, (out >> 8) & 255, out & 255);
        assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1, "{:x}", out);
    }

    #[test]
    fn contrast_expands_around_midgrey() {
        let hi = ColorLut::new(Profile::HighContrast.grade());
        assert!(hi.r[200] > 200);
        assert!(hi.r[50] < 50);
        assert_eq!(ColorLut::new(Grade::default()).r[128], 128);
    }

    #[test]
    fn scale_same_size_is_copy_and_nearest_upscales_exactly() {
        let src = [1u32, 2, 3, 4];
        let mut d = [0u32; 4];
        scale(&src, 2, 2, &mut d, 2, 2, ScaleQuality::Bilinear);
        assert_eq!(d, src);
        let mut d4 = [0u32; 16];
        scale(&src, 2, 2, &mut d4, 4, 4, ScaleQuality::Nearest);
        assert_eq!(d4, [1, 1, 2, 2, 1, 1, 2, 2, 3, 3, 4, 4, 3, 3, 4, 4]);
    }

    #[test]
    fn bilinear_interpolates_and_preserves_flat_colour() {
        let flat = [0xFF33_6699u32; 9];
        let mut d = [0u32; 25];
        scale(&flat, 3, 3, &mut d, 5, 5, ScaleQuality::Bilinear);
        assert!(d.iter().all(|&p| p == 0xFF33_6699));
        // black|white gradient: middle output pixel is mid-grey
        let src = [0xFF00_0000u32, 0xFFFF_FFFF];
        let mut d = [0u32; 5];
        scale(&src, 2, 1, &mut d, 5, 1, ScaleQuality::Bilinear);
        assert_eq!(d[0], 0xFF00_0000);
        assert_eq!(d[4], 0xFFFF_FFFF);
        let mid = d[2] & 0xFF;
        assert!((120..=135).contains(&mid), "{}", mid);
        // monotonically non-decreasing
        for i in 1..5 {
            assert!((d[i] & 0xFF) >= (d[i - 1] & 0xFF));
        }
    }

    #[test]
    fn scale_down_and_partial_rows() {
        let src: std::vec::Vec<u32> = (0..16).collect();
        let mut d = [0u32; 4];
        scale(&src, 4, 4, &mut d, 2, 2, ScaleQuality::Nearest);
        assert_eq!(d, [0, 2, 8, 10]);
        let mut part = [99u32; 4];
        scale_rows(&src, 4, 4, &mut part, 2, 2, 1, 2, ScaleQuality::Nearest);
        assert_eq!(part, [99, 99, 8, 10]);
    }

    #[test]
    fn pacing_math_and_fps_meter() {
        assert_eq!(frame_budget_ticks(60, 3000), 50_000_000);
        assert_eq!(frame_budget_ticks(165, 3300), 20_000_000);
        assert_eq!(frame_budget_ticks(0, 3000), 0);
        assert_eq!(frame_budget_ticks(REFRESH_UNLIMITED, 3000), 0);
    }

    #[test]
    fn unlimited_is_a_selectable_rate_and_survives_sanitising() {
        assert_eq!(*REFRESH_RATES.last().unwrap(), REFRESH_UNLIMITED);
        assert!(REFRESH_RATES.contains(&60));
        assert_eq!(refresh_label(0), "Unlimited");
        assert_eq!(refresh_label(144), "144 Hz");
        // Only the sentinel escapes the clamp; real rates stay in range.
        assert_eq!(sanitize_refresh(0), 0);
        assert_eq!(sanitize_refresh(1), 24);
        assert_eq!(sanitize_refresh(9999), 360);
        assert_eq!(sanitize_refresh(144), 144);
        // Every listed rate is a fixed point of sanitising.
        assert!(REFRESH_RATES.iter().all(|&r| sanitize_refresh(r) == r));
        let mut m = FpsMeter::new();
        let hz = 1_000_000u64;
        let mut fps = 0;
        // 100 frames, one every 10_000 ticks => 100 fps; the window closes after the 100th.
        for i in 0..=100u64 {
            fps = m.tick(1 + i * 10_000, hz);
        }
        assert!((99..=101).contains(&fps), "fps {}", fps);
    }

    #[test]
    fn presets_are_valid_and_unique() {
        let mut seen = std::vec::Vec::new();
        for &(w, h, _) in PRESETS {
            assert!(validate_size(w, h).is_ok(), "{}x{}", w, h);
            assert!(!seen.contains(&(w, h)));
            seen.push((w, h));
        }
        assert!(REFRESH_RATES.contains(&165));
    }
}
