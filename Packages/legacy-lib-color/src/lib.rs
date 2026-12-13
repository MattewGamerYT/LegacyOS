#![no_std]

//! LegacyOS colour library (`liblegacy_color.kl`): packed ARGB helpers, sRGB<->linear (integer LUT),
//! HSV/HSL conversion, alpha compositing with correct rounding, luminance and WCAG contrast.

pub const COLOR_ABI_VERSION: u32 = 0x0001_0000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
    pub const fn from_argb(v: u32) -> Self {
        Self { a: (v >> 24) as u8, r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
    }
    pub const fn to_argb(self) -> u32 {
        ((self.a as u32) << 24) | ((self.r as u32) << 16) | ((self.g as u32) << 8) | self.b as u32
    }
}

#[inline]
fn div255(x: u32) -> u32 {
    (x + 128 + ((x + 128) >> 8)) >> 8
}

/// Source-over compositing of straight-alpha `src` onto an opaque `dst`.
pub fn over_opaque(dst: Rgba, src: Rgba) -> Rgba {
    let a = src.a as u32;
    let m = |s: u8, d: u8| div255(s as u32 * a + d as u32 * (255 - a)) as u8;
    Rgba { r: m(src.r, dst.r), g: m(src.g, dst.g), b: m(src.b, dst.b), a: 255 }
}

/// Source-over for two straight-alpha colours.
pub fn over(dst: Rgba, src: Rgba) -> Rgba {
    let sa = src.a as u32;
    let da = dst.a as u32;
    let out_a = sa + div255(da * (255 - sa));
    if out_a == 0 {
        return Rgba::new(0, 0, 0, 0);
    }
    let ch = |s: u8, d: u8| {
        let num = s as u32 * sa * 255 + d as u32 * da * (255 - sa);
        (num / (out_a * 255)).min(255) as u8
    };
    Rgba { r: ch(src.r, dst.r), g: ch(src.g, dst.g), b: ch(src.b, dst.b), a: out_a.min(255) as u8 }
}

