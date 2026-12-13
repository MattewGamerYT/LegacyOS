//! Procedural wallpapers rendered once into the wallpaper buffer.

use alloc::vec::Vec;

fn lerp(a: (u32, u32, u32), b: (u32, u32, u32), n: i32, d: i32) -> u32 {
    let d = d.max(1);
    let n = n.clamp(0, d);
    let m = |x: u32, y: u32| ((x as i32 * (d - n) + y as i32 * n) / d) as u32;
    0xFF00_0000 | (m(a.0, b.0) << 16) | (m(a.1, b.1) << 8) | m(a.2, b.2)
}

fn rect(px: &mut [u32], w: i32, h: i32, x: i32, y: i32, rw: i32, rh: i32, c: u32) {
    for yy in y.max(0)..(y + rh).min(h) {
        for xx in x.max(0)..(x + rw).min(w) {
            px[(yy * w + xx) as usize] = c;
        }
    }
}

fn blend_px(dst: u32, src: u32, a: u32) -> u32 {
    let inv = 255 - a;
    let r = (((src >> 16) & 255) * a + ((dst >> 16) & 255) * inv) / 255;
    let g = (((src >> 8) & 255) * a + ((dst >> 8) & 255) * inv) / 255;
    let b = ((src & 255) * a + (dst & 255) * inv) / 255;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

pub fn render(px: &mut Vec<u32>, w: i32, h: i32, idx: usize) {
    match idx {
        1 => nebula(px, w, h),
        2 => gradient(px, w, h, (14, 30, 28), (48, 80, 62), (150, 120, 80)),
        3 => gradient(px, w, h, (28, 31, 38), (44, 48, 58), (22, 24, 30)),
        _ => lakefront(px, w, h),
    }
}

fn gradient(px: &mut [u32], w: i32, h: i32, top: (u32, u32, u32), mid: (u32, u32, u32), bot: (u32, u32, u32)) {
    for y in 0..h {
        let c = if y < h / 2 { lerp(top, mid, y, h / 2) } else { lerp(mid, bot, y - h / 2, h - h / 2) };
        for x in 0..w {
            px[(y * w + x) as usize] = c;
        }
    }
}

fn space(px: &mut [u32], w: i32, h: i32) {
    gradient(px, w, h, (6, 8, 22), (18, 16, 46), (40, 24, 66));
    let mut s: u32 = 0x1234_5678;
    for _ in 0..(w * h / 900) {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        let x = (s % w as u32) as i32;
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        let y = (s % h as u32) as i32;
        let b = 120 + (s >> 24) % 135;
        px[(y * w + x) as usize] = 0xFF00_0000 | (b << 16) | (b << 8) | b;
        if b > 220 && x + 1 < w {
            px[(y * w + x + 1) as usize] = 0xFF00_0000 | (b << 16) | (b << 8) | b;
        }
    }
}

/// Dusk lakefront with a skyline and wooden pier posts, in the spirit of the Redox desktop.
fn lakefront(px: &mut [u32], w: i32, h: i32) {
    let horizon = h * 45 / 100;
    for y in 0..horizon {
        let split = horizon * 65 / 100;
        let c = if y < split { lerp((82, 120, 158), (132, 162, 190), y, split) } else { lerp((132, 162, 190), (228, 178, 152), y - split, horizon - split) };
        for x in 0..w {
            px[(y * w + x) as usize] = c;
        }
    }
    let wh = (h - horizon).max(1);
    for y in horizon..h {
        let dy = y - horizon;
        let mut c = if dy < wh / 4 { lerp((185, 165, 162), (108, 134, 156), dy, wh / 4) } else { lerp((108, 134, 156), (48, 72, 94), dy - wh / 4, wh - wh / 4) };
        if y % 7 == 0 {
            c = blend_px(c, 0xFFD2E0EE, 14);
        }
        for x in 0..w {
            px[(y * w + x) as usize] = c;
        }
    }
    let b: [(i32, i32, i32); 20] = [
        (41, 3, 18), (44, 2, 28), (47, 3, 22), (51, 3, 36), (55, 2, 19), (58, 3, 30), (62, 4, 72), (67, 2, 24), (70, 3, 44), (74, 4, 58),
        (79, 3, 34), (83, 3, 26), (87, 3, 40), (91, 2, 20), (94, 4, 48), (18, 2, 14), (21, 3, 20), (26, 2, 12), (31, 2, 16), (35, 3, 19),
    ];
    for (xp, wp, hp) in b {
        let bx = w * xp / 100;
        let bw = (w * wp / 100).max(8);
        let bh = hp * h / 720;
        let by = horizon - bh;
        rect(px, w, h, bx, by, bw, bh, 0xFF1C283A);
        // reflection
        for yy in horizon..(horizon + (bh / 2).max(6)).min(h) {
            for xx in bx.max(0)..(bx + bw).min(w) {
                let i = (yy * w + xx) as usize;
                px[i] = blend_px(px[i], 0xFF1C283A, 60);
            }
        }
        let mut wy = by + 4;
        while wy + 3 < horizon {
            let mut wx = bx + 3;
            while wx + 2 < bx + bw {
                if (wx * 7 + wy * 13) % 5 == 0 {
                    rect(px, w, h, wx, wy, 2, 2, 0xFFF6D48E);
                }
                wx += 5;
            }
            wy += 6;
        }
    }
    let posts: [(i32, i32, i32, i32); 14] = [
        (11, 56, 12, 14), (16, 54, 11, 13), (21, 52, 9, 12), (26, 50, 8, 10), (31, 49, 7, 9), (36, 48, 6, 8), (40, 47, 5, 7),
        (43, 62, 18, 38), (38, 66, 16, 24), (29, 64, 14, 22), (20, 61, 13, 20), (12, 59, 12, 18), (52, 52, 9, 14), (58, 50, 7, 11),
    ];
    for (xp, yp, pw, hp) in posts {
        let x = w * xp / 100;
        let y = h * yp / 100;
        let ph = h * hp / 100;
        rect(px, w, h, x, y, pw, ph, 0xFF181316);
        rect(px, w, h, x, y, pw, 2, 0xFF5C525A);
        rect(px, w, h, x + pw - 2, y, 2, ph, 0xFF423A40);
    }
}

/// Cosmic-cliffs style nebula: orange/rust dust clouds over a deep blue core, with stars.
/// Built from layered integer value-noise so it is real procedural art, not a stored image.
fn hash(x: i32, y: i32, seed: u32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x27d4_eb2d) ^ (y as u32).wrapping_mul(0x1656_67b1) ^ seed.wrapping_mul(0x9e37_79b9);
    h ^= h >> 15;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ (h >> 16)
}

