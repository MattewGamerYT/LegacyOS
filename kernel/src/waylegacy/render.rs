//! WayLegacy renderer: damage-clipped compositing into a RAM backbuffer, then
//! row-wise present to the linear framebuffer. Draws wallpaper, window shadows,
//! rounded decorated frames, client buffers (with ARGB blending), and the cursor.

use super::compositor::*;
use super::server::{surface_state, BufferSnapshot, Client};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use legacy_lib_display::{letterbox, ColorLut, Grade, Placement, ScalePlan, ScaleQuality};
use legacy_lib_wayland::Rect;

pub struct Renderer {
    pub w: i32,
    pub h: i32,
    pub back: Vec<u32>,
    pub wallpaper: Vec<u32>,
    fb: *mut u32,
    fb_pitch_px: usize,
    /// Real scanout size (the framebuffer the firmware gave us).
    pub native_w: i32,
    pub native_h: i32,
    quality: ScaleQuality,
    grade: Grade,
    lut: ColorLut,
    graded: bool,
    keep_aspect: bool,
    /// Single-row burst buffer for graded/scaled scanline writes into uncached VRAM.
    row_scratch: Vec<u32>,
    place: Placement,
    plan: Option<ScalePlan>,
}

unsafe impl Send for Renderer {}

#[inline(always)]
fn blend(dst: u32, src: u32, a: u32) -> u32 {
    if a >= 255 {
        return src | 0xFF00_0000;
    }
    if a == 0 {
        return dst;
    }
    let inv = 255 - a;
    let vr = ((src >> 16) & 255) * a + ((dst >> 16) & 255) * inv + 128;
    let vg = ((src >> 8) & 255) * a + ((dst >> 8) & 255) * inv + 128;
    let vb = (src & 255) * a + (dst & 255) * inv + 128;
    let r = (vr + (vr >> 8)) >> 8;
    let g = (vg + (vg >> 8)) >> 8;
    let b = (vb + (vb >> 8)) >> 8;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

impl Renderer {
    pub fn new(fb: *mut u32, w: i32, h: i32, pitch_px: usize) -> Option<Self> {
        let n = (w as usize) * (h as usize);
        let mut back = Vec::new();
        let mut wall = Vec::new();
        back.try_reserve_exact(n).ok()?;
        wall.try_reserve_exact(n).ok()?;
        back.resize(n, 0);
        wall.resize(n, 0);
        let mut row_scratch = Vec::new();
        row_scratch.try_reserve_exact(w as usize).ok()?;
        row_scratch.resize(w as usize, 0);
        Some(Self {
            w,
            h,
            back,
            wallpaper: wall,
            fb,
            fb_pitch_px: pitch_px,
            native_w: w,
            native_h: h,
            quality: ScaleQuality::Bilinear,
            grade: Grade::default(),
            lut: ColorLut::new(Grade::default()),
            graded: false,
            keep_aspect: true,
            row_scratch,
            place: Placement { x: 0, y: 0, w: w as u32, h: h as u32 },
            plan: None,
        })
    }

    /// Changes the render size. Reallocates the scene buffers; the caller must repaint everything.
    pub fn set_render_size(&mut self, rw: i32, rh: i32) -> bool {
        let n = (rw as usize) * (rh as usize);
        let mut back = Vec::new();
        let mut wall = Vec::new();
        if back.try_reserve_exact(n).is_err() || wall.try_reserve_exact(n).is_err() {
            return false;
        }
        back.resize(n, 0);
        wall.resize(n, 0);
        self.back = back;
        self.wallpaper = wall;
        self.w = rw;
        self.h = rh;
        self.update_output_mode();
        true
    }

    pub fn set_output(&mut self, quality: ScaleQuality, grade: Grade, keep_aspect: bool) {
        let aspect_changed = self.keep_aspect != keep_aspect;
        self.quality = quality;
        if self.grade != grade {
            self.grade = grade;
            self.graded = !grade.is_identity();
            self.lut = ColorLut::new(grade);
        }
        self.keep_aspect = keep_aspect;
        if aspect_changed {
            self.update_output_mode();
        }
    }

    fn scaling(&self) -> bool {
        self.w != self.native_w || self.h != self.native_h
    }

    fn update_output_mode(&mut self) {
        self.place = if self.keep_aspect {
            letterbox(self.w as u32, self.h as u32, self.native_w as u32, self.native_h as u32)
        } else {
            Placement { x: 0, y: 0, w: self.native_w as u32, h: self.native_h as u32 }
        };
        self.plan = if self.scaling() {
            Some(ScalePlan::new(self.w as usize, self.h as usize, self.place.w as usize, self.place.h as usize))
        } else {
            None
        };
        // Clear the whole scanout once so letterbox bars are black, not stale pixels.
        for y in 0..self.native_h as usize {
            unsafe { core::ptr::write_bytes(self.fb.add(y * self.fb_pitch_px), 0, self.native_w as usize) };
        }
    }

    /// Maps a native screen coordinate to render coordinates (for the pointer).
    pub fn to_render(&self, x: i32, y: i32) -> (i32, i32) {
        if !self.scaling() {
            return (x, y);
        }
        let p = self.place;
        let rx = ((x - p.x as i32).max(0) as i64 * self.w as i64 / p.w.max(1) as i64) as i32;
        let ry = ((y - p.y as i32).max(0) as i64 * self.h as i64 / p.h.max(1) as i64) as i32;
        (rx.clamp(0, self.w - 1), ry.clamp(0, self.h - 1))
    }

    #[inline]
    fn clip(&self, r: Rect) -> Rect {
        r.intersect(&Rect::new(0, 0, self.w, self.h))
    }

    fn fill(&mut self, r: Rect, clip: &Rect, color: u32) {
        let r = self.clip(r).intersect(clip);
        if r.is_empty() {
            return;
        }
        for y in r.y..r.bottom() {
            let o = (y * self.w) as usize;
            self.back[o + r.x as usize..o + r.right() as usize].fill(color | 0xFF00_0000);
        }
    }

    fn fill_alpha(&mut self, r: Rect, clip: &Rect, color: u32, a: u32) {
        let r = self.clip(r).intersect(clip);
        if r.is_empty() {
            return;
        }
        for y in r.y..r.bottom() {
            let o = (y * self.w) as usize;
            for x in r.x..r.right() {
                let i = o + x as usize;
                self.back[i] = blend(self.back[i], color, a);
            }
        }
    }

    /// Rounded-rect coverage for pixel (px,py) inside a rect of size (w,h) with radius r: 0..255.
    fn corner_cov(px: i32, py: i32, w: i32, h: i32, r: i32) -> u32 {
        if r <= 0 {
            return 255;
        }
        let cx = if px < r { r - px } else if px >= w - r { px - (w - r - 1) } else { 0 };
        let cy = if py < r { r - py } else if py >= h - r { py - (h - r - 1) } else { 0 };
        if cx == 0 || cy == 0 {
            return 255;
        }
        // distance^2 of pixel centre from corner circle centre, scaled by 4.
        let dx = 2 * cx - 1;
        let dy = 2 * cy - 1;
        let d2 = dx * dx + dy * dy;
        let r2 = 4 * r * r;
        if d2 <= r2 - 4 * r {
            255
        } else if d2 >= r2 + 4 * r {
            0
        } else {
            let t = (r2 + 4 * r - d2) as u32;
            (t * 255 / (8 * r as u32)).min(255)
        }
    }

    fn fill_rounded(&mut self, r: Rect, rad: i32, clip: &Rect, color: u32, alpha: u32) {
        let vis = self.clip(r).intersect(clip);
        if vis.is_empty() || alpha == 0 {
            return;
        }
        let solid_col = color | 0xFF00_0000;
        let vw = vis.w as usize;
        for y in vis.y..vis.bottom() {
            let o = (y * self.w) as usize;
            let ly = y - r.y;
            if rad <= 0 || (ly >= rad && ly < r.h - rad) {
                let row = &mut self.back[o + vis.x as usize..o + vis.x as usize + vw];
                if alpha >= 255 {
                    row.fill(solid_col);
                } else {
                    for px in row.iter_mut() {
                        *px = blend(*px, color, alpha);
                    }
                }
                continue;
            }
            for x in vis.x..vis.right() {
                let cov = Self::corner_cov(x - r.x, ly, r.w, r.h, rad);
                if cov == 0 {
                    continue;
                }
                let a = cov * alpha / 255;
                let i = o + x as usize;
                self.back[i] = blend(self.back[i], color, a);
            }
        }
    }

    pub fn draw_text(&mut self, x: i32, y: i32, s: &str, color: u32, clip: &Rect) {
        let mut cx = x;
        for b in s.bytes() {
            if cx + 8 > clip.x && cx < clip.right() {
                let g = crate::fb_console::glyph_8x16(b);
                for (ry, bits) in g.iter().enumerate() {
                    let py = y + ry as i32;
                    if py < clip.y || py >= clip.bottom() || py < 0 || py >= self.h {
                        continue;
                    }
                    for rx in 0..8 {
                        if bits & (0x80 >> rx) != 0 {
                            let px = cx + rx;
                            if px >= clip.x && px < clip.right() && px >= 0 && px < self.w {
                                self.back[(py * self.w + px) as usize] = color | 0xFF00_0000;
                            }
                        }
                    }
                }
            }
            cx += 8;
        }
    }

    fn blit_client(&mut self, content: &BufferSnapshot, dst: Rect, clip: &Rect) {
        let vis = self.clip(Rect::new(dst.x, dst.y, content.width.min(dst.w), content.height.min(dst.h))).intersect(clip);
        if vis.is_empty() {
            return;
        }
        let data = content.pool.data.lock();
        let sx0 = (vis.x - dst.x) as usize;
        let vis_w = vis.w as usize;
        for y in vis.y..vis.bottom() {
            let sy = (y - dst.y) as usize;
            let row_base = content.offset_words + sy * content.stride_words + sx0;
            if row_base >= data.len() {
                continue;
            }
            let count = (data.len() - row_base).min(vis_w);
            let dro = (y * self.w + vis.x) as usize;
            let src_row = &data[row_base..row_base + count];
            let dst_row = &mut self.back[dro..dro + count];
            if content.has_alpha {
                for (d, &s) in dst_row.iter_mut().zip(src_row.iter()) {
                    let a = s >> 24;
                    if a == 255 {
                        *d = s;
                    } else if a != 0 {
                        *d = blend(*d, s, a);
                    }
                }
            } else {
                for (d, &s) in dst_row.iter_mut().zip(src_row.iter()) {
                    *d = s | 0xFF00_0000;
                }
            }
        }
    }

    fn draw_shadow(&mut self, f: Rect, clip: &Rect, strong: bool) {
        // Soft, short drop shadow like Orbital (only the 4 outer border strips around `f`).
        let layers = if strong { 5 } else { 3 };
        let a = if strong { 14 } else { 9 };
        for i in 0..layers {
            let g = layers - i;
            let r = Rect::new(f.x - g + 1, f.y - g + 3, f.w + 2 * g - 2, f.h + 2 * g);
            if f.y > r.y {
                self.fill_alpha(Rect::new(r.x, r.y, r.w, f.y - r.y), clip, 0x000000, a);
            }
            if r.bottom() > f.bottom() {
                self.fill_alpha(Rect::new(r.x, f.bottom(), r.w, r.bottom() - f.bottom()), clip, 0x000000, a);
            }
            if f.x > r.x {
                self.fill_alpha(Rect::new(r.x, f.y, f.x - r.x, f.h), clip, 0x000000, a);
            }
            if r.right() > f.right() {
                self.fill_alpha(Rect::new(f.right(), f.y, r.right() - f.right(), f.h), clip, 0x000000, a);
            }
        }
    }

    fn draw_window(&mut self, win: &Window, active: bool, content: Option<&Arc<BufferSnapshot>>, clip: &Rect) {
        let f = win.frame;
        self.draw_shadow(f, clip, active);
        // 1px border, flat title bar, flat content.
        self.fill(f, clip, COL_BORDER);
        let title = Rect::new(f.x + 1, f.y + 1, f.w - 2, TITLE_H - 1);
        let tcol = if active { COL_TITLE_ACTIVE } else { COL_TITLE_INACTIVE };
        self.fill(title, clip, tcol);
        let content_rect = win.content_rect();
        self.fill(content_rect, clip, 0x000000);
        if let Some(c) = content {
            self.blit_client(c, content_rect, clip);
        }
        // Centered title text.
        let tw = win.title.len() as i32 * 8;
        let tx = f.x + ((f.w - tw) / 2).max(8);
        let tclip = Rect::new(f.x + 8, f.y, f.w - 80, TITLE_H).intersect(clip);
        if !tclip.is_empty() {
            let col = if active { 0xF2F2F2 } else { 0x8E8E93 };
            self.draw_text(tx, f.y + 4, &win.title, col, &tclip);
        }
        // Round window buttons: minimise (amber), maximise (green), close (red).
        for (r, c) in [(win.min_rect(), 0xFFBD2E), (win.max_rect(), 0x28C940), (win.close_rect(), 0xFF5F57)] {
            let col = if active { c } else { 0x59595C };
            self.fill_rounded(r, 7, clip, col, 255);
        }
    }

    /// Presents a damaged render-space rectangle: scale it into the scanout, colour grade it, and
    /// write only the affected scanout pixels.
    pub fn present_rect(&mut self, r: Rect) {
        let r = self.clip(r);
        if r.is_empty() {
            return;
        }
        if !self.scaling() {
            let rw = r.w as usize;
            if !self.graded {
                for y in r.y..r.bottom() {
                    unsafe {
                        let src = self.back.as_ptr().add((y * self.w + r.x) as usize);
                        let dst = self.fb.add(y as usize * self.fb_pitch_px + r.x as usize);
                        core::ptr::copy_nonoverlapping(src, dst, rw);
                    }
                }
            } else {
                if self.row_scratch.len() < rw {
                    self.row_scratch.resize(rw, 0);
                }
                let scratch = &mut self.row_scratch[..rw];
                for y in r.y..r.bottom() {
                    let off = (y * self.w + r.x) as usize;
                    let src_row = &self.back[off..off + rw];
                    for (d, &px) in scratch.iter_mut().zip(src_row.iter()) {
                        *d = self.lut.apply(px);
                    }
                    unsafe {
                        let dst = self.fb.add(y as usize * self.fb_pitch_px + r.x as usize);
                        core::ptr::copy_nonoverlapping(scratch.as_ptr(), dst, rw);
                    }
                }
            }
            return;
        }
        let p = self.place;
        // Destination rectangle covering the damaged source pixels (+1 px margin for the filter).
        let sx0 = (r.x - 1).max(0) as u64;
        let sx1 = ((r.right() + 1).min(self.w)) as u64;
        let sy0 = (r.y - 1).max(0) as u64;
        let sy1 = ((r.bottom() + 1).min(self.h)) as u64;
        let (dw, dh) = (p.w as u64, p.h as u64);
        let (sw, sh) = (self.w as u64, self.h as u64);
        let max_dx = (p.x as u64 + dw).min(self.native_w as u64);
        let max_dy = (p.y as u64 + dh).min(self.native_h as u64);
        let dx0 = (p.x as u64 + sx0 * dw / sw).min(max_dx);
        let dx1 = (p.x as u64 + (sx1 * dw + sw - 1) / sw).min(max_dx);
        let dy0 = (p.y as u64 + sy0 * dh / sh).min(max_dy);
        let dy1 = (p.y as u64 + (sy1 * dh + sh - 1) / sh).min(max_dy);
        if dx1 <= dx0 || dy1 <= dy0 {
            return;
        }
        let (row0, row1) = ((dy0 - p.y as u64) as usize, (dy1 - p.y as u64).min(p.h as u64) as usize);
        let (c0, c1) = ((dx0 - p.x as u64) as usize, (dx1 - p.x as u64).min(p.w as u64) as usize);
        if c1 <= c0 || row1 <= row0 {
            return;
        }
        let cw = c1 - c0;
        if self.row_scratch.len() < cw {
            self.row_scratch.resize(cw, 0);
        }
        let plan = self.plan.get_or_insert_with(|| {
            ScalePlan::new(self.w as usize, self.h as usize, p.w as usize, p.h as usize)
        });
        let sw_u = plan.sw;
        let scratch = &mut self.row_scratch[..cw];
        match self.quality {
            ScaleQuality::Nearest => {
                let sx_slice = &plan.nx_map[c0..c1];
                for oy in row0..row1 {
                    let sy = plan.ny_map[oy];
                    let srow = &self.back[sy * sw_u..sy * sw_u + sw_u];
                    if !self.graded {
                        for (d, &sx) in scratch.iter_mut().zip(sx_slice.iter()) {
                            *d = srow[sx];
                        }
                    } else {
                        for (d, &sx) in scratch.iter_mut().zip(sx_slice.iter()) {
                            *d = self.lut.apply(srow[sx]);
                        }
                    }
                    let dst_y = p.y as usize + oy;
                    unsafe {
                        let dst = self.fb.add(dst_y * self.fb_pitch_px + p.x as usize + c0);
                        core::ptr::copy_nonoverlapping(scratch.as_ptr(), dst, cw);
                    }
                }
            }
            ScaleQuality::Bilinear => {
                let xt_slice = &plan.bx_taps[c0..c1];
                for oy in row0..row1 {
                    let (y_0, y_1, wy) = plan.by_taps[oy];
                    let inv_wy = 256 - wy;
                    let r0 = &self.back[y_0 * sw_u..y_0 * sw_u + sw_u];
                    let r1 = &self.back[y_1 * sw_u..y_1 * sw_u + sw_u];
                    for (d, &(x_0, x_1, wx)) in scratch.iter_mut().zip(xt_slice.iter()) {
                        let inv_wx = 256 - wx;
                        let p00 = r0[x_0];
                        let p10 = r0[x_1];
                        let p01 = r1[x_0];
                        let p11 = r1[x_1];
                        let top_r = ((p00 >> 16) & 0xFF) * inv_wx + ((p10 >> 16) & 0xFF) * wx;
                        let bot_r = ((p01 >> 16) & 0xFF) * inv_wx + ((p11 >> 16) & 0xFF) * wx;
                        let cr = ((top_r * inv_wy + bot_r * wy + 32768) >> 16).min(255);
                        let top_g = ((p00 >> 8) & 0xFF) * inv_wx + ((p10 >> 8) & 0xFF) * wx;
                        let bot_g = ((p01 >> 8) & 0xFF) * inv_wx + ((p11 >> 8) & 0xFF) * wx;
                        let cg = ((top_g * inv_wy + bot_g * wy + 32768) >> 16).min(255);
                        let top_b = (p00 & 0xFF) * inv_wx + (p10 & 0xFF) * wx;
                        let bot_b = (p01 & 0xFF) * inv_wx + (p11 & 0xFF) * wx;
                        let cb = ((top_b * inv_wy + bot_b * wy + 32768) >> 16).min(255);
                        let px = 0xFF00_0000 | (cr << 16) | (cg << 8) | cb;
                        *d = if self.graded { self.lut.apply(px) } else { px };
                    }
                    let dst_y = p.y as usize + oy;
                    unsafe {
                        let dst = self.fb.add(dst_y * self.fb_pitch_px + p.x as usize + c0);
                        core::ptr::copy_nonoverlapping(scratch.as_ptr(), dst, cw);
                    }
                }
            }
        }
    }

    pub fn restore_wallpaper(&mut self, r: Rect) {
        let r = self.clip(r);
        if r.is_empty() {
            return;
        }
        for y in r.y..r.bottom() {
            let o = (y * self.w) as usize;
            let (a, b) = (o + r.x as usize, o + r.right() as usize);
            self.back[a..b].copy_from_slice(&self.wallpaper[a..b]);
        }
    }

    /// Composite one damage rectangle: wallpaper -> desktop layer -> windows (bottom to top).
    pub fn composite(
        &mut self,
        scene: &Scene,
        clients: &BTreeMap<u32, Client>,
        damage: Rect,
    ) {
        self.composite_with_desktop(scene, clients, damage, |_, _| {});
    }

    /// Composite one damage rectangle with a desktop overlay hook painted before windows.
    pub fn composite_with_desktop(
        &mut self,
        scene: &Scene,
        clients: &BTreeMap<u32, Client>,
        damage: Rect,
        desktop: impl FnOnce(&mut Self, &Rect),
    ) {
        let clip = self.clip(damage);
        if clip.is_empty() {
            return;
        }
        self.restore_wallpaper(clip);
        desktop(self, &clip);
        for w in scene.windows.iter() {
            if !w.mapped || w.minimized {
                continue;
            }
            let grown = Rect::new(w.frame.x - 14, w.frame.y - 8, w.frame.w + 28, w.frame.h + 28);
            if grown.intersect(&clip).is_empty() {
                continue;
            }
            let active = scene.focus == Some(w.key);
            let content = clients
                .get(&w.key.0)
                .and_then(|c| surface_state(c, w.key.1))
                .and_then(|s| s.content.clone());
            self.draw_window(w, active, content.as_ref(), &clip);
        }
    }

    pub fn fill_rect_pub(&mut self, r: Rect, clip: &Rect, color: u32) {
        self.fill(r, clip, color);
    }
    pub fn fill_alpha_pub(&mut self, r: Rect, clip: &Rect, color: u32, a: u32) {
        self.fill_alpha(r, clip, color, a);
    }
    pub fn fill_rounded_pub(&mut self, r: Rect, rad: i32, clip: &Rect, color: u32, alpha: u32) {
        self.fill_rounded(r, rad, clip, color, alpha);
    }

    /// Draws an anti-aliased arrow cursor with a dark outline directly in the backbuffer region.
    /// `scale` is a percentage (100, 150, 200, 300). High contrast draws a black cursor with a white outline.
    pub fn draw_cursor(&mut self, x: i32, y: i32, clip: &Rect, scale: u32, high_contrast: bool) {
        const SHAPE: [&str; 17] = [
            "X...........",
            "XX..........",
            "XWX.........",
            "XWWX........",
            "XWWWX.......",
            "XWWWWX......",
            "XWWWWWX.....",
            "XWWWWWWX....",
            "XWWWWWWWX...",
            "XWWWWWXXXX..",
            "XWWXWWX.....",
            "XWX.XWWX....",
            "XX..XWWX....",
            "X....XWWX...",
            ".....XWWX...",
            "......XX....",
            "............",
        ];
        let (outline, fill) = if high_contrast { (0xFFFFFFFFu32, 0xFF000000u32) } else { (0xFF10121A, 0xFFF5F7FA) };
        let scale = scale.clamp(100, 300) as i32;
        // Each source cell covers `scale/100` pixels; sample the sprite per destination pixel.
        let (dw, dh) = (12 * scale / 100, 17 * scale / 100);
        for dy in 0..dh {
            for dx in 0..dw {
                let (sx, sy) = ((dx * 100 / scale) as usize, (dy * 100 / scale) as usize);
                let Some(&ch) = SHAPE.get(sy).and_then(|r| r.as_bytes().get(sx)) else { continue };
                let (px, py) = (x + dx, y + dy);
                if px < 0 || py < 0 || px >= self.w || py >= self.h || !clip.contains(px, py) {
                    continue;
                }
                let i = (py * self.w + px) as usize;
                match ch {
                    b'X' => self.back[i] = outline,
                    b'W' => self.back[i] = fill,
                    _ => {}
                }
            }
        }
    }
}

pub const CURSOR_W: i32 = 12;
pub const CURSOR_H: i32 = 17;
