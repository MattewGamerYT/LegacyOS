//! Client-side WayLegacy library (what `.ex` apps link against, `libwaylegacy`).
//! Speaks the real wire protocol to the compositor over a byte pipe and renders into
//! shared pools. Provides a small toolkit: canvas, text, buttons, input event parsing.

use super::server::{Client, ShmBlock};
use super::shm;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use legacy_lib_wayland::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    PointerEnter { x: i32, y: i32 },
    PointerLeave,
    PointerMotion { x: i32, y: i32 },
    PointerButton { button: u32, pressed: bool },
    PointerAxis { axis: u32, delta: i32 },
    KeyboardEnter,
    KeyboardLeave,
    Key { code: u32, pressed: bool, shift: bool, ctrl: bool, alt: bool, ascii: u8 },
    Configure { w: i32, h: i32, state: u32 },
    CloseRequested,
    FrameDone,
}

/// Client connection (the "socket" is a pair of queues serviced by the compositor).
pub struct Connection {
    pub client_id: u32,
    out: Vec<u8>,
    inbox: MessageStream,
    next_id: u32,
    pub registry: u32,
    pub compositor: u32,
    pub shm: u32,
    pub shell: u32,
    pub seat: u32,
    pub output: u32,
    pub globals: Vec<(u32, String, u32)>,
    pub output_size: (i32, i32),
    pub events: VecDeque<InputEvent>,
    pub pointer: (i32, i32),
    pub dead: bool,
    pub error: Option<String>,
    pub frame_pending: bool,
}

impl Connection {
    pub fn new(client_id: u32) -> Self {
        Self {
            client_id,
            out: Vec::new(),
            inbox: MessageStream::new(),
            next_id: FIRST_CLIENT_ID,
            registry: 0,
            compositor: 0,
            shm: 0,
            shell: 0,
            seat: 0,
            output: 0,
            globals: Vec::new(),
            output_size: (0, 0),
            events: VecDeque::new(),
            pointer: (0, 0),
            dead: false,
            error: None,
            frame_pending: false,
        }
    }

    pub fn alloc_id(&mut self) -> u32 {
        let i = self.next_id;
        self.next_id += 1;
        i
    }

    pub fn send(&mut self, m: Message) {
        let _ = m.encode(&mut self.out);
    }

    /// Bytes ready to be written to the server.
    pub fn take_outgoing(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.out)
    }

    /// Bytes received from the server.
    pub fn receive(&mut self, bytes: &[u8]) {
        self.inbox.push(bytes);
        loop {
            match self.inbox.next_message() {
                Ok(Some(m)) => self.handle_event(m),
                Ok(None) => break,
                Err(_) => {
                    self.dead = true;
                    self.error = Some("malformed event from compositor".into());
                    break;
                }
            }
        }
    }

    fn handle_event(&mut self, m: Message) {
        if m.object == DISPLAY_ID {
            if m.opcode == evt::DISPLAY_ERROR {
                let mut pos = 2;
                let text = m.read_string(&mut pos).unwrap_or_default();
                self.error = Some(text);
                self.dead = true;
            }
            return;
        }
        if m.object == self.registry && m.opcode == evt::REGISTRY_GLOBAL {
            let mut pos = 1;
            if let Ok(name) = m.read_string(&mut pos) {
                let ver = m.arg(pos);
                self.globals.push((m.arg(0), name, ver));
            }
            return;
        }
        if m.object == self.output && m.opcode == evt::OUTPUT_MODE {
            self.output_size = (m.arg(0) as i32, m.arg(1) as i32);
            return;
        }
        if m.object == self.seat && self.seat != 0 {
            match m.opcode {
                evt::POINTER_ENTER => {
                    let (x, y) = (m.arg(2) as i32, m.arg(3) as i32);
                    self.pointer = (x, y);
                    self.events.push_back(InputEvent::PointerEnter { x, y });
                }
                evt::POINTER_LEAVE => self.events.push_back(InputEvent::PointerLeave),
                evt::POINTER_MOTION => {
                    let (x, y) = (m.arg(1) as i32, m.arg(2) as i32);
                    self.pointer = (x, y);
                    self.events.push_back(InputEvent::PointerMotion { x, y });
                }
                evt::POINTER_BUTTON => self.events.push_back(InputEvent::PointerButton {
                    button: m.arg(2),
                    pressed: m.arg(3) == KEY_STATE_PRESSED,
                }),
                evt::POINTER_AXIS => self.events.push_back(InputEvent::PointerAxis {
                    axis: m.arg(1),
                    delta: m.arg(2) as i32,
                }),
                evt::KEYBOARD_ENTER => self.events.push_back(InputEvent::KeyboardEnter),
                evt::KEYBOARD_LEAVE => self.events.push_back(InputEvent::KeyboardLeave),
                evt::KEYBOARD_KEY => {
                    let packed = m.arg(4);
                    self.events.push_back(InputEvent::Key {
                        code: m.arg(2),
                        pressed: m.arg(3) == KEY_STATE_PRESSED,
                        shift: packed & 1 != 0,
                        ctrl: packed & 2 != 0,
                        alt: packed & 4 != 0,
                        ascii: ((packed >> 8) & 0xFF) as u8,
                    });
                }
                _ => {}
            }
            return;
        }
        if m.opcode == evt::SHSURF_CONFIGURE {
            self.events.push_back(InputEvent::Configure { w: m.arg(0) as i32, h: m.arg(1) as i32, state: m.arg(2) });
        } else if m.opcode == evt::SHSURF_CLOSE {
            self.events.push_back(InputEvent::CloseRequested);
        } else if m.opcode == evt::CALLBACK_DONE {
            self.frame_pending = false;
            self.events.push_back(InputEvent::FrameDone);
        }
    }

    // ---- handshake helpers -------------------------------------------------

    /// Queue the registry handshake: get_registry, then bind every global we need.
    pub fn start_handshake(&mut self) {
        self.registry = self.alloc_id();
        let r = self.registry;
        self.send(Message::new(DISPLAY_ID, req::DISPLAY_GET_REGISTRY).u32(r));
    }

    pub fn bind_globals(&mut self) {
        let globals = self.globals.clone();
        for (name, iface, ver) in globals {
            let id = self.alloc_id();
            match iface.as_str() {
                "wl_compositor" => self.compositor = id,
                "wl_shm" => self.shm = id,
                "wl_shell" => self.shell = id,
                "wl_seat" => self.seat = id,
                "wl_output" => self.output = id,
                _ => continue,
            }
            let reg = self.registry;
            self.send(Message::new(reg, req::REGISTRY_BIND).u32(name).string(&iface).u32(ver).u32(id));
        }
    }
}

