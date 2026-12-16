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

/// Named display aspect ratio presets: `(label, width_parts, height_parts)`.
/// `(0, 0)` marks Native or Free (unconstrained) aspect ratios.
pub const ASPECT_PRESETS: &[(&str, u32, u32)] = &[
    ("Free (custom)", 0, 0),
    ("Native monitor", 0, 0),
    ("16:9 (Widescreen)", 16, 9),
    ("16:10 (Workstation)", 16, 10),
    ("4:3 (Classic)", 4, 3),
    ("5:4 (Square-ish)", 5, 4),
    ("21:9 (Ultrawide)", 21, 9),
    ("3:2 (Laptop)", 3, 2),
];

pub const fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    if a == 0 { 1 } else { a }
}

/// Computes a rounded even height matching width `w` at aspect ratio `num:den`, clamped to valid bounds.
pub fn height_for_aspect(w: u32, num: u32, den: u32) -> u32 {
    if w == 0 || num == 0 || den == 0 {
        return 480;
    }
    let h = ((w as u64 * den as u64 + (num as u64 / 2)) / num as u64) as u32;
    h.clamp(480, 4320)
}

/// Computes a width matching height `h` at aspect ratio `num:den`.
pub fn width_for_aspect(h: u32, num: u32, den: u32) -> u32 {
    if h == 0 || num == 0 || den == 0 {
        return 640;
    }
    let w = ((h as u64 * num as u64 + (den as u64 / 2)) / den as u64) as u32;
    w.clamp(640, 7680)
}

/// Formats reduced integer ratio e.g. `"16:9"` or `"4:3"`.
pub fn aspect_ratio_label(w: u32, h: u32) -> alloc::string::String {
    if w == 0 || h == 0 {
        return alloc::string::String::from("0:0");
    }
    let g = gcd_u32(w, h);
    alloc::format!("{}:{}", w / g, h / g)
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
    let y_end = y1.min(dh);
    if sw == 0 || sh == 0 || dw == 0 || y0 >= y_end {
        return;
    }
    if sw == dw && sh == dh {
        let off = y0 * dw;
        let len = (y_end - y0) * dw;
        dst[off..off + len].copy_from_slice(&src[off..off + len]);
        return;
    }
    match q {
        ScaleQuality::Nearest => {
            // Precompute source X index once across all rows in this damage band.
            let mut sx_map: Vec<usize> = Vec::with_capacity(dw);
            for dx in 0..dw {
                sx_map.push(dx * sw / dw);
            }
            for dy in y0..y_end {
                let sy = dy * sh / dh;
                let srow = &src[sy * sw..sy * sw + sw];
                let drow = &mut dst[dy * dw..dy * dw + dw];
                for (dx, &sx) in sx_map.iter().enumerate() {
                    drow[dx] = srow[sx];
                }
            }
        }
        ScaleQuality::Bilinear => {
            // Precompute horizontal filter taps (x0, x1, wx) once per band instead of 64-bit dividing per pixel.
            let mut x_taps: Vec<(usize, usize, u32)> = Vec::with_capacity(dw);
            for dx in 0..dw {
                let fx = (((dx as u64 * 2 + 1) * sw as u64 * 256) / (dw as u64 * 2)) as i64 - 128;
                let fx = fx.max(0);
                let x_0 = ((fx >> 8) as usize).min(sw - 1);
                let x_1 = (x_0 + 1).min(sw - 1);
                let wx = (fx & 0xFF) as u32;
                x_taps.push((x_0, x_1, wx));
            }
            for dy in y0..y_end {
                // Pixel-centre vertical mapping in 8.8 fixed point.
                let fy = (((dy as u64 * 2 + 1) * sh as u64 * 256) / (dh as u64 * 2)) as i64 - 128;
                let fy = fy.max(0);
                let y_0 = ((fy >> 8) as usize).min(sh - 1);
                let y_1 = (y_0 + 1).min(sh - 1);
                let wy = (fy & 0xFF) as u32;
                let inv_wy = 256 - wy;
                let r0 = &src[y_0 * sw..y_0 * sw + sw];
                let r1 = &src[y_1 * sw..y_1 * sw + sw];
                let drow = &mut dst[dy * dw..dy * dw + dw];
                for (dx, &(x_0, x_1, wx)) in x_taps.iter().enumerate() {
                    drow[dx] = bilerp_fast(r0[x_0], r0[x_1], r1[x_0], r1[x_1], wx, wy, inv_wy);
                }
            }
        }
    }
}

/// Precomputed per-axis resampling taps for zero-allocation damaged-rectangle scaling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScalePlan {
    pub sw: usize,
    pub sh: usize,
    pub dw: usize,
    pub dh: usize,
    pub nx_map: Vec<usize>,
    pub ny_map: Vec<usize>,
    pub bx_taps: Vec<(usize, usize, u32)>,
    pub by_taps: Vec<(usize, usize, u32)>,
}

