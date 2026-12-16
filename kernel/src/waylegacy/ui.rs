//! LegacyOS widget toolkit for WayLegacy clients.
//!
//! Apps build a column of widgets each frame, the toolkit lays them out inside a rectangle, draws
//! them, and turns pointer/keyboard input into *events* that the app handles. State that belongs to
//! the widget (open dropdown, slider drag, text cursor) lives in [`Ui`], keyed by a stable id.

use super::client::{Canvas, InputEvent};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub mod theme {
    pub const BG: u32 = 0x1E1E20;
    pub const PANEL: u32 = 0x27272A;
    pub const PANEL_HI: u32 = 0x323236;
    pub const BORDER: u32 = 0x3A3A3F;
    pub const TEXT: u32 = 0xEDEDEF;
    pub const DIM: u32 = 0x9A9AA2;
    pub const ACCENT: u32 = 0x4C8DFF;
    pub const ACCENT_HI: u32 = 0x6FA3FF;
    pub const GOOD: u32 = 0x4CB782;
    pub const WARN: u32 = 0xE0B341;
    pub const BAD: u32 = 0xE5535B;
}
use theme::*;

pub const ROW_H: i32 = 30;

/// Something the user did to a widget this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    Clicked,
    /// A toggle/checkbox changed to this value.
    Toggled(bool),
    /// A slider moved to this value (already clamped to its range).
    Slider(i32),
    /// A dropdown/list item was chosen.
    Chose(usize),
    /// A text field's content changed or Enter was pressed.
    Text,
    Submitted,
}

#[derive(Default)]
pub struct Ui {
    pub mouse: (i32, i32),
    pub down: bool,
    pub pressed: bool,
    pub released: bool,
    pub right_down: bool,
    pub right_pressed: bool,
    pub right_released: bool,
    pub key: Option<(u32, u8, bool, bool)>, // code, ascii, ctrl, shift
    pub scroll: i32,
    pub focus_id: u32,
    drag_id: u32,
    open_dropdown: u32,
    pub text_buf: String,
    cursor: usize,
    next_id: u32,
    /// Dropdown popups are painted last, on top of everything.
    popups: Vec<Popup>,
    hot_rects: Vec<(u32, i32, i32, i32, i32)>,
    hover_sig: u64,
    pub dirty: bool,
}

struct Popup {
    id: u32,
    x: i32,
    y: i32,
    w: i32,
    items: Vec<String>,
    selected: usize,
}

impl Ui {
    pub fn new() -> Self {
        Self { dirty: true, ..Default::default() }
    }

    fn hover_signature(&self, x: i32, y: i32) -> u64 {
        if self.open_dropdown != 0 {
            for p in &self.popups {
                let h = p.items.len() as i32 * 26 + 8;
                let py = p.y;
                if in_rect((x, y), p.x, py, p.w, h) {
                    let row = ((y - py - 4) / 26).max(0) as u64;
                    return 0x1_0000_0000 | row;
                }
            }
            return 0x2_0000_0000;
        }
        for &(id, rx, ry, rw, rh) in &self.hot_rects {
            if in_rect((x, y), rx, ry, rw, rh) {
                return id as u64;
            }
        }
        0
    }

    /// Feeds one input event; returns true if the UI needs a repaint.
    pub fn event(&mut self, ev: &InputEvent) -> bool {
        match *ev {
            InputEvent::PointerMotion { x, y } => {
                self.mouse = (x, y);
                let sig = self.hover_signature(x, y);
                if self.drag_id != 0 || sig != self.hover_sig {
                    self.hover_sig = sig;
                    self.dirty = true;
                    true
                } else {
                    false
                }
            }
            InputEvent::PointerEnter { x, y } => {
                self.mouse = (x, y);
                self.hover_sig = self.hover_signature(x, y);
                self.dirty = true;
                true
            }
            InputEvent::PointerLeave => {
                self.mouse = (-1, -1);
                self.hover_sig = 0;
                self.down = false;
                self.right_down = false;
                self.dirty = true;
                true
            }
            InputEvent::PointerButton { button: 0x110, pressed } => {
                self.down = pressed;
                if pressed {
                    self.pressed = true;
                } else {
                    self.released = true;
                }
                self.dirty = true;
                true
            }
            InputEvent::PointerButton { button: 0x111, pressed } => {
                self.right_down = pressed;
                if pressed {
                    self.right_pressed = true;
                } else {
                    self.right_released = true;
                }
                self.dirty = true;
                true
            }
            InputEvent::PointerAxis { delta, .. } => {
                self.scroll += delta;
                self.dirty = true;
                true
            }
            InputEvent::Key { code, pressed: true, ascii, ctrl, shift, .. } => {
                self.key = Some((code, ascii, ctrl, shift));
                self.dirty = true;
                true
            }
            _ => false,
        }
    }

