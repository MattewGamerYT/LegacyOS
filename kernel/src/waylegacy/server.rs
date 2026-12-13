//! WayLegacy protocol server: per-client object tables, requests, events.
//!
//! This is the real protocol state machine. A client is a byte pipe pair:
//! bytes written by the client are decoded here as framed messages and dispatched
//! to objects; events are encoded back into the client's receive queue.
//! Pixel buffers live in shared pools (physical kernel memory) that the compositor
//! reads directly, exactly like `wl_shm`.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use legacy_lib_wayland::*;
use spin::Mutex;

pub type ClientId = u32;
pub type SurfaceKey = (ClientId, u32);

/// Shared memory pool: a block of pixel memory both sides can see.
pub struct ShmBlock {
    pub data: Mutex<Vec<u32>>,
}

impl ShmBlock {
    pub fn new(words: usize) -> Arc<Self> {
        Arc::new(Self { data: Mutex::new(alloc::vec![0u32; words]) })
    }
}

#[derive(Clone)]
pub struct Pool {
    pub block: Arc<ShmBlock>,
    pub size_bytes: usize,
}

#[derive(Clone)]
pub struct BufferObj {
    pub pool: Arc<ShmBlock>,
    pub offset_words: usize,
    pub width: i32,
    pub height: i32,
    pub stride_words: usize,
    pub format: ShmFormat,
}

#[derive(Default, Clone)]
pub struct SurfaceState {
    pub buffer: Option<u32>,
    pub pending_buffer: Option<Option<u32>>,
    pub pending_damage: Vec<Rect>,
    pub frame_callbacks: Vec<u32>,
    pub pending_frame_callbacks: Vec<u32>,
    pub committed: bool,
    /// Latest committed content (resolved at commit time so a destroyed buffer cannot dangle).
    pub content: Option<Arc<BufferSnapshot>>,
    pub damage: DamageList,
    pub role: Option<u32>, // shell surface object id
}

/// An immutable-at-commit view of a buffer (shared block + geometry).
pub struct BufferSnapshot {
    pub pool: Arc<ShmBlock>,
    pub offset_words: usize,
    pub width: i32,
    pub height: i32,
    pub stride_words: usize,
    pub has_alpha: bool,
}

#[derive(Clone, Default)]
pub struct ShellSurfaceState {
    pub surface_id: u32,
    pub title: String,
    pub app_id: String,
    pub toplevel: bool,
    pub want_maximized: Option<bool>,
    pub want_minimized: bool,
    pub want_close: bool,
    pub want_move: bool,
}

pub enum Object {
    Display,
    Registry,
    Compositor,
    Shm,
    Pool(Pool),
    Buffer(BufferObj),
    Surface(SurfaceState),
    Shell,
    ShellSurface(ShellSurfaceState),
    Seat,
    Output,
    Callback,
}

pub struct Client {
    pub id: ClientId,
    pub name: String,
    pub objects: BTreeMap<u32, Object>,
    pub rx: MessageStream,
    pub tx: VecDeque<u8>,
    pub dead: bool,
    pub next_server_id: u32,
    pub seat_id: Option<u32>,
    pub serial: u32,
    /// Display size announced via wl_output.
    pub output: (i32, i32),
}

impl Client {
    pub fn new(id: ClientId, name: &str, output: (i32, i32)) -> Self {
        let mut objects = BTreeMap::new();
        objects.insert(DISPLAY_ID, Object::Display);
        Self {
            id,
            name: name.into(),
            objects,
            rx: MessageStream::new(),
            tx: VecDeque::new(),
            dead: false,
            next_server_id: FIRST_SERVER_ID,
            seat_id: None,
            serial: 1,
            output,
        }
    }

    pub fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }

    pub fn send(&mut self, m: Message) {
        let mut v = Vec::new();
        if m.encode(&mut v).is_ok() {
            self.tx.extend(v);
        }
    }

    pub fn protocol_error(&mut self, obj: u32, code: ErrorCode, text: &str) {
        let m = Message::new(DISPLAY_ID, evt::DISPLAY_ERROR).u32(obj).u32(code as u32).string(text);
        self.send(m);
        self.dead = true;
    }

    /// Feed raw bytes from the client's socket.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.rx.push(bytes);
    }

    /// Drain client->server events produced by this client.
    pub fn take_tx(&mut self, max: usize) -> Vec<u8> {
        let n = self.tx.len().min(max);
        self.tx.drain(..n).collect()
    }
}

