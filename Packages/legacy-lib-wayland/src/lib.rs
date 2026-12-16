#![no_std]

//! WayLegacy wire protocol (`liblegacy_wayland.kl`).
//!
//! A compact Wayland-style display protocol for LegacyOS. Clients and the
//! `WayLegacy` compositor exchange framed messages addressed to numbered
//! objects. Pixel data never travels in messages: clients render into shared
//! buffers (`wl_shm`-style pools) and send only `attach`/`damage`/`commit`.
//!
//! Wire format (little endian, 4-byte aligned):
//! ```text
//!  u32 object_id
//!  u16 opcode
//!  u16 size        (total message size in bytes, header included, multiple of 4)
//!  [args...]       (u32 words; strings are u32 length + bytes + NUL, padded to 4)
//! ```

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

pub const PROTOCOL_VERSION: u32 = 1;
pub const HEADER_SIZE: usize = 8;
pub const MAX_MESSAGE_SIZE: usize = 4096;

/// Well-known object id of the display singleton (always 1).
pub const DISPLAY_ID: u32 = 1;
/// First id a client may allocate.
pub const FIRST_CLIENT_ID: u32 = 2;
/// First id the compositor may allocate (server-side objects).
pub const FIRST_SERVER_ID: u32 = 0xFF00_0000;

/// Interfaces of the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Interface {
    Display = 1,
    Registry = 2,
    Compositor = 3,
    Shm = 4,
    ShmPool = 5,
    Buffer = 6,
    Surface = 7,
    Shell = 8,
    ShellSurface = 9,
    Seat = 10,
    Output = 11,
    Callback = 12,
}

impl Interface {
    pub fn from_u32(v: u32) -> Option<Self> {
        Some(match v {
            1 => Self::Display,
            2 => Self::Registry,
            3 => Self::Compositor,
            4 => Self::Shm,
            5 => Self::ShmPool,
            6 => Self::Buffer,
            7 => Self::Surface,
            8 => Self::Shell,
            9 => Self::ShellSurface,
            10 => Self::Seat,
            11 => Self::Output,
            12 => Self::Callback,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Display => "wl_display",
            Self::Registry => "wl_registry",
            Self::Compositor => "wl_compositor",
            Self::Shm => "wl_shm",
            Self::ShmPool => "wl_shm_pool",
            Self::Buffer => "wl_buffer",
            Self::Surface => "wl_surface",
            Self::Shell => "wl_shell",
            Self::ShellSurface => "wl_shell_surface",
            Self::Seat => "wl_seat",
            Self::Output => "wl_output",
            Self::Callback => "wl_callback",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        Some(match s {
            "wl_compositor" => Self::Compositor,
            "wl_shm" => Self::Shm,
            "wl_shell" => Self::Shell,
            "wl_seat" => Self::Seat,
            "wl_output" => Self::Output,
            _ => return None,
        })
    }
}

/// Pixel formats for shared buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ShmFormat {
    Argb8888 = 0,
    Xrgb8888 = 1,
}

impl ShmFormat {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Argb8888),
            1 => Some(Self::Xrgb8888),
            _ => None,
        }
    }
}

/// Client -> compositor requests (opcode numbering is per interface).
pub mod req {
    // wl_display
    pub const DISPLAY_SYNC: u16 = 0; // (callback_id)
    pub const DISPLAY_GET_REGISTRY: u16 = 1; // (registry_id)
    // wl_registry
    pub const REGISTRY_BIND: u16 = 0; // (name, interface_id_str, version, new_id)
    // wl_compositor
    pub const COMPOSITOR_CREATE_SURFACE: u16 = 0; // (new_id)
    // wl_shm
    pub const SHM_CREATE_POOL: u16 = 0; // (new_id, pool_handle, size)
    // wl_shm_pool
    pub const POOL_CREATE_BUFFER: u16 = 0; // (new_id, offset, w, h, stride, format)
    pub const POOL_DESTROY: u16 = 1;
    // wl_buffer
    pub const BUFFER_DESTROY: u16 = 0;
    // wl_surface
    pub const SURFACE_ATTACH: u16 = 0; // (buffer_id, x, y)
    pub const SURFACE_DAMAGE: u16 = 1; // (x, y, w, h)
    pub const SURFACE_FRAME: u16 = 2; // (callback_id)
    pub const SURFACE_COMMIT: u16 = 3;
    pub const SURFACE_DESTROY: u16 = 4;
    // wl_shell
    pub const SHELL_GET_SHELL_SURFACE: u16 = 0; // (new_id, surface_id)
    // wl_shell_surface
    pub const SHSURF_SET_TITLE: u16 = 0; // (string)
    pub const SHSURF_SET_APP_ID: u16 = 1; // (string)
    pub const SHSURF_SET_TOPLEVEL: u16 = 2;
    pub const SHSURF_MOVE: u16 = 3;
    pub const SHSURF_SET_MAXIMIZED: u16 = 4; // (0/1)
    pub const SHSURF_SET_MINIMIZED: u16 = 5;
    pub const SHSURF_CLOSE: u16 = 6;
    pub const SHSURF_PONG: u16 = 7; // (serial)
    // wl_seat
    pub const SEAT_GET_POINTER: u16 = 0;
    pub const SEAT_GET_KEYBOARD: u16 = 1;
}

