//! WayLegacy compositor core: scene graph, z-order, decorations, input routing,
//! damage-tracked compositing from client shared buffers onto the real framebuffer.

use super::server::*;
use alloc::string::String;
use alloc::vec::Vec;
use legacy_lib_wayland::*;

pub const TITLE_H: i32 = 24;
pub const BORDER: i32 = 1;
pub const RADIUS: i32 = 0;
pub const DOCK_H: i32 = 36;
pub const MIN_W: i32 = 180;
pub const MIN_H: i32 = 100;

pub const COL_TITLE_ACTIVE: u32 = 0x1C1C1E;
pub const COL_TITLE_INACTIVE: u32 = 0x2A2A2D;
pub const COL_TITLE_TEXT: u32 = 0xE6E9EF;
pub const COL_TITLE_DIM: u32 = 0x8B93A3;
pub const COL_BORDER: u32 = 0x0A0A0B;
pub const COL_CLOSE: u32 = 0xE5535B;
pub const COL_MAX: u32 = 0x4CB782;
pub const COL_MIN: u32 = 0xE0B341;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    None,
    Client,
    Title,
    Close,
    Maximize,
    Minimize,
    ResizeBR,
}

pub struct Window {
    pub key: SurfaceKey,
    pub title: String,
    pub app_id: String,
    /// Outer frame (decorations included) in screen coordinates.
    pub frame: Rect,
    pub maximized: bool,
    pub restore: Rect,
    pub minimized: bool,
    pub mapped: bool,
    pub client_w: i32,
    pub client_h: i32,
}

impl Window {
    pub fn content_rect(&self) -> Rect {
        Rect::new(self.frame.x + BORDER, self.frame.y + TITLE_H, self.frame.w - 2 * BORDER, self.frame.h - TITLE_H - BORDER)
    }

    pub fn title_rect(&self) -> Rect {
        Rect::new(self.frame.x, self.frame.y, self.frame.w, TITLE_H)
    }

    pub fn close_rect(&self) -> Rect {
        Rect::new(self.frame.right() - 22, self.frame.y + 5, 14, 14)
    }
    pub fn max_rect(&self) -> Rect {
        Rect::new(self.frame.right() - 42, self.frame.y + 5, 14, 14)
    }
    pub fn min_rect(&self) -> Rect {
        Rect::new(self.frame.right() - 62, self.frame.y + 5, 14, 14)
    }
    pub fn grip_rect(&self) -> Rect {
        Rect::new(self.frame.right() - 14, self.frame.bottom() - 14, 14, 14)
    }

    pub fn hit(&self, x: i32, y: i32) -> Hit {
        if !self.frame.contains(x, y) {
            return Hit::None;
        }
        if self.close_rect().contains(x, y) {
            return Hit::Close;
        }
        if self.max_rect().contains(x, y) {
            return Hit::Maximize;
        }
        if self.min_rect().contains(x, y) {
            return Hit::Minimize;
        }
        if !self.maximized && self.grip_rect().contains(x, y) {
            return Hit::ResizeBR;
        }
        if self.title_rect().contains(x, y) {
            return Hit::Title;
        }
        Hit::Client
    }
}

pub struct Scene {
    pub width: i32,
    pub height: i32,
    /// Bottom-to-top.
    pub windows: Vec<Window>,
    pub focus: Option<SurfaceKey>,
    pub pointer_focus: Option<SurfaceKey>,
    pub damage: DamageList,
    pub cascade: i32,
}

impl Scene {
    pub fn new(width: i32, height: i32) -> Self {
        let mut d = DamageList::new();
        d.add(Rect::new(0, 0, width, height));
        Self { width, height, windows: Vec::new(), focus: None, pointer_focus: None, damage: d, cascade: 0 }
    }

    /// Called when the render size changes; the whole output is damaged.
    pub fn resize_output(&mut self, w: i32, h: i32) {
        self.width = w;
        self.height = h;
        self.damage.clear();
        self.damage.add(Rect::new(0, 0, w, h));
    }

