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

    fn event(&mut self, ev: InputEvent, _w: i32, _h: i32) -> bool {
        match ev {
            InputEvent::Key { pressed: true, code, ascii, ctrl, .. } => {
                if ctrl && code == 0x2E {
                    self.input.clear();
                    self.lines.push("^C".into());
                } else if ctrl && code == 0x26 {
                    self.lines.clear();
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
// Code editor: syntax highlighting, auto indent, compile and run for .leg files
// ---------------------------------------------------------------------------
pub struct Editor {
    path: String,
    lines: Vec<String>,
    cx: usize,
    cy: usize,
    top: usize,
    modified: bool,
    status: String,
    dirty: bool,
    /// Output pane contents after F5 (compiler messages and program output).
    output: Vec<String>,
    output_error_line: Option<usize>,
    /// Set by F5; the shell compiles and runs the saved file and hands the text back.
    pub run_request: Option<String>,
}

impl Editor {
    pub fn new(path: &str) -> Self {
        let text = crate::vfs::VFS.lock().read(path).and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
        let mut lines: Vec<String> = text.split('\n').map(|s| s.to_string()).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        let hint = if path.ends_with(".leg") { "Ctrl+S save   F5 compile and run" } else { "Ctrl+S save" };
        Self { path: path.into(), lines, cx: 0, cy: 0, top: 0, modified: false, status: hint.into(), dirty: true, output: Vec::new(), output_error_line: None, run_request: None }
    }

    fn save(&mut self) {
        let data = self.lines.join("\n").into_bytes();
        crate::vfs::VFS.lock().write(&self.path, data);
        self.modified = false;
        self.status = format!("Saved {}", self.path);
    }

    fn is_leg(&self) -> bool {
        self.path.ends_with(".leg")
    }

    /// The shell calls this with the result of compiling and running the file.
    pub fn set_run_output(&mut self, text: &str) {
        self.output = text.lines().map(|l| l.to_string()).collect();
        // Compiler errors look like `... error (line N): message`; mark that line in the editor.
        self.output_error_line = self.output.iter().find_map(|l| {
            let i = l.find("error (line ")?;
            let rest = &l[i + "error (line ".len()..];
            rest[..rest.find(')')?].parse::<usize>().ok()
        });
        self.status = if self.output_error_line.is_some() { "Compile failed".into() } else { "Finished".into() };
        self.dirty = true;
    }

    fn output_rows(&self) -> usize {
        if self.output.is_empty() { 0 } else { self.output.len().min(8) + 1 }
    }

    fn text_rows(&self, h: i32) -> usize {
        (((h - 24) / 16) as usize).saturating_sub(self.output_rows()).max(1)
    }

    fn indent_of(line: &str) -> usize {
        line.bytes().take_while(|&b| b == b' ').count()
    }
}

impl App for Editor {
    fn id(&self) -> &'static str { "editor" }
    fn title(&self) -> String { format!("{}{} - Editor", self.path, if self.modified { " *" } else { "" }) }
    fn size(&self) -> (i32, i32) { (680, 480) }

    fn event(&mut self, ev: InputEvent, _w: i32, h: i32) -> bool {
        let InputEvent::Key { pressed: true, code, ascii, ctrl, .. } = ev else { return false };
        let rows = self.text_rows(h);
        if ctrl && code == 0x1F {
            self.save();
        } else if code == 0x3F {
            // F5: save, then ask the shell to compile and run.
            if self.is_leg() {
                self.save();
                self.run_request = Some(self.path.clone());
                self.status = "Running...".into();
            } else {
                self.status = "F5 runs .leg files only".into();
            }
        } else if code == 0x48 {
            self.cy = self.cy.saturating_sub(1);
        } else if code == 0x50 {
            self.cy = (self.cy + 1).min(self.lines.len() - 1);
        } else if code == 0x4B {
            if self.cx > 0 { self.cx -= 1 } else if self.cy > 0 { self.cy -= 1; self.cx = self.lines[self.cy].len() }
        } else if code == 0x4D {
            if self.cx < self.lines[self.cy].len() { self.cx += 1 } else if self.cy + 1 < self.lines.len() { self.cy += 1; self.cx = 0 }
        } else if code == 0x47 {
            // Home: first non-blank, then column 0
            let ind = Self::indent_of(&self.lines[self.cy]);
            self.cx = if self.cx == ind { 0 } else { ind };
        } else if code == 0x4F {
            self.cx = self.lines[self.cy].len();
        } else if code == 0x49 {
            self.cy = self.cy.saturating_sub(rows);
        } else if code == 0x51 {
            self.cy = (self.cy + rows).min(self.lines.len() - 1);
        } else if code == 0x53 {
            // Delete
            if self.cx < self.lines[self.cy].len() {
                self.lines[self.cy].remove(self.cx);
            } else if self.cy + 1 < self.lines.len() {
                let next = self.lines.remove(self.cy + 1);
                self.lines[self.cy].push_str(&next);
            }
            self.modified = true;
        } else if code == 0x0F {
            // Tab inserts spaces up to the next multiple of four.
            let n = 4 - self.cx % 4;
            for _ in 0..n {
                self.lines[self.cy].insert(self.cx, ' ');
                self.cx += 1;
            }
            self.modified = true;
        } else if code == 0x1C {
            // Enter keeps the indentation; after an opening brace it indents one level deeper.
            let line = &self.lines[self.cy];
            let mut indent = Self::indent_of(line);
            if line[..self.cx.min(line.len())].trim_end().ends_with('{') {
                indent += 4;
            }
            let rest = self.lines[self.cy].split_off(self.cx);
            let rest = if rest.trim_start().starts_with('}') && indent >= 4 && self.lines[self.cy].trim_end().ends_with('{') {
                // Enter between `{` and `}`: the closing brace goes on its own, shallower line.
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
                self.lines[self.cy].remove(self.cx - 1);
                self.cx -= 1;
            } else if self.cy > 0 {
                let cur = self.lines.remove(self.cy);
                self.cy -= 1;
                self.cx = self.lines[self.cy].len();
                self.lines[self.cy].push_str(&cur);
            }
            self.modified = true;
        } else if ascii >= 32 && ascii < 127 && !ctrl {
            self.lines[self.cy].insert(self.cx, ascii as char);
            self.cx += 1;
            self.modified = true;
        } else {
            return false;
        }
        self.cx = self.cx.min(self.lines[self.cy].len());
        if self.cy < self.top {
            self.top = self.cy;
        } else if self.cy >= self.top + rows {
            self.top = self.cy + 1 - rows;
        }
        self.dirty = true;
        true
    }

    fn tick(&mut self, _t: u64) -> bool {
        let d = self.dirty;
        self.dirty = false;
        d
    }

    fn paint(&mut self, cv: &mut Canvas) {
        use legacy_lib_leg::highlight::{classify_line, Class};
        cv.clear(0x11131A);
        let rows = self.text_rows(cv.h);
        let cols = ((cv.w - 52) / 8) as usize;
        let leg = self.is_leg();
        for (i, l) in self.lines.iter().enumerate().skip(self.top).take(rows) {
            let y = ((i - self.top) * 16) as i32;
            if self.output_error_line == Some(i + 1) {
                cv.fill_rect(0, y, cv.w, 16, 0x3A1F24);
            } else if i == self.cy {
                cv.fill_rect(44, y, cv.w - 44, 16, 0x181B24);
            }
            cv.text(4, y, &format!("{:>4}", i + 1), if self.output_error_line == Some(i + 1) { BAD } else { 0x4A5163 });
            if leg {
                let classes = classify_line(l);
                for (k, ch) in l.bytes().enumerate().take(cols) {
                    let col = match classes[k] {
                        Class::Keyword => 0xC792EA,
                        Class::Number => 0xF78C6C,
                        Class::Str => 0xC3E88D,
                        Class::Comment => 0x5C6370,
                        Class::Operator => 0x89DDFF,
                        Class::Ident => 0xD7DCE5,
                        Class::Plain => FG,
                    };
                    let mut buf = [0u8; 4];
                    let s = (ch as char).encode_utf8(&mut buf);
                    cv.text(48 + k as i32 * 8, y, s, col);
                }
            } else {
                cv.text_clip(48, y, l, FG, cols);
            }
        }
        if self.cy >= self.top && self.cy < self.top + rows {
            let x = 48 + (self.cx as i32) * 8;
            let y = ((self.cy - self.top) * 16) as i32;
            cv.fill_rect(x, y, 2, 16, ACCENT);
        }
        // Output pane
        if !self.output.is_empty() {
            let oy = (rows * 16) as i32;
            cv.fill_rect(0, oy, cv.w, cv.h - 22 - oy, 0x0B0D11);
            cv.fill_rect(0, oy, cv.w, 1, 0x2A2F3B);
            cv.text(8, oy + 2, "Output", DIM);
            let shown = self.output.len().min(8);
            let first = self.output.len() - shown;
            for (k, l) in self.output.iter().skip(first).enumerate() {
                let col = if l.contains("error") { BAD } else { 0xCFD5E0 };
                cv.text_clip(8, oy + 18 + k as i32 * 16, l, col, ((cv.w - 16) / 8) as usize);
            }
        }
        cv.fill_rect(0, cv.h - 22, cv.w, 22, PANEL);
        cv.text(8, cv.h - 20, &format!("{}  Ln {}, Col {}", self.status, self.cy + 1, self.cx + 1), DIM);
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
        // One lock, two reads. `VFS` is a spin mutex and is not reentrant: taking it twice inside a
        // single expression keeps the first guard alive and deadlocks on the second.
        let (pkgs, kls) = {
            let v = crate::vfs::VFS.lock();
            (v.packages().len(), v.loaded_kls().len())
        };
        cv.text(14, 330, &format!("Processes {}   Packages {}   KLs {}", procs, pkgs, kls), DIM);
    }
}

// ---------------------------------------------------------------------------
// About
// ---------------------------------------------------------------------------
pub struct About;
impl App for About {
    fn id(&self) -> &'static str { "about" }
    fn title(&self) -> String { "About LegacyOS".into() }
    fn size(&self) -> (i32, i32) { (460, 320) }
    fn event(&mut self, _e: InputEvent, _w: i32, _h: i32) -> bool { false }
    fn paint(&mut self, cv: &mut Canvas) {
        cv.clear(BG);
        cv.fill_rounded(30, 30, 64, 64, 32, ACCENT);
        cv.text(52, 54, "LX", 0x0B1220);
        cv.text(112, 36, "LegacyOS", FG);
        cv.text(112, 56, "Kernel 0.3.0 (x86_64, Rust, MIT)", DIM);
        cv.text(112, 74, "Compositor: WayLegacy 1.0", DIM);
        let cpu = crate::hal::cpu_info();
        let mem = *crate::mem::MEMORY_SUMMARY.lock();
        cv.text(30, 130, &format!("CPU     {}", cpu.brand), FG);
        cv.text(30, 150, &format!("Memory  {} MiB usable", mem.usable_bytes / 1048576), FG);
        if let Some(g) = crate::gfx::geometry() {
            cv.text(30, 170, &format!("Display {}x{} {}bpp", g.width, g.height, g.bpp), FG);
        }
        cv.text(30, 190, "Formats .ex executable  .kl library  .rpkg package", DIM);
        cv.text(30, 260, "Released under the MIT License.", DIM);
    }
}

pub type BoxedApp = Box<dyn App>;