/// Compositor -> client events.
pub mod evt {
    // wl_display
    pub const DISPLAY_ERROR: u16 = 0; // (object_id, code, string)
    pub const DISPLAY_DELETE_ID: u16 = 1; // (id)
    // wl_registry
    pub const REGISTRY_GLOBAL: u16 = 0; // (name, interface_str, version)
    // wl_shm
    pub const SHM_FORMAT: u16 = 0; // (format)
    // wl_buffer
    pub const BUFFER_RELEASE: u16 = 0;
    // wl_callback
    pub const CALLBACK_DONE: u16 = 0; // (data)
    // wl_shell_surface
    pub const SHSURF_PING: u16 = 0; // (serial)
    pub const SHSURF_CONFIGURE: u16 = 1; // (w, h, state_flags)
    pub const SHSURF_CLOSE: u16 = 2;
    // wl_seat -> pointer / keyboard share the seat object id as dispatcher
    pub const SEAT_CAPABILITIES: u16 = 0; // (caps bitmask)
    pub const POINTER_ENTER: u16 = 1; // (serial, surface_id, x, y)
    pub const POINTER_LEAVE: u16 = 2; // (serial, surface_id)
    pub const POINTER_MOTION: u16 = 3; // (time, x, y)
    pub const POINTER_BUTTON: u16 = 4; // (serial, time, button, state)
    pub const KEYBOARD_ENTER: u16 = 5; // (serial, surface_id)
    pub const KEYBOARD_LEAVE: u16 = 6; // (serial, surface_id)
    pub const KEYBOARD_KEY: u16 = 7; // (serial, time, key, state)
    pub const POINTER_AXIS: u16 = 8; // (time, axis, delta_signed)
    // wl_output
    pub const OUTPUT_MODE: u16 = 0; // (w, h, refresh_mhz)
}

pub const SEAT_CAP_POINTER: u32 = 1;
pub const SEAT_CAP_KEYBOARD: u32 = 2;

pub const STATE_MAXIMIZED: u32 = 1;
pub const STATE_ACTIVATED: u32 = 2;

pub const BUTTON_LEFT: u32 = 0x110;
pub const BUTTON_RIGHT: u32 = 0x111;
pub const BUTTON_MIDDLE: u32 = 0x112;
pub const AXIS_VERTICAL: u32 = 0;
pub const AXIS_HORIZONTAL: u32 = 1;
pub const KEY_STATE_RELEASED: u32 = 0;
pub const KEY_STATE_PRESSED: u32 = 1;

/// Protocol error codes (carried by `wl_display.error`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ErrorCode {
    InvalidObject = 0,
    InvalidMethod = 1,
    NoMemory = 2,
    InvalidArgument = 3,
    ProtocolViolation = 4,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    Truncated,
    BadSize,
    Unaligned,
    TooLarge,
    BadString,
}

/// A decoded protocol message header + raw argument words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub object: u32,
    pub opcode: u16,
    pub args: Vec<u32>,
}

impl Message {
    pub fn new(object: u32, opcode: u16) -> Self {
        Self { object, opcode, args: Vec::new() }
    }

    pub fn u32(mut self, v: u32) -> Self {
        self.args.push(v);
        self
    }

    pub fn i32(self, v: i32) -> Self {
        self.u32(v as u32)
    }

