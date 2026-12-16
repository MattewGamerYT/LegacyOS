//! WayLegacy shell + main loop: dock, launcher, tray, input routing, event pump.

use super::apps::*;
use super::client::{self, Connection, InputEvent, Window as CWindow};
use super::compositor::*;
use super::a11y::{self, Filters};
use super::display::DisplayConfig;
use super::files::Files;
use legacy_lib_display::FpsMeter;
use super::icons::{self, Icon};
use super::render::*;
use super::server::*;
use super::settings::{self, Settings};
use super::wallpaper;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use legacy_lib_auth::SessionContext;
use legacy_lib_wayland::*;

use crate::arch::{self, KERNEL_TICKS};
use crate::hal::HardwareProfile;
use legacy_lib_fm::{self as fm, Kind};

struct Running {
    client_id: u32,
    conn: Connection,
    win: Option<CWindow>,
    app: Box<dyn App>,
    handshake_done: bool,
    surface_mapped: bool,
    configured: (i32, i32),
}

struct DesktopItem {
    name: String,
    path: String,
    is_dir: bool,
    kind: Kind,
    rect: Rect,
}

struct Launcher {
    open: bool,
}

#[derive(Clone, Debug)]
struct DesktopMenu {
    x: i32,
    y: i32,
    target_idx: Option<usize>,
}

const DESKTOP_BG_ACTIONS: &[&str] = &[
    "New File",
    "New Folder",
    "Open Terminal",
    "Open Files",
    "Open Browsy",
    "Open Code Studio",
    "Display Settings",
    "Refresh Desktop",
];

const DESKTOP_ICON_ACTIONS: &[&str] = &[
    "Open",
    "Edit in Code Studio",
    "Delete",
    "New File",
    "Refresh Desktop",
];

const APPS: [(&str, &str); 8] = [
    ("terminal", "Terminal"),
    ("files", "Files"),
    ("editor", "Code Studio"),
    ("browsy", "Browsy Browser"),
    ("gputest", "Graphics Tester"),
    ("monitor", "System Monitor"),
    ("settings", "Settings"),
    ("about", "About LegacyOS"),
];

fn make_app(id: &str, arg: Option<&str>, hw_profile: HardwareProfile, home_dir: &str) -> Option<Box<dyn App>> {
    Some(match id {
        "terminal" => Box::new(Terminal::new()),
        "files" => Box::new(Files::new_at(Some(arg.unwrap_or(home_dir)))),
        "editor" => {
            // Reopen the file last edited (set by Files or by `sysrc de_last_file=...`), else the motd.
            let last = settings::cfg_get("de_last_file")
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty() && crate::vfs::VFS.lock().exists(v));
            let p = arg.map(String::from).or_else(|| last.clone()).unwrap_or_else(|| String::from("/etc/motd"));
            if last.as_deref() != Some(p.as_str()) {
                settings::cfg_set_vfs_only("de_last_file", &p);
            }
            Box::new(Editor::new(&p))
        }
        "browsy" => Box::new(super::browsy::Browsy::new()),
        "gputest" => Box::new(super::gputest::GpuTester::new()),
        "monitor" => Box::new(Monitor::new()),
        "settings" => Box::new(Settings::new(hw_profile)),
        "about" => Box::new(About::new()),
        _ => return None,
    })
}

pub struct Shell {
    r: Renderer,
    scene: Scene,
    servers: BTreeMap<u32, Client>,
    running: Vec<Running>,
    next_client: u32,
    launcher: Launcher,
    mouse: (i32, i32),
    last_mouse: (i32, i32),
    btns: u8,
    drag: Option<(SurfaceKey, i32, i32)>,
    resize: Option<(SurfaceKey, i32, i32, i32, i32)>,
    brightness: u32,
    wallpaper_idx: usize,
    session_name: String,
    quit: bool,
    power: Option<PowerAction>,
    last_clock: u8,
    cursor_rect: Rect,
    pending_tasks: Vec<String>,
    hover_dock: Option<usize>,
    pub display: DisplayConfig,
    pub a11y: Filters,
    last_raw: (i64, i64),
    fps: FpsMeter,
    native: (u32, u32),
    hw_profile: HardwareProfile,
    home_dir: String,
    desktop_dir: String,
    desktop_items: Vec<DesktopItem>,
    desktop_epoch: u64,
    selected_desktop: Option<usize>,
    hovered_desktop: Option<usize>,
    last_desktop_click: (usize, u64),
    desktop_menu: Option<DesktopMenu>,
    cached_tz: (i32, String),
    cached_tz_epoch: u64,
    cached_rtc: crate::acpi::RtcDateTime,
    last_rtc_poll_tick: u64,
}

fn dock_rect(sw: i32, sh: i32) -> Rect {
    Rect::new(0, sh - DOCK_H, sw, DOCK_H)
}

fn launcher_btn(sh: i32) -> Rect {
    Rect::new(6, sh - DOCK_H + 5, 26, 26)
}

fn launcher_menu(sh: i32) -> Rect {
    let h = APPS.len() as i32 * 30 + 52;
    Rect::new(0, sh - DOCK_H - h, 220, h)
}

fn desktop_menu_rect(m: &DesktopMenu, sw: i32, sh: i32) -> Rect {
    let count = if m.target_idx.is_some() { DESKTOP_ICON_ACTIONS.len() } else { DESKTOP_BG_ACTIONS.len() };
    let w = 196;
    let h = count as i32 * 26 + 8;
    let x = m.x.clamp(4, (sw - w - 4).max(4));
    let y = m.y.clamp(4, (sh - DOCK_H - h - 4).max(4));
    Rect::new(x, y, w, h)
}

/// Power actions offered at the bottom of the start menu.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PowerAction {
    Restart,
    Shutdown,
}