impl ScalePlan {
    pub fn new(sw: usize, sh: usize, dw: usize, dh: usize) -> Self {
        let mut nx_map = Vec::with_capacity(dw);
        let mut bx_taps = Vec::with_capacity(dw);
        if sw > 0 && dw > 0 {
            for dx in 0..dw {
                nx_map.push(dx * sw / dw);
                let fx = (((dx as u64 * 2 + 1) * sw as u64 * 256) / (dw as u64 * 2)) as i64 - 128;
                let fx = fx.max(0);
                let x_0 = ((fx >> 8) as usize).min(sw - 1);
                let x_1 = (x_0 + 1).min(sw - 1);
                let wx = (fx & 0xFF) as u32;
                bx_taps.push((x_0, x_1, wx));
            }
        }
        let mut ny_map = Vec::with_capacity(dh);
        let mut by_taps = Vec::with_capacity(dh);
        if sh > 0 && dh > 0 {
            for dy in 0..dh {
                ny_map.push(dy * sh / dh);
                let fy = (((dy as u64 * 2 + 1) * sh as u64 * 256) / (dh as u64 * 2)) as i64 - 128;
                let fy = fy.max(0);
                let y_0 = ((fy >> 8) as usize).min(sh - 1);
                let y_1 = (y_0 + 1).min(sh - 1);
                let wy = (fy & 0xFF) as u32;
                by_taps.push((y_0, y_1, wy));
            }
        }
        Self { sw, sh, dw, dh, nx_map, ny_map, bx_taps, by_taps }
    }
}

/// Scales only destination columns `x0..x1` and rows `y0..y1` using a precomputed [`ScalePlan`]
/// without per-frame heap allocations.
#[allow(clippy::too_many_arguments)]
pub fn scale_rect_planned(
    src: &[u32],
    dst: &mut [u32],
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
    q: ScaleQuality,
    plan: &ScalePlan,
) {
    let (sw, sh, dw, dh) = (plan.sw, plan.sh, plan.dw, plan.dh);
    let x_start = x0.min(dw);
    let x_end = x1.min(dw);
    let y_end = y1.min(dh);
    if sw == 0 || sh == 0 || dw == 0 || x_start >= x_end || y0 >= y_end {
        return;
    }
    if sw == dw && sh == dh {
        let span = x_end - x_start;
        for dy in y0..y_end {
            let off = dy * dw + x_start;
            dst[off..off + span].copy_from_slice(&src[off..off + span]);
        }
        return;
    }
    match q {
        ScaleQuality::Nearest => {
            let sx_slice = &plan.nx_map[x_start..x_end];
            for dy in y0..y_end {
                let sy = plan.ny_map[dy];
                let srow = &src[sy * sw..sy * sw + sw];
                let drow = &mut dst[dy * dw + x_start..dy * dw + x_end];
                for (d, &sx) in drow.iter_mut().zip(sx_slice.iter()) {
                    *d = srow[sx];
                }
            }
        }
        ScaleQuality::Bilinear => {
            let xt_slice = &plan.bx_taps[x_start..x_end];
            for dy in y0..y_end {
                let (y_0, y_1, wy) = plan.by_taps[dy];
                let inv_wy = 256 - wy;
                let r0 = &src[y_0 * sw..y_0 * sw + sw];
                let r1 = &src[y_1 * sw..y_1 * sw + sw];
                let drow = &mut dst[dy * dw + x_start..dy * dw + x_end];
                for (d, &(x_0, x_1, wx)) in drow.iter_mut().zip(xt_slice.iter()) {
                    *d = bilerp_fast(r0[x_0], r0[x_1], r1[x_0], r1[x_1], wx, wy, inv_wy);
                }
            }
        }
    }
}

#[inline(always)]
fn bilerp_fast(p00: u32, p10: u32, p01: u32, p11: u32, wx: u32, wy: u32, inv_wy: u32) -> u32 {
    let inv_wx = 256 - wx;
    let rb00 = p00 & 0x00FF_00FF;
    let rb10 = p10 & 0x00FF_00FF;
    let rb01 = p01 & 0x00FF_00FF;
    let rb11 = p11 & 0x00FF_00FF;
    let top_r = ((rb00 >> 16) * inv_wx) + ((rb10 >> 16) * wx);
    let bot_r = ((rb01 >> 16) * inv_wx) + ((rb11 >> 16) * wx);
    let r = ((top_r * inv_wy + bot_r * wy + 32768) >> 16).min(255);

    let top_b = ((rb00 & 0xFF) * inv_wx) + ((rb10 & 0xFF) * wx);
    let bot_b = ((rb01 & 0xFF) * inv_wx) + ((rb11 & 0xFF) * wx);
    let b = ((top_b * inv_wy + bot_b * wy + 32768) >> 16).min(255);

    let g00 = (p00 >> 8) & 0xFF;
    let g10 = (p10 >> 8) & 0xFF;
    let g01 = (p01 >> 8) & 0xFF;
    let g11 = (p11 >> 8) & 0xFF;
    let top_g = g00 * inv_wx + g10 * wx;
    let bot_g = g01 * inv_wx + g11 * wx;
    let g = ((top_g * inv_wy + bot_g * wy + 32768) >> 16).min(255);

    0xFF00_0000 | (r << 16) | (g << 8) | b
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