    /// Appends a string argument: `u32 len_with_nul`, bytes, NUL, zero padding.
    pub fn string(mut self, s: &str) -> Self {
        let bytes = s.as_bytes();
        let len = bytes.len() + 1;
        self.args.push(len as u32);
        let padded = (len + 3) & !3;
        let mut buf = alloc::vec![0u8; padded];
        buf[..bytes.len()].copy_from_slice(bytes);
        for c in buf.chunks(4) {
            self.args.push(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        }
        self
    }

    pub fn encoded_len(&self) -> usize {
        HEADER_SIZE + self.args.len() * 4
    }

    pub fn encode(&self, out: &mut Vec<u8>) -> Result<(), WireError> {
        let size = self.encoded_len();
        if size > MAX_MESSAGE_SIZE {
            return Err(WireError::TooLarge);
        }
        out.extend_from_slice(&self.object.to_le_bytes());
        out.extend_from_slice(&self.opcode.to_le_bytes());
        out.extend_from_slice(&(size as u16).to_le_bytes());
        for a in &self.args {
            out.extend_from_slice(&a.to_le_bytes());
        }
        Ok(())
    }

    /// Reads a string argument starting at `*pos` in `args`, advancing `*pos`.
    pub fn read_string(&self, pos: &mut usize) -> Result<String, WireError> {
        let len = *self.args.get(*pos).ok_or(WireError::Truncated)? as usize;
        if len == 0 || len > MAX_MESSAGE_SIZE {
            return Err(WireError::BadString);
        }
        let words = (len + 3) / 4;
        if *pos + 1 + words > self.args.len() {
            return Err(WireError::Truncated);
        }
        let mut bytes = Vec::with_capacity(words * 4);
        for w in &self.args[*pos + 1..*pos + 1 + words] {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        if bytes[len - 1] != 0 {
            return Err(WireError::BadString);
        }
        bytes.truncate(len - 1);
        *pos += 1 + words;
        String::from_utf8(bytes).map_err(|_| WireError::BadString)
    }

    pub fn arg(&self, i: usize) -> u32 {
        self.args.get(i).copied().unwrap_or(0)
    }
}

/// Attempts to decode one message from the front of `buf`.
/// Returns `Ok(Some((msg, consumed)))`, `Ok(None)` if more bytes are needed.
pub fn decode_one(buf: &[u8]) -> Result<Option<(Message, usize)>, WireError> {
    if buf.len() < HEADER_SIZE {
        return Ok(None);
    }
    let object = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let opcode = u16::from_le_bytes([buf[4], buf[5]]);
    let size = u16::from_le_bytes([buf[6], buf[7]]) as usize;
    if size < HEADER_SIZE {
        return Err(WireError::BadSize);
    }
    if size % 4 != 0 {
        return Err(WireError::Unaligned);
    }
    if size > MAX_MESSAGE_SIZE {
        return Err(WireError::TooLarge);
    }
    if buf.len() < size {
        return Ok(None);
    }
    let mut args = Vec::with_capacity((size - HEADER_SIZE) / 4);
    for c in buf[HEADER_SIZE..size].chunks_exact(4) {
        args.push(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
    }
    Ok(Some((Message { object, opcode, args }, size)))
}

/// Streaming decoder: accumulates bytes and yields whole messages.
#[derive(Default)]
pub struct MessageStream {
    buf: Vec<u8>,
}

impl MessageStream {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn next_message(&mut self) -> Result<Option<Message>, WireError> {
        match decode_one(&self.buf)? {
            Some((m, used)) => {
                self.buf.drain(..used);
                Ok(Some(m))
            }
            None => Ok(None),
        }
    }

    pub fn pending_bytes(&self) -> usize {
        self.buf.len()
    }
}

/// Integer rectangle used for damage tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn right(&self) -> i32 {
        self.x.saturating_add(self.w)
    }

    pub fn bottom(&self) -> i32 {
        self.y.saturating_add(self.h)
    }

    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.right() && py < self.bottom()
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = self.right().min(o.right());
        let y1 = self.bottom().min(o.bottom());
        if x1 <= x0 || y1 <= y0 {
            Rect::default()
        } else {
            Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
        }
    }

    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let x0 = self.x.min(o.x);
        let y0 = self.y.min(o.y);
        let x1 = self.right().max(o.right());
        let y1 = self.bottom().max(o.bottom());
        Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }

    pub fn translate(&self, dx: i32, dy: i32) -> Rect {
        Rect { x: self.x + dx, y: self.y + dy, w: self.w, h: self.h }
    }
}

/// Accumulates damage as a bounded set of rectangles (merges when full).
#[derive(Debug, Clone, Default)]
pub struct DamageList {
    rects: Vec<Rect>,
}

const MAX_DAMAGE_RECTS: usize = 16;

impl DamageList {
    pub fn new() -> Self {
        Self { rects: Vec::new() }
    }

    pub fn add(&mut self, r: Rect) {
        if r.is_empty() {
            return;
        }
        // Absorb into an existing rect if fully covered or if it covers others.
        for e in self.rects.iter_mut() {
            let i = e.intersect(&r);
            if i == r {
                return;
            }
            if i == *e {
                *e = r;
                self.dedupe();
                return;
            }
        }
        if self.rects.len() >= MAX_DAMAGE_RECTS {
            let mut u = r;
            for e in self.rects.drain(..) {
                u = u.union(&e);
            }
            self.rects.push(u);
        } else {
            self.rects.push(r);
        }
    }

