#![no_std]

//! LegacyOS text library (`liblegacy_text.kl`): UTF-8 validation/decoding, display width,
//! word wrapping, and a gap-buffer line editor used by the editor and terminal.

extern crate alloc;
use alloc::vec::Vec;

pub const TEXT_ABI_VERSION: u32 = 0x0001_0000;

/// Decodes one UTF-8 scalar from the start of `b`. Returns (char, bytes_used).
/// Rejects overlong forms, surrogates, and values above U+10FFFF.
pub fn decode_utf8(b: &[u8]) -> Option<(char, usize)> {
    let b0 = *b.first()?;
    let (len, min, init) = match b0 {
        0x00..=0x7F => return Some((b0 as char, 1)),
        0xC2..=0xDF => (2, 0x80, (b0 & 0x1F) as u32),
        0xE0..=0xEF => (3, 0x800, (b0 & 0x0F) as u32),
        0xF0..=0xF4 => (4, 0x10000, (b0 & 0x07) as u32),
        _ => return None,
    };
    if b.len() < len {
        return None;
    }
    let mut cp = init;
    for &c in &b[1..len] {
        if c & 0xC0 != 0x80 {
            return None;
        }
        cp = (cp << 6) | (c & 0x3F) as u32;
    }
    if cp < min {
        return None;
    }
    char::from_u32(cp).map(|c| (c, len))
}

pub fn is_valid_utf8(mut b: &[u8]) -> bool {
    while !b.is_empty() {
        match decode_utf8(b) {
            Some((_, n)) => b = &b[n..],
            None => return false,
        }
    }
    true
}

/// Terminal cell width: 0 for combining marks / controls, 2 for East Asian wide, else 1.
pub fn char_width(c: char) -> usize {
    let u = c as u32;
    if u == 0 || (u < 32) || (0x7F..0xA0).contains(&u) {
        return 0;
    }
    if (0x0300..=0x036F).contains(&u) || (0x200B..=0x200F).contains(&u) || (0xFE00..=0xFE0F).contains(&u) {
        return 0;
    }
    if (0x1100..=0x115F).contains(&u)
        || (0x2E80..=0xA4CF).contains(&u)
        || (0xAC00..=0xD7A3).contains(&u)
        || (0xF900..=0xFAFF).contains(&u)
        || (0xFE30..=0xFE6F).contains(&u)
        || (0xFF00..=0xFF60).contains(&u)
        || (0xFFE0..=0xFFE6).contains(&u)
        || (0x1F300..=0x1F64F).contains(&u)
        || (0x20000..=0x3FFFD).contains(&u)
    {
        return 2;
    }
    1
}

pub fn str_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

/// Greedy word wrap to `cols` display columns. Words longer than a line are hard-broken.
pub fn wrap(text: &str, cols: usize) -> Vec<alloc::string::String> {
    use alloc::string::String;
    let mut out = Vec::new();
    if cols == 0 {
        return out;
    }
    for para in text.split('\n') {
        let mut line = String::new();
        let mut w = 0usize;
        for word in para.split(' ') {
            let ww = str_width(word);
            let need = if w == 0 { ww } else { w + 1 + ww };
            if need <= cols {
                if w != 0 {
                    line.push(' ');
                }
                line.push_str(word);
                w = need;
                continue;
            }
            if w != 0 {
                out.push(core::mem::take(&mut line));
                w = 0;
            }
            if ww <= cols {
                line.push_str(word);
                w = ww;
            } else {
                for ch in word.chars() {
                    let cw = char_width(ch);
                    if w + cw > cols {
                        out.push(core::mem::take(&mut line));
                        w = 0;
                    }
                    line.push(ch);
                    w += cw;
                }
            }
        }
        out.push(line);
    }
    out
}

/// Gap buffer for fast cursor-local edits.
pub struct GapBuffer {
    buf: Vec<u8>,
    gap_start: usize,
    gap_end: usize,
}