    pub fn work_area(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height - DOCK_H)
    }

    pub fn find(&self, key: SurfaceKey) -> Option<usize> {
        self.windows.iter().position(|w| w.key == key)
    }

    pub fn add_damage(&mut self, r: Rect) {
        let r = r.intersect(&Rect::new(0, 0, self.width, self.height));
        self.damage.add(r);
    }

    pub fn map_window(&mut self, key: SurfaceKey, title: &str, app_id: &str, cw: i32, ch: i32) {
        let wa = self.work_area();
        let fw = (cw + 2 * BORDER).clamp(MIN_W, wa.w);
        let fh = (ch + TITLE_H + BORDER).clamp(MIN_H, wa.h);
        let off = (self.cascade % 8) * 28;
        self.cascade += 1;
        let x = (60 + off).min((wa.w - fw).max(0));
        let y = (40 + off).min((wa.h - fh).max(0));
        let frame = Rect::new(x, y, fw, fh);
        self.windows.push(Window {
            key,
            title: title.into(),
            app_id: app_id.into(),
            frame,
            maximized: false,
            restore: frame,
            minimized: false,
            mapped: true,
            client_w: cw,
            client_h: ch,
        });
        self.add_damage(Rect::new(frame.x - 12, frame.y - 6, frame.w + 24, frame.h + 24));
        self.focus = Some(key);
    }

    pub fn unmap(&mut self, key: SurfaceKey) {
        if let Some(i) = self.find(key) {
            let f = self.windows[i].frame;
            self.windows.remove(i);
            self.add_damage(Rect::new(f.x - 12, f.y - 6, f.w + 24, f.h + 24));
            if self.focus == Some(key) {
                self.focus = self.windows.iter().rev().find(|w| !w.minimized).map(|w| w.key);
            }
            if self.pointer_focus == Some(key) {
                self.pointer_focus = None;
            }
        }
    }

    pub fn raise(&mut self, key: SurfaceKey) {
        if let Some(i) = self.find(key) {
            let w = self.windows.remove(i);
            let f = w.frame;
            self.windows.push(w);
            self.add_damage(f);
        }
        self.focus = Some(key);
    }

    pub fn move_by(&mut self, key: SurfaceKey, dx: i32, dy: i32) {
        if let Some(i) = self.find(key) {
            let old = self.windows[i].frame;
            if self.windows[i].maximized {
                return;
            }
            let wa = self.work_area();
            let f = &mut self.windows[i].frame;
            f.x = (f.x + dx).clamp(-(f.w - 60), wa.w - 60);
            f.y = (f.y + dy).clamp(0, (wa.h - TITLE_H).max(0));
            let new = *f;
            self.add_damage(Rect::new(old.x - 12, old.y - 6, old.w + 24, old.h + 24));
            self.add_damage(Rect::new(new.x - 12, new.y - 6, new.w + 24, new.h + 24));
        }
    }

    /// Resizes the window frame; returns the new client size for a configure event.
    pub fn resize_to(&mut self, key: SurfaceKey, new_w: i32, new_h: i32) -> Option<(i32, i32)> {
        let i = self.find(key)?;
        let wa = self.work_area();
        let old = self.windows[i].frame;
        let w = new_w.clamp(MIN_W, wa.w);
        let h = new_h.clamp(MIN_H, wa.h);
        self.windows[i].frame.w = w;
        self.windows[i].frame.h = h;
        let cw = w - 2 * BORDER;
        let ch = h - TITLE_H - BORDER;
        self.windows[i].client_w = cw;
        self.windows[i].client_h = ch;
        let new = self.windows[i].frame;
        self.add_damage(old.union(&new).translate(-12, -6).union(&old.union(&new).translate(12, 18)));
        Some((cw, ch))
    }

    pub fn set_maximized(&mut self, key: SurfaceKey, on: bool) -> Option<(i32, i32)> {
        let i = self.find(key)?;
        let wa = self.work_area();
        let old = self.windows[i].frame;
        if on && !self.windows[i].maximized {
            self.windows[i].restore = old;
            self.windows[i].frame = wa;
            self.windows[i].maximized = true;
        } else if !on && self.windows[i].maximized {
            self.windows[i].frame = self.windows[i].restore;
            self.windows[i].maximized = false;
        } else {
            return None;
        }
        let f = self.windows[i].frame;
        self.windows[i].client_w = f.w - 2 * BORDER;
        self.windows[i].client_h = f.h - TITLE_H - BORDER;
        self.add_damage(Rect::new(0, 0, self.width, self.height - DOCK_H));
        Some((self.windows[i].client_w, self.windows[i].client_h))
    }

    pub fn set_minimized(&mut self, key: SurfaceKey, on: bool) {
        if let Some(i) = self.find(key) {
            self.windows[i].minimized = on;
            let f = self.windows[i].frame;
            self.add_damage(Rect::new(f.x - 12, f.y - 6, f.w + 24, f.h + 24));
            if on && self.focus == Some(key) {
                self.focus = self.windows.iter().rev().find(|w| !w.minimized && w.key != key).map(|w| w.key);
            }
            if !on {
                self.focus = Some(key);
            }
        }
    }

    /// Topmost visible window under the point.
    pub fn window_at(&self, x: i32, y: i32) -> Option<usize> {
        for i in (0..self.windows.len()).rev() {
            let w = &self.windows[i];
            if w.mapped && !w.minimized && w.frame.contains(x, y) {
                return Some(i);
            }
        }
        None
    }
}