    fn dedupe(&mut self) {
        let mut i = 0;
        while i < self.rects.len() {
            let mut covered = false;
            for j in 0..self.rects.len() {
                if i != j && self.rects[j].intersect(&self.rects[i]) == self.rects[i] {
                    if self.rects[j] != self.rects[i] || j < i {
                        covered = true;
                        break;
                    }
                }
            }
            if covered {
                self.rects.swap_remove(i);
            } else {
                i += 1;
            }
        }
    }

    pub fn rects(&self) -> &[Rect] {
        &self.rects
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    pub fn clear(&mut self) {
        self.rects.clear();
    }

    pub fn bounds(&self) -> Rect {
        let mut u = Rect::default();
        for r in &self.rects {
            u = u.union(r);
        }
        u
    }
}

#[no_mangle]
pub extern "C" fn wayland_protocol_version() -> u32 {
    PROTOCOL_VERSION
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_basic() {
        let m = Message::new(7, 3).u32(10).i32(-5).u32(0xDEADBEEF);
        let mut out = Vec::new();
        m.encode(&mut out).unwrap();
        assert_eq!(out.len(), 8 + 12);
        let (d, used) = decode_one(&out).unwrap().unwrap();
        assert_eq!(used, out.len());
        assert_eq!(d, m);
        assert_eq!(d.arg(1) as i32, -5);
    }

    #[test]
    fn string_roundtrip_all_paddings() {
        for s in ["", "a", "ab", "abc", "abcd", "wl_compositor", "héllo ✓"] {
            let m = Message::new(2, 0).u32(9).string(s).u32(77);
            let mut out = Vec::new();
            m.encode(&mut out).unwrap();
            assert_eq!(out.len() % 4, 0);
            let (d, _) = decode_one(&out).unwrap().unwrap();
            let mut pos = 1;
            assert_eq!(d.read_string(&mut pos).unwrap(), s);
            assert_eq!(d.arg(pos), 77);
        }
    }

    #[test]
    fn incomplete_returns_none() {
        let m = Message::new(1, 1).u32(1);
        let mut out = Vec::new();
        m.encode(&mut out).unwrap();
        for cut in 0..out.len() {
            assert_eq!(decode_one(&out[..cut]).unwrap(), None);
        }
    }

    #[test]
    fn rejects_bad_headers() {
        let mut b = Vec::new();
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes());
        assert_eq!(decode_one(&b), Err(WireError::BadSize));
        let mut b = Vec::new();
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&10u16.to_le_bytes());
        b.extend_from_slice(&[0; 8]);
        assert_eq!(decode_one(&b), Err(WireError::Unaligned));
    }

    #[test]
    fn stream_reassembles_split_messages() {
        let mut all = Vec::new();
        for i in 0..5u32 {
            Message::new(i + 1, i as u16).u32(i * 3).string("title").encode(&mut all).unwrap();
        }
        let mut st = MessageStream::new();
        let mut got = Vec::new();
        for chunk in all.chunks(3) {
            st.push(chunk);
            while let Some(m) = st.next_message().unwrap() {
                got.push(m);
            }
        }
        assert_eq!(got.len(), 5);
        assert_eq!(got[4].object, 5);
        assert_eq!(st.pending_bytes(), 0);
    }

    #[test]
    fn string_rejects_missing_nul() {
        let mut m = Message::new(1, 0);
        m.args.push(4);
        m.args.push(u32::from_le_bytes(*b"abcd"));
        let mut pos = 0;
        assert_eq!(m.read_string(&mut pos), Err(WireError::BadString));
    }

    #[test]
    fn rect_ops() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(5, 5, 10, 10);
        assert_eq!(a.intersect(&b), Rect::new(5, 5, 5, 5));
        assert_eq!(a.union(&b), Rect::new(0, 0, 15, 15));
        assert!(a.intersect(&Rect::new(20, 20, 3, 3)).is_empty());
    }

    #[test]
    fn damage_merges_and_bounds() {
        let mut d = DamageList::new();
        d.add(Rect::new(0, 0, 10, 10));
        d.add(Rect::new(2, 2, 3, 3)); // covered
        assert_eq!(d.rects().len(), 1);
        d.add(Rect::new(0, 0, 20, 20)); // covers existing
        assert_eq!(d.rects().len(), 1);
        for i in 0..40 {
            d.add(Rect::new(100 + i * 50, 0, 5, 5));
        }
        assert!(d.rects().len() <= MAX_DAMAGE_RECTS);
        assert!(d.bounds().w > 1000);
    }
}
