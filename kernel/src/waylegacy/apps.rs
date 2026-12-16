//! Native WayLegacy clients. Each is a real protocol client: it owns a `Connection`,
//! creates a surface through the registry handshake, renders into shared memory and
//! reacts to pointer/keyboard events delivered over the wire.

use super::client::*;
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

pub const BG: u32 = 0x14161B;
pub const FG: u32 = 0xD7DCE5;
pub const DIM: u32 = 0x8B93A3;
pub const ACCENT: u32 = 0x5B9BFF;
pub const PANEL: u32 = 0x1C1F26;
pub const PANEL_HI: u32 = 0x2A2F3B;
pub const GOOD: u32 = 0x4CB782;
pub const BAD: u32 = 0xE5535B;

/// Every application implements this; the host drives it with input events.
pub trait App {
    fn id(&self) -> &'static str;
    fn title(&self) -> String;
    fn size(&self) -> (i32, i32);
    fn event(&mut self, ev: InputEvent, w: i32, h: i32) -> bool;
    fn tick(&mut self, _ticks: u64) -> bool {
        false
    }
    fn paint(&mut self, cv: &mut Canvas);
    fn wants_close(&self) -> bool {
        false
    }
}

pub struct Button {
    pub label: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Button {
    pub fn new(label: &str, x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { label: label.into(), x, y, w, h }
    }
    pub fn hit(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
    pub fn paint(&self, cv: &mut Canvas, hover: bool, accent: bool) {
        let bg = if accent { if hover { 0x78B0FF } else { ACCENT } } else if hover { 0x353B49 } else { PANEL_HI };
        cv.fill_rounded(self.x, self.y, self.w, self.h, 5, bg);
        let tw = self.label.len() as i32 * 8;
        let col = if accent { 0x0B1220 } else { FG };
        cv.text(self.x + (self.w - tw) / 2, self.y + (self.h - 16) / 2, &self.label, col);
    }
}

fn ascii_of(code: u32, shift: bool, caps: bool) -> u8 {
    crate::arch::scancode_to_ascii(code as u8, shift, caps).unwrap_or(0)
}

pub fn key_event_ascii(ev: &InputEvent) -> Option<(u8, bool, bool)> {
    if let InputEvent::Key { pressed: true, ascii, ctrl, alt, .. } = ev {
        return Some((*ascii, *ctrl, *alt));
    }
    None
}

// ---------------------------------------------------------------------------
// Terminal: real shell command execution through the kernel command engine
// ---------------------------------------------------------------------------
pub struct Terminal {
    lines: Vec<String>,
    input: String,
    history: Vec<String>,
    hist_pos: usize,
    scroll: usize,
    dirty: bool,
    pub pending_cmd: Option<String>,
    close: bool,
}

impl Terminal {
    pub fn new() -> Self {
        let mut t = Self { lines: Vec::new(), input: String::new(), history: Vec::new(), hist_pos: 0, scroll: 0, dirty: true, pending_cmd: None, close: false };
        t.lines.push("LegacyOS Terminal (WayLegacy client). Type 'help' for commands.".into());
        t
    }

    pub fn push_output(&mut self, out: &str) {
        for l in out.split('\n') {
            let l = l.trim_end_matches('\r');
            // wrap at 100 columns
            let mut s = l;
            while s.len() > 100 {
                let (a, b) = s.split_at(100);
                self.lines.push(a.into());
                s = b;
            }
            self.lines.push(s.into());
        }
        if self.lines.len() > 2000 {
            let drop = self.lines.len() - 2000;
            self.lines.drain(..drop);
        }
        self.scroll = 0;
        self.dirty = true;
    }
}

impl App for Terminal {
    fn id(&self) -> &'static str { "terminal" }
    fn title(&self) -> String { "Terminal".into() }
    fn size(&self) -> (i32, i32) { (680, 420) }
    fn wants_close(&self) -> bool { self.close }

    fn event(&mut self, ev: InputEvent, _w: i32, h: i32) -> bool {
        let rows = ((h - 8) / 16).max(1) as usize;
        let max_scroll = self.lines.len().saturating_sub(rows.saturating_sub(1));
        match ev {
            InputEvent::PointerAxis { axis: 0, delta } => {
                self.scroll = (self.scroll as i32 - delta * 3).clamp(0, max_scroll as i32) as usize;
                self.dirty = true;
                true
            }
            InputEvent::Key { pressed: true, code, ascii, ctrl, .. } => {
                if ctrl && code == 0x2E {
                    self.input.clear();
                    self.lines.push("^C".into());
                } else if ctrl && code == 0x26 {
                    self.lines.clear();
                    self.scroll = 0;
                } else if code == 0x49 {
                    self.scroll = (self.scroll + rows.saturating_sub(1)).min(max_scroll);
                } else if code == 0x51 {
                    self.scroll = self.scroll.saturating_sub(rows.saturating_sub(1));
                } else if code == 0x1C {
                    let cmd = core::mem::take(&mut self.input);
                    self.lines.push(format!("# {}", cmd));
                    if !cmd.trim().is_empty() {
                        self.history.push(cmd.clone());
                        self.hist_pos = self.history.len();
                        if cmd.trim() == "exit" {
                            self.close = true;
                        } else {
                            self.pending_cmd = Some(cmd);
                        }
                    }
                } else if code == 0x0E {
                    self.input.pop();
                } else if code == 0x48 && !self.history.is_empty() {
                    self.hist_pos = self.hist_pos.saturating_sub(1);
                    self.input = self.history[self.hist_pos].clone();
                } else if code == 0x50 {
                    if self.hist_pos + 1 < self.history.len() {
                        self.hist_pos += 1;
                        self.input = self.history[self.hist_pos].clone();
                    } else {
                        self.hist_pos = self.history.len();
                        self.input.clear();
                    }
                } else if ascii >= 32 && ascii < 127 && self.input.len() < 200 && !ctrl {
                    self.input.push(ascii as char);
                }
                self.dirty = true;
                true
            }
            _ => false,
        }
    }

    fn tick(&mut self, ticks: u64) -> bool {
        let d = self.dirty || (ticks % 50 == 0);
        self.dirty = false;
        d
    }

    fn paint(&mut self, cv: &mut Canvas) {
        cv.clear(0x000000);
        let rows = ((cv.h - 8) / 16) as usize;
        let cols = ((cv.w - 12) / 8) as usize;
        let total = self.lines.len() + 1;
        let start = total.saturating_sub(rows + self.scroll);
        let mut y = 4;
        for l in self.lines.iter().skip(start).take(rows.saturating_sub(1)) {
            let col = if l.starts_with("# ") { 0xE8E8E8 } else { 0xC8C8C8 };
            cv.text_clip(6, y, l, col, cols);
            y += 16;
        }
        let blink = (crate::arch::KERNEL_TICKS.load(Ordering::Relaxed) / 50) % 2 == 0;
        let prompt = format!("# {}{}", self.input, if blink { "_" } else { " " });
        cv.text_clip(6, y.min(cv.h - 20), &prompt, 0xE8E8E8, cols);
    }
}

// ---------------------------------------------------------------------------
// Code Studio: multi-language IDE & compiler frontend (C, C++, Rust, Python, ASM, Leg)
// ---------------------------------------------------------------------------
const ED_TOP_H: i32 = 34;

pub struct Editor {
    path: String,
    lang: legacy_lib_cc::Language,
    lines: Vec<String>,
    cx: usize,
    cy: usize,
    top: usize,
    modified: bool,
    status: String,
    dirty: bool,
    mouse: (i32, i32),
    menu: Option<(i32, i32)>,
    output: Vec<String>,
    output_error_line: Option<usize>,
    pub run_request: Option<(String, legacy_lib_cc::Language)>,
}

const ED_MENU: &[&str] = &[
    "Compile & Run (F5)",
    "Save (Ctrl+S)",
    "New Template",
    "Next Language",
    "Clear Output",
];

impl Editor {
    pub fn new(path: &str) -> Self {
        let text = crate::vfs::VFS.lock().read(path).and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
        let mut lines: Vec<String> = text.split('\n').map(|s| s.trim_end_matches('\r').to_string()).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        let lang = legacy_lib_cc::Language::from_path(path);
        let hint = format!("{} | Ctrl+S save | F5 compile & run", lang.label());
        Self {
            path: path.into(),
            lang,
            lines,
            cx: 0,
            cy: 0,
            top: 0,
            modified: false,
            status: hint,
            dirty: true,
            mouse: (0, 0),
            menu: None,
            output: Vec::new(),
            output_error_line: None,
            run_request: None,
        }
    }

    fn save(&mut self) {
        let data = self.lines.join("\n").into_bytes();
        crate::vfs::VFS.lock().write(&self.path, data);
        let _ = crate::persist::sync_vfs();
        self.modified = false;
        self.status = format!("Saved {}", self.path);
    }

    fn load_template(&mut self) {
        let new_path = format!("/tmp/main{}", self.lang.ext());
        self.path = new_path;
        self.lines = self.lang.template().lines().map(String::from).collect();
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.cx = 0;
        self.cy = 0;
        self.top = 0;
        self.output.clear();
        self.output_error_line = None;
        self.modified = true;
        self.status = format!("Loaded {} template -> {}", self.lang.label(), self.path);
    }

    fn trigger_run(&mut self) {
        self.save();
        self.run_request = Some((self.path.clone(), self.lang));
        self.status = format!("Compiling & running ({})...", self.lang.label());
    }

    /// The shell calls this with the result of compiling/interpreting and running the file.
    pub fn set_run_output(&mut self, text: &str) {
        self.output = text.lines().map(|l| l.to_string()).collect();
        self.output_error_line = self.output.iter().find_map(|l| {
            let i = l.find("error (line ").or_else(|| l.find("Error (line "))?;
            let rest = &l[i + "error (line ".len()..];
            rest[..rest.find(')')?].parse::<usize>().ok()
        });
        self.status = if self.output_error_line.is_some() || text.contains("SyntaxError:") {
            "Build/Run failed".into()
        } else {
            format!("Finished ({})", self.lang.label())
        };
        self.dirty = true;
    }

    fn output_rows(&self) -> usize {
        if self.output.is_empty() { 0 } else { self.output.len().min(8) + 1 }
    }

    fn text_rows(&self, h: i32) -> usize {
        (((h - ED_TOP_H - 24) / 16) as usize).saturating_sub(self.output_rows()).max(1)
    }

    fn indent_of(line: &str) -> usize {
        line.bytes().take_while(|&b| b == b' ').count()
    }

    fn clamp_char_boundary(s: &str, idx: usize) -> usize {
        let mut i = idx.min(s.len());
        while i > 0 && !s.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    fn prev_char_boundary(s: &str, idx: usize) -> usize {
        let mut i = Self::clamp_char_boundary(s, idx);
        if i == 0 {
            return 0;
        }
        i -= 1;
        while i > 0 && !s.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    fn next_char_boundary(s: &str, idx: usize) -> usize {
        let cur = Self::clamp_char_boundary(s, idx);
        if cur >= s.len() {
            return s.len();
        }
        let mut i = cur + 1;
        while i < s.len() && !s.is_char_boundary(i) {
            i += 1;
        }
        i
    }

    fn toolbar_btns(&self, w: i32) -> [legacy_lib_wayland::Rect; 4] {
        use legacy_lib_wayland::Rect;
        let b_new = Rect::new(8, 4, 86, 26);
        let b_save = Rect::new(100, 4, 72, 26);
        let b_run = Rect::new(178, 4, 92, 26);
        let lang_w = 132.min((w - 284).max(80));
        let b_lang = Rect::new((w - lang_w - 8).max(276), 4, lang_w, 26);
        [b_new, b_save, b_run, b_lang]
    }
}

impl App for Editor {
    fn id(&self) -> &'static str { "editor" }
    fn title(&self) -> String { format!("{}{} - Code Studio", self.path, if self.modified { " *" } else { "" }) }
    fn size(&self) -> (i32, i32) { (760, 520) }

    fn event(&mut self, ev: InputEvent, w: i32, h: i32) -> bool {
        let rows = self.text_rows(h);
        match ev {
            InputEvent::PointerMotion { x, y } => {
                self.mouse = (x, y);
                if self.menu.is_some() {
                    self.dirty = true;
                    return true;
                }
                false
            }
            InputEvent::PointerAxis { axis: 0, delta } => {
                let max_top = self.lines.len().saturating_sub(rows) as i32;
                self.top = (self.top as i32 - delta * 3).clamp(0, max_top) as usize;
                self.dirty = true;
                true
            }
            InputEvent::PointerButton { button: 0x111, pressed: true } => {
                self.menu = Some(self.mouse);
                self.dirty = true;
                true
            }
            InputEvent::PointerButton { button: 0x110, pressed: true } => {
                let (mx, my) = self.mouse;
                if let Some((ex, ey)) = self.menu.take() {
                    let mw = 176;
                    let mh = ED_MENU.len() as i32 * 24 + 8;
                    let rx = ex.clamp(4, (w - mw - 4).max(4));
                    let ry = ey.clamp(ED_TOP_H + 2, (h - mh - 26).max(ED_TOP_H + 2));
                    if mx >= rx && mx < rx + mw && my >= ry && my < ry + mh {
                        match ((my - ry - 4) / 24) as usize {
                            0 => self.trigger_run(),
                            1 => self.save(),
                            2 => self.load_template(),
                            3 => {
                                self.lang = self.lang.next();
                                self.status = format!("Toolchain: {}", self.lang.label());
                            }
                            4 => self.output.clear(),
                            _ => {}
                        }
                        self.dirty = true;
                        return true;
                    }
                }
                if my < ED_TOP_H {
                    let btns = self.toolbar_btns(w);
                    if btns[0].contains(mx, my) {
                        self.load_template();
                    } else if btns[1].contains(mx, my) {
                        self.save();
                    } else if btns[2].contains(mx, my) {
                        self.trigger_run();
                    } else if btns[3].contains(mx, my) {
                        self.lang = self.lang.next();
                        self.status = format!("Toolchain: {} (click 'Template' or edit & F5)", self.lang.label());
                    }
                    self.dirty = true;
                    return true;
                }
                let text_bottom = ED_TOP_H + (rows as i32) * 16;
                if my >= ED_TOP_H && my < text_bottom && mx >= 48 {
                    let line_idx = self.top + ((my - ED_TOP_H) / 16) as usize;
                    if line_idx < self.lines.len() {
                        self.cy = line_idx;
                        let target_col = ((mx - 48 + 4) / 8).max(0) as usize;
                        let line = &self.lines[self.cy];
                        self.cx = line
                            .char_indices()
                            .nth(target_col)
                            .map(|(idx, _)| idx)
                            .unwrap_or(line.len());
                        self.dirty = true;
                        return true;
                    }
                }
                self.dirty = true;
                true
            }
            InputEvent::Key { pressed: true, code, ascii, ctrl, .. } => {
                self.menu = None;
                self.cx = Self::clamp_char_boundary(&self.lines[self.cy], self.cx);
                if ctrl && code == 0x1F {
                    self.save();
                } else if ctrl && code == 0x31 {
                    self.load_template();
                } else if code == 0x3F {
                    self.trigger_run();
                } else if code == 0x48 {
                    self.cy = self.cy.saturating_sub(1);
                } else if code == 0x50 {
                    self.cy = (self.cy + 1).min(self.lines.len() - 1);
                } else if code == 0x4B {
                    if self.cx > 0 {
                        self.cx = Self::prev_char_boundary(&self.lines[self.cy], self.cx);
                    } else if self.cy > 0 {
                        self.cy -= 1;
                        self.cx = self.lines[self.cy].len();
                    }
                } else if code == 0x4D {
                    if self.cx < self.lines[self.cy].len() {
                        self.cx = Self::next_char_boundary(&self.lines[self.cy], self.cx);
                    } else if self.cy + 1 < self.lines.len() {
                        self.cy += 1;
                        self.cx = 0;
                    }
                } else if code == 0x47 {
                    let ind = Self::indent_of(&self.lines[self.cy]);
                    self.cx = if self.cx == ind { 0 } else { ind };
                } else if code == 0x4F {
                    self.cx = self.lines[self.cy].len();
                } else if code == 0x49 {
                    self.cy = self.cy.saturating_sub(rows);
                } else if code == 0x51 {
                    self.cy = (self.cy + rows).min(self.lines.len() - 1);
                } else if code == 0x53 {
                    let cx = Self::clamp_char_boundary(&self.lines[self.cy], self.cx);
                    if cx < self.lines[self.cy].len() {
                        self.lines[self.cy].remove(cx);
                    } else if self.cy + 1 < self.lines.len() {
                        let next = self.lines.remove(self.cy + 1);
                        self.lines[self.cy].push_str(&next);
                    }
                    self.modified = true;
                } else if code == 0x0F {
                    let n = 4 - self.cx % 4;
                    for _ in 0..n {
                        self.lines[self.cy].insert(self.cx, ' ');
                        self.cx += 1;
                    }
                    self.modified = true;
                } else if code == 0x1C {
                    let cx = Self::clamp_char_boundary(&self.lines[self.cy], self.cx);
                    let line = &self.lines[self.cy];
                    let mut indent = Self::indent_of(line);
                    let before_cur = line[..cx].trim_end();
                    if before_cur.ends_with('{') || before_cur.ends_with(':') {
                        indent += 4;
                    }
                    let rest = self.lines[self.cy].split_off(cx);
                    let rest = if rest.trim_start().starts_with('}') && indent >= 4 && self.lines[self.cy].trim_end().ends_with('{') {
                        let closing = format!("{}{}", " ".repeat(indent - 4), rest.trim_start());
                        self.lines.insert(self.cy + 1, " ".repeat(indent));
                        self.lines.insert(self.cy + 2, closing);
                        self.cy += 1;
                        self.cx = indent;
                        self.modified = true;
                        self.dirty = true;
                        if self.cy >= self.top + rows {
                            self.top = self.cy + 1 - rows;
                        }
                        return true;
                    } else {
                        rest
                    };
                    self.lines.insert(self.cy + 1, format!("{}{}", " ".repeat(indent), rest));
                    self.cy += 1;
                    self.cx = indent;
                    self.modified = true;
                } else if code == 0x0E {
                    if self.cx > 0 {
                        let prev = Self::prev_char_boundary(&self.lines[self.cy], self.cx);
                        self.lines[self.cy].remove(prev);
                        self.cx = prev;
                    } else if self.cy > 0 {
                        let cur = self.lines.remove(self.cy);
                        self.cy -= 1;
                        self.cx = self.lines[self.cy].len();
                        self.lines[self.cy].push_str(&cur);
                    }
                    self.modified = true;
                } else if ascii >= 32 && ascii < 127 && !ctrl {
                    let cx = Self::clamp_char_boundary(&self.lines[self.cy], self.cx);
                    self.lines[self.cy].insert(cx, ascii as char);
                    self.cx = cx + 1;
                    self.modified = true;
                } else {
                    return false;
                }
                self.cx = Self::clamp_char_boundary(&self.lines[self.cy], self.cx);
                if self.cy < self.top {
                    self.top = self.cy;
                } else if self.cy >= self.top + rows {
                    self.top = self.cy + 1 - rows;
                }
                self.dirty = true;
                true
            }
            _ => false,
        }
    }

    fn tick(&mut self, _t: u64) -> bool {
        let d = self.dirty;
        self.dirty = false;
        d
    }

    fn paint(&mut self, cv: &mut Canvas) {
        use legacy_lib_cc::{classify_line, SyntaxClass};
        cv.clear(0x11131A);
        if cv.w < 64 || cv.h < 48 {
            return;
        }

        // Top IDE toolbar
        cv.fill_rect(0, 0, cv.w, ED_TOP_H, PANEL);
        cv.fill_rect(0, ED_TOP_H - 1, cv.w, 1, 0x2A2F3B);
        let btns = self.toolbar_btns(cv.w);
        let lang_lbl = format!("Lang: {}", self.lang.label());
        let specs = [
            (btns[0], "Template", false),
            (btns[1], "Save", false),
            (btns[2], "Run (F5)", true),
            (btns[3], lang_lbl.as_str(), false),
        ];
        for (r, lbl, primary) in specs {
            let hov = r.contains(self.mouse.0, self.mouse.1);
            let bg = if primary { if hov { 0x62A8FF } else { ACCENT } } else if hov { 0x353B49 } else { PANEL_HI };
            let fg = if primary { 0x0B1220 } else { FG };
            cv.fill_rounded(r.x, r.y, r.w, r.h, 4, bg);
            let tx = r.x + ((r.w - (lbl.len() as i32 * 8)) / 2).max(4);
            cv.text_clip(tx, r.y + 5, lbl, fg, ((r.w - 8) / 8).max(1) as usize);
        }

        let rows = self.text_rows(cv.h);
        let cols = ((cv.w - 52) / 8).max(1) as usize;
        let max_clip_cols = ((cv.w - 16) / 8).max(1) as usize;
        for (i, l) in self.lines.iter().enumerate().skip(self.top).take(rows) {
            let y = ED_TOP_H + ((i - self.top) * 16) as i32;
            if self.output_error_line == Some(i + 1) {
                cv.fill_rect(0, y, cv.w, 16, 0x3A1F24);
            } else if i == self.cy {
                cv.fill_rect(44, y, (cv.w - 44).max(0), 16, 0x181B24);
            }
            cv.text(4, y, &format!("{:>4}", i + 1), if self.output_error_line == Some(i + 1) { BAD } else { 0x4A5163 });
            let classes = classify_line(self.lang, l);
            let mut cur_col_idx = 0usize;
            let mut run_start = 0usize;
            let mut run_x = 0usize;
            let mut run_color = FG;
            let mut have_run = false;
            for (b_idx, ch) in l.char_indices() {
                if cur_col_idx >= cols {
                    break;
                }
                let cls = classes.get(b_idx).copied().unwrap_or(SyntaxClass::Plain);
                let col = match cls {
                    SyntaxClass::Keyword => 0xC792EA,
                    SyntaxClass::Type => 0x82AAFF,
                    SyntaxClass::Number => 0xF78C6C,
                    SyntaxClass::Str => 0xC3E88D,
                    SyntaxClass::Comment => 0x5C6370,
                    SyntaxClass::Operator => 0x89DDFF,
                    SyntaxClass::Directive => 0xFFCB6B,
                    SyntaxClass::Ident => 0xD7DCE5,
                    SyntaxClass::Plain => FG,
                };
                if have_run && col != run_color {
                    cv.text(48 + run_x as i32 * 8, y, &l[run_start..b_idx], run_color);
                    run_start = b_idx;
                    run_x = cur_col_idx;
                    run_color = col;
                } else if !have_run {
                    run_start = b_idx;
                    run_x = cur_col_idx;
                    run_color = col;
                    have_run = true;
                }
                cur_col_idx += 1;
                if cur_col_idx >= cols {
                    let end = b_idx + ch.len_utf8();
                    cv.text(48 + run_x as i32 * 8, y, &l[run_start..end], run_color);
                    have_run = false;
                    break;
                }
            }
            if have_run {
                cv.text(48 + run_x as i32 * 8, y, &l[run_start..], run_color);
            }
        }
        if self.cy < self.lines.len() && self.cy >= self.top && self.cy < self.top + rows {
            let line = &self.lines[self.cy];
            let cx = Self::clamp_char_boundary(line, self.cx);
            let cur_cols = line[..cx].chars().count();
            let x = 48 + (cur_cols.min(cols) as i32) * 8;
            let y = ED_TOP_H + ((self.cy - self.top) * 16) as i32;
            cv.fill_rect(x, y, 2, 16, ACCENT);
        }
        if !self.output.is_empty() {
            let oy = ED_TOP_H + (rows * 16) as i32;
            cv.fill_rect(0, oy, cv.w, (cv.h - 22 - oy).max(0), 0x0B0D11);
            cv.fill_rect(0, oy, cv.w, 1, 0x2A2F3B);
            cv.text(8, oy + 2, "Compiler & Execution Output", DIM);
            let shown = self.output.len().min(8);
            let first = self.output.len() - shown;
            for (k, l) in self.output.iter().skip(first).enumerate() {
                let col = if l.contains("error") || l.contains("Error") { BAD } else { 0xCFD5E0 };
                cv.text_clip(8, oy + 18 + k as i32 * 16, l, col, max_clip_cols);
            }
        }
        if let Some((ex, ey)) = self.menu {
            let mw = 176;
            let mh = ED_MENU.len() as i32 * 24 + 8;
            let rx = ex.clamp(4, (cv.w - mw - 4).max(4));
            let ry = ey.clamp(ED_TOP_H + 2, (cv.h - mh - 26).max(ED_TOP_H + 2));
            cv.fill_rounded(rx - 1, ry - 1, mw + 2, mh + 2, 5, 0x353B49);
            cv.fill_rounded(rx, ry, mw, mh, 5, PANEL);
            for (idx, lbl) in ED_MENU.iter().enumerate() {
                let iy = ry + 4 + idx as i32 * 24;
                if self.mouse.0 >= rx && self.mouse.0 < rx + mw && self.mouse.1 >= iy && self.mouse.1 < iy + 24 {
                    cv.fill_rect(rx + 2, iy, mw - 4, 24, 0x2B3A57);
                }
                cv.text(rx + 10, iy + 4, lbl, FG);
            }
        }
        cv.fill_rect(0, cv.h - 22, cv.w, 22, PANEL);
        cv.text_clip(8, cv.h - 20, &format!("{} | Ln {}, Col {}", self.status, self.cy + 1, self.cx + 1), DIM, max_clip_cols);
    }
}

// ---------------------------------------------------------------------------
// System monitor: real kernel/hardware telemetry
// ---------------------------------------------------------------------------
pub struct Monitor {
    hist_heap: Vec<u32>,
    hist_frames: Vec<u32>,
    last_ticks: u64,
    dirty: bool,
}

impl Monitor {
    pub fn new() -> Self {
        Self { hist_heap: Vec::new(), hist_frames: Vec::new(), last_ticks: 0, dirty: true }
    }
}

impl App for Monitor {
    fn id(&self) -> &'static str { "monitor" }
    fn title(&self) -> String { "System Monitor".into() }
    fn size(&self) -> (i32, i32) { (560, 380) }
    fn event(&mut self, _e: InputEvent, _w: i32, _h: i32) -> bool { false }

    fn tick(&mut self, ticks: u64) -> bool {
        if ticks >= self.last_ticks + 50 {
            self.last_ticks = ticks;
            let (used, free) = crate::mem::heap_usage();
            let pct = (used as u64 * 100 / (used + free).max(1) as u64) as u32;
            self.hist_heap.push(pct);
            let mem = *crate::mem::MEMORY_SUMMARY.lock();
            let total = (mem.usable_bytes / 4096).max(1);
            let free_f = crate::mem::FRAME_ALLOCATOR.lock().free_frame_count() as u64;
            self.hist_frames.push(((total - free_f.min(total)) * 100 / total) as u32);
            if self.hist_heap.len() > 60 {
                self.hist_heap.remove(0);
                self.hist_frames.remove(0);
            }
            self.dirty = true;
        }
        let d = self.dirty;
        self.dirty = false;
        d
    }

    fn paint(&mut self, cv: &mut Canvas) {
        cv.clear(BG);
        let ticks = crate::arch::KERNEL_TICKS.load(Ordering::Relaxed);
        let (used, free) = crate::mem::heap_usage();
        let mem = *crate::mem::MEMORY_SUMMARY.lock();
        let free_f = crate::mem::FRAME_ALLOCATOR.lock().free_frame_count();
        let cpu = crate::hal::cpu_info();
        let secs = ticks / 100;
        cv.text(14, 12, &format!("CPU    {}", cpu.brand), FG);
        cv.text(14, 30, &format!("Cores  {}   TSC {} MHz   AVX2 {}", cpu.logical_cores, cpu.tsc_mhz, if cpu.has_avx2 { "yes" } else { "no" }), DIM);
        cv.text(14, 48, &format!("Uptime {:02}:{:02}:{:02}   ticks {}", secs / 3600, (secs / 60) % 60, secs % 60, ticks), DIM);
        let graph = |cv: &mut Canvas, y: i32, label: &str, hist: &Vec<u32>, col: u32, detail: &str| {
            cv.text(14, y, label, FG);
            cv.text(cv.w - 14 - detail.len() as i32 * 8, y, detail, DIM);
            cv.fill_rounded(14, y + 20, cv.w - 28, 90, 6, PANEL);
            for (i, v) in hist.iter().enumerate() {
                let bw = (cv.w - 36) / 60;
                let bh = (*v as i32 * 82) / 100;
                cv.fill_rect(18 + i as i32 * bw, y + 20 + 86 - bh, bw.max(2) - 1, bh, col);
            }
        };
        graph(cv, 78, "Kernel heap", &self.hist_heap, ACCENT, &format!("{} / {} KiB", used / 1024, (used + free) / 1024));
        graph(cv, 200, "Physical memory", &self.hist_frames, GOOD, &format!("{} MiB usable, {} free frames", mem.usable_bytes / 1048576, free_f));
        let (procs, _) = {
            let mut st = crate::sys_state::SYS_STATE.lock();
            st.ensure_init();
            (st.procs.len(), 0)
        };
        let (pkgs, kls) = {
            let v = crate::vfs::VFS.lock();
            (v.packages().len(), v.loaded_kls().len())
        };
        cv.text(14, 330, &format!("Processes {}   Packages {}   KLs {}", procs, pkgs, kls), DIM);
    }
}

// ---------------------------------------------------------------------------
// About LegacyOS & Interactive System Hub
// ---------------------------------------------------------------------------
pub struct About {
    mouse: (i32, i32),
    launch_btns: Vec<(Button, &'static str)>,
    action_btns: Vec<(Button, &'static str)>,
    pub spawn_request: Option<(&'static str, Option<String>)>,
    pub cmd_request: Option<String>,
    last_action: String,
    last_ticks: u64,
    dirty: bool,
}

impl About {
    pub fn new() -> Self {
        let launch_btns = alloc::vec![
            (Button::new("Terminal", 24, 290, 114, 30), "terminal"),
            (Button::new("Files", 146, 290, 94, 30), "files"),
            (Button::new("Code Studio", 248, 290, 122, 30), "editor"),
            (Button::new("Browsy", 378, 290, 96, 30), "browsy"),
            (Button::new("GPU Tester", 482, 290, 126, 30), "gputest"),
        ];
        let action_btns = alloc::vec![
            (Button::new("Settings", 24, 344, 118, 30), "app:settings"),
            (Button::new("Sync Disk", 150, 344, 124, 30), "cmd:sync"),
            (Button::new("Net DHCP", 282, 344, 124, 30), "cmd:ifconfig dhcp"),
            (Button::new("Run Installer", 414, 344, 140, 30), "cmd:install"),
        ];
        Self {
            mouse: (0, 0),
            launch_btns,
            action_btns,
            spawn_request: None,
            cmd_request: None,
            last_action: String::from("Live hardware & OS hub ready."),
            last_ticks: 0,
            dirty: true,
        }
    }

    pub fn set_action_result(&mut self, msg: &str) {
        let first = msg.lines().find(|l| !l.trim().is_empty()).unwrap_or("Done.");
        self.last_action = String::from(first.trim());
        self.dirty = true;
    }
}

impl App for About {
    fn id(&self) -> &'static str { "about" }
    fn title(&self) -> String { "About LegacyOS & Hub".into() }
    fn size(&self) -> (i32, i32) { (640, 440) }

    fn tick(&mut self, ticks: u64) -> bool {
        if ticks >= self.last_ticks + 100 {
            self.last_ticks = ticks;
            self.dirty = true;
        }
        core::mem::take(&mut self.dirty)
    }

    fn event(&mut self, ev: InputEvent, _w: i32, _h: i32) -> bool {
        match ev {
            InputEvent::PointerMotion { x, y } => {
                self.mouse = (x, y);
                self.dirty = true;
                true
            }
            InputEvent::PointerButton { button: 0x110, pressed: true } => {
                let (mx, my) = self.mouse;
                for (btn, app_id) in &self.launch_btns {
                    if btn.hit(mx, my) {
                        self.spawn_request = Some((*app_id, None));
                        self.last_action = format!("Opening {}...", btn.label);
                        self.dirty = true;
                        return true;
                    }
                }
                for (btn, act) in &self.action_btns {
                    if btn.hit(mx, my) {
                        if let Some(app_id) = act.strip_prefix("app:") {
                            let target: &'static str = match app_id {
                                "settings" => "settings",
                                _ => "about",
                            };
                            self.spawn_request = Some((target, None));
                            self.last_action = format!("Opening {}...", btn.label);
                        } else if let Some(cmd) = act.strip_prefix("cmd:") {
                            self.cmd_request = Some(String::from(cmd));
                            self.last_action = format!("Executing '{}'...", cmd);
                        }
                        self.dirty = true;
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }

    fn paint(&mut self, cv: &mut Canvas) {
        cv.clear(BG);
        cv.fill_rounded(20, 18, 56, 56, 28, ACCENT);
        cv.text(39, 38, "LX", 0x0B1220);
        cv.text(92, 22, "LegacyOS / x86_64 Interactive System Hub", FG);
        cv.text(92, 42, "Bare-Metal Rust Kernel 0.2.0 | WayLegacy Compositor", DIM);
        cv.text(92, 60, "Toolchains: C, C++, Rust, Python 3, ASM, Leg (.ex/.kl/.rpkg)", DIM);

        let cpu = crate::hal::cpu_info();
        let mem = *crate::mem::MEMORY_SUMMARY.lock();
        let net_snap = crate::net::snapshot();
        let net_hw = crate::hal::probe_network_hardware();
        let fps = super::shell::MEASURED_FPS.load(Ordering::Relaxed);
        let root_dev = crate::persist::mounted_root_device();
        let (vfs_files, vfs_bytes, pkgs, kls) = {
            let v = crate::vfs::VFS.lock();
            (v.list().len(), v.total_bytes(), v.packages().len(), v.loaded_kls().len())
        };
        let pci_count = unsafe { crate::hal::scan_pci().len() };

        cv.fill_rounded(20, 92, (cv.w - 40).max(200), 174, 6, PANEL);
        let max_c = ((cv.w - 64) / 8).max(20) as usize;
        cv.text_clip(32, 104, &format!("CPU     {} ({} cores, {} MHz)", cpu.brand, cpu.logical_cores, cpu.tsc_mhz), FG, max_c);
        cv.text_clip(32, 126, &format!("Memory  {} MiB usable | PCI Functions: {}", mem.usable_bytes / 1048576, pci_count), FG, max_c);
        if let Some(g) = crate::gfx::geometry() {
            cv.text_clip(32, 148, &format!("Display {}x{} {}bpp | Live Compositor: {} FPS", g.width, g.height, g.bpp, fps), FG, max_c);
        }
        cv.text_clip(32, 170, &format!("Storage Root={} | VFS: {} files ({} KiB)", root_dev, vfs_files, vfs_bytes / 1024), FG, max_c);
        let net_line = if let Some(s) = net_snap {
            format!("Network {} ({}) Link={} IP={}", s.ifname, s.driver_name, if s.link_up { "UP" } else { "DOWN" }, crate::net::format_ipv4(s.ip))
        } else {
            format!("Network {} ({})", net_hw.ethernet_name, if net_hw.ethernet_up { "Link UP" } else { "Link DOWN" })
        };
        cv.text_clip(32, 192, &net_line, FG, max_c);
        cv.text_clip(32, 214, &format!("System  {} .rpkg packages | {} .kl modules | VM={}", pkgs, kls, if cpu.is_hypervisor { cpu.hypervisor_sig.as_str() } else { "BareMetal" }), DIM, max_c);

        cv.text(24, 270, "Quick Launch Applications:", DIM);
        for (btn, _) in &self.launch_btns {
            let hov = btn.hit(self.mouse.0, self.mouse.1);
            btn.paint(cv, hov, false);
        }
        cv.text(24, 326, "System Controls:", DIM);
        for (idx, (btn, _)) in self.action_btns.iter().enumerate() {
            let hov = btn.hit(self.mouse.0, self.mouse.1);
            btn.paint(cv, hov, idx == 3);
        }

        cv.fill_rect(0, cv.h - 28, cv.w, 28, PANEL);
        cv.text_clip(14, cv.h - 22, &self.last_action, GOOD, ((cv.w - 28) / 8).max(12) as usize);
    }
}

pub type BoxedApp = Box<dyn App>;