/// Side effects the compositor must apply after processing a client's requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    SurfaceCommitted(SurfaceKey),
    SurfaceDestroyed(SurfaceKey),
    ShellSurfaceChanged(SurfaceKey),
    BeginMove(SurfaceKey),
    Close(SurfaceKey),
    Minimize(SurfaceKey),
    Maximize(SurfaceKey, bool),
    ClientDied(ClientId),
}

const GLOBALS: &[(u32, &str, u32)] = &[
    (1, "wl_compositor", 1),
    (2, "wl_shm", 1),
    (3, "wl_shell", 1),
    (4, "wl_seat", 1),
    (5, "wl_output", 1),
];

pub fn process_client(c: &mut Client, effects: &mut Vec<Effect>) {
    loop {
        if c.dead {
            break;
        }
        let msg = match c.rx.next_message() {
            Ok(Some(m)) => m,
            Ok(None) => break,
            Err(_) => {
                c.protocol_error(DISPLAY_ID, ErrorCode::ProtocolViolation, "malformed message");
                break;
            }
        };
        dispatch(c, msg, effects);
    }
    if c.dead {
        effects.push(Effect::ClientDied(c.id));
    }
}

fn new_id_ok(c: &Client, id: u32) -> bool {
    id >= FIRST_CLIENT_ID && id < FIRST_SERVER_ID && !c.objects.contains_key(&id)
}