fn vnoise(x: i32, y: i32, cell: i32, seed: u32) -> i32 {
    let (cx, cy) = (x.div_euclid(cell), y.div_euclid(cell));
    let (fx, fy) = (x.rem_euclid(cell), y.rem_euclid(cell));
    let n = |a: i32, b: i32| (hash(a, b, seed) & 0xFFFF) as i32;
    let tx = fx * 256 / cell;
    let ty = fy * 256 / cell;
    let ex = tx * tx / 256 * (768 - 2 * tx) / 256;
    let ey = ty * ty / 256 * (768 - 2 * ty) / 256;
    let top = n(cx, cy) * (256 - ex) / 256 + n(cx + 1, cy) * ex / 256;
    let bot = n(cx, cy + 1) * (256 - ex) / 256 + n(cx + 1, cy + 1) * ex / 256;
    top * (256 - ey) / 256 + bot * ey / 256
}

fn fbm(x: i32, y: i32, seed: u32) -> i32 {
    let mut total = 0;
    let mut amp = 256;
    let mut norm = 0;
    let mut cell = 160;
    for o in 0..5 {
        total += vnoise(x, y, cell, seed + o) * amp / 256;
        norm += amp;
        amp = amp * 11 / 20;
        cell = (cell / 2).max(4);
    }
    total * 256 / norm.max(1) // 0..65535
}

fn nebula(px: &mut [u32], w: i32, h: i32) {
    for y in 0..h {
        for x in 0..w {
            // Domain-warped dust field
            let wx = x + (fbm(x, y, 7) - 32768) / 420;
            let wy = y + (fbm(x + 913, y + 211, 11) - 32768) / 420;
            let d = fbm(wx, wy, 3); // 0..65535 dust density
            let core = {
                let dx = (x - w * 42 / 100) as i64;
                let dy = (y - h * 52 / 100) as i64;
                let r2 = (dx * dx + dy * dy) as i64;
                let rr = ((w as i64 * w as i64) / 9).max(1);
                (255 - (r2 * 255 / rr).min(255)) as i32 // 0..255 glow near the core
            };
            // Palette: deep blue void -> rust orange dust -> bright cream ridges, blue core glow.
            let t = d / 256; // 0..255
            let (mut r, mut g, mut b) = (6 + t / 14, 8 + t / 12, 20 + t / 5);
            let dust = ((t - 96).max(0) * 255 / 160).min(255);
            r += dust * 215 / 255;
            g += dust * 96 / 255;
            b += dust * 28 / 255;
            let ridge = ((t - 200).max(0) * 255 / 55).min(255);
            r += ridge * 40 / 255;
            g += ridge * 90 / 255;
            b += ridge * 90 / 255;
            // blue core
            let cg = core * core / 255;
            r += cg * 30 / 255 * (255 - dust) / 255;
            g += cg * 95 / 255 * (255 - dust) / 255;
            b += cg * 190 / 255;
            px[(y * w + x) as usize] = 0xFF00_0000 | ((r.min(255) as u32) << 16) | ((g.min(255) as u32) << 8) | b.min(255) as u32;
        }
    }
    // Stars: sparse point sources, a few with diffraction spikes.
    for sy in 0..h {
        for sx in 0..w {
            let hh = hash(sx, sy, 99);
            if hh % 1700 == 0 {
                let br = 150 + (hh >> 20) % 105;
                px[(sy * w + sx) as usize] = 0xFF00_0000 | (br << 16) | (br << 8) | br;
            }
        }
    }
    for k in 0..7 {
        let sx = (hash(k, 1, 5) % w as u32) as i32;
        let sy = (hash(k, 2, 5) % (h as u32 * 85 / 100)) as i32;
        for d in -14i32..=14 {
            let a = (255 - d.abs() * 17).max(0) as u32;
            for (x, y) in [(sx + d, sy), (sx, sy + d)] {
                if x >= 0 && y >= 0 && x < w && y < h {
                    let i = (y * w + x) as usize;
                    px[i] = blend_px(px[i], 0xFFFFF2D8, a);
                }
            }
        }
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                let (x, y) = (sx + dx, sy + dy);
                if x >= 0 && y >= 0 && x < w && y < h {
                    px[(y * w + x) as usize] = 0xFFFFFFFF;
                }
            }
        }
    }
}