impl GapBuffer {
    pub fn new() -> Self {
        Self::with_capacity(64)
    }
    pub fn with_capacity(n: usize) -> Self {
        Self { buf: alloc::vec![0; n.max(8)], gap_start: 0, gap_end: n.max(8) }
    }
    pub fn len(&self) -> usize {
        self.buf.len() - (self.gap_end - self.gap_start)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn cursor(&self) -> usize {
        self.gap_start
    }
    fn grow(&mut self, extra: usize) {
        let gap = self.gap_end - self.gap_start;
        if gap >= extra {
            return;
        }
        let add = (extra - gap).max(self.buf.len());
        let tail = self.buf.len() - self.gap_end;
        self.buf.resize(self.buf.len() + add, 0);
        let new_end = self.buf.len() - tail;
        self.buf.copy_within(self.gap_end..self.gap_end + tail, new_end);
        self.gap_end = new_end;
    }
    pub fn move_to(&mut self, pos: usize) {
        let pos = pos.min(self.len());
        if pos < self.gap_start {
            let n = self.gap_start - pos;
            self.buf.copy_within(pos..self.gap_start, self.gap_end - n);
            self.gap_start -= n;
            self.gap_end -= n;
        } else if pos > self.gap_start {
            let n = pos - self.gap_start;
            self.buf.copy_within(self.gap_end..self.gap_end + n, self.gap_start);
            self.gap_start += n;
            self.gap_end += n;
        }
    }
    pub fn insert(&mut self, data: &[u8]) {
        self.grow(data.len());
        self.buf[self.gap_start..self.gap_start + data.len()].copy_from_slice(data);
        self.gap_start += data.len();
    }
    /// Deletes `n` bytes before the cursor.
    pub fn backspace(&mut self, n: usize) -> usize {
        let n = n.min(self.gap_start);
        self.gap_start -= n;
        n
    }
    pub fn delete_forward(&mut self, n: usize) -> usize {
        let n = n.min(self.buf.len() - self.gap_end);
        self.gap_end += n;
        n
    }
    pub fn to_vec(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(self.len());
        v.extend_from_slice(&self.buf[..self.gap_start]);
        v.extend_from_slice(&self.buf[self.gap_end..]);
        v
    }
}

impl Default for GapBuffer {
    fn default() -> Self {
        Self::new()
    }
}

#[no_mangle]
pub extern "C" fn text_abi_version() -> u32 {
    TEXT_ABI_VERSION
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_matches_std() {
        let samples: [&[u8]; 9] = [b"a", "é".as_bytes(), "€".as_bytes(), "😀".as_bytes(), &[0xC0, 0x80], &[0xED, 0xA0, 0x80], &[0xF4, 0x90, 0x80, 0x80], &[0xE2, 0x82], &[0xFF]];
        for s in samples {
            assert_eq!(decode_utf8(s).is_some(), core::str::from_utf8(s).is_ok(), "{:?}", s);
        }
        assert!(is_valid_utf8("héllo wörld 😀".as_bytes()));
        assert!(!is_valid_utf8(&[b'a', 0xC3]));
        assert_eq!(decode_utf8("€x".as_bytes()), Some(('€', 3)));
    }

    #[test]
    fn widths() {
        assert_eq!(str_width("abc"), 3);
        assert_eq!(str_width("日本"), 4);
        assert_eq!(str_width("e\u{0301}"), 1);
    }

    #[test]
    fn wrapping() {
        let l = wrap("the quick brown fox jumps", 10);
        assert_eq!(l, ["the quick", "brown fox", "jumps"]);
        let l = wrap("abcdefghijkl", 5);
        assert_eq!(l, ["abcde", "fghij", "kl"]);
        assert_eq!(wrap("a\n\nb", 4), ["a", "", "b"]);
        assert!(wrap("x", 0).is_empty());
    }

    #[test]
    fn gap_buffer_edits() {
        let mut g = GapBuffer::with_capacity(4);
        g.insert(b"hello world");
        assert_eq!(g.to_vec(), b"hello world");
        g.move_to(5);
        g.insert(b",");
        assert_eq!(g.to_vec(), b"hello, world");
        g.move_to(0);
        assert_eq!(g.delete_forward(1), 1);
        assert_eq!(g.to_vec(), b"ello, world");
        g.move_to(g.len());
        assert_eq!(g.backspace(5), 5);
        assert_eq!(g.to_vec(), b"ello, ");
        assert_eq!(g.backspace(100), 6);
        assert!(g.is_empty());
        // random-ish stress vs Vec model
        let mut model: std::vec::Vec<u8> = std::vec::Vec::new();
        let mut gb = GapBuffer::new();
        let mut seed = 12345u32;
        for _ in 0..2000 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let pos = (seed >> 8) as usize % (model.len() + 1);
            gb.move_to(pos);
            if seed % 3 == 0 && pos > 0 {
                gb.backspace(1);
                model.remove(pos - 1);
            } else {
                let b = b'a' + (seed % 26) as u8;
                gb.insert(&[b]);
                model.insert(pos, b);
            }
            assert_eq!(gb.len(), model.len());
        }
        assert_eq!(gb.to_vec(), model);
    }
}