/// The two footer buttons `(rect, action, label)`. Drawing and hit testing both use this, so the
/// visible button and the clickable area are always the same rectangle.
fn power_buttons(menu: Rect) -> [(Rect, PowerAction, &'static str); 2] {
    let y = menu.bottom() - 40;
    let w = (menu.w - 1 - 8 * 3) / 2;
    [
        (Rect::new(menu.x + 8, y, w, 32), PowerAction::Restart, "Restart"),
        (Rect::new(menu.x + 16 + w, y, w, 32), PowerAction::Shutdown, "Shutdown"),
    ]
}

impl Shell {
    fn spawn(&mut self, id: &str, arg: Option<&str>) {
        let Some(app) = make_app(id, arg, self.hw_profile, &self.home_dir) else { return };
        let cid = self.next_client;
        self.next_client += 1;
        self.servers.insert(cid, Client::new(cid, id, (self.r.w, self.r.h)));
        let mut conn = Connection::new(cid);
        conn.start_handshake();
        self.running.push(Running { client_id: cid, conn, win: None, app, handshake_done: false, surface_mapped: false, configured: (0, 0) });
    }

    fn layout_desktop_items(&mut self) {
        let max_y = (self.r.h - DOCK_H - 12).max(120);
        let (cell_w, cell_h, pad_x, pad_y) = (84, 84, 18, 18);
        let mut x = pad_x;
        let mut y = pad_y;
        for item in self.desktop_items.iter_mut() {
            if y + cell_h > max_y && y > pad_y {
                y = pad_y;
                x += cell_w + 10;
            }
            item.rect = Rect::new(x, y, cell_w, cell_h);
            y += cell_h + 8;
        }
    }

    fn sync_desktop_items(&mut self) {
        let ep = crate::vfs::mod_epoch();
        if ep == self.desktop_epoch {
            return;
        }
        self.desktop_epoch = ep;
        let index = crate::vfs::VFS.lock().list_entries();
        let mut list = fm::list_dir(&index, &self.desktop_dir);
        list.retain(|e| !e.name.starts_with('.'));
        fm::sort_entries(&mut list, fm::Sort::default());
        let old_selected_path = self
            .selected_desktop
            .and_then(|i| self.desktop_items.get(i))
            .map(|it| it.path.clone());
        self.desktop_items = list
            .into_iter()
            .map(|e| DesktopItem {
                name: e.name,
                path: e.path,
                is_dir: e.is_dir,
                kind: e.kind,
                rect: Rect::default(),
            })
            .collect();
        self.layout_desktop_items();
        self.selected_desktop = old_selected_path.and_then(|p| self.desktop_items.iter().position(|it| it.path == p));
        if self.hovered_desktop.map_or(false, |i| i >= self.desktop_items.len()) {
            self.hovered_desktop = None;
        }
        let (w, h) = (self.r.w, (self.r.h - DOCK_H).max(0));
        self.scene.add_damage(Rect::new(0, 0, w, h));
    }

    fn desktop_item_at(&self, mx: i32, my: i32) -> Option<usize> {
        self.desktop_items.iter().position(|it| it.rect.contains(mx, my))
    }

    fn close_desktop_menu(&mut self) {
        if let Some(m) = self.desktop_menu.take() {
            let r = desktop_menu_rect(&m, self.r.w, self.r.h);
            self.scene.add_damage(Rect::new(r.x - 2, r.y - 2, r.w + 4, r.h + 4));
        }
    }

    fn next_free_desktop_path(&self, stem: &str, ext: &str) -> String {
        let v = crate::vfs::VFS.lock();
        for i in 1..=99u32 {
            let suffix = if i == 1 { String::new() } else { format!("_{}", i) };
            let p = if ext.is_empty() {
                format!("{}/{}{}", self.desktop_dir, stem, suffix)
            } else {
                format!("{}/{}{}.{}", self.desktop_dir, stem, suffix, ext)
            };
            if !v.exists(&p) {
                return p;
            }
        }
        format!("{}/{}.{}", self.desktop_dir, stem, ext)
    }

    fn trigger_desktop_menu_action(&mut self, idx: usize, target_idx: Option<usize>) {
        if let Some(ti) = target_idx {
            let item = self.desktop_items.get(ti).map(|it| (it.is_dir, it.kind, it.path.clone()));
            match DESKTOP_ICON_ACTIONS.get(idx).copied() {
                Some("Open") => {
                    if let Some((is_dir, kind, path)) = item {
                        if is_dir {
                            self.spawn("files", Some(&path));
                        } else if kind == Kind::Executable {
                            self.pending_tasks.push(format!("run {}", path));
                        } else {
                            self.spawn("editor", Some(&path));
                        }
                    }
                }
                Some("Edit in Code Studio") => {
                    if let Some((is_dir, _, path)) = item {
                        if !is_dir {
                            self.spawn("editor", Some(&path));
                        }
                    }
                }
                Some("Delete") => {
                    if let Some((_, _, path)) = item {
                        let _ = crate::vfs::VFS.lock().remove(&path);
                        let _ = crate::persist::sync_vfs();
                        self.sync_desktop_items();
                    }
                }
                Some("New File") => {
                    let p = self.next_free_desktop_path("untitled", "txt");
                    crate::vfs::VFS.lock().write(&p, Vec::new());
                    let _ = crate::persist::sync_vfs();
                    self.sync_desktop_items();
                    self.spawn("editor", Some(&p));
                }
                Some("Refresh Desktop") => {
                    self.desktop_epoch = 0;
                    self.sync_desktop_items();
                }
                _ => {}
            }
            return;
        }
        match DESKTOP_BG_ACTIONS.get(idx).copied() {
            Some("New File") => {
                let p = self.next_free_desktop_path("untitled", "txt");
                crate::vfs::VFS.lock().write(&p, Vec::new());
                let _ = crate::persist::sync_vfs();
                self.sync_desktop_items();
                self.spawn("editor", Some(&p));
            }
            Some("New Folder") => {
                let p = self.next_free_desktop_path("NewFolder", "");
                let _ = crate::vfs::VFS.lock().mkdir(&p);
                let _ = crate::persist::sync_vfs();
                self.sync_desktop_items();
            }
            Some("Open Terminal") => self.spawn("terminal", None),
            Some("Open Files") => self.spawn("files", None),
            Some("Open Browsy") => self.spawn("browsy", None),
            Some("Open Code Studio") => self.spawn("editor", None),
            Some("Display Settings") => self.spawn("settings", None),
            Some("Refresh Desktop") => {
                self.desktop_epoch = 0;
                self.sync_desktop_items();
            }
            _ => {}
        }
    }

    /// Drives the protocol: client -> server bytes, server processing, server -> client bytes.
    fn pump_protocol(&mut self) -> Vec<(u32, Effect)> {
        let mut all: Vec<(u32, Effect)> = Vec::new();
        for run in self.running.iter_mut() {
            if let Some(srv) = self.servers.get_mut(&run.client_id) {
                client::pump(&mut run.conn, srv);
                let mut fx = Vec::new();
                process_client(srv, &mut fx);
                for e in fx {
                    all.push((run.client_id, e));
                }
                client::pump(&mut run.conn, srv);
                // Handshake: once globals arrive, bind them and create the window.
                if !run.handshake_done && !run.conn.globals.is_empty() && run.conn.compositor == 0 {
                    run.conn.bind_globals();
                    client::pump(&mut run.conn, srv);
                    let mut fx2 = Vec::new();
                    process_client(srv, &mut fx2);
                    client::pump(&mut run.conn, srv);
                    for e in fx2 {
                        all.push((run.client_id, e));
                    }
                }
                if !run.handshake_done && run.conn.compositor != 0 && run.conn.shm != 0 && run.conn.shell != 0 && run.win.is_none() {
                    let (w, h) = run.app.size();
                    let title = run.app.title();
                    run.win = CWindow::create(&mut run.conn, w, h, &title, run.app.id());
                    run.handshake_done = true;
                    client::pump(&mut run.conn, srv);
                    let mut fx3 = Vec::new();
                    process_client(srv, &mut fx3);
                    client::pump(&mut run.conn, srv);
                    for e in fx3 {
                        all.push((run.client_id, e));
                    }
                }
            }
        }
        all
    }

    fn apply_effects(&mut self, fx: Vec<(u32, Effect)>) {
        for (_cid, e) in fx {
            match e {
                Effect::SurfaceCommitted(key) => {
                    let Some(srv) = self.servers.get_mut(&key.0) else { continue };
                    let (title, app_id, toplevel) = match shell_state_for_surface(srv, key.1) {
                        Some(s) => (s.title.clone(), s.app_id.clone(), s.toplevel),
                        None => continue,
                    };
                    let (cw, ch, dmg) = match surface_state_mut(srv, key.1) {
                        Some(s) => {
                            let (cw, ch) = s.content.as_ref().map(|c| (c.width, c.height)).unwrap_or((0, 0));
                            let d: Vec<Rect> = s.damage.rects().to_vec();
                            s.damage.clear();
                            (cw, ch, d)
                        }
                        None => continue,
                    };
                    if cw == 0 {
                        continue;
                    }
                    if let Some(i) = self.scene.find(key) {
                        let win_content = self.scene.windows[i].content_rect();
                        for d in dmg {
                            self.scene.add_damage(Rect::new(win_content.x + d.x, win_content.y + d.y, d.w, d.h));
                        }
                    } else if toplevel {
                        self.scene.map_window(key, &title, &app_id, cw, ch);
                        let f = self.scene.windows.last().unwrap().frame;
                        if let Some(r) = self.running.iter_mut().find(|r| r.client_id == key.0) {
                            r.surface_mapped = true;
                        }
                        let _ = f;
                    }
                }
                Effect::SurfaceDestroyed(key) => self.scene.unmap(key),
                Effect::ShellSurfaceChanged(key) => {
                    let Some(srv) = self.servers.get(&key.0) else { continue };
                    if let Some(s) = shell_state_for_surface(srv, key.1) {
                        let t = s.title.clone();
                        if let Some(i) = self.scene.find(key) {
                            self.scene.windows[i].title = t;
                            let f = self.scene.windows[i].frame;
                            self.scene.add_damage(Rect::new(f.x, f.y, f.w, TITLE_H));
                        }
                    }
                }
                Effect::BeginMove(_) => {}
                Effect::Close(key) => self.close_window(key),
                Effect::Minimize(key) => self.scene.set_minimized(key, true),
                Effect::Maximize(key, on) => self.do_maximize(key, on),
                Effect::ClientDied(cid) => {
                    let keys: Vec<SurfaceKey> = self.scene.windows.iter().filter(|w| w.key.0 == cid).map(|w| w.key).collect();
                    for k in keys {
                        self.scene.unmap(k);
                    }
                    self.running.retain(|r| r.client_id != cid);
                    self.servers.remove(&cid);
                    super::shm::purge_client(cid);
                }
            }
        }
    }

    fn close_window(&mut self, key: SurfaceKey) {
        if let Some(srv) = self.servers.get_mut(&key.0) {
            let sh = shell_surface_id_for_surface(srv, key.1);
            if let Some(sh) = sh {
                srv.send(Message::new(sh, evt::SHSURF_CLOSE));
            }
        }
    }

    fn do_maximize(&mut self, key: SurfaceKey, on: bool) {
        let cur = self.scene.find(key).map(|i| self.scene.windows[i].maximized).unwrap_or(false);
        let want = if on { !cur } else { false };
        if let Some((cw, ch)) = self.scene.set_maximized(key, want) {
            self.reconfigure(key, cw, ch, if want { STATE_MAXIMIZED } else { 0 });
        }
    }

    /// Tells a client its content area changed so it can reallocate buffers.
    fn reconfigure(&mut self, key: SurfaceKey, w: i32, h: i32, state: u32) {
        if let Some(srv) = self.servers.get_mut(&key.0) {
            if let Some(sh) = shell_surface_id_for_surface(srv, key.1) {
                srv.send(Message::new(sh, evt::SHSURF_CONFIGURE).u32(w as u32).u32(h as u32).u32(state | STATE_ACTIVATED));
            }
        }
        if let Some(run) = self.running.iter_mut().find(|r| r.client_id == key.0) {
            run.configured = (w, h);
        }
    }

    fn send_input(&mut self, key: SurfaceKey, mut build: impl FnMut(&mut Client, u32)) {
        if let Some(srv) = self.servers.get_mut(&key.0) {
            if let Some(seat) = srv.seat_id {
                build(srv, seat);
            }
        }
    }

    fn set_focus(&mut self, new: Option<SurfaceKey>) {
        let old = self.scene.focus;
        if old == new {
            return;
        }
        if let Some(o) = old {
            self.send_input(o, |c, seat| {
                let s = c.next_serial();
                c.send(Message::new(seat, evt::KEYBOARD_LEAVE).u32(s).u32(o.1));
            });
            if let Some(i) = self.scene.find(o) {
                let f = self.scene.windows[i].frame;
                self.scene.add_damage(Rect::new(f.x, f.y, f.w, TITLE_H));
            }
        }
        if let Some(n) = new {
            self.scene.raise(n);
            self.send_input(n, |c, seat| {
                let s = c.next_serial();
                c.send(Message::new(seat, evt::KEYBOARD_ENTER).u32(s).u32(n.1));
            });
        } else {
            self.scene.focus = None;
        }
    }

    fn handle_pointer(&mut self) {
        // Apply the user's speed/acceleration to the raw movement, then publish the new position.
        let (rdx, rdy) = arch::take_mouse_delta();
        let wheel_dz = arch::take_mouse_scroll();
        let (mut nx, mut ny, btns, _) = arch::mouse_snapshot();
        if rdx != 0 || rdy != 0 {
            let s = self.a11y.settings;
            let (fdx, fdy) = self.a11y.pointer.apply(rdx as i32, rdy as i32, &s);
            // The IRQ already added the raw delta; replace it with the filtered one.
            let base_x = nx - rdx;
            let base_y = ny - rdy;
            nx = (base_x + fdx as i64).clamp(0, self.native.0 as i64 - 1);
            ny = (base_y + fdy as i64).clamp(0, self.native.1 as i64 - 1);
            arch::set_mouse_position(nx, ny);
        }
        let (mut pressed, mut released) = arch::take_mouse_edges();
        let btns = legacy_lib_a11y::map_buttons(btns, self.a11y.settings.swap_buttons);
        pressed = legacy_lib_a11y::map_buttons(pressed, self.a11y.settings.swap_buttons);
        released = legacy_lib_a11y::map_buttons(released, self.a11y.settings.swap_buttons);
        let (mx, my) = self.r.to_render(nx as i32, ny as i32);
        let moved = (mx, my) != self.mouse;
        let old_btns = self.btns;
        self.mouse = (mx, my);
        self.btns = btns;
        // A press+release between two frames still yields a press edge (and a release edge).
        let left_down = pressed & 1 != 0;
        let left_up = released & 1 != 0;
        let right_down = pressed & 2 != 0;
        // Effective held state for drags: held now, or pressed this frame.
        let left_held = btns & 1 != 0;

        // Active drag/resize
        if let Some((key, ox, oy)) = self.drag {
            if left_held {
                if moved {
                    if let Some(i) = self.scene.find(key) {
                        let f = self.scene.windows[i].frame;
                        let (dx, dy) = (mx - ox - f.x, my - oy - f.y);
                        self.scene.move_by(key, dx, dy);
                    }
                }
                return;
            } else {
                self.drag = None;
            }
        }
        if let Some((key, sx, sy, sw, sh)) = self.resize {
            if left_held {
                if moved {
                    if let Some((cw, ch)) = self.scene.resize_to(key, sw + (mx - sx), sh + (my - sy)) {
                        self.reconfigure(key, cw, ch, 0);
                    }
                }
                return;
            } else {
                self.resize = None;
            }
        }

        let sw = self.r.w;
        let sh = self.r.h;
        // Dock hover
        let in_dock = dock_rect(sw, sh).contains(mx, my);
        let _ = in_dock;

        if left_down {
            // Desktop right-click context menu hit test
            if let Some(dm) = self.desktop_menu.clone() {
                let mr = desktop_menu_rect(&dm, sw, sh);
                if mr.contains(mx, my) {
                    let row = ((my - mr.y - 4) / 26).max(0) as usize;
                    let target_idx = dm.target_idx;
                    self.close_desktop_menu();
                    self.trigger_desktop_menu_action(row, target_idx);
                    return;
                }
                self.close_desktop_menu();
            }
            // Launcher menu
            if self.launcher.open {
                let menu = launcher_menu(sh);
                if menu.contains(mx, my) {
                    let idx = (my - menu.y - 6) / 30;
                    if idx >= 0 && (idx as usize) < APPS.len() {
                        let id = APPS[idx as usize].0;
                        self.launcher.open = false;
                        self.scene.add_damage(menu_damage(sh));
                        self.spawn(id, None);
                        return;
                    }
                    for (rect, action, _) in power_buttons(menu) {
                        if rect.contains(mx, my) {
                            self.launcher.open = false;
                            self.power = Some(action);
                            self.quit = true;
                        }
                    }
                    return;
                }
                self.launcher.open = false;
                self.scene.add_damage(menu_damage(sh));
            }
            if launcher_btn(sh).contains(mx, my) {
                self.launcher.open = !self.launcher.open;
                self.scene.add_damage(menu_damage(sh));
                return;
            }
            // Dock task buttons
            if let Some(key) = self.dock_task_at(mx, my) {
                let (min, focused) = {
                    let i = self.scene.find(key).unwrap();
                    (self.scene.windows[i].minimized, self.scene.focus == Some(key))
                };
                if min {
                    self.scene.set_minimized(key, false);
                    self.set_focus(Some(key));
                } else if focused {
                    self.scene.set_minimized(key, true);
                } else {
                    self.set_focus(Some(key));
                }
                self.scene.add_damage(dock_rect(sw, sh));
                return;
            }
            // Windows
            if let Some(i) = self.scene.window_at(mx, my) {
                let key = self.scene.windows[i].key;
                let hit = self.scene.windows[i].hit(mx, my);
                self.set_focus(Some(key));
                match hit {
                    Hit::Close => self.close_window(key),
                    Hit::Maximize => self.do_maximize(key, true),
                    Hit::Minimize => self.scene.set_minimized(key, true),
                    Hit::Title => {
                        let f = self.scene.find(key).map(|i| self.scene.windows[i].frame).unwrap();
                        self.drag = Some((key, mx - f.x, my - f.y));
                    }
                    Hit::ResizeBR => {
                        let f = self.scene.find(key).map(|i| self.scene.windows[i].frame).unwrap();
                        self.resize = Some((key, mx, my, f.w, f.h));
                    }
                    _ => {}
                }
                self.scene.add_damage(dock_rect(sw, sh));
            } else if !dock_rect(sw, sh).contains(mx, my) {
                self.set_focus(None);
                self.scene.add_damage(dock_rect(sw, sh));
                let prev_sel = self.selected_desktop;
                if let Some(idx) = self.desktop_item_at(mx, my) {
                    let now_ticks = KERNEL_TICKS.load(Ordering::Relaxed);
                    let is_dbl = self.last_desktop_click.0 == idx
                        && now_ticks.saturating_sub(self.last_desktop_click.1) <= 50;
                    if prev_sel != Some(idx) {
                        if let Some(old) = prev_sel.and_then(|i| self.desktop_items.get(i)) {
                            self.scene.add_damage(old.rect);
                        }
                        self.selected_desktop = Some(idx);
                        self.scene.add_damage(self.desktop_items[idx].rect);
                    }
                    if is_dbl {
                        self.last_desktop_click = (usize::MAX, 0);
                        let (is_dir, kind, path) = {
                            let it = &self.desktop_items[idx];
                            (it.is_dir, it.kind, it.path.clone())
                        };
                        if is_dir {
                            self.spawn("files", Some(&path));
                        } else if kind == Kind::Executable {
                            self.pending_tasks.push(format!("run {}", path));
                        } else {
                            self.spawn("editor", Some(&path));
                        }
                    } else {
                        self.last_desktop_click = (idx, now_ticks);
                    }
                } else if let Some(old) = prev_sel {
                    self.selected_desktop = None;
                    self.last_desktop_click = (usize::MAX, 0);
                    if let Some(it) = self.desktop_items.get(old) {
                        self.scene.add_damage(it.rect);
                    }
                }
            }
        } else if right_down {
            if self.launcher.open {
                self.launcher.open = false;
                self.scene.add_damage(menu_damage(sh));
            }
            self.close_desktop_menu();
            if let Some(i) = self.scene.window_at(mx, my) {
                // Focus/raise the window on right-click and let BUTTON_RIGHT pass to the client app.
                let key = self.scene.windows[i].key;
                self.set_focus(Some(key));
                self.scene.add_damage(dock_rect(sw, sh));
            } else if !dock_rect(sw, sh).contains(mx, my) {
                self.set_focus(None);
                self.scene.add_damage(dock_rect(sw, sh));
                let target_idx = self.desktop_item_at(mx, my);
                if target_idx != self.selected_desktop {
                    if let Some(old) = self.selected_desktop.and_then(|i| self.desktop_items.get(i)) {
                        self.scene.add_damage(old.rect);
                    }
                    self.selected_desktop = target_idx;
                    if let Some(ni) = target_idx.and_then(|i| self.desktop_items.get(i)) {
                        self.scene.add_damage(ni.rect);
                    }
                }
                let dm = DesktopMenu { x: mx, y: my, target_idx };
                let r = desktop_menu_rect(&dm, sw, sh);
                self.desktop_menu = Some(dm);
                self.scene.add_damage(Rect::new(r.x - 2, r.y - 2, r.w + 4, r.h + 4));
                return;
            }
        } else if moved && self.desktop_menu.is_some() {
            if let Some(dm) = self.desktop_menu.clone() {
                let r = desktop_menu_rect(&dm, sw, sh);
                if r.contains(mx, my) {
                    self.scene.add_damage(r);
                }
            }
        } else if moved && !in_dock && !self.launcher.open && self.scene.window_at(mx, my).is_none() {
            let new_hov = self.desktop_item_at(mx, my);
            if new_hov != self.hovered_desktop {
                if let Some(old) = self.hovered_desktop.and_then(|i| self.desktop_items.get(i)) {
                    self.scene.add_damage(old.rect);
                }
                if let Some(new_i) = new_hov.and_then(|i| self.desktop_items.get(i)) {
                    self.scene.add_damage(new_i.rect);
                }
                self.hovered_desktop = new_hov;
            }
        } else if moved && self.hovered_desktop.is_some() {
            if let Some(old) = self.hovered_desktop.and_then(|i| self.desktop_items.get(i)) {
                self.scene.add_damage(old.rect);
            }
            self.hovered_desktop = None;
        }

        // Pointer routing to client under cursor
        let target = if self.desktop_menu.is_some() {
            None
        } else {
            self.scene.window_at(mx, my).and_then(|i| {
                let w = &self.scene.windows[i];
                if w.hit(mx, my) == Hit::Client {
                    Some((w.key, w.content_rect()))
                } else {
                    None
                }
            })
        };
        let prev = self.scene.pointer_focus;
        let tkey = target.map(|t| t.0);
        if prev != tkey {
            if let Some(p) = prev {
                self.send_input(p, |c, seat| {
                    let s = c.next_serial();
                    c.send(Message::new(seat, evt::POINTER_LEAVE).u32(s).u32(p.1));
                });
            }
            if let Some((k, rc)) = target {
                let (lx, ly) = (mx - rc.x, my - rc.y);
                self.send_input(k, |c, seat| {
                    let s = c.next_serial();
                    c.send(Message::new(seat, evt::POINTER_ENTER).u32(s).u32(k.1).u32(lx as u32).u32(ly as u32));
                });
            }
            self.scene.pointer_focus = tkey;
        }
        if let Some((k, rc)) = target {
            let (lx, ly) = (mx - rc.x, my - rc.y);
            let t = KERNEL_TICKS.load(Ordering::Relaxed) as u32;
            if moved {
                self.send_input(k, |c, seat| c.send(Message::new(seat, evt::POINTER_MOTION).u32(t).u32(lx as u32).u32(ly as u32)));
            }
            for (bit, code) in [(1u8, BUTTON_LEFT), (2, BUTTON_RIGHT), (4, BUTTON_MIDDLE)] {
                let _ = old_btns;
                // Emit press then release from latched edges so quick clicks are never dropped.
                for (edge, state) in [(pressed & bit != 0, KEY_STATE_PRESSED), (released & bit != 0, KEY_STATE_RELEASED)] {
                    if edge {
                        self.send_input(k, |c, seat| {
                            let s = c.next_serial();
                            c.send(Message::new(seat, evt::POINTER_BUTTON).u32(s).u32(t).u32(code).u32(state));
                        });
                    }
                }
            }
            if wheel_dz != 0 {
                self.send_input(k, |c, seat| {
                    c.send(Message::new(seat, evt::POINTER_AXIS).u32(t).u32(AXIS_VERTICAL).i32(wheel_dz));
                });
            }
        }
        let _ = left_up;
    }

    /// Applies a new display configuration: render size, scaler, grading. Safe to call at any time.
    fn apply_display(&mut self, cfg: DisplayConfig) {
        if (cfg.render_w as i32, cfg.render_h as i32) != (self.r.w, self.r.h) {
            let (nw, nh) = (cfg.render_w as i32, cfg.render_h as i32);
            if !self.r.set_render_size(nw, nh) {
                crate::kprintln!("[waylegacy] not enough memory for {}x{}; keeping the current size.", nw, nh);
                return;
            }
            wallpaper::render(&mut self.r.wallpaper, nw, nh, self.wallpaper_idx);
            self.scene.resize_output(nw, nh);
            self.layout_desktop_items();
            let wa = self.scene.work_area();
            for i in 0..self.scene.windows.len() {
                let (f, key, maxed) = (self.scene.windows[i].frame, self.scene.windows[i].key, self.scene.windows[i].maximized);
                if maxed {
                    // Re-maximise so the window fills the new work area and tells its client the new size.
                    self.scene.set_maximized(key, false);
                    if let Some((cw, ch)) = self.scene.set_maximized(key, true) {
                        self.reconfigure(key, cw, ch, STATE_MAXIMIZED);
                    }
                } else if f.right() > wa.w || f.bottom() > wa.h {
                    let nx = (wa.w - f.w).max(0).min(f.x.max(0));
                    let ny = (wa.h - f.h).max(0).min(f.y.max(0));
                    self.scene.move_by(key, nx - f.x, ny - f.y);
                }
            }
        }
        self.r.set_output(cfg.scale_quality(), cfg.grade(), cfg.keep_aspect);
        self.display = cfg;
        let (w, h) = (self.r.w, self.r.h);
        self.scene.add_damage(Rect::new(0, 0, w, h));
    }

    fn dock_tasks(&self) -> Vec<(SurfaceKey, Rect)> {
        let mut v = Vec::new();
        let mut x = 52;
        for w in self.scene.windows.iter() {
            v.push((w.key, Rect::new(x, self.r.h - DOCK_H + 5, 150, 34)));
            x += 156;
        }
        v
    }

    fn dock_task_at(&self, mx: i32, my: i32) -> Option<SurfaceKey> {
        self.dock_tasks().into_iter().find(|(_, r)| r.contains(mx, my)).map(|(k, _)| k)
    }

    fn now_ms(&self) -> u64 {
        KERNEL_TICKS.load(Ordering::Relaxed) * 10
    }

    /// Delivers one key event to the focused client.
    fn deliver_key(&mut self, scancode: u8, extended: bool, pressed: bool, shift: bool, ctrl: bool, alt: bool, caps: bool) {
        let Some(focus) = self.scene.focus else { return };
        let ascii = if extended { 0 } else { arch::scancode_to_ascii(scancode, shift, caps).unwrap_or(0) };
        let code = if extended { 0x100 | scancode as u32 } else { scancode as u32 };
        let packed = (shift as u32) | ((ctrl as u32) << 1) | ((alt as u32) << 2) | ((ascii as u32) << 8);
        let t = KERNEL_TICKS.load(Ordering::Relaxed) as u32;
        let wire_code = if extended { scancode as u32 } else { code };
        let _ = code;
        self.send_input(focus, |c, seat| {
            let s = c.next_serial();
            c.send(Message::new(seat, evt::KEYBOARD_KEY).u32(s).u32(t).u32(wire_code).u32(if pressed { KEY_STATE_PRESSED } else { KEY_STATE_RELEASED }).u32(packed));
        });
    }

    /// Auto-repeat and slow-keys timers; call once per frame.
    fn poll_key_timers(&mut self) {
        let now = self.now_ms();
        let s = self.a11y.settings;
        if s.slow_keys_ms > 0 {
            if let Some(key) = self.a11y.slow.poll(now, s.slow_keys_ms) {
                let (sc, ext) = ((key & 0xFF) as u8, key & 0x100 != 0);
                let m = self.a11y.sticky.key_down();
                self.deliver_key(sc, ext, true, m.shift, m.ctrl, m.alt, false);
                if a11y::is_repeatable(sc, ext) {
                    self.a11y.repeat.press(key, now, &s);
                }
            }
        }
        if let Some(key) = self.a11y.repeat.poll(now, &s) {
            let (sc, ext) = ((key & 0xFF) as u8, key & 0x100 != 0);
            let m = self.a11y.sticky.effective();
            self.deliver_key(sc, ext, true, m.shift, m.ctrl, m.alt, false);
        }
    }

    fn handle_keyboard(&mut self, session: &mut SessionContext, rsdp: usize, tsc: u32, prof: HardwareProfile) {
        self.poll_key_timers();
        while let Some(ev) = arch::pop_raw_key_event() {
            let key_id = ev.scancode as u32 | if ev.extended { 0x100 } else { 0 };
            let s = self.a11y.settings;
            let now = self.now_ms();
            // Modifier keys feed the sticky-keys state machine when it is enabled.
            if let Some(m) = a11y::modifier_of(ev.scancode, ev.extended) {
                if s.sticky_keys {
                    if ev.pressed { self.a11y.sticky.modifier_down(m) } else { self.a11y.sticky.modifier_up(m) }
                    self.scene.add_damage(Rect::new(self.r.w - 180, self.r.h - DOCK_H, 180, DOCK_H));
                    continue;
                }
            } else if s.slow_keys_ms > 0 && !ev.extended {
                if ev.pressed {
                    self.a11y.slow.press(key_id, now);
                    continue;
                } else if self.a11y.slow.release(key_id) {
                    continue; // released before the threshold: ignore the whole press
                }
            }
            // Release stops repeat for that key.
            if !ev.pressed {
                self.a11y.repeat.release(key_id);
            }
            // Effective modifiers: sticky latches combine with the physical ones.
            let (mut shift, mut ctrl, mut alt) = (ev.shift, ev.ctrl, ev.alt);
            if s.sticky_keys && ev.pressed && a11y::modifier_of(ev.scancode, ev.extended).is_none() {
                let m = self.a11y.sticky.key_down();
                shift |= m.shift;
                ctrl |= m.ctrl;
                alt |= m.alt;
                self.scene.add_damage(Rect::new(self.r.w - 180, self.r.h - DOCK_H, 180, DOCK_H));
            }
            let ev = arch::RawKeyEvent { shift, ctrl, alt, ..ev };
            if ev.pressed && a11y::is_repeatable(ev.scancode, ev.extended) {
                self.a11y.repeat.press(key_id, now, &s);
            }
            // Global shortcuts
            if ev.pressed && ev.alt {
                match (ev.scancode, ev.extended) {
                    (0x0F, false) => {
                        // Alt+Tab: cycle focus
                        if self.scene.windows.len() > 1 {
                            let target = self.scene.windows.iter().find(|w| !w.minimized && Some(w.key) != self.scene.focus).map(|w| w.key);
                            if let Some(t) = target {
                                self.set_focus(Some(t));
                                self.scene.add_damage(dock_rect(self.r.w, self.r.h));
                            }
                        }
                        continue;
                    }
                    (0x3E, false) => {
                        // Alt+F4: close
                        if let Some(f) = self.scene.focus {
                            self.close_window(f);
                        }
                        continue;
                    }
                    (0x14, false) => {
                        self.spawn("terminal", None);
                        continue;
                    }
                    // Alt+F files, Alt+S settings, Alt+M system monitor, Alt+E editor
                    (0x21, false) => {
                        self.spawn("files", None);
                        continue;
                    }
                    (0x1F, false) => {
                        self.spawn("settings", None);
                        continue;
                    }
                    (0x32, false) => {
                        self.spawn("monitor", None);
                        continue;
                    }
                    (0x12, false) => {
                        self.spawn("editor", None);
                        continue;
                    }
                    _ => {}
                }
            }
            if ev.pressed && ev.ctrl && ev.alt && ev.scancode == 0x53 {
                self.quit = true;
                continue;
            }
            // Super/Windows key toggles launcher
            if ev.pressed && ev.extended && (ev.scancode == 0x5B || ev.scancode == 0x5C) {
                self.launcher.open = !self.launcher.open;
                self.scene.add_damage(menu_damage(self.r.h));
                continue;
            }
            self.deliver_key(ev.scancode, ev.extended, ev.pressed, ev.shift, ev.ctrl, ev.alt, ev.caps);
        }
        let _ = (session, rsdp, tsc, prof);
    }

    /// Client-side step: let each app consume events and paint when it asks.
    fn run_clients(&mut self, session: &mut SessionContext, rsdp: usize, tsc: u32, prof: HardwareProfile) {
        let ticks = KERNEL_TICKS.load(Ordering::Relaxed);
        let mut spawn_list: Vec<(String, Option<String>)> = Vec::new();
        let mut new_display: Option<DisplayConfig> = None;
        let mut close_list: Vec<u32> = Vec::new();
        for run in self.running.iter_mut() {
            let Some(srv) = self.servers.get_mut(&run.client_id) else { continue };
            // receive latest events from server
            client::pump(&mut run.conn, srv);
            if run.conn.dead {
                close_list.push(run.client_id);
                continue;
            }
            let Some(win) = run.win.as_mut() else { continue };
            let (mut w, mut h) = (win.width, win.height);
            let mut repaint = false;
            let mut closing = false;
            while let Some(mut ev) = run.conn.events.pop_front() {
                if matches!(ev, InputEvent::PointerMotion { .. }) {
                    while matches!(run.conn.events.front(), Some(InputEvent::PointerMotion { .. })) {
                        ev = run.conn.events.pop_front().unwrap();
                    }
                }
                match ev {
                    InputEvent::CloseRequested => closing = true,
                    InputEvent::Configure { w: nw, h: nh, .. } => {
                        if nw > 0 && nh > 0 && (nw != w || nh != h) {
                            // Reallocate buffers at the new size.
                            let title = run.app.title();
                            win.destroy(&mut run.conn);
                            if let Some(nwin) = CWindow::create(&mut run.conn, nw, nh, &title, run.app.id()) {
                                *win = nwin;
                                w = nw;
                                h = nh;
                                repaint = true;
                            }
                        }
                    }
                    other => {
                        if run.app.event(other, w, h) {
                            repaint = true;
                        }
                    }
                }
            }
            if run.app.tick(ticks) {
                repaint = true;
            }
            if run.app.wants_close() {
                closing = true;
            }
            if closing {
                close_list.push(run.client_id);
                continue;
            }
            // Title may change (e.g., file manager path).
            if repaint {
                let app = &mut run.app;
                win.draw(&mut run.conn, |cv| app.paint(cv));
                let t = app.title();
                run.conn.send(Message::new(win.shell_surface, req::SHSURF_SET_TITLE).string(&t));
            }
            client::pump(&mut run.conn, srv);
        }

        // Terminal commands, Code Studio builds, and About Hub actions go through the real kernel engine.
        let mut cmds: Vec<(usize, String)> = Vec::new();
        let mut runs: Vec<(usize, String, legacy_lib_cc::Language)> = Vec::new();
        for (i, run) in self.running.iter_mut().enumerate() {
            if run.app.id() == "terminal" {
                if let Some(t) = downcast_terminal(&mut run.app) {
                    if let Some(c) = t.pending_cmd.take() {
                        cmds.push((i, c));
                    }
                }
            }
            if run.app.id() == "editor" {
                if let Some(e) = downcast_editor(&mut run.app) {
                    if let Some((p, lang)) = e.run_request.take() {
                        runs.push((i, p, lang));
                    }
                }
            }
            if run.app.id() == "files" {
                if let Some(f) = downcast_files(&mut run.app) {
                    if let Some(p) = f.open_in_editor.take() {
                        spawn_list.push(("editor".into(), Some(p)));
                    }
                    if let Some(p) = f.run_ex.take() {
                        cmds.push((usize::MAX, format!("run {}", p)));
                    }
                }
            }
            if run.app.id() == "settings" {
                if let Some(s) = downcast_settings(&mut run.app) {
                    if let Some(i) = s.wallpaper_changed.take() {
                        self.wallpaper_idx = i;
                        wallpaper::render(&mut self.r.wallpaper, self.r.w, self.r.h, i);
                        self.scene.add_damage(Rect::new(0, 0, self.r.w, self.r.h));
                    }
                    if let Some(cfg) = s.display_changed.take() {
                        new_display = Some(cfg);
                    }
                }
            }
            if run.app.id() == "about" {
                if let Some(a) = downcast_about(&mut run.app) {
                    if let Some((id, arg)) = a.spawn_request.take() {
                        spawn_list.push((String::from(id), arg));
                    }
                    if let Some(c) = a.cmd_request.take() {
                        cmds.push((i, c));
                    }
                }
            }
        }
        if let Some(cfg) = new_display {
            if cfg != self.display {
                self.apply_display(cfg);
            }
        }
        for (i, src, lang) in runs {
            let text = if lang == legacy_lib_cc::Language::Python {
                run_captured(&alloc::format!("py {}", src), rsdp, tsc, prof, session)
            } else {
                let fname = src.rsplit('/').next().unwrap_or("prog");
                let stem = fname.strip_suffix(lang.ext()).unwrap_or(fname);
                let out_path = alloc::format!("/tmp/{}.ex", stem);
                let compiler = match lang {
                    legacy_lib_cc::Language::C => "cc",
                    legacy_lib_cc::Language::Cpp => "cppc",
                    legacy_lib_cc::Language::Rust => "rustc",
                    legacy_lib_cc::Language::Asm => "asm",
                    legacy_lib_cc::Language::Leg | legacy_lib_cc::Language::Python => "lc",
                };
                let mut out = run_captured(&alloc::format!("{} {} {}", compiler, src, out_path), rsdp, tsc, prof, session);
                if !out.contains("error") && !out.contains("Error") && !out.contains("cannot") {
                    out.push_str(&run_captured(&alloc::format!("run {}", out_path), rsdp, tsc, prof, session));
                }
                out
            };
            if let Some(run) = self.running.get_mut(i) {
                if let Some(e) = downcast_editor(&mut run.app) {
                    e.set_run_output(&text);
                }
            }
        }
        for (i, cmd) in cmds {
            let out = run_captured(&cmd, rsdp, tsc, prof, session);
            if i != usize::MAX {
                if let Some(run) = self.running.get_mut(i) {
                    if let Some(t) = downcast_terminal(&mut run.app) {
                        t.push_output(&out);
                    } else if let Some(a) = downcast_about(&mut run.app) {
                        a.set_action_result(&out);
                    }
                }
            }
        }
        for cmd in core::mem::take(&mut self.pending_tasks) {
            let _ = run_captured(&cmd, rsdp, tsc, prof, session);
        }
        if crate::fb_console::take_tui_framebuffer_used() {
            arch::clamp_mouse_bounds(self.native.0 as i64, self.native.1 as i64);
            arch::set_raw_key_mode(true);
            arch::drain_input_buffers();
            let (w, h) = (self.r.w, self.r.h);
            self.scene.add_damage(Rect::new(0, 0, w, h));
        }
        for (id, arg) in spawn_list {
            self.spawn(&id, arg.as_deref());
        }
        for cid in close_list {
            let keys: Vec<SurfaceKey> = self.scene.windows.iter().filter(|w| w.key.0 == cid).map(|w| w.key).collect();
            for k in keys {
                self.scene.unmap(k);
            }
            self.running.retain(|r| r.client_id != cid);
            self.servers.remove(&cid);
            super::shm::purge_client(cid);
            self.scene.add_damage(dock_rect(self.r.w, self.r.h));
        }
    }

    fn draw_shell(&mut self, clip: &Rect) {
        let (sw, sh) = (self.r.w, self.r.h);
        let dock = dock_rect(sw, sh);
        if !dock.intersect(clip).is_empty() {
            // Flat, solid, slightly translucent bar (Orbital style).
            self.r.fill_alpha_pub(dock, clip, 0x1B1B1E, 240);
            self.r.fill_rect_pub(Rect::new(0, dock.y, sw, 1), clip, 0x38383D);
            let b = launcher_btn(sh);
            icons::draw(&mut self.r, clip, Icon::Logo, b.x + 1, b.y + 1);
            let mut x = 46;
            let keys: Vec<(bool, bool, Icon)> = self
                .scene
                .windows
                .iter()
                .map(|w| (self.scene.focus == Some(w.key) && !w.minimized, w.minimized, icons::icon_for(&w.app_id)))
                .collect();
            for (active, minimized, ic) in keys {
                if active {
                    self.r.fill_rounded_pub(Rect::new(x - 4, sh - DOCK_H + 3, 32, 30), 5, clip, 0x34343A, 255);
                }
                icons::draw(&mut self.r, clip, ic, x, sh - DOCK_H + 6);
                if !minimized {
                    self.r.fill_rect_pub(Rect::new(x + 8, sh - 4, 8, 2), clip, if active { 0xF2F2F2 } else { 0x77777D });
                }
                x += 36;
            }
            self.draw_tray(clip);
        }
        if self.launcher.open {
            let m = launcher_menu(sh);
            if !m.intersect(clip).is_empty() {
                self.r.fill_rect_pub(m, clip, 0x1B1B1E);
                self.r.fill_rect_pub(Rect::new(m.right() - 1, m.y, 1, m.h), clip, 0x38383D);
                self.r.fill_rect_pub(Rect::new(m.x, m.y, m.w, 1), clip, 0x38383D);
                for (i, (id, name)) in APPS.iter().enumerate() {
                    let row = Rect::new(m.x, m.y + 6 + i as i32 * 30, m.w - 1, 30);
                    if row.contains(self.mouse.0, self.mouse.1) {
                        self.r.fill_rect_pub(row, clip, 0x34343A);
                    }
                    icons::draw(&mut self.r, clip, icons::icon_for(id), row.x + 10, row.y + 3);
                    self.r.draw_text(row.x + 44, row.y + 7, name, 0xF2F2F2, clip);
                }
                let py = m.bottom() - 46;
                self.r.fill_rect_pub(Rect::new(m.x, py, m.w - 1, 1), clip, 0x38383D);
                for (rect, action, label) in power_buttons(m) {
                    let hover = rect.contains(self.mouse.0, self.mouse.1);
                    let (base, hot, text) = match action {
                        PowerAction::Restart => (0x2C2C31, 0x3A3A41, 0xF2F2F2),
                        PowerAction::Shutdown => (0x3A2326, 0x5A2E32, 0xFF8A82),
                    };
                    self.r.fill_rect_pub(rect, clip, if hover { hot } else { base });
                    let tx = rect.x + (rect.w - label.len() as i32 * 8) / 2;
                    self.r.draw_text(tx, rect.y + 8, label, text, clip);
                }
            }
        }
        if let Some(ref dm) = self.desktop_menu {
            let r = desktop_menu_rect(dm, sw, sh);
            if !r.intersect(clip).is_empty() {
                let acts = if dm.target_idx.is_some() { DESKTOP_ICON_ACTIONS } else { DESKTOP_BG_ACTIONS };
                self.r.fill_rect_pub(Rect::new(r.x - 1, r.y - 1, r.w + 2, r.h + 2), clip, 0x38383D);
                self.r.fill_rect_pub(r, clip, 0x1E1E22);
                for (i, &label) in acts.iter().enumerate() {
                    let row = Rect::new(r.x + 3, r.y + 4 + i as i32 * 26, r.w - 6, 26);
                    if row.contains(self.mouse.0, self.mouse.1) {
                        self.r.fill_rounded_pub(row, 4, clip, 0x35589E, 255);
                    }
                    let col = if label == "Delete" { 0xFF7B7B } else { 0xF2F2F2 };
                    self.r.draw_text(row.x + 10, row.y + 5, label, col, clip);
                }
            }
        }
    }

    fn draw_tray(&mut self, clip: &Rect) {
        let (sw, sh) = (self.r.w, self.r.h);
        let y = sh - DOCK_H;
        let loc = crate::acpi::apply_tz_offset(self.cached_rtc, self.cached_tz.0);
        let clock = format!("{:02}:{:02}", loc.hour, loc.minute);
        let cx = sw - 5 * 8 - 12;
        self.r.draw_text(cx, y + 10, &clock, 0xF2F2F2, clip);
        if self.display.show_fps {
            let t = format!("{} fps", self.fps.fps());
            self.r.draw_text(cx - 12 - t.len() as i32 * 8, y + 10, &t, 0x9A9AA2, clip);
        }
        // Volume
        let vx = cx - 34;
        let muted = arch::is_audio_muted();
        let vcol = if muted { 0x6B6B70 } else { 0xE6E6E8 };
        self.r.fill_rect_pub(Rect::new(vx, y + 14, 4, 8), clip, vcol);
        self.r.fill_rect_pub(Rect::new(vx + 4, y + 11, 3, 14), clip, vcol);
        if !muted {
            self.r.fill_rect_pub(Rect::new(vx + 10, y + 14, 2, 8), clip, vcol);
        }
        // Network: reflects the real adapter state.
        let nx = vx - 30;
        let (has_eth, up) = net_state();
        let ncol = if has_eth && up { 0xE6E6E8 } else { 0x6B6B70 };
        self.r.fill_rect_pub(Rect::new(nx, y + 12, 18, 12), clip, ncol);
        self.r.fill_rect_pub(Rect::new(nx + 2, y + 14, 14, 8), clip, 0x1B1B1E);
        self.r.fill_rect_pub(Rect::new(nx + 7, y + 24, 4, 2), clip, ncol);
        if !(has_eth && up) {
            for d in 0..8 {
                self.r.fill_rect_pub(Rect::new(nx + 10 + d, y + 16 + d / 2 * 2, 2, 2), clip, 0xFF5F57);
            }
        }
    }

    fn present(&mut self) {
        if self.scene.damage.is_empty() {
            return;
        }
        let raw_rects: Vec<Rect> = self.scene.damage.rects().to_vec();
        self.scene.damage.clear();
        // Coalesce overlapping/adjacent damage rects so overlapping regions aren't composited/scaled twice.
        let mut rects: Vec<Rect> = Vec::with_capacity(raw_rects.len());
        let screen = Rect::new(0, 0, self.r.w, self.r.h);
        for rr in raw_rects {
            let rr = rr.intersect(&screen);
            if rr.is_empty() {
                continue;
            }
            let mut merged = false;
            for existing in rects.iter_mut() {
                if !existing.intersect(&rr).is_empty() {
                    *existing = existing.union(&rr);
                    merged = true;
                    break;
                }
            }
            if !merged {
                rects.push(rr);
            }
        }
        let cs = self.a11y.settings.cursor_scale as i32;
        let cursor_rect = Rect::new(self.mouse.0, self.mouse.1, CURSOR_W * cs / 100 + 2, CURSOR_H * cs / 100 + 2);
        for dr in rects {
            let dr = dr.intersect(&screen);
            if dr.is_empty() {
                continue;
            }
            let items = &self.desktop_items;
            let sel = self.selected_desktop;
            let hov = self.hovered_desktop;
            self.r.composite_with_desktop(&self.scene, &self.servers, dr, |r, clip| {
                draw_desktop_icons(r, clip, items, sel, hov);
            });
            self.draw_shell(&dr);
            if !cursor_rect.intersect(&dr).is_empty() {
                self.r.draw_cursor(self.mouse.0, self.mouse.1, &dr, cs as u32, self.a11y.settings.high_contrast);
            }
            self.r.present_rect(dr);
        }
        self.cursor_rect = cursor_rect;
    }

    fn update_cursor(&mut self) {
        if self.mouse != self.last_mouse {
            let cs = self.a11y.settings.cursor_scale as i32;
            let (cw, ch) = (CURSOR_W * cs / 100 + 3, CURSOR_H * cs / 100 + 3);
            let old = Rect::new(self.last_mouse.0, self.last_mouse.1, cw, ch);
            let new = Rect::new(self.mouse.0, self.mouse.1, cw, ch);
            self.scene.add_damage(old);
            self.scene.add_damage(new);
            self.last_mouse = self.mouse;
        }
    }
}

fn draw_desktop_icons(
    r: &mut Renderer,
    clip: &Rect,
    items: &[DesktopItem],
    selected: Option<usize>,
    hovered: Option<usize>,
) {
    for (i, item) in items.iter().enumerate() {
        if item.rect.intersect(clip).is_empty() {
            continue;
        }
        let is_sel = selected == Some(i);
        let is_hov = hovered == Some(i);
        if is_sel {
            r.fill_alpha_pub(item.rect, clip, 0x3D6FE0, 145);
            r.fill_rect_pub(Rect::new(item.rect.x, item.rect.y, item.rect.w, 1), clip, 0x7FB0FF);
            r.fill_rect_pub(Rect::new(item.rect.x, item.rect.bottom() - 1, item.rect.w, 1), clip, 0x7FB0FF);
        } else if is_hov {
            r.fill_alpha_pub(item.rect, clip, 0xFFFFFF, 36);
        }
        let ix = item.rect.x + (item.rect.w - 36) / 2;
        let iy = item.rect.y + 8;
        if item.is_dir {
            r.fill_rounded_pub(Rect::new(ix, iy + 2, 16, 8), 2, clip, 0x4A90D9, 255);
            r.fill_rounded_pub(Rect::new(ix, iy + 7, 36, 25), 4, clip, 0x63A9F2, 255);
            r.fill_rect_pub(Rect::new(ix + 2, iy + 10, 32, 2), clip, 0x90C7FF);
        } else if item.kind == Kind::Executable {
            r.fill_rounded_pub(Rect::new(ix + 2, iy + 3, 32, 28), 5, clip, 0x22573E, 255);
            r.fill_rect_pub(Rect::new(ix + 2, iy + 3, 32, 5), clip, 0x52B788);
            r.draw_text(ix + 9, iy + 12, ">_", 0xE6FBF0, clip);
        } else if item.kind == Kind::Package {
            r.fill_rounded_pub(Rect::new(ix + 2, iy + 3, 32, 28), 4, clip, 0x8E5718, 255);
            r.fill_rect_pub(Rect::new(ix + 2, iy + 13, 32, 5), clip, 0xF29D3D);
            r.fill_rect_pub(Rect::new(ix + 15, iy + 3, 6, 28), clip, 0xF29D3D);
        } else if item.kind == Kind::Library {
            r.fill_rounded_pub(Rect::new(ix + 2, iy + 3, 32, 28), 4, clip, 0x5B3AA6, 255);
            r.fill_rect_pub(Rect::new(ix + 6, iy + 10, 24, 14), clip, 0xB88AF2);
        } else {
            r.fill_rounded_pub(Rect::new(ix + 5, iy + 2, 26, 30), 3, clip, 0xDCE5F2, 255);
            r.fill_rect_pub(Rect::new(ix + 23, iy + 2, 8, 8), clip, 0x9BB0D0);
            r.fill_rect_pub(Rect::new(ix + 9, iy + 12, 18, 2), clip, 0x5D6E8A);
            r.fill_rect_pub(Rect::new(ix + 9, iy + 18, 16, 2), clip, 0x5D6E8A);
            r.fill_rect_pub(Rect::new(ix + 9, iy + 24, 12, 2), clip, 0x5D6E8A);
        }
        let mut label = String::new();
        let mut count = 0usize;
        for ch in item.name.chars() {
            if count == 9 {
                label.push_str("..");
                break;
            }
            label.push(ch);
            count += 1;
        }
        let tx = item.rect.x + (item.rect.w - label.chars().count() as i32 * 8) / 2;
        let ty = item.rect.y + 48;
        r.draw_text(tx + 1, ty + 1, &label, 0x090C12, clip);
        r.draw_text(tx, ty, &label, 0xF5F7FA, clip);
    }
}

fn menu_damage(sh: i32) -> Rect {
    let m = launcher_menu(sh);
    Rect::new(m.x - 4, m.y - 4, m.w + 8, m.h + 12)
}

/// True while the compositor is running (between `run` starting and returning).
static DE_RUNNING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Set by `stopde`; the compositor loop notices it on its next frame and exits.
static STOP_REQUESTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn is_running() -> bool {
    DE_RUNNING.load(Ordering::SeqCst)
}

/// Asks the desktop to close. Returns `false` if it was not running.
pub fn request_stop() -> bool {
    if !is_running() {
        return false;
    }
    STOP_REQUESTED.store(true, Ordering::SeqCst);
    true
}

/// Frames per second the compositor actually achieved in its last measurement window.
pub static MEASURED_FPS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Measured work time per compositor frame in microseconds.
pub static MEASURED_FRAME_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

static NET_CACHE: spin::Mutex<(u64, bool, bool)> = spin::Mutex::new((0, false, false));

fn net_state() -> (bool, bool) {
    let t = KERNEL_TICKS.load(Ordering::Relaxed);
    let mut c = NET_CACHE.lock();
    if c.0 == 0 || t > c.0 + 300 {
        let (has_eth, up) = if let Some(s) = crate::net::snapshot() {
            (true, s.link_up)
        } else {
            let n = crate::hal::probe_network_hardware();
            (n.has_ethernet, n.ethernet_up)
        };
        *c = (t.max(1), has_eth, up);
    }
    (c.1, c.2)
}

fn run_captured(cmd: &str, rsdp: usize, tsc: u32, prof: HardwareProfile, session: &mut SessionContext) -> String {
    crate::fb_console::begin_capture();
    crate::shell::execute_for_de(cmd, rsdp, tsc, prof, session);
    crate::fb_console::end_capture()
}

// Typed access to concrete apps through the trait object.
fn downcast_terminal(app: &mut Box<dyn App>) -> Option<&mut Terminal> {
    if app.id() == "terminal" {
        // SAFETY: id() uniquely identifies the concrete type constructed in make_app.
        Some(unsafe { &mut *(app.as_mut() as *mut dyn App as *mut Terminal) })
    } else {
        None
    }
}
fn downcast_editor(app: &mut Box<dyn App>) -> Option<&mut Editor> {
    if app.id() == "editor" {
        // SAFETY: id() uniquely identifies the concrete type constructed in make_app.
        Some(unsafe { &mut *(app.as_mut() as *mut dyn App as *mut Editor) })
    } else {
        None
    }
}

fn downcast_files(app: &mut Box<dyn App>) -> Option<&mut Files> {
    if app.id() == "files" {
        Some(unsafe { &mut *(app.as_mut() as *mut dyn App as *mut Files) })
    } else {
        None
    }
}
fn downcast_settings(app: &mut Box<dyn App>) -> Option<&mut Settings> {
    if app.id() == "settings" {
        Some(unsafe { &mut *(app.as_mut() as *mut dyn App as *mut Settings) })
    } else {
        None
    }
}
fn downcast_about(app: &mut Box<dyn App>) -> Option<&mut About> {
    if app.id() == "about" {
        Some(unsafe { &mut *(app.as_mut() as *mut dyn App as *mut About) })
    } else {
        None
    }
}

/// Entry point: starts WayLegacy and runs until the user exits to the console.
pub fn run(rsdp_addr: usize, tsc_mhz: u32, hw_profile: HardwareProfile, session: &mut SessionContext) {
    let Some(geom) = crate::gfx::geometry() else {
        crate::kprintln!("[waylegacy] no 32-bpp framebuffer available.");
        return;
    };
    if geom.bpp != 32 || geom.width < 640 || geom.height < 480 {
        crate::kprintln!("[waylegacy] requires a >= 640x480 32bpp framebuffer (have {}x{}x{}).", geom.width, geom.height, geom.bpp);
        return;
    }
    let (nw, nh) = (geom.width as u32, geom.height as u32);
    let cfg = DisplayConfig::load(nw, nh);
    let Some(mut r) = Renderer::new(geom.addr as *mut u32, nw as i32, nh as i32, geom.pitch_bytes / 4) else {
        crate::kprintln!("[waylegacy] out of memory for compositor buffers.");
        return;
    };
    if (cfg.render_w, cfg.render_h) != (nw, nh) && !r.set_render_size(cfg.render_w as i32, cfg.render_h as i32) {
        crate::kprintln!("[waylegacy] not enough memory for {}x{}; using native size.", cfg.render_w, cfg.render_h);
    }
    r.set_output(cfg.scale_quality(), cfg.grade(), cfg.keep_aspect);
    let (w, h) = (r.w, r.h);
    let wp = settings::cfg_u32("de_wallpaper", 0) as usize;
    wallpaper::render(&mut r.wallpaper, w, h, wp);

    crate::kprintln!("[waylegacy] WayLegacy compositor starting: render {}x{} -> scanout {}x{} (protocol v{})", w, h, nw, nh, PROTOCOL_VERSION);
    arch::clamp_mouse_bounds(nw as i64, nh as i64);
    arch::set_raw_key_mode(true);
    crate::audio::init();
    let _ = crate::hal::cpu_info();
    if session.uid >= 1000 && !session.username.is_empty() {
        crate::vfs::ensure_user_home_dirs(&session.username);
    } else {
        let hdir = crate::vfs::active_home_for_session(session);
        if let Some(u) = hdir.strip_prefix("/home/") {
            crate::vfs::ensure_user_home_dirs(u);
        }
    }
    let home_dir = crate::vfs::active_home_for_session(session);
    let desktop_dir = format!("{}/Desktop", home_dir);
    let init_rtc = crate::acpi::read_cmos_rtc();
    let init_tick = KERNEL_TICKS.load(Ordering::Relaxed);
    let init_tz = crate::installer::active_tz_hours();
    let init_epoch = crate::vfs::mod_epoch();

    let mut sh = Box::new(Shell {
        r,
        scene: Scene::new(w, h),
        servers: BTreeMap::new(),
        running: Vec::new(),
        next_client: 1,
        launcher: Launcher { open: false },
        mouse: (w / 2, h / 2),
        last_mouse: (w / 2, h / 2),
        btns: 0,
        drag: None,
        resize: None,
        brightness: 100,
        wallpaper_idx: wp,
        session_name: session.username.clone(),
        quit: false,
        power: None,
        last_clock: 255,
        cursor_rect: Rect::default(),
        pending_tasks: Vec::new(),
        hover_dock: None,
        display: cfg,
        a11y: Filters::new(a11y::load()),
        last_raw: (0, 0),
        fps: FpsMeter::new(),
        native: (nw, nh),
        hw_profile,
        home_dir,
        desktop_dir,
        desktop_items: Vec::new(),
        desktop_epoch: 0,
        selected_desktop: None,
        hovered_desktop: None,
        last_desktop_click: (usize::MAX, 0),
        desktop_menu: None,
        cached_tz: init_tz,
        cached_tz_epoch: init_epoch,
        cached_rtc: init_rtc,
        last_rtc_poll_tick: init_tick,
    });
    let v = settings::cfg_u32("audio_volume", 80) as u8;
    arch::set_audio_volume(v);
    sh.sync_desktop_items();

    sh.spawn("terminal", None);

    let mut frame_deadline = 0u64;
    let mut frame_start_tsc = unsafe { core::arch::x86_64::_rdtsc() };
    DE_RUNNING.store(true, Ordering::SeqCst);
    while !sh.quit {
        if STOP_REQUESTED.load(Ordering::SeqCst) {
            sh.quit = true;
            break;
        }
        if let Some(new) = settings::PENDING_A11Y.lock().take() {
            sh.a11y.set(new);
            let (w, h) = (sh.r.w, sh.r.h);
            sh.scene.add_damage(Rect::new(0, 0, w, h));
        }
        sh.handle_keyboard(session, rsdp_addr, tsc_mhz, hw_profile);
        sh.handle_pointer();
        let fx = sh.pump_protocol();
        sh.apply_effects(fx);
        sh.run_clients(session, rsdp_addr, tsc_mhz, hw_profile);
        let fx = sh.pump_protocol();
        sh.apply_effects(fx);

        // Keep desktop icons & timezone cache synced only when VFS changes.
        let vfs_ep = crate::vfs::mod_epoch();
        if vfs_ep != sh.desktop_epoch {
            sh.sync_desktop_items();
        }
        if vfs_ep != sh.cached_tz_epoch {
            sh.cached_tz_epoch = vfs_ep;
            let new_tz = crate::installer::active_tz_hours();
            if new_tz.0 != sh.cached_tz.0 {
                sh.cached_tz = new_tz;
                sh.last_clock = 255;
            }
        }
        // Clock: poll CMOS RTC at ~2 Hz and repaint only the tray when the minute changes.
        let cur_tick = KERNEL_TICKS.load(Ordering::Relaxed);
        if cur_tick >= sh.last_rtc_poll_tick.saturating_add(50) || sh.last_clock == 255 {
            sh.last_rtc_poll_tick = cur_tick;
            sh.cached_rtc = crate::acpi::read_cmos_rtc();
            let loc = crate::acpi::apply_tz_offset(sh.cached_rtc, sh.cached_tz.0);
            if loc.minute != sh.last_clock {
                sh.last_clock = loc.minute;
                let (sw, shh) = (sh.r.w, sh.r.h);
                sh.scene.add_damage(Rect::new(sw - 320, shh - DOCK_H, 320, DOCK_H));
            }
        }
        sh.update_cursor();
        sh.present();

        // Frame callbacks: tell clients their previous frame was shown.
        for (_, srv) in sh.servers.iter_mut() {
            let cbs: Vec<(u32, Vec<u32>)> = srv
                .objects
                .iter_mut()
                .filter_map(|(id, o)| if let Object::Surface(s) = o { if s.frame_callbacks.is_empty() { None } else { Some((*id, core::mem::take(&mut s.frame_callbacks))) } } else { None })
                .collect();
            for (_, list) in cbs {
                for cb in list {
                    srv.send(Message::new(cb, evt::CALLBACK_DONE).u32(KERNEL_TICKS.load(Ordering::Relaxed) as u32));
                }
            }
        }
        // Frame pacing against the TSC; only hlt when remaining budget exceeds one 10ms PIT tick (+2ms margin),
        // otherwise a 10ms hlt() caps 120/144/165/240 Hz displays to ~100 Hz.
        let tsc_hz = tsc_mhz as u64 * 1_000_000;
        let now = unsafe { core::arch::x86_64::_rdtsc() };
        let work_us = now.saturating_sub(frame_start_tsc) / (tsc_mhz.max(1) as u64);
        MEASURED_FRAME_US.store(work_us.min(999_999) as u32, Ordering::Relaxed);
        let fps_before = sh.fps.fps();
        let fps_now = sh.fps.tick(now, tsc_hz);
        MEASURED_FPS.store(fps_now, Ordering::Relaxed);
        if sh.display.show_fps && fps_now != fps_before {
            crate::serial::_print(format_args!("[waylegacy] {} fps (cap {})\n", fps_now, legacy_lib_display::refresh_label(sh.display.refresh_hz)));
        }
        let budget = legacy_lib_display::frame_budget_ticks(sh.display.refresh_hz, tsc_mhz);
        if frame_deadline == 0 {
            frame_deadline = now;
        }
        frame_deadline += budget;
        if frame_deadline < now {
            frame_deadline = now;
        }
        let unlimited = sh.display.refresh_hz == legacy_lib_display::REFRESH_UNLIMITED;
        let frame_ms = if unlimited { 0 } else { (1000 / sh.display.refresh_hz.max(1)) as u64 };
        let max_ticks = frame_ms / 10 + 2;
        let wait_start = KERNEL_TICKS.load(Ordering::Relaxed);
        let hlt_threshold = tsc_mhz as u64 * 12_000; // PIT ticks at 10 ms; only hlt when > 12 ms remains
        loop {
            if unlimited {
                break;
            }
            let t = unsafe { core::arch::x86_64::_rdtsc() };
            if t >= frame_deadline || KERNEL_TICKS.load(Ordering::Relaxed) >= wait_start + max_ticks {
                break;
            }
            if frame_deadline - t > hlt_threshold {
                x86_64::instructions::hlt();
            } else {
                core::hint::spin_loop();
            }
        }
        frame_start_tsc = unsafe { core::arch::x86_64::_rdtsc() };
        if frame_start_tsc + budget * 4 < frame_deadline {
            frame_deadline = 0;
        }
    }

    // Flush any modified files to persistent disk before stopping or resetting.
    let _ = crate::persist::sync_vfs();
    // Leave the hardware quiet whatever happens next: stop audio streams before any reset or power-off.
    crate::audio::stop_tone();
    crate::audio::stop_capture();
    arch::set_raw_key_mode(false);
    crate::fb_console::restore_console_view();
    STOP_REQUESTED.store(false, Ordering::SeqCst);
    DE_RUNNING.store(false, Ordering::SeqCst);
    match sh.power {
        Some(PowerAction::Restart) => {
            crate::kprintln!("[power] Restarting...");
            arch::reboot_8042();
        }
        Some(PowerAction::Shutdown) => {
            crate::kprintln!("[power] Shutting down...");
            crate::acpi::system_poweroff();
        }
        None => crate::kprintln!("[waylegacy] compositor stopped; back to console."),
    }
}