/// sRGB (8-bit) -> linear light (0..=65535), integer-only.
///
/// Uses the standard two-piece transfer curve. The 2.4 exponent is evaluated as
/// `base^2 * base^0.4`, where `base^0.4` is the fifth root of `base^2`, found by bisection.
pub fn srgb_to_linear_u16(c: u8) -> u16 {
    let cf = c as u64 * 65535 / 255;
    if cf <= 2651 {
        return (cf * 1000 / 12920) as u16;
    }
    let base = ((cf + 3604) * 65535) / 69139; // (c + 0.055) / 1.055 in Q16
    let b2 = base * base / 65535;
    let (mut lo, mut hi) = (0u64, 65535u64);
    for _ in 0..20 {
        let mid = (lo + hi) / 2;
        let m2 = mid * mid / 65535;
        let m4 = m2 * m2 / 65535;
        let m5 = m4 * mid / 65535;
        if m5 < b2 {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    (b2 * lo / 65535).min(65535) as u16
}

/// Relative luminance in 0..=65535.
pub fn luminance(c: Rgba) -> u32 {
    let r = srgb_to_linear_u16(c.r) as u64;
    let g = srgb_to_linear_u16(c.g) as u64;
    let b = srgb_to_linear_u16(c.b) as u64;
    ((r * 2126 + g * 7152 + b * 722) / 10000) as u32
}

/// WCAG contrast ratio times 100 (e.g. 450 = 4.5:1).
pub fn contrast_x100(a: Rgba, b: Rgba) -> u32 {
    let (la, lb) = (luminance(a) as u64, luminance(b) as u64);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    // (hi + 0.05) / (lo + 0.05) with 0.05 = 3277 in Q16
    ((hi + 3277) * 100 / (lo + 3277)) as u32
}

/// RGB -> HSV with H in 0..360, S and V in 0..=100.
pub fn rgb_to_hsv(c: Rgba) -> (u16, u8, u8) {
    let (r, g, b) = (c.r as i32, c.g as i32, c.b as i32);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let v = (max * 100 + 127) / 255;
    if max == 0 {
        return (0, 0, 0);
    }
    let s = (d * 100 + max / 2) / max;
    if d == 0 {
        return (0, s as u8, v as u8);
    }
    let h6 = if max == r {
        ((g - b) * 60) / d
    } else if max == g {
        120 + ((b - r) * 60) / d
    } else {
        240 + ((r - g) * 60) / d
    };
    (h6.rem_euclid(360) as u16, s as u8, v as u8)
}

pub fn hsv_to_rgb(h: u16, s: u8, v: u8) -> Rgba {
    let (h, s, v) = ((h % 360) as i32, s.min(100) as i32, v.min(100) as i32);
    let vv = v * 255 / 100;
    let c = vv * s / 100;
    let hp = h / 60;
    let f = (h % 60) * 255 / 60;
    let m = vv - c;
    let x_up = c * f / 255;
    let x_dn = c - x_up;
    let (r, g, b) = match hp {
        0 => (c, x_up, 0),
        1 => (x_dn, c, 0),
        2 => (0, c, x_up),
        3 => (0, x_dn, c),
        4 => (x_up, 0, c),
        _ => (c, 0, x_dn),
    };
    Rgba::new((r + m) as u8, (g + m) as u8, (b + m) as u8, 255)
}

/// Linear interpolation of packed ARGB colours, `t` in 0..=256.
pub fn mix(a: u32, b: u32, t: u32) -> u32 {
    let t = t.min(256);
    let ch = |s: u32| ((((a >> s) & 255) * (256 - t) + ((b >> s) & 255) * t) >> 8) & 255;
    (ch(24) << 24) | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

#[no_mangle]
pub extern "C" fn color_abi_version() -> u32 {
    COLOR_ABI_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argb_roundtrip() {
        let c = Rgba::from_argb(0x80_11_22_33);
        assert_eq!(c, Rgba::new(0x11, 0x22, 0x33, 0x80));
        assert_eq!(c.to_argb(), 0x80112233);
    }

    #[test]
    fn compositing_edges() {
        let d = Rgba::new(10, 20, 30, 255);
        assert_eq!(over_opaque(d, Rgba::new(200, 100, 50, 255)), Rgba::new(200, 100, 50, 255));
        assert_eq!(over_opaque(d, Rgba::new(200, 100, 50, 0)), d);
        let half = over_opaque(Rgba::new(0, 0, 0, 255), Rgba::new(255, 255, 255, 128));
        assert!((half.r as i32 - 128).abs() <= 1);
        assert_eq!(over(Rgba::new(0, 0, 0, 0), Rgba::new(9, 9, 9, 0)).a, 0);
    }

    #[test]
    fn srgb_linearisation_matches_reference() {
        for c in (0u32..=255).step_by(5) {
            let x = c as f64 / 255.0;
            let want = if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) };
            let got = srgb_to_linear_u16(c as u8) as f64 / 65535.0;
            assert!((want - got).abs() < 0.002, "c={} want {} got {}", c, want, got);
        }
    }

    #[test]
    fn wcag_contrast() {
        let black = Rgba::new(0, 0, 0, 255);
        let white = Rgba::new(255, 255, 255, 255);
        let c = contrast_x100(black, white);
        assert!((c as i32 - 2100).abs() <= 25, "black/white contrast {}", c);
        assert_eq!(contrast_x100(white, white), 100);
    }

    #[test]
    fn hsv_roundtrip() {
        for (r, g, b) in [(255u8, 0u8, 0u8), (0, 255, 0), (0, 0, 255), (255, 255, 0), (128, 64, 200), (10, 10, 10)] {
            let (h, s, v) = rgb_to_hsv(Rgba::new(r, g, b, 255));
            let back = hsv_to_rgb(h, s, v);
            assert!((back.r as i32 - r as i32).abs() <= 6 && (back.g as i32 - g as i32).abs() <= 6 && (back.b as i32 - b as i32).abs() <= 6, "{:?} -> {:?}", (r, g, b), back);
        }
        assert_eq!(rgb_to_hsv(Rgba::new(255, 0, 0, 255)), (0, 100, 100));
        assert_eq!(rgb_to_hsv(Rgba::new(0, 0, 0, 255)), (0, 0, 0));
    }

    #[test]
    fn mix_endpoints() {
        assert_eq!(mix(0xFF000000, 0xFFFFFFFF, 0), 0xFF000000);
        assert_eq!(mix(0xFF000000, 0xFFFFFFFF, 256), 0xFFFFFFFF);
    }
}