fn dispatch(c: &mut Client, m: Message, fx: &mut Vec<Effect>) {
    let kind = match c.objects.get(&m.object) {
        Some(o) => core::mem::discriminant(o),
        None => {
            c.protocol_error(m.object, ErrorCode::InvalidObject, "no such object");
            return;
        }
    };
    let _ = kind;
    let oid = m.object;

    // Resolve object class without holding a borrow.
    enum K { Display, Registry, Compositor, Shm, Pool, Buffer, Surface, Shell, ShellSurface, Seat, Other }
    let k = match c.objects.get(&oid).unwrap() {
        Object::Display => K::Display,
        Object::Registry => K::Registry,
        Object::Compositor => K::Compositor,
        Object::Shm => K::Shm,
        Object::Pool(_) => K::Pool,
        Object::Buffer(_) => K::Buffer,
        Object::Surface(_) => K::Surface,
        Object::Shell => K::Shell,
        Object::ShellSurface(_) => K::ShellSurface,
        Object::Seat => K::Seat,
        _ => K::Other,
    };

    match (k, m.opcode) {
        (K::Display, req::DISPLAY_SYNC) => {
            let cb = m.arg(0);
            if !new_id_ok(c, cb) {
                return c.protocol_error(oid, ErrorCode::InvalidArgument, "bad callback id");
            }
            c.send(Message::new(cb, evt::CALLBACK_DONE).u32(crate::arch::KERNEL_TICKS.load(core::sync::atomic::Ordering::Relaxed) as u32));
            c.send(Message::new(DISPLAY_ID, evt::DISPLAY_DELETE_ID).u32(cb));
        }
        (K::Display, req::DISPLAY_GET_REGISTRY) => {
            let rid = m.arg(0);
            if !new_id_ok(c, rid) {
                return c.protocol_error(oid, ErrorCode::InvalidArgument, "bad registry id");
            }
            c.objects.insert(rid, Object::Registry);
            for (name, iface, ver) in GLOBALS {
                c.send(Message::new(rid, evt::REGISTRY_GLOBAL).u32(*name).string(iface).u32(*ver));
            }
        }
        (K::Registry, req::REGISTRY_BIND) => {
            let mut pos = 1;
            let name = m.arg(0);
            let iface = match m.read_string(&mut pos) {
                Ok(s) => s,
                Err(_) => return c.protocol_error(oid, ErrorCode::InvalidArgument, "bad interface string"),
            };
            let _version = m.arg(pos);
            let new_id = m.arg(pos + 1);
            if !new_id_ok(c, new_id) {
                return c.protocol_error(oid, ErrorCode::InvalidArgument, "bad new id");
            }
            let listed = GLOBALS.iter().any(|(n, i, _)| *n == name && *i == iface);
            if !listed {
                return c.protocol_error(oid, ErrorCode::InvalidArgument, "unknown global");
            }
            match Interface::from_name(&iface) {
                Some(Interface::Compositor) => {
                    c.objects.insert(new_id, Object::Compositor);
                }
                Some(Interface::Shm) => {
                    c.objects.insert(new_id, Object::Shm);
                    c.send(Message::new(new_id, evt::SHM_FORMAT).u32(ShmFormat::Argb8888 as u32));
                    c.send(Message::new(new_id, evt::SHM_FORMAT).u32(ShmFormat::Xrgb8888 as u32));
                }
                Some(Interface::Shell) => {
                    c.objects.insert(new_id, Object::Shell);
                }
                Some(Interface::Seat) => {
                    c.objects.insert(new_id, Object::Seat);
                    c.seat_id = Some(new_id);
                    c.send(Message::new(new_id, evt::SEAT_CAPABILITIES).u32(SEAT_CAP_POINTER | SEAT_CAP_KEYBOARD));
                }
                Some(Interface::Output) => {
                    c.objects.insert(new_id, Object::Output);
                    let (w, h) = c.output;
                    c.send(Message::new(new_id, evt::OUTPUT_MODE).u32(w as u32).u32(h as u32).u32(60_000));
                }
                _ => return c.protocol_error(oid, ErrorCode::InvalidArgument, "unsupported global"),
            }
        }
        (K::Compositor, req::COMPOSITOR_CREATE_SURFACE) => {
            let sid = m.arg(0);
            if !new_id_ok(c, sid) {
                return c.protocol_error(oid, ErrorCode::InvalidArgument, "bad surface id");
            }
            c.objects.insert(sid, Object::Surface(SurfaceState::default()));
        }
        (K::Shm, req::SHM_CREATE_POOL) => {
            let pid = m.arg(0);
            let handle = m.arg(1);
            let size = m.arg(2) as usize;
            if !new_id_ok(c, pid) {
                return c.protocol_error(oid, ErrorCode::InvalidArgument, "bad pool id");
            }
            if size == 0 || size > 64 * 1024 * 1024 {
                return c.protocol_error(oid, ErrorCode::NoMemory, "bad pool size");
            }
            match super::shm::take_handle(c.id, handle) {
                Some(block) => {
                    let have = block.data.lock().len() * 4;
                    if have < size {
                        return c.protocol_error(oid, ErrorCode::InvalidArgument, "pool larger than backing");
                    }
                    c.objects.insert(pid, Object::Pool(Pool { block, size_bytes: size }));
                }
                None => return c.protocol_error(oid, ErrorCode::InvalidArgument, "invalid shm handle"),
            }
        }
        (K::Pool, req::POOL_CREATE_BUFFER) => {
            let (bid, off, w, h, stride, fmt) = (m.arg(0), m.arg(1), m.arg(2) as i32, m.arg(3) as i32, m.arg(4), m.arg(5));
            if !new_id_ok(c, bid) {
                return c.protocol_error(oid, ErrorCode::InvalidArgument, "bad buffer id");
            }
            let Some(format) = ShmFormat::from_u32(fmt) else {
                return c.protocol_error(oid, ErrorCode::InvalidArgument, "bad format");
            };
            let pool = match c.objects.get(&oid) {
                Some(Object::Pool(p)) => p.clone(),
                _ => return,
            };
            if w <= 0 || h <= 0 || w > 8192 || h > 8192 || stride % 4 != 0 || (stride as usize) < (w as usize) * 4 || off % 4 != 0 {
                return c.protocol_error(oid, ErrorCode::InvalidArgument, "bad buffer geometry");
            }
            let need = (off as u64) + (stride as u64) * (h as u64);
            if need > pool.size_bytes as u64 {
                return c.protocol_error(oid, ErrorCode::InvalidArgument, "buffer exceeds pool");
            }
            c.objects.insert(
                bid,
                Object::Buffer(BufferObj {
                    pool: pool.block.clone(),
                    offset_words: (off / 4) as usize,
                    width: w,
                    height: h,
                    stride_words: (stride / 4) as usize,
                    format,
                }),
            );
        }
        (K::Pool, req::POOL_DESTROY) | (K::Buffer, req::BUFFER_DESTROY) => {
            c.objects.remove(&oid);
            c.send(Message::new(DISPLAY_ID, evt::DISPLAY_DELETE_ID).u32(oid));
        }
        (K::Surface, req::SURFACE_ATTACH) => {
            let buf = m.arg(0);
            if buf != 0 && !matches!(c.objects.get(&buf), Some(Object::Buffer(_))) {
                return c.protocol_error(oid, ErrorCode::InvalidObject, "attach: not a buffer");
            }
            if let Some(Object::Surface(s)) = c.objects.get_mut(&oid) {
                s.pending_buffer = Some(if buf == 0 { None } else { Some(buf) });
            }
        }
        (K::Surface, req::SURFACE_DAMAGE) => {
            let r = Rect::new(m.arg(0) as i32, m.arg(1) as i32, m.arg(2) as i32, m.arg(3) as i32);
            if let Some(Object::Surface(s)) = c.objects.get_mut(&oid) {
                if s.pending_damage.len() < 64 {
                    s.pending_damage.push(r);
                }
            }
        }
        (K::Surface, req::SURFACE_FRAME) => {
            let cb = m.arg(0);
            if !new_id_ok(c, cb) {
                return c.protocol_error(oid, ErrorCode::InvalidArgument, "bad callback id");
            }
            c.objects.insert(cb, Object::Callback);
            if let Some(Object::Surface(s)) = c.objects.get_mut(&oid) {
                s.pending_frame_callbacks.push(cb);
            }
        }
        (K::Surface, req::SURFACE_COMMIT) => commit_surface(c, oid, fx),
        (K::Surface, req::SURFACE_DESTROY) => {
            c.objects.remove(&oid);
            fx.push(Effect::SurfaceDestroyed((c.id, oid)));
            c.send(Message::new(DISPLAY_ID, evt::DISPLAY_DELETE_ID).u32(oid));
        }
        (K::Shell, req::SHELL_GET_SHELL_SURFACE) => {
            let (nid, sid) = (m.arg(0), m.arg(1));
            if !new_id_ok(c, nid) {
                return c.protocol_error(oid, ErrorCode::InvalidArgument, "bad shell surface id");
            }
            match c.objects.get_mut(&sid) {
                Some(Object::Surface(s)) => {
                    if s.role.is_some() {
                        return c.protocol_error(oid, ErrorCode::ProtocolViolation, "surface already has a role");
                    }
                    s.role = Some(nid);
                }
                _ => return c.protocol_error(oid, ErrorCode::InvalidObject, "not a surface"),
            }
            c.objects.insert(nid, Object::ShellSurface(ShellSurfaceState { surface_id: sid, ..Default::default() }));
        }
        (K::ShellSurface, op) => {
            let sid = match c.objects.get(&oid) {
                Some(Object::ShellSurface(s)) => s.surface_id,
                _ => return,
            };
            let key = (c.id, sid);
            match op {
                req::SHSURF_SET_TITLE | req::SHSURF_SET_APP_ID => {
                    let mut pos = 0;
                    let s = match m.read_string(&mut pos) {
                        Ok(s) => s,
                        Err(_) => return c.protocol_error(oid, ErrorCode::InvalidArgument, "bad string"),
                    };
                    let s: String = s.chars().take(96).collect();
                    if let Some(Object::ShellSurface(st)) = c.objects.get_mut(&oid) {
                        if op == req::SHSURF_SET_TITLE { st.title = s } else { st.app_id = s }
                    }
                    fx.push(Effect::ShellSurfaceChanged(key));
                }
                req::SHSURF_SET_TOPLEVEL => {
                    if let Some(Object::ShellSurface(st)) = c.objects.get_mut(&oid) {
                        st.toplevel = true;
                    }
                    fx.push(Effect::ShellSurfaceChanged(key));
                }
                req::SHSURF_MOVE => fx.push(Effect::BeginMove(key)),
                req::SHSURF_SET_MAXIMIZED => fx.push(Effect::Maximize(key, m.arg(0) != 0)),
                req::SHSURF_SET_MINIMIZED => fx.push(Effect::Minimize(key)),
                req::SHSURF_CLOSE => fx.push(Effect::Close(key)),
                req::SHSURF_PONG => {}
                _ => c.protocol_error(oid, ErrorCode::InvalidMethod, "unknown shell_surface request"),
            }
        }
        (K::Seat, req::SEAT_GET_POINTER) | (K::Seat, req::SEAT_GET_KEYBOARD) => {
            // Pointer/keyboard events are delivered on the seat object itself.
        }
        _ => c.protocol_error(oid, ErrorCode::InvalidMethod, "unknown request"),
    }
}