    /// Call at the start of laying out a frame.
    pub fn begin(&mut self) {
        self.next_id = 1;
        self.popups.clear();
        self.hot_rects.clear();
    }

    /// Call after laying out; clears one-shot input.
    pub fn end(&mut self, cv: &mut Canvas) {
        // Paint dropdown popups above everything else.
        let popups = core::mem::take(&mut self.popups);
        for p in &popups {
            let h = p.items.len() as i32 * 26 + 8;
            let y = if p.y + h > cv.h { (cv.h - h).max(0) } else { p.y };
            cv.fill_rounded(p.x - 1, y - 1, p.w + 2, h + 2, 6, BORDER);
            cv.fill_rounded(p.x, y, p.w, h, 6, PANEL);
            for (i, it) in p.items.iter().enumerate() {
                let ry = y + 4 + i as i32 * 26;
                let hover = in_rect(self.mouse, p.x + 4, ry, p.w - 8, 26);
                if hover {
                    cv.fill_rounded(p.x + 4, ry, p.w - 8, 26, 4, PANEL_HI);
                }
                if i == p.selected {
                    cv.fill_rect(p.x + 8, ry + 8, 3, 10, ACCENT);
                }
                cv.text_clip(p.x + 18, ry + 5, it, TEXT, ((p.w - 24) / 8) as usize);
            }
        }
        self.popups = popups;
        self.pressed = false;
        self.released = false;
        self.right_pressed = false;
        self.right_released = false;
        self.key = None;
        self.scroll = 0;
        self.dirty = false;
    }

    fn id(&mut self) -> u32 {
        let i = self.next_id;
        self.next_id += 1;
        i
    }

    fn popup_hit(&self) -> bool {
        // While a dropdown is open, clicks outside it must not reach widgets underneath.
        self.open_dropdown != 0
    }

    // ------------------------------------------------------------------ widgets

    pub fn heading(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, text: &str) {
        cv.text(x, *y, text, TEXT);
        cv.fill_rect(x, *y + 20, 36, 2, ACCENT);
        *y += 32;
    }

    pub fn label(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, text: &str, color: u32) {
        cv.text(x, *y + 5, text, color);
        *y += ROW_H - 6;
    }

    pub fn separator(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, w: i32) {
        *y += 6;
        cv.fill_rect(x, *y, w, 1, BORDER);
        *y += 10;
    }

    pub fn button(&mut self, cv: &mut Canvas, x: i32, y: i32, w: i32, label: &str, primary: bool) -> Action {
        let id = self.id();
        self.hot_rects.push((id, x, y, w, 28));
        let hover = in_rect(self.mouse, x, y, w, 28) && !self.popup_hit();
        let held = hover && self.down;
        let bg = if primary { if held { 0x3A6FCC } else if hover { ACCENT_HI } else { ACCENT } } else if held { 0x44444A } else if hover { 0x3B3B40 } else { PANEL_HI };
        cv.fill_rounded(x, y, w, 28, 5, bg);
        let tw = label.chars().count() as i32 * 8;
        cv.text(x + (w - tw) / 2, y + 6, label, if primary { 0x08121F } else { TEXT });
        if hover && self.pressed {
            self.dirty = true;
            return Action::Clicked;
        }
        Action::None
    }

    /// Toggle switch with a label on the left. Returns `Toggled` when flipped.
    pub fn toggle(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, w: i32, label: &str, on: bool) -> Action {
        let id = self.id();
        self.hot_rects.push((id, x, *y, w, ROW_H));
        let sx = x + w - 44;
        let hover = in_rect(self.mouse, x, *y, w, ROW_H) && !self.popup_hit();
        if hover {
            cv.fill_rounded(x - 6, *y, w + 12, ROW_H, 5, 0x26262A);
        }
        cv.text(x, *y + 7, label, TEXT);
        cv.fill_rounded(sx, *y + 5, 38, 20, 10, if on { ACCENT } else { 0x55555B });
        let knob_x = if on { sx + 20 } else { sx + 2 };
        cv.fill_rounded(knob_x, *y + 7, 16, 16, 8, 0xFFFFFF);
        let act = if hover && self.pressed { Action::Toggled(!on) } else { Action::None };
        *y += ROW_H;
        act
    }

