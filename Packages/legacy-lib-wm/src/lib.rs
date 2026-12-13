#![no_std]

//! LegacyOS Window Manager & Desktop Compositor Library (`liblegacy_wm.kl`).
//! Provides dirty-rectangle tracking, z-order focus stacking, and Orbital-style
//! bottom dock & dark window chrome hit-test geometry.

pub const WM_ABI_VERSION: u32 = 0x0001_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyRect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl DirtyRect {
    pub const fn new(x: usize, y: usize, w: usize, h: usize) -> Self {
        Self { x, y, w, h }
    }

    pub fn union(self, other: Self) -> Self {
        if self.w == 0 || self.h == 0 {
            return other;
        }
        if other.w == 0 || other.h == 0 {
            return self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = (self.x + self.w).max(other.x + other.w);
        let y1 = (self.y + self.h).max(other.y + other.h);
        Self {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        }
    }

    pub fn clamp(self, max_w: usize, max_h: usize) -> Self {
        let x = self.x.min(max_w);
        let y = self.y.min(max_h);
        Self {
            x,
            y,
            w: self.w.min(max_w.saturating_sub(x)),
            h: self.h.min(max_h.saturating_sub(y)),
        }
    }
}

pub fn dock_icon_x(slot: usize) -> usize {
    50 + slot * 38
}

pub fn hit_test_dock_slot(mx: usize, my: usize, panel_y: usize, panel_h: usize, count: usize) -> Option<usize> {
    if my < panel_y || my >= panel_y + panel_h {
        return None;
    }
    for i in 0..count {
        let x0 = dock_icon_x(i);
        if mx >= x0 && mx < x0 + 32 {
            return Some(i);
        }
    }
    None
}

#[no_mangle]
pub extern "C" fn wm_abi_version() -> u32 {
    WM_ABI_VERSION
}