fn commit_surface(c: &mut Client, sid: u32, fx: &mut Vec<Effect>) {
    // Apply pending state atomically.
    let (pending_buf, damage, cbs) = match c.objects.get_mut(&sid) {
        Some(Object::Surface(s)) => {
            let pb = s.pending_buffer.take();
            let dm = core::mem::take(&mut s.pending_damage);
            let cb = core::mem::take(&mut s.pending_frame_callbacks);
            (pb, dm, cb)
        }
        _ => return,
    };

    let mut release: Option<u32> = None;
    let mut new_content: Option<Option<Arc<BufferSnapshot>>> = None;

    if let Some(pb) = pending_buf {
        match pb {
            None => new_content = Some(None),
            Some(bid) => match c.objects.get(&bid) {
                Some(Object::Buffer(b)) => {
                    new_content = Some(Some(Arc::new(BufferSnapshot {
                        pool: b.pool.clone(),
                        offset_words: b.offset_words,
                        width: b.width,
                        height: b.height,
                        stride_words: b.stride_words,
                        has_alpha: b.format == ShmFormat::Argb8888,
                    })));
                }
                _ => return c.protocol_error(sid, ErrorCode::InvalidObject, "attached buffer was destroyed"),
            },
        }
    }

    if let Some(Object::Surface(s)) = c.objects.get_mut(&sid) {
        if let Some(nc) = new_content {
            if let Some(old) = s.buffer.take() {
                release = Some(old);
            }
            // Buffer contents are snapshotted by reference, so the client may reuse
            // the buffer immediately after commit only once released; we release at once
            // because the compositor copies from the pool at composite time and the client
            // double-buffers via two buffers (standard wl_shm practice).
            s.buffer = match &pending_buf {
                Some(Some(b)) => Some(*b),
                _ => None,
            };
            s.content = nc;
            // Whole-buffer damage on first/new attach if none supplied.
            if damage.is_empty() {
                if let Some(ct) = &s.content {
                    s.damage.add(Rect::new(0, 0, ct.width, ct.height));
                }
            }
        }
        for d in damage {
            s.damage.add(d);
        }
        s.frame_callbacks.extend(cbs);
        s.committed = true;
    }
    if let Some(old) = release {
        if c.objects.contains_key(&old) {
            c.send(Message::new(old, evt::BUFFER_RELEASE));
        }
    }
    fx.push(Effect::SurfaceCommitted((c.id, sid)));
}

/// Look up a surface's committed state.
pub fn surface_state<'a>(c: &'a Client, sid: u32) -> Option<&'a SurfaceState> {
    match c.objects.get(&sid) {
        Some(Object::Surface(s)) => Some(s),
        _ => None,
    }
}

pub fn surface_state_mut<'a>(c: &'a mut Client, sid: u32) -> Option<&'a mut SurfaceState> {
    match c.objects.get_mut(&sid) {
        Some(Object::Surface(s)) => Some(s),
        _ => None,
    }
}

pub fn shell_state_for_surface<'a>(c: &'a Client, sid: u32) -> Option<&'a ShellSurfaceState> {
    let role = surface_state(c, sid)?.role?;
    match c.objects.get(&role) {
        Some(Object::ShellSurface(s)) => Some(s),
        _ => None,
    }
}

pub fn shell_surface_id_for_surface(c: &Client, sid: u32) -> Option<u32> {
    surface_state(c, sid)?.role
}