/// A toplevel window the client owns: surface + shell surface + double buffer.
pub struct Window {
    pub surface: u32,
    pub shell_surface: u32,
    pub width: i32,
    pub height: i32,
    pool: u32,
    blocks: Arc<ShmBlock>,
    buffers: [u32; 2],
    front: usize,
    pub frame_cb_pending: bool,
}

impl Window {
    /// Creates a window with two buffers (double-buffered) in one pool.
    pub fn create(conn: &mut Connection, w: i32, h: i32, title: &str, app_id: &str) -> Option<Window> {
        let stride = (w * 4) as u32;
        let one = (stride as usize) * (h as usize);
        let total = one * 2;
        let (handle, block) = shm::alloc_block(conn.client_id, total)?;
        let (comp, shm_id, shell) = (conn.compositor, conn.shm, conn.shell);
        let surface = conn.alloc_id();
        conn.send(Message::new(comp, req::COMPOSITOR_CREATE_SURFACE).u32(surface));
        let shell_surface = conn.alloc_id();
        conn.send(Message::new(shell, req::SHELL_GET_SHELL_SURFACE).u32(shell_surface).u32(surface));
        conn.send(Message::new(shell_surface, req::SHSURF_SET_TITLE).string(title));
        conn.send(Message::new(shell_surface, req::SHSURF_SET_APP_ID).string(app_id));
        conn.send(Message::new(shell_surface, req::SHSURF_SET_TOPLEVEL));
        let pool = conn.alloc_id();
        conn.send(Message::new(shm_id, req::SHM_CREATE_POOL).u32(pool).u32(handle).u32(total as u32));
        let b0 = conn.alloc_id();
        let b1 = conn.alloc_id();
        for (i, b) in [b0, b1].iter().enumerate() {
            conn.send(
                Message::new(pool, req::POOL_CREATE_BUFFER)
                    .u32(*b)
                    .u32((one * i) as u32)
                    .u32(w as u32)
                    .u32(h as u32)
                    .u32(stride)
                    .u32(ShmFormat::Argb8888 as u32),
            );
        }
        Some(Window { surface, shell_surface, width: w, height: h, pool, blocks: block, buffers: [b0, b1], front: 0, frame_cb_pending: false })
    }

    /// Words per buffer.
    fn words(&self) -> usize {
        (self.width * self.height) as usize
    }