    /// Horizontal slider with label and live value text.
    #[allow(clippy::too_many_arguments)]
    pub fn slider(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, w: i32, label: &str, value: i32, min: i32, max: i32, unit: &str) -> Action {
        let id = self.id();
        cv.text(x, *y + 2, label, TEXT);
        let vt = alloc::format!("{}{}", value, unit);
        cv.text(x + w - vt.len() as i32 * 8, *y + 2, &vt, DIM);
        let ty = *y + 26;
        let (tx, tw) = (x, w);
        cv.fill_rounded(tx, ty - 2, tw, 6, 3, 0x45454B);
        let span = (max - min).max(1);
        let fillw = ((value - min).clamp(0, span) as i64 * tw as i64 / span as i64) as i32;
        cv.fill_rounded(tx, ty - 2, fillw.max(6), 6, 3, ACCENT);
        let kx = tx + fillw;
        self.hot_rects.push((id, tx - 8, ty - 12, tw + 16, 26));
        let hover = in_rect(self.mouse, tx - 8, ty - 12, tw + 16, 26) && !self.popup_hit();
        let active = self.drag_id == id;
        cv.fill_rounded(kx - 8, ty - 7, 16, 16, 8, if active || hover { 0xFFFFFF } else { 0xDADADF });
        let mut act = Action::None;
        if hover && self.pressed {
            self.drag_id = id;
        }
        if self.drag_id == id {
            if self.down {
                let rel = (self.mouse.0 - tx).clamp(0, tw) as i64;
                let nv = min + (rel * span as i64 / tw as i64) as i32;
                if nv != value {
                    act = Action::Slider(nv);
                }
            } else {
                self.drag_id = 0;
            }
        }
        *y += 46;
        act
    }

    /// Dropdown selector. The popup is painted last (on top) by [`Ui::end`].
    pub fn dropdown(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, w: i32, label: &str, items: &[String], selected: usize) -> Action {
        let id = self.id();
        cv.text(x, *y + 2, label, TEXT);
        let bx = x + w / 2;
        let bw = w - w / 2;
        self.hot_rects.push((id, bx, *y - 2, bw, 28));
        let open = self.open_dropdown == id;
        let hover = in_rect(self.mouse, bx, *y - 2, bw, 28) && (!self.popup_hit() || open);
        cv.fill_rounded(bx, *y - 2, bw, 28, 5, if open { 0x3B3B40 } else if hover { 0x36363B } else { PANEL_HI });
        let cur = items.get(selected).map(|s| s.as_str()).unwrap_or("-");
        cv.text_clip(bx + 10, *y + 4, cur, TEXT, ((bw - 34) / 8).max(1) as usize);
        // chevron
        for d in 0..4 {
            cv.fill_rect(bx + bw - 20 + d, *y + 8 + d, 10 - 2 * d, 1, DIM);
        }
        let mut act = Action::None;
        if open {
            let h = items.len() as i32 * 26 + 8;
            let py = if *y + 28 + h > cv.h { (cv.h - h).max(0) } else { *y + 28 };
            self.popups.push(Popup { id, x: bx, y: py, w: bw, items: items.to_vec(), selected });
            if self.pressed {
                if in_rect(self.mouse, bx, py, bw, h) {
                    let idx = ((self.mouse.1 - py - 4) / 26).max(0) as usize;
                    if idx < items.len() {
                        act = Action::Chose(idx);
                    }
                }
                self.open_dropdown = 0;
                self.dirty = true;
            }
        } else if hover && self.pressed {
            self.open_dropdown = id;
            self.dirty = true;
        }
        *y += 34;
        act
    }

