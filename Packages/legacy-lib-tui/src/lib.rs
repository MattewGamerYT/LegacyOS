#![no_std]

//! LegacyOS Multi-Line Interactive Text Editor Buffer (`liblegacy_tui.kl`).

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

pub const TUI_ABI_VERSION: u32 = 0x0001_0000;

#[derive(Debug, Clone)]
pub struct TextEditorDoc {
    pub lines: Vec<String>,
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub scroll_row: usize,
    pub dirty: bool,
}

impl TextEditorDoc {
    pub fn from_str(text: &str) -> Self {
        let mut lines: Vec<String> = text.lines().map(String::from).collect();
        if text.ends_with('\n') || lines.is_empty() {
            lines.push(String::new());
        }
        Self {
            lines,
            cursor_row: 0,
            cursor_col: 0,
            scroll_row: 0,
            dirty: false,
        }
    }

    pub fn serialize(&self) -> String {
        let mut out = String::new();
        for (idx, l) in self.lines.iter().enumerate() {
            out.push_str(l);
            if idx + 1 < self.lines.len() {
                out.push('\n');
            }
        }
        out
    }

    fn clamp_col(&mut self) {
        let len = self.lines.get(self.cursor_row).map(|s| s.len()).unwrap_or(0);
        if self.cursor_col > len {
            self.cursor_col = len;
        }
    }

    pub fn move_up(&mut self) {
        if self.cursor_row > 0 {
            self.cursor_row -= 1;
            self.clamp_col();
        }
    }

    pub fn move_down(&mut self) {
        if self.cursor_row + 1 < self.lines.len() {
            self.cursor_row += 1;
            self.clamp_col();
        }
    }

    pub fn move_left(&mut self) {
        if self.cursor_col > 0 {
            self.cursor_col -= 1;
        } else if self.cursor_row > 0 {
            self.cursor_row -= 1;
            self.cursor_col = self.lines[self.cursor_row].len();
        }
    }

    pub fn move_right(&mut self) {
        let len = self.lines[self.cursor_row].len();
        if self.cursor_col < len {
            self.cursor_col += 1;
        } else if self.cursor_row + 1 < self.lines.len() {
            self.cursor_row += 1;
            self.cursor_col = 0;
        }
    }

    pub fn insert_char(&mut self, ch: char) {
        let line = &mut self.lines[self.cursor_row];
        let idx = self.cursor_col.min(line.len());
        line.insert(idx, ch);
        self.cursor_col = idx + ch.len_utf8();
        self.dirty = true;
    }

    pub fn insert_newline(&mut self) {
        let line = &mut self.lines[self.cursor_row];
        let idx = self.cursor_col.min(line.len());
        let tail = String::from(&line[idx..]);
        line.truncate(idx);
        self.cursor_row += 1;
        self.lines.insert(self.cursor_row, tail);
        self.cursor_col = 0;
        self.dirty = true;
    }

    pub fn backspace(&mut self) {
        if self.cursor_col > 0 {
            let line = &mut self.lines[self.cursor_row];
            let remove_idx = self.cursor_col.min(line.len()) - 1;
            line.remove(remove_idx);
            self.cursor_col = remove_idx;
            self.dirty = true;
        } else if self.cursor_row > 0 {
            let removed = self.lines.remove(self.cursor_row);
            self.cursor_row -= 1;
            self.cursor_col = self.lines[self.cursor_row].len();
            self.lines[self.cursor_row].push_str(&removed);
            self.dirty = true;
        }
    }

    pub fn ensure_visible(&mut self, visible_rows: usize) {
        let vis = visible_rows.max(1);
        if self.cursor_row < self.scroll_row {
            self.scroll_row = self.cursor_row;
        } else if self.cursor_row >= self.scroll_row + vis {
            self.scroll_row = self.cursor_row + 1 - vis;
        }
    }
}

#[no_mangle]
pub extern "C" fn tui_abi_version() -> u32 {
    TUI_ABI_VERSION
}