    /// Run `f` on the back buffer canvas, then attach+damage+commit it.
    pub fn draw<F: FnOnce(&mut Canvas)>(&mut self, conn: &mut Connection, f: F) {
        let back = 1 - self.front;
        let words = self.words();
        {
            let mut data = self.blocks.data.lock();
            let slice = &mut data[back * words..back * words + words];
            let mut cv = Canvas { px: slice, w: self.width, h: self.height };
            f(&mut cv);
        }
        let b = self.buffers[back];
        conn.send(Message::new(self.surface, req::SURFACE_ATTACH).u32(b).i32(0).i32(0));
        conn.send(Message::new(self.surface, req::SURFACE_DAMAGE).u32(0).u32(0).u32(self.width as u32).u32(self.height as u32));
        conn.send(Message::new(self.surface, req::SURFACE_COMMIT));
        self.front = back;
    }

    pub fn request_close(&self, conn: &mut Connection) {
        conn.send(Message::new(self.shell_surface, req::SHSURF_CLOSE));
    }

    pub fn destroy(&self, conn: &mut Connection) {
        conn.send(Message::new(self.surface, req::SURFACE_DESTROY));
        let _ = self.pool;
    }
}

/// Software canvas over a shared pixel buffer (ARGB8888).
pub struct Canvas<'a> {
    pub px: &'a mut [u32],
    pub w: i32,
    pub h: i32,
}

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

impl<'a> Canvas<'a> {
    pub fn clear(&mut self, color: u32) {
        self.px.fill(color | 0xFF00_0000);
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let c = color | 0xFF00_0000;
        for yy in y0..y1 {
            let o = (yy * self.w) as usize;
            self.px[o + x0 as usize..o + x1 as usize].fill(c);
        }
    }

    pub fn fill_rect_alpha(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32, alpha: u32) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        for yy in y0..y1 {
            for xx in x0..x1 {
                let i = (yy * self.w + xx) as usize;
                self.px[i] = blend(self.px[i], color, alpha);
            }
        }
    }

    pub fn rect_outline(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        self.fill_rect(x, y, w, 1, color);
        self.fill_rect(x, y + h - 1, w, 1, color);
        self.fill_rect(x, y, 1, h, color);
        self.fill_rect(x + w - 1, y, 1, h, color);
    }

    pub fn fill_rounded(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, color: u32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let r = r.min(w / 2).min(h / 2).max(0);
        if r == 0 {
            self.fill_rect(x, y, w, h, color);
            return;
        }
        self.fill_rect(x, y + r, w, h - 2 * r, color);
        let lim = (2 * r) * (2 * r);
        let solid = color | 0xFF00_0000;
        for yy in (0..r).chain((h - r)..h) {
            let py = y + yy;
            if py < 0 || py >= self.h {
                continue;
            }
            self.fill_rect(x + r, py, w - 2 * r, 1, color);
            let cy = if yy < r { r - yy } else { yy - (h - r) + 1 };
            let dy2 = (2 * cy - 1) * (2 * cy - 1);
            let row_off = (py * self.w) as usize;
            for xx in (0..r).chain((w - r)..w) {
                let px = x + xx;
                if px < 0 || px >= self.w {
                    continue;
                }
                let cx = if xx < r { r - xx } else { xx - (w - r) + 1 };
                let d2 = (2 * cx - 1) * (2 * cx - 1) + dy2;
                if d2 > lim + 2 * r {
                    continue;
                }
                let i = row_off + px as usize;
                self.px[i] = if d2 > lim - 2 * r {
                    blend(self.px[i], color, 128)
                } else {
                    solid
                };
            }
        }
    }

    pub fn text(&mut self, x: i32, y: i32, s: &str, color: u32) {
        let mut cx = x;
        for b in s.bytes() {
            let g = crate::fb_console::glyph_8x16(b);
            for (ry, bits) in g.iter().enumerate() {
                let py = y + ry as i32;
                if py < 0 || py >= self.h {
                    continue;
                }
                for rx in 0..8 {
                    if bits & (0x80 >> rx) != 0 {
                        let px = cx + rx;
                        if px >= 0 && px < self.w {
                            self.px[(py * self.w + px) as usize] = color | 0xFF00_0000;
                        }
                    }
                }
            }
            cx += 8;
        }
    }

    /// Draws text clipped to `max_chars` columns.
    pub fn text_clip(&mut self, x: i32, y: i32, s: &str, color: u32, max_chars: usize) {
        let t: String = s.chars().take(max_chars).collect();
        self.text(x, y, &t, color);
    }
}

pub const fn text_width(chars: usize) -> i32 {
    (chars * 8) as i32
}

/// Bridge: pump bytes between a client connection and the server-side `Client`.
pub fn pump(conn: &mut Connection, server: &mut Client) {
    let out = conn.take_outgoing();
    if !out.is_empty() {
        server.feed(&out);
    }
    let back = server.take_tx(8192);
    if !back.is_empty() {
        conn.receive(&back);
    }
}