    /// Single-line text field. Edits `value` in place.
    pub fn text_field(&mut self, cv: &mut Canvas, x: i32, y: i32, w: i32, value: &mut String, id_hint: u32, digits_only: bool) -> Action {
        let id = 1000 + id_hint;
        self.hot_rects.push((id, x, y, w, 28));
        let hover = in_rect(self.mouse, x, y, w, 28) && !self.popup_hit();
        if hover && self.pressed {
            self.focus_id = id;
            self.cursor = value.len();
        }
        let focused = self.focus_id == id;
        cv.fill_rounded(x - 1, y - 1, w + 2, 30, 5, if focused { ACCENT } else { BORDER });
        cv.fill_rounded(x, y, w, 28, 5, 0x18181A);
        cv.text_clip(x + 8, y + 6, value, TEXT, ((w - 16) / 8).max(1) as usize);
        let mut act = Action::None;
        if focused {
            let cx = x + 8 + (value.len().min(((w - 16) / 8).max(1) as usize) as i32) * 8;
            cv.fill_rect(cx, y + 5, 2, 18, ACCENT);
            if let Some((code, ascii, ctrl, _)) = self.key {
                if code == 0x0E {
                    if value.pop().is_some() {
                        act = Action::Text;
                    }
                } else if code == 0x1C {
                    act = Action::Submitted;
                } else if !ctrl && ascii >= 32 && ascii < 127 && value.len() < 64 && (!digits_only || ascii.is_ascii_digit()) {
                    value.push(ascii as char);
                    act = Action::Text;
                }
            }
        }
        act
    }

    /// A list of selectable rows (e.g. audio ports). Returns the clicked index.
    pub fn list(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, w: i32, rows: &[(String, String, bool)]) -> Action {
        let mut act = Action::None;
        for (i, (title, detail, selected)) in rows.iter().enumerate() {
            let rh = 38;
            self.hot_rects.push((9000 + i as u32, x, *y, w, rh));
            let hover = in_rect(self.mouse, x, *y, w, rh) && !self.popup_hit();
            let bg = if *selected { 0x2B3A57 } else if hover { 0x2F2F34 } else { PANEL };
            cv.fill_rounded(x, *y, w, rh - 4, 5, bg);
            if *selected {
                cv.fill_rect(x, *y + 6, 3, rh - 16, ACCENT);
            }
            cv.text_clip(x + 14, *y + 3, title, TEXT, ((w - 20) / 8) as usize);
            cv.text_clip(x + 14, *y + 18, detail, DIM, ((w - 20) / 8) as usize);
            if hover && self.pressed {
                act = Action::Chose(i);
            }
            *y += rh;
        }
        act
    }

    /// Vertical tab/sidebar list; returns the clicked index.
    pub fn sidebar(&mut self, cv: &mut Canvas, x: i32, y: i32, w: i32, items: &[&str], selected: usize) -> Action {
        let mut act = Action::None;
        for (i, it) in items.iter().enumerate() {
            let ry = y + i as i32 * 34;
            self.hot_rects.push((8000 + i as u32, x, ry, w, 32));
            let hover = in_rect(self.mouse, x, ry, w, 32) && !self.popup_hit();
            if i == selected {
                cv.fill_rounded(x + 6, ry, w - 12, 32, 6, 0x2B3A57);
                cv.fill_rect(x + 6, ry + 8, 3, 16, ACCENT);
            } else if hover {
                cv.fill_rounded(x + 6, ry, w - 12, 32, 6, 0x2A2A2E);
            }
            cv.text(x + 20, ry + 8, it, if i == selected { TEXT } else { 0xBFBFC6 });
            if hover && self.pressed {
                act = Action::Chose(i);
            }
        }
        act
    }

    /// A horizontal level meter (e.g. microphone input).
    pub fn meter(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, w: i32, label: &str, pct: u8) {
        cv.text(x, *y + 2, label, TEXT);
        let ty = *y + 24;
        cv.fill_rounded(x, ty, w, 10, 5, 0x35353A);
        let fw = (w as i64 * pct.min(100) as i64 / 100) as i32;
        let col = if pct > 85 { BAD } else if pct > 60 { WARN } else { GOOD };
        if fw > 0 {
            cv.fill_rounded(x, ty, fw.max(8), 10, 5, col);
        }
        *y += 42;
    }

    pub fn is_dropdown_open(&self) -> bool {
        self.open_dropdown != 0
    }

    pub fn close_dropdown(&mut self) {
        self.open_dropdown = 0;
    }

    pub fn consumed_by_popup(&self) -> bool {
        self.popup_hit()
    }
}

pub fn in_rect(p: (i32, i32), x: i32, y: i32, w: i32, h: i32) -> bool {
    p.0 >= x && p.1 >= y && p.0 < x + w && p.1 < y + h
}

/// Convenience for building dropdown item lists.
pub fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}
