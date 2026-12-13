#![no_std]

//! LegacyOS 2D/Surface Graphics Acceleration Library (`liblegacy_gfx.kl`).
//! Provides 64-bit paired-pixel ARGB8888 span fills, alpha compositing,
//! rounded-rectangle masks, and linear gradient rasterization for UEFI GOP / KMS.

#[derive(Debug, Clone, Copy)]
pub struct SurfaceDesc {
    pub ptr: *mut u32,
    pub width: usize,
    pub height: usize,
    pub pitch_pixels: usize,
}

#[inline(always)]
pub fn pack_argb(r: u8, g: u8, b: u8, a: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline(always)]
pub fn blend_argb(dst: u32, src: u32, alpha: u8) -> u32 {
    if alpha == 0 {
        return dst;
    }
    if alpha == 255 {
        return src;
    }
    let a = alpha as u32;
    let inv = 255 - a;
    let r = (((src >> 16) & 0xFF) * a + ((dst >> 16) & 0xFF) * inv) >> 8;
    let g = (((src >> 8) & 0xFF) * a + ((dst >> 8) & 0xFF) * inv) >> 8;
    let b = ((src & 0xFF) * a + (dst & 0xFF) * inv) >> 8;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

/// Fast 64-bit (2 pixels per write) span fill when alignment permits.
///
/// # Safety
/// `row_ptr` must be valid for at least `count` `u32` writes.
#[inline]
pub unsafe fn fill_span_u64(row_ptr: *mut u32, count: usize, color: u32) {
    let mut i = 0usize;
    if ((row_ptr as usize) & 7) != 0 && i < count {
        row_ptr.write_volatile(color);
        i = 1;
    }
    let packed = ((color as u64) << 32) | (color as u64);
    while i + 2 <= count {
        (row_ptr.add(i) as *mut u64).write_volatile(packed);
        i += 2;
    }
    if i < count {
        row_ptr.add(i).write_volatile(color);
    }
}

/// Draws a filled rectangle directly onto a 32-bpp framebuffer surface using 64-bit writes.
///
/// # Safety
/// `surf.ptr` must point to mapped writable framebuffer memory covering `surf.height * surf.pitch_pixels` pixels.
pub unsafe fn fill_rect_fast(surf: &SurfaceDesc, x: usize, y: usize, w: usize, h: usize, color: u32) {
    if x >= surf.width || y >= surf.height || w == 0 || h == 0 {
        return;
    }
    let max_w = w.min(surf.width - x);
    let max_h = h.min(surf.height - y);
    for row in 0..max_h {
        let ptr = surf.ptr.add((y + row) * surf.pitch_pixels + x);
        fill_span_u64(ptr, max_w, color);
    }
}

/// Renders an alpha-blended translucent glass rectangle (for compositor / benchmark validation).
///
/// # Safety
/// `surf.ptr` must point to mapped writable framebuffer memory.
pub unsafe fn fill_rect_alpha(
    surf: &SurfaceDesc,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    color: u32,
    alpha: u8,
) {
    if x >= surf.width || y >= surf.height || w == 0 || h == 0 {
        return;
    }
    let max_w = w.min(surf.width - x);
    let max_h = h.min(surf.height - y);
    for row in 0..max_h {
        let ptr = surf.ptr.add((y + row) * surf.pitch_pixels + x);
        for col in 0..max_w {
            let p = ptr.add(col);
            let bg = *p;
            *p = blend_argb(bg, color, alpha);
        }
    }
}

/// Ultra-fast RAM surface rectangle fill (avoids volatile barrier overhead on CPU backbuffers).
///
/// # Safety
/// `surf.ptr` must point to normal writable system RAM (`surf.height * surf.pitch_pixels` pixels).
#[inline]
pub unsafe fn fill_rect_ram(surf: &SurfaceDesc, x: usize, y: usize, w: usize, h: usize, color: u32) {
    if x >= surf.width || y >= surf.height || w == 0 || h == 0 {
        return;
    }
    let max_w = w.min(surf.width - x);
    let max_h = h.min(surf.height - y);
    for row in 0..max_h {
        let slice = core::slice::from_raw_parts_mut(
            surf.ptr.add((y + row) * surf.pitch_pixels + x),
            max_w,
        );
        slice.fill(color);
    }
}

/// Draws a smooth filled circle at center `(cx, cy)` with radius `r`.
///
/// # Safety
/// `surf.ptr` must point to writable 32-bpp pixel buffer memory.
pub unsafe fn fill_circle(surf: &SurfaceDesc, cx: isize, cy: isize, r: isize, color: u32) {
    if r <= 0 {
        return;
    }
    let r2 = r * r;
    for dy in -r..=r {
        let py = cy + dy;
        if py < 0 || (py as usize) >= surf.height {
            continue;
        }
        let mut span = 0isize;
        while (span + 1) * (span + 1) + dy * dy <= r2 {
            span += 1;
        }
        let x0 = (cx - span).max(0) as usize;
        let x1 = (cx + span + 1).min(surf.width as isize).max(0) as usize;
        if x1 > x0 {
            let row = core::slice::from_raw_parts_mut(
                surf.ptr.add((py as usize) * surf.pitch_pixels + x0),
                x1 - x0,
            );
            row.fill(color);
        }
    }
}

/// Draws an anti-aliased rounded rectangle on a RAM surface using pure integer corner math.
///
/// # Safety
/// `surf.ptr` must point to normal writable 32-bpp RAM (`surf.height * surf.pitch_pixels` pixels).
pub unsafe fn fill_rounded_rect_ram(
    surf: &SurfaceDesc,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
    color: u32,
) {
    if x >= surf.width || y >= surf.height || w == 0 || h == 0 {
        return;
    }
    let max_w = w.min(surf.width - x);
    let max_h = h.min(surf.height - y);
    let r = radius.min(max_w / 2).min(max_h / 2);
    if r == 0 {
        fill_rect_ram(surf, x, y, max_w, max_h, color);
        return;
    }

    let r2 = r as isize;
    let inner_lim = (2 * r2 - 1) * (2 * r2 - 1);
    let outer_lim = (2 * r2 + 1) * (2 * r2 + 1);

    for row in 0..max_h {
        let row_ptr = surf.ptr.add((y + row) * surf.pitch_pixels + x);
        let in_top = row < r;
        let in_bot = row >= max_h - r;
        if !in_top && !in_bot {
            core::slice::from_raw_parts_mut(row_ptr, max_w).fill(color);
            continue;
        }

        let dy = if in_top {
            (r - row) as isize
        } else {
            (row - (max_h - r) + 1) as isize
        };
        let dy2 = (2 * dy - 1) * (2 * dy - 1);

        if max_w > 2 * r {
            core::slice::from_raw_parts_mut(row_ptr.add(r), max_w - 2 * r).fill(color);
        }

        for cx_off in 0..r {
            let dx = (r - cx_off) as isize;
            let dist2 = (2 * dx - 1) * (2 * dx - 1) + dy2;

            // Left corner pixel
            let lx = cx_off;
            // Right corner pixel
            let rx = max_w - 1 - cx_off;

            if dist2 <= inner_lim {
                *row_ptr.add(lx) = color;
                *row_ptr.add(rx) = color;
            } else if dist2 <= outer_lim {
                let bg_l = *row_ptr.add(lx);
                *row_ptr.add(lx) = blend_argb(bg_l, color, 128);
                let bg_r = *row_ptr.add(rx);
                *row_ptr.add(rx) = blend_argb(bg_r, color, 128);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayColorProfile {
    Standard = 0,
    WarmTwilight = 1,
    CoolNight = 2,
    HighContrast = 3,
    Vivid = 4,
}

impl DisplayColorProfile {
    pub fn from_index(idx: u8) -> Self {
        match idx {
            1 => Self::WarmTwilight,
            2 => Self::CoolNight,
            3 => Self::HighContrast,
            4 => Self::Vivid,
            _ => Self::Standard,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Standard => "sRGB Standard",
            Self::WarmTwilight => "Warm Twilight",
            Self::CoolNight => "Cool Night",
            Self::HighContrast => "High Contrast",
            Self::Vivid => "Vivid Wide-Gamut",
        }
    }
}

/// Applies real-time display brightness (20..100%) and color profile grading to a RAM framebuffer.
pub fn apply_display_postprocess(
    pixels: &mut [u32],
    brightness_pct: u8,
    profile: DisplayColorProfile,
) {
    let bright = (brightness_pct.clamp(20, 100) as u32 * 256) / 100;
    if bright == 256 && profile == DisplayColorProfile::Standard {
        return;
    }

    let (r_gain, g_gain, b_gain): (u32, u32, u32) = match profile {
        DisplayColorProfile::Standard => (256, 256, 256),
        DisplayColorProfile::WarmTwilight => (264, 244, 206),
        DisplayColorProfile::CoolNight => (218, 240, 268),
        DisplayColorProfile::HighContrast => (272, 272, 272),
        DisplayColorProfile::Vivid => (268, 258, 268),
    };

    let rs = (r_gain * bright) >> 8;
    let gs = (g_gain * bright) >> 8;
    let bs = (b_gain * bright) >> 8;

    for px in pixels.iter_mut() {
        let v = *px;
        let mut r = ((v >> 16) & 0xFF) * rs >> 8;
        let mut g = ((v >> 8) & 0xFF) * gs >> 8;
        let mut b = (v & 0xFF) * bs >> 8;
        if profile == DisplayColorProfile::HighContrast {
            r = if r > 128 { (r + 12).min(255) } else { r.saturating_sub(12) };
            g = if g > 128 { (g + 12).min(255) } else { g.saturating_sub(12) };
            b = if b > 128 { (b + 12).min(255) } else { b.saturating_sub(12) };
        } else {
            r = r.min(255);
            g = g.min(255);
            b = b.min(255);
        }
        *px = 0xFF00_0000 | (r << 16) | (g << 8) | b;
    }
}

#[no_mangle]
pub extern "C" fn gfx_blend_pixel(dst: u32, src: u32, alpha: u8) -> u32 {
    blend_argb(dst, src, alpha)
}

#[no_mangle]
pub extern "C" fn gfx_abi_version() -> u32 {
    0x0001_0000
}
