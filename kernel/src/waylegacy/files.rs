//! Files: a Dolphin-style file manager.
//!
//! Layout: toolbar (back, forward, up, refresh, new folder, view), a clickable breadcrumb bar, a
//! places sidebar, the file view (details table or icons) and a status bar. All path, sort, history
//! and clipboard rules live in `legacy-lib-fm` and are unit tested there; this file only draws and
//! applies operations to the VFS.

use super::apps::App;
use super::client::*;
use super::ui::{in_rect, theme::*};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use legacy_lib_fm::{self as fm, ClipMode, Clipboard, Entry, History, Kind, Sort, SortKey};

const TOOLBAR_H: i32 = 40;
const CRUMB_H: i32 = 30;
const STATUS_H: i32 = 26;
const SIDEBAR_W: i32 = 150;
const HEADER_H: i32 = 24;
const ROW_H: i32 = 24;
const ICON_CELL: (i32, i32) = (92, 84);

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Details,
    Icons,
}

enum Prompt {
    None,
    NewFile(String),
    NewFolder(String),
    Rename(String, String),
    ConfirmDelete,
}

#[derive(Clone, Copy)]
struct FileMenu {
    x: i32,
    y: i32,
    on_item: bool,
}

const FILE_ITEM_MENU: &[&str] = &[
    "Open / Edit",
    "New File",
    "New Folder",
    "Rename (F2)",
    "Copy (Ctrl+C)",
    "Cut (Ctrl+X)",
    "Delete (Del)",
    "Properties",
];

const FILE_BG_MENU: &[&str] = &[
    "New File",
    "New Folder",
    "Paste (Ctrl+V)",
    "Refresh (F5)",
    "Toggle Hidden",
];

pub struct Files {
    cwd: String,
    entries: Vec<Entry>,
    selected: Vec<usize>,
    selected_paths_cache: Vec<String>,
    anchor: usize,
    scroll: i32,
    sort: Sort,
    view: View,
    history: History,
    clip: Clipboard,
    filter: String,
    filter_focus: bool,
    show_hidden: bool,
    prompt: Prompt,
    menu: Option<FileMenu>,
    status: String,
    mouse: (i32, i32),
    last_click: (usize, u64),
    ticks: u64,
    ctrl: bool,
    shift: bool,
    home_dir: String,
    devices: Vec<(String, String)>,
    props: Option<Vec<String>>,
    pub open_in_editor: Option<String>,
    pub run_ex: Option<String>,
    dirty: bool,
    vfs_used_bytes: usize,
    last_vfs_epoch: u64,
    entry_modes: Vec<u16>,
    last_hover_key: (u8, usize),
}

const PLACES_H: i32 = 24;

fn default_home_dir() -> String {
    let sess = legacy_lib_auth::SessionContext::bootstrap_shell();
    crate::vfs::active_home_for_session(&sess)
}

fn infer_home_from_start(start_dir: Option<&str>) -> String {
    if let Some(p) = start_dir {
        if let Some(rest) = p.strip_prefix("/home/") {
            let user = rest.split('/').next().unwrap_or("");
            if !user.is_empty() {
                return format!("/home/{}", user);
            }
        }
    }
    default_home_dir()
}

fn probe_storage_devices() -> Vec<(String, String)> {
    let mut out = Vec::new();
    out.push((String::from("Root LegacyFS"), String::from(crate::persist::mounted_root_device())));
    if let Some(i) = crate::nvme::info() {
        out.push((i.model, fm::human_size(i.bytes)));
    }
    let devs = unsafe { crate::hal::scan_pci() };
    for d in &devs {
        if legacy_drv_ahci::drv_ahci_match(d.class_code, d.subclass, d.prog_if) && d.bar5_phys != 0 {
            unsafe { crate::hal::pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
            if let Some(mmio) = unsafe { crate::mem::map_mmio_pages(d.bar5_phys, 2) } {
                let info = unsafe { legacy_drv_ahci::probe_ahci_abar(mmio) };
                for p in unsafe { legacy_drv_ahci::probe_ahci_ports(mmio, info.ports_implemented_mask) } {
                    let label = match p.kind {
                        legacy_drv_ahci::AhciDeviceKind::SataDisk => format!("SATA Disk p{}", p.port),
                        legacy_drv_ahci::AhciDeviceKind::SatapiOptical => format!("SATAPI Optical p{}", p.port),
                        _ => continue,
                    };
                    out.push((label, format!("{}.{} Gbps", p.speed_gbps_x10 / 10, p.speed_gbps_x10 % 10)));
                }
            }
        }
    }
    out
}

impl Files {
    pub fn new() -> Self {
        Self::new_at(None)
    }

    pub fn new_at(start_dir: Option<&str>) -> Self {
        let home_dir = infer_home_from_start(start_dir);
        let start = start_dir.map(fm::normalize).unwrap_or_else(|| home_dir.clone());
        let mut f = Self {
            cwd: start,
            entries: Vec::new(),
            selected: Vec::new(),
            selected_paths_cache: Vec::new(),
            anchor: 0,
            scroll: 0,
            sort: Sort::default(),
            view: View::Details,
            history: History::new(),
            clip: Clipboard::default(),
            filter: String::new(),
            filter_focus: false,
            show_hidden: false,
            prompt: Prompt::None,
            menu: None,
            status: String::new(),
            mouse: (0, 0),
            last_click: (usize::MAX, 0),
            ticks: 0,
            ctrl: false,
            shift: false,
            home_dir,
            devices: probe_storage_devices(),
            props: None,
            open_in_editor: None,
            run_ex: None,
            dirty: true,
            vfs_used_bytes: 0,
            last_vfs_epoch: 0,
            entry_modes: Vec::new(),
            last_hover_key: (0, 0),
        };
        f.refresh();
        f
    }

    fn places(&self) -> Vec<(&'static str, String)> {
        alloc::vec![
            ("Home", self.home_dir.clone()),
            ("Desktop", format!("{}/Desktop", self.home_dir)),
            ("Documents", format!("{}/Documents", self.home_dir)),
            ("Downloads", format!("{}/Downloads", self.home_dir)),
            ("Music", format!("{}/Music", self.home_dir)),
            ("Pictures", format!("{}/Pictures", self.home_dir)),
            ("Videos", format!("{}/Videos", self.home_dir)),
            ("Root", String::from("/")),
            ("Programs", String::from("/bin")),
            ("System", String::from("/etc")),
            ("Packages", String::from("/pkg")),
        ]
    }

    fn hover_key(&self, mx: i32, my: i32, w: i32, h: i32) -> (u8, usize) {
        if my < TOOLBAR_H {
            for n in 0..8i32 {
                if in_rect((mx, my), 8 + n * 34, 6, 30, 28) {
                    return (1, n as usize);
                }
            }
            return (0, 0);
        }
        if my < TOOLBAR_H + CRUMB_H {
            let mut x = 10;
            let crumbs = fm::breadcrumbs(&self.cwd);
            for (i, (label, _)) in crumbs.iter().enumerate() {
                let wpx = label.chars().count() as i32 * 8 + 16;
                if in_rect((mx, my), x, TOOLBAR_H + 3, wpx, CRUMB_H - 6) {
                    return (2, i);
                }
                x += wpx + 8;
            }
            return (0, 0);
        }
        if mx < SIDEBAR_W {
            let mut y = TOOLBAR_H + CRUMB_H + 26;
            let n_places = self.places().len();
            for i in 0..n_places {
                if in_rect((mx, my), 6, y, SIDEBAR_W - 12, PLACES_H - 2) {
                    return (3, i);
                }
                y += PLACES_H;
            }
            return (0, 0);
        }
        if let Some(i) = self.entry_at(mx, my, w, h) {
            return (4, i);
        }
        (0, 0)
    }

    fn refresh(&mut self) {
        let (index, used) = {
            let v = crate::vfs::VFS.lock();
            (v.list_entries(), v.total_bytes())
        };
        self.vfs_used_bytes = used;
        self.last_vfs_epoch = crate::vfs::mod_epoch();
        let mut list = fm::list_dir(&index, &self.cwd);
        if !self.show_hidden {
            list.retain(|e| !e.name.starts_with('.'));
        }
        if !self.filter.is_empty() {
            let f = self.filter.clone();
            list.retain(|e| fm::matches_filter(&e.name, &f));
        }
        fm::sort_entries(&mut list, self.sort);
        self.entry_modes = list
            .iter()
            .map(|e| crate::vfs::FileMeta::default_for(&e.path, e.is_dir).mode)
            .collect();
        self.entries = list;
        // Selection is stored as indices for drawing, but its identity is the path: after the list
        // is rebuilt (new folder, sort change) re-find the same entries instead of keeping stale numbers.
        let keep = core::mem::take(&mut self.selected_paths_cache);
        self.selected = self.entries.iter().enumerate().filter(|(_, e)| keep.contains(&e.path)).map(|(i, _)| i).collect();
        self.dirty = true;
    }

    fn go(&mut self, path: &str, record: bool) {
        let target = fm::normalize(path);
        if record && target != self.cwd {
            self.history.visit(&self.cwd.clone());
        }
        self.cwd = target;
        self.set_selection(Vec::new());
        self.scroll = 0;
        self.filter.clear();
        self.props = None;
        self.refresh();
    }

    fn set_selection(&mut self, sel: Vec<usize>) {
        self.selected = sel;
        self.selected_paths_cache = self.selected.iter().filter_map(|&i| self.entries.get(i)).map(|e| e.path.clone()).collect();
        #[cfg(feature = "de-trace")]
        crate::serial::_print(format_args!("[files] selection {:?} of {} entries\n", self.selected_paths_cache, self.entries.len()));
    }

    fn selected_paths(&self) -> Vec<String> {
        self.selected.iter().filter_map(|&i| self.entries.get(i)).map(|e| e.path.clone()).collect()
    }

    fn open_entry(&mut self, i: usize) {
        let Some(e) = self.entries.get(i).cloned() else { return };
        if e.is_dir {
            self.go(&e.path, true);
        } else if e.kind == Kind::Executable {
            self.run_ex = Some(e.path);
        } else {
            self.open_in_editor = Some(e.path);
        }
    }

    // --------------------------------------------------------------------------- operations

    fn exists(path: &str) -> bool {
        let v = crate::vfs::VFS.lock();
        v.exists(path) || v.list().iter().any(|(p, _)| p.starts_with(&format!("{}/", path)))
    }

    fn make_file(&mut self, name: &str) {
        if let Err(e) = fm::validate_name(name) {
            self.status = e.to_string();
            return;
        }
        let path = fm::join(&self.cwd, name);
        if Self::exists(&path) {
            self.status = format!("\"{}\" already exists.", name);
            return;
        }
        let seed: Vec<u8> = if name.ends_with(".c") || name.ends_with(".cpp") || name.ends_with(".rs") || name.ends_with(".py") || name.ends_with(".asm") || name.ends_with(".leg") {
            legacy_lib_cc::Language::from_path(name).template().as_bytes().to_vec()
        } else {
            Vec::new()
        };
        crate::vfs::VFS.lock().write(&path, seed);
        let _ = crate::persist::sync_vfs();
        self.status = format!("Created file \"{}\".", name);
        self.refresh();
    }

    fn make_folder(&mut self, name: &str) {
        if let Err(e) = fm::validate_name(name) {
            self.status = e.to_string();
            return;
        }
        let path = fm::join(&self.cwd, name);
        if Self::exists(&path) {
            self.status = format!("\"{}\" already exists.", name);
            return;
        }
        crate::vfs::VFS.lock().mkdir(&path);
        let _ = crate::persist::sync_vfs();
        self.status = format!("Created folder \"{}\".", name);
        self.refresh();
    }

    fn rename_to(&mut self, old: &str, new_name: &str) {
        if fm::is_protected(old) {
            self.status = format!("\"{}\" is a system folder and cannot be renamed.", fm::file_name(old));
            return;
        }
        if let Err(e) = fm::validate_name(new_name) {
            self.status = e.to_string();
            return;
        }
        let dst = fm::join(&fm::parent(old), new_name);
        if dst == old {
            return;
        }
        if Self::exists(&dst) {
            self.status = format!("\"{}\" already exists.", new_name);
            return;
        }
        let ok = crate::vfs::VFS.lock().rename(old, &dst);
        if ok {
            let _ = crate::persist::sync_vfs();
        }
        self.status = if ok { format!("Renamed to \"{}\".", new_name) } else { String::from("Could not rename (is it a folder with files?).") };
        self.refresh();
    }

    fn delete_selected(&mut self) {
        let paths = self.selected_paths();
        if let Some(p) = paths.iter().find(|p| fm::is_protected(p)) {
            self.status = format!("\"{}\" is a system folder and cannot be deleted.", fm::file_name(p));
            return;
        }
        let mut removed = 0;
        for p in &paths {
            let mut v = crate::vfs::VFS.lock();
            // Remove the entry and anything below it.
            let below: Vec<String> = v.list().into_iter().map(|(q, _)| q).filter(|q| q.starts_with(&format!("{}/", p))).collect();
            for q in below {
                v.remove(&q);
            }
            if v.remove(p) || !Self::path_has_children(&v, p) {
                removed += 1;
            }
        }
        if removed > 0 {
            let _ = crate::persist::sync_vfs();
        }
        self.set_selection(Vec::new());
        self.status = format!("Deleted {} item{}.", removed, if removed == 1 { "" } else { "s" });
        self.refresh();
    }

    fn path_has_children(v: &crate::vfs::KernelVfs, p: &str) -> bool {
        v.list().iter().any(|(q, _)| q.starts_with(&format!("{}/", p)))
    }

    fn paste(&mut self) {
        let dest = self.cwd.clone();
        let plan = match self.clip.plan_paste(&dest, |p| Self::exists(p)) {
            Ok(p) => p,
            Err(e) => {
                self.status = e.to_string();
                return;
            }
        };
        let mut done = 0;
        for op in &plan {
            let mut v = crate::vfs::VFS.lock();
            let sources: Vec<(String, usize)> = v.list().into_iter().filter(|(p, _)| *p == op.from || p.starts_with(&format!("{}/", op.from))).collect();
            if sources.is_empty() {
                v.mkdir(&op.to);
            }
            for (p, _) in &sources {
                let target = format!("{}{}", op.to, &p[op.from.len()..]);
                if let Some(data) = v.read(p) {
                    v.write(&target, data);
                } else {
                    v.mkdir(&target);
                }
            }
            if op.is_move {
                for (p, _) in sources.iter().rev() {
                    v.remove(p);
                }
            }
            done += 1;
        }
        if done > 0 {
            let _ = crate::persist::sync_vfs();
        }
        if self.clip.mode == Some(ClipMode::Cut) {
            self.clip = Clipboard::default();
        }
        self.status = format!("Pasted {} item{}.", done, if done == 1 { "" } else { "s" });
        self.refresh();
    }

    fn show_properties(&mut self) {
        let Some(&i) = self.selected.first() else { return };
        let Some(e) = self.entries.get(i).cloned() else { return };
        let meta = crate::vfs::VFS.lock().meta_of(&e.path);
        let mut lines = Vec::new();
        lines.push(format!("Name: {}", e.name));
        lines.push(format!("Location: {}", fm::parent(&e.path)));
        lines.push(format!("Type: {}", e.kind.label()));
        lines.push(format!("Size: {}", if e.is_dir { String::from("folder") } else { format!("{} ({} bytes)", fm::human_size(e.size), e.size) }));
        lines.push(format!("Permissions: {} ({:o})", fm::mode_string(meta.mode, e.is_dir), meta.mode));
        lines.push(format!("Owner: {}:{}", meta.owner, meta.group));
        self.props = Some(lines);
    }

    fn sort_by(&mut self, key: SortKey) {
        if self.sort.key == key {
            self.sort.descending = !self.sort.descending;
        } else {
            self.sort = Sort { key, descending: false, folders_first: true };
        }
        self.refresh();
    }

    fn content_rect(&self, w: i32, h: i32) -> (i32, i32, i32, i32) {
        let x = SIDEBAR_W;
        let y = TOOLBAR_H + CRUMB_H;
        (x, y, w - x, h - y - STATUS_H)
    }

    fn entry_at(&self, mx: i32, my: i32, w: i32, h: i32) -> Option<usize> {
        let (cx, cy, cw, ch) = self.content_rect(w, h);
        if !in_rect((mx, my), cx, cy, cw, ch) {
            return None;
        }
        match self.view {
            View::Details => {
                let top = cy + HEADER_H;
                if my < top {
                    return None;
                }
                let i = ((my - top + self.scroll) / ROW_H) as usize;
                (i < self.entries.len()).then_some(i)
            }
            View::Icons => {
                let cols = (cw / ICON_CELL.0).max(1);
                let col = (mx - cx) / ICON_CELL.0;
                let row = (my - cy + self.scroll) / ICON_CELL.1;
                if col >= cols {
                    return None;
                }
                let i = (row * cols + col) as usize;
                (i < self.entries.len()).then_some(i)
            }
        }
    }

    fn click_entry(&mut self, i: usize) {
        if self.shift && !self.selected.is_empty() {
            let (a, b) = (self.anchor.min(i), self.anchor.max(i));
            self.set_selection((a..=b).collect());
        } else if self.ctrl {
            let mut sel = self.selected.clone();
            if let Some(p) = sel.iter().position(|&s| s == i) {
                sel.remove(p);
            } else {
                sel.push(i);
            }
            self.set_selection(sel);
            self.anchor = i;
        } else {
            self.set_selection(alloc::vec![i]);
            self.anchor = i;
        }
        // Double click opens.
        let now = self.ticks;
        if self.last_click.0 == i && now.saturating_sub(self.last_click.1) < 40 && !self.ctrl && !self.shift {
            self.open_entry(i);
            self.last_click = (usize::MAX, 0);
        } else {
            self.last_click = (i, now);
        }
        self.props = None;
    }

    fn menu_rect(&self, w: i32, h: i32) -> Option<(i32, i32, i32, i32)> {
        let m = self.menu?;
        let count = if m.on_item { FILE_ITEM_MENU.len() } else { FILE_BG_MENU.len() };
        let mw = 172;
        let mh = count as i32 * 24 + 8;
        let mx = m.x.clamp(4, (w - mw - 4).max(4));
        let my = m.y.clamp(TOOLBAR_H + 2, (h - STATUS_H - mh - 4).max(TOOLBAR_H + 2));
        Some((mx, my, mw, mh))
    }

    fn trigger_menu_row(&mut self, on_item: bool, row: usize) {
        if on_item {
            match row {
                0 => {
                    if let Some(&i) = self.selected.first() {
                        self.open_entry(i);
                    }
                }
                1 => self.prompt = Prompt::NewFile(String::new()),
                2 => self.prompt = Prompt::NewFolder(String::new()),
                3 => {
                    if let Some(&i) = self.selected.first() {
                        if let Some(e) = self.entries.get(i) {
                            if fm::is_protected(&e.path) {
                                self.status = format!("\"{}\" is a system folder and cannot be renamed.", e.name);
                            } else {
                                self.prompt = Prompt::Rename(e.path.clone(), e.name.clone());
                            }
                        }
                    }
                }
                4 => {
                    if !self.selected.is_empty() {
                        self.clip.set(ClipMode::Copy, self.selected_paths());
                        self.status = format!("Copied {} item(s).", self.selected.len());
                    }
                }
                5 => {
                    if !self.selected.is_empty() {
                        if self.selected_paths().iter().any(|p| fm::is_protected(p)) {
                            self.status = String::from("System folders cannot be moved.");
                        } else {
                            self.clip.set(ClipMode::Cut, self.selected_paths());
                            self.status = format!("Cut {} item(s).", self.selected.len());
                        }
                    }
                }
                6 => {
                    if !self.selected.is_empty() {
                        self.prompt = Prompt::ConfirmDelete;
                    }
                }
                7 => self.show_properties(),
                _ => {}
            }
        } else {
            match row {
                0 => self.prompt = Prompt::NewFile(String::new()),
                1 => self.prompt = Prompt::NewFolder(String::new()),
                2 => self.paste(),
                3 => self.refresh(),
                4 => {
                    self.show_hidden = !self.show_hidden;
                    self.refresh();
                }
                _ => {}
            }
        }
    }

    fn handle_click(&mut self, w: i32, h: i32) -> bool {
        let (mx, my) = self.mouse;
        // Prompts own the mouse.
        if !matches!(self.prompt, Prompt::None) {
            let (px, py, pw, ph) = prompt_rect(w, h);
            if matches!(self.prompt, Prompt::ConfirmDelete) {
                if in_rect((mx, my), px + pw - 170, py + ph - 40, 70, 28) {
                    self.delete_selected();
                    self.prompt = Prompt::None;
                } else if in_rect((mx, my), px + pw - 90, py + ph - 40, 70, 28) {
                    self.prompt = Prompt::None;
                }
            }
            return true;
        }
        if let Some((rx, ry, rw, rh)) = self.menu_rect(w, h) {
            let on_item = self.menu.map(|m| m.on_item).unwrap_or(false);
            self.menu = None;
            if in_rect((mx, my), rx, ry, rw, rh) {
                let row = ((my - ry - 4) / 24) as usize;
                self.trigger_menu_row(on_item, row);
                return true;
            }
        }
        self.filter_focus = false;
        // Toolbar buttons
        if my < TOOLBAR_H {
            let btn = |n: i32| in_rect((mx, my), 8 + n * 34, 6, 30, 28);
            if btn(0) {
                if let Some(p) = self.history.go_back(&self.cwd.clone()) {
                    self.go(&p, false);
                }
            } else if btn(1) {
                if let Some(p) = self.history.go_forward(&self.cwd.clone()) {
                    self.go(&p, false);
                }
            } else if btn(2) {
                let p = fm::parent(&self.cwd);
                self.go(&p, true);
            } else if btn(3) {
                self.refresh();
            } else if btn(4) {
                self.prompt = Prompt::NewFile(String::new());
            } else if btn(5) {
                self.prompt = Prompt::NewFolder(String::new());
            } else if btn(6) {
                self.view = if self.view == View::Details { View::Icons } else { View::Details };
                self.scroll = 0;
            } else if btn(7) {
                self.show_hidden = !self.show_hidden;
                self.refresh();
            } else if in_rect((mx, my), w - 190, 8, 180, 24) {
                self.filter_focus = true;
            }
            return true;
        }
        // Breadcrumbs
        if my < TOOLBAR_H + CRUMB_H {
            let mut x = 10;
            for (label, path) in fm::breadcrumbs(&self.cwd) {
                let wpx = label.chars().count() as i32 * 8 + 16;
                if in_rect((mx, my), x, TOOLBAR_H + 3, wpx, CRUMB_H - 6) {
                    self.go(&path, true);
                    return true;
                }
                x += wpx + 8;
            }
            return true;
        }
        // Places sidebar
        if mx < SIDEBAR_W {
            let mut y = TOOLBAR_H + CRUMB_H + 26;
            for (_, path) in self.places() {
                if in_rect((mx, my), 6, y, SIDEBAR_W - 12, PLACES_H - 2) {
                    self.go(&path, true);
                    return true;
                }
                y += PLACES_H;
            }
            return true;
        }
        // Column headers
        if self.view == View::Details {
            let (cx, cy, cw, _) = self.content_rect(w, h);
            if in_rect((mx, my), cx, cy, cw, HEADER_H) {
                let rel = mx - cx;
                if rel < cw - 330 {
                    self.sort_by(SortKey::Name);
                } else if rel < cw - 230 {
                    self.sort_by(SortKey::Size);
                } else if rel < cw - 110 {
                    self.sort_by(SortKey::Kind);
                }
                return true;
            }
        }
        match self.entry_at(mx, my, w, h) {
            Some(i) => self.click_entry(i),
            None => {
                self.set_selection(Vec::new());
                self.props = None;
            }
        }
        true
    }
}

fn prompt_rect(w: i32, h: i32) -> (i32, i32, i32, i32) {
    let (pw, ph) = (340, 130);
    ((w - pw) / 2, (h - ph) / 2, pw, ph)
}

impl App for Files {
    fn id(&self) -> &'static str {
        "files"
    }
    fn title(&self) -> String {
        format!("Files - {}", if self.cwd == "/" { "/" } else { fm::file_name(&self.cwd) })
    }
    fn size(&self) -> (i32, i32) {
        (760, 500)
    }

    fn tick(&mut self, t: u64) -> bool {
        self.ticks = t;
        if crate::vfs::mod_epoch() != self.last_vfs_epoch && matches!(self.prompt, Prompt::None) {
            self.refresh();
        }
        core::mem::take(&mut self.dirty)
    }

    fn event(&mut self, ev: InputEvent, w: i32, h: i32) -> bool {
        match ev {
            InputEvent::PointerMotion { x, y } => {
                self.mouse = (x, y);
                let hk = self.hover_key(x, y, w, h);
                if hk != self.last_hover_key || !matches!(self.prompt, Prompt::None) || self.menu.is_some() {
                    self.last_hover_key = hk;
                    self.dirty = true;
                    true
                } else {
                    false
                }
            }
            InputEvent::PointerEnter { x, y } => {
                self.mouse = (x, y);
                self.last_hover_key = self.hover_key(x, y, w, h);
                self.dirty = true;
                true
            }
            InputEvent::PointerButton { button: 0x110, pressed: true } => {
                let r = self.handle_click(w, h);
                self.dirty = true;
                r
            }
            InputEvent::PointerButton { button: 0x111, pressed: true } => {
                if let Some(i) = self.entry_at(self.mouse.0, self.mouse.1, w, h) {
                    if !self.selected.contains(&i) {
                        self.set_selection(alloc::vec![i]);
                    }
                    self.menu = Some(FileMenu { x: self.mouse.0, y: self.mouse.1, on_item: true });
                } else {
                    self.props = None;
                    self.menu = Some(FileMenu { x: self.mouse.0, y: self.mouse.1, on_item: false });
                }
                self.dirty = true;
                true
            }
            InputEvent::PointerAxis { axis: 0, delta } => {
                let step = if self.view == View::Icons { ICON_CELL.1 / 2 } else { ROW_H * 2 };
                self.scroll = (self.scroll + delta * step).max(0);
                self.dirty = true;
                true
            }
            InputEvent::Key { code, pressed, ascii, ctrl, shift, .. } => {
                // Remember modifiers for click handling (delivered with every key event).
                if code == 0x1D || code == 0x2A || code == 0x36 {
                    return false;
                }
                self.ctrl = ctrl;
                self.shift = shift;
                if !pressed {
                    return false;
                }
                self.dirty = true;
                // Text prompts
                let mut finished: Option<Prompt> = None;
                match &mut self.prompt {
                    Prompt::NewFile(s) | Prompt::NewFolder(s) | Prompt::Rename(_, s) => {
                        match code {
                            0x01 => finished = Some(Prompt::None),
                            0x1C => {
                                let name = s.clone();
                                match core::mem::replace(&mut self.prompt, Prompt::None) {
                                    Prompt::NewFile(_) => self.make_file(&name),
                                    Prompt::NewFolder(_) => self.make_folder(&name),
                                    Prompt::Rename(old, _) => self.rename_to(&old, &name),
                                    _ => {}
                                }
                                return true;
                            }
                            0x0E => {
                                s.pop();
                            }
                            _ if (32..127).contains(&ascii) && s.len() < 100 => s.push(ascii as char),
                            _ => {}
                        }
                        if let Some(p) = finished {
                            self.prompt = p;
                        }
                        return true;
                    }
                    Prompt::ConfirmDelete => {
                        if code == 0x1C {
                            self.delete_selected();
                            self.prompt = Prompt::None;
                        } else if code == 0x01 {
                            self.prompt = Prompt::None;
                        }
                        return true;
                    }
                    Prompt::None => {}
                }
                // Filter box
                if self.filter_focus {
                    match code {
                        0x01 | 0x1C => self.filter_focus = false,
                        0x0E => {
                            self.filter.pop();
                            self.refresh();
                        }
                        _ if (32..127).contains(&ascii) && self.filter.len() < 40 => {
                            self.filter.push(ascii as char);
                            self.refresh();
                        }
                        _ => {}
                    }
                    return true;
                }
                // File shortcuts
                let n = self.entries.len();
                match (code, ctrl) {
                    (0x48, _) => {
                        let cur = self.selected.last().copied().unwrap_or(0);
                        let next = cur.saturating_sub(if self.view == View::Icons { 6 } else { 1 });
                        if n > 0 {
                            self.set_selection(alloc::vec![next]);
                            self.anchor = next;
                        }
                    }
                    (0x50, _) => {
                        let cur = self.selected.last().copied().unwrap_or(0);
                        let step = if self.view == View::Icons { 6 } else { 1 };
                        if n > 0 {
                            let next = if self.selected.is_empty() { 0 } else { (cur + step).min(n - 1) };
                            self.set_selection(alloc::vec![next]);
                            self.anchor = next;
                        }
                    }
                    (0x1C, _) => {
                        if let Some(&i) = self.selected.first() {
                            self.open_entry(i);
                        }
                    }
                    (0x0E, _) => {
                        let p = fm::parent(&self.cwd);
                        self.go(&p, true);
                    }
                    (0x3C, _) => {
                        // F2 rename
                        if let Some(&i) = self.selected.first() {
                            if let Some(e) = self.entries.get(i) {
                                if fm::is_protected(&e.path) {
                                    self.status = format!("\"{}\" is a system folder and cannot be renamed.", e.name);
                                } else {
                                    self.prompt = Prompt::Rename(e.path.clone(), e.name.clone());
                                }
                            }
                        }
                    }
                    (0x53, _) if !self.selected.is_empty() => self.prompt = Prompt::ConfirmDelete,
                    (0x2E, true) if !self.selected.is_empty() => {
                        self.clip.set(ClipMode::Copy, self.selected_paths());
                        self.status = format!("Copied {} item(s).", self.selected.len());
                    }
                    (0x2D, true) if !self.selected.is_empty() && self.selected_paths().iter().any(|p| fm::is_protected(p)) => {
                        self.status = String::from("System folders cannot be moved.");
                    }
                    (0x2D, true) if !self.selected.is_empty() => {
                        self.clip.set(ClipMode::Cut, self.selected_paths());
                        self.status = format!("Cut {} item(s).", self.selected.len());
                    }
                    (0x2F, true) => self.paste(),
                    (0x1E, true) => self.set_selection((0..n).collect()),
                    (0x31, true) if self.shift => self.prompt = Prompt::NewFolder(String::new()),
                    (0x31, true) => self.prompt = Prompt::NewFile(String::new()),
                    (0x21, true) => self.filter_focus = true,
                    (0x3F, _) => self.refresh(),
                    _ => {}
                }
                true
            }
            _ => false,
        }
    }

    fn paint(&mut self, cv: &mut Canvas) {
        let (w, h) = (cv.w, cv.h);
        cv.clear(BG);

        // ---- toolbar
        cv.fill_rect(0, 0, w, TOOLBAR_H, PANEL);
        let icons: [(&str, bool); 8] = [
            ("<", self.history.can_back()),
            (">", self.history.can_forward()),
            ("^", self.cwd != "/"),
            ("R", true),
            ("+F", true),
            ("+D", true),
            (if self.view == View::Details { "=" } else { "#" }, true),
            (".", true),
        ];
        for (n, (g, enabled)) in icons.iter().enumerate() {
            let x = 8 + n as i32 * 34;
            let hover = in_rect(self.mouse, x, 6, 30, 28) && *enabled;
            let active = n == 7 && self.show_hidden;
            cv.fill_rounded(x, 6, 30, 28, 5, if active { 0x2B3A57 } else if hover { PANEL_HI } else { PANEL });
            let tx = x + (30 - g.len() as i32 * 8) / 2;
            cv.text(tx, 12, g, if *enabled { TEXT } else { 0x55555B });
        }
        // filter box
        let fx = w - 190;
        cv.fill_rounded(fx - 1, 7, 182, 26, 5, if self.filter_focus { ACCENT } else { BORDER });
        cv.fill_rounded(fx, 8, 180, 24, 5, 0x18181A);
        if self.filter.is_empty() && !self.filter_focus {
            cv.text(fx + 8, 12, "Filter...", 0x66666C);
        } else {
            let shown: &str = &self.filter;
            cv.text_clip(fx + 8, 12, shown, TEXT, 20);
            if self.filter_focus {
                let cx = fx + 8 + (self.filter.len().min(20) as i32) * 8;
                cv.fill_rect(cx, 11, 2, 16, ACCENT);
            }
        }
        cv.fill_rect(0, TOOLBAR_H - 1, w, 1, BORDER);

        // ---- breadcrumbs
        cv.fill_rect(0, TOOLBAR_H, w, CRUMB_H, BG);
        let mut x = 10;
        let crumbs = fm::breadcrumbs(&self.cwd);
        for (i, (label, _)) in crumbs.iter().enumerate() {
            let wpx = label.chars().count() as i32 * 8 + 16;
            let hover = in_rect(self.mouse, x, TOOLBAR_H + 3, wpx, CRUMB_H - 6);
            if hover {
                cv.fill_rounded(x, TOOLBAR_H + 3, wpx, CRUMB_H - 6, 4, PANEL_HI);
            }
            cv.text(x + 8, TOOLBAR_H + 7, label, if i + 1 == crumbs.len() { TEXT } else { DIM });
            x += wpx;
            if i + 1 < crumbs.len() {
                cv.text(x, TOOLBAR_H + 7, ">", 0x55555B);
                x += 8;
            }
        }
        cv.fill_rect(0, TOOLBAR_H + CRUMB_H - 1, w, 1, BORDER);

        // ---- places sidebar
        let (cx, cy, cw, ch) = self.content_rect(w, h);
        cv.fill_rect(0, TOOLBAR_H + CRUMB_H, SIDEBAR_W, h - TOOLBAR_H - CRUMB_H - STATUS_H, PANEL);
        cv.text(12, TOOLBAR_H + CRUMB_H + 6, "Places", DIM);
        let mut y = TOOLBAR_H + CRUMB_H + 26;
        for (name, path) in self.places() {
            let here = self.cwd == path;
            let hover = in_rect(self.mouse, 6, y, SIDEBAR_W - 12, PLACES_H - 2);
            if here {
                cv.fill_rounded(6, y, SIDEBAR_W - 12, PLACES_H - 2, 5, 0x2B3A57);
            } else if hover {
                cv.fill_rounded(6, y, SIDEBAR_W - 12, PLACES_H - 2, 5, PANEL_HI);
            }
            cv.fill_rounded(14, y + 6, 12, 10, 2, 0xE8A8D4);
            cv.text(32, y + 3, name, if here { TEXT } else { 0xBFBFC6 });
            y += PLACES_H;
        }
        y += 8;
        if y + 20 < h - STATUS_H {
            cv.text(12, y, "Devices", DIM);
            y += 18;
            for (name, detail) in &self.devices {
                if y + 28 >= h - STATUS_H {
                    break;
                }
                cv.fill_rounded(14, y + 4, 12, 9, 2, 0x5DD28A);
                cv.text_clip(32, y, name, TEXT, 14);
                cv.text_clip(32, y + 14, detail, DIM, 14);
                y += 30;
            }
        }
        cv.fill_rect(SIDEBAR_W - 1, TOOLBAR_H + CRUMB_H, 1, h - TOOLBAR_H - CRUMB_H - STATUS_H, BORDER);

        // ---- file view
        let n = self.entries.len() as i32;
        match self.view {
            View::Details => {
                let content_h = n * ROW_H;
                let view_h = ch - HEADER_H;
                self.scroll = self.scroll.clamp(0, (content_h - view_h).max(0));
                let size_x = cx + cw - 330;
                let kind_x = cx + cw - 230;
                let perm_x = cx + cw - 110;
                // header
                cv.fill_rect(cx, cy, cw, HEADER_H, PANEL);
                for (label, lx, key) in [("Name", cx + 34, SortKey::Name), ("Size", size_x + 10, SortKey::Size), ("Type", kind_x + 10, SortKey::Kind)] {
                    let arrow = if self.sort.key == key { if self.sort.descending { " v" } else { " ^" } } else { "" };
                    cv.text(lx, cy + 4, &format!("{}{}", label, arrow), if self.sort.key == key { TEXT } else { DIM });
                }
                cv.text(perm_x + 10, cy + 4, "Mode", DIM);
                cv.fill_rect(cx, cy + HEADER_H - 1, cw, 1, BORDER);
                // rows
                let first = (self.scroll / ROW_H).max(0);
                for i in first..n {
                    let ry = cy + HEADER_H + i * ROW_H - self.scroll;
                    if ry >= cy + ch {
                        break;
                    }
                    let e = &self.entries[i as usize];
                    let sel = self.selected.contains(&(i as usize));
                    let hover = in_rect(self.mouse, cx, ry, cw, ROW_H) && ry >= cy + HEADER_H;
                    if sel {
                        cv.fill_rect(cx, ry, cw, ROW_H, 0x2B3A57);
                    } else if hover {
                        cv.fill_rect(cx, ry, cw, ROW_H, 0x232327);
                    } else if i % 2 == 1 {
                        cv.fill_rect(cx, ry, cw, ROW_H, 0x1B1B1E);
                    }
                    draw_kind_icon(cv, cx + 10, ry + 5, e.kind);
                    cv.text_clip(cx + 34, ry + 4, &e.name, TEXT, ((size_x - cx - 40) / 8).max(1) as usize);
                    if !e.is_dir {
                        cv.text(size_x + 10, ry + 4, &fm::human_size(e.size), DIM);
                    }
                    cv.text(kind_x + 10, ry + 4, e.kind.label(), DIM);
                    let mode = self.entry_modes.get(i as usize).copied().unwrap_or(0o644);
                    cv.text(perm_x + 10, ry + 4, &fm::mode_string(mode, e.is_dir), 0x77777D);
                }
                if content_h > view_h {
                    let thumb = (view_h * view_h / content_h).max(24);
                    let ty = cy + HEADER_H + (view_h - thumb) * self.scroll / (content_h - view_h).max(1);
                    cv.fill_rounded(cx + cw - 7, ty, 4, thumb, 2, 0x55555B);
                }
            }
            View::Icons => {
                let cols = (cw / ICON_CELL.0).max(1);
                let rows = (n + cols - 1) / cols;
                self.scroll = self.scroll.clamp(0, (rows * ICON_CELL.1 - ch).max(0));
                for (i, e) in self.entries.iter().enumerate() {
                    let (col, row) = (i as i32 % cols, i as i32 / cols);
                    let (ix, iy) = (cx + col * ICON_CELL.0, cy + row * ICON_CELL.1 - self.scroll);
                    if iy + ICON_CELL.1 < cy || iy >= cy + ch {
                        continue;
                    }
                    let sel = self.selected.contains(&i);
                    if sel {
                        cv.fill_rounded(ix + 4, iy + 4, ICON_CELL.0 - 8, ICON_CELL.1 - 8, 6, 0x2B3A57);
                    } else if in_rect(self.mouse, ix, iy, ICON_CELL.0, ICON_CELL.1) {
                        cv.fill_rounded(ix + 4, iy + 4, ICON_CELL.0 - 8, ICON_CELL.1 - 8, 6, 0x232327);
                    }
                    draw_big_icon(cv, ix + ICON_CELL.0 / 2 - 16, iy + 10, e.kind);
                    let label_w = ((ICON_CELL.0 - 8) / 8) as usize;
                    let shown: String = if e.name.len() > label_w { format!("{}..", &e.name[..label_w - 2]) } else { e.name.clone() };
                    cv.text(ix + (ICON_CELL.0 - shown.len() as i32 * 8) / 2, iy + 52, &shown, TEXT);
                }
            }
        }
        if self.entries.is_empty() {
            cv.text(cx + cw / 2 - 48, cy + ch / 2, if self.filter.is_empty() { "Folder is empty" } else { "No matches" }, 0x66666C);
        }

        // ---- properties panel (right click)
        if let Some(lines) = &self.props {
            let pw = 300;
            let ph = 24 + lines.len() as i32 * 20;
            let (px, py) = (cx + cw - pw - 12, cy + 8);
            cv.fill_rounded(px - 1, py - 1, pw + 2, ph + 2, 8, BORDER);
            cv.fill_rounded(px, py, pw, ph, 8, PANEL);
            cv.text(px + 12, py + 6, "Properties", TEXT);
            for (i, l) in lines.iter().enumerate() {
                cv.text_clip(px + 12, py + 28 + i as i32 * 20, l, DIM, ((pw - 24) / 8) as usize);
            }
        }

        // ---- status bar
        let sy = h - STATUS_H;
        cv.fill_rect(0, sy, w, STATUS_H, PANEL);
        cv.fill_rect(0, sy, w, 1, BORDER);
        let folders = self.entries.iter().filter(|e| e.is_dir).count();
        let files = self.entries.len() - folders;
        let left = if self.selected.is_empty() {
            format!("{} folder{}, {} file{}", folders, if folders == 1 { "" } else { "s" }, files, if files == 1 { "" } else { "s" })
        } else {
            let total: u64 = self.selected.iter().filter_map(|&i| self.entries.get(i)).map(|e| e.size).sum();
            format!("{} selected ({})", self.selected.len(), fm::human_size(total))
        };
        cv.text(10, sy + 5, &left, DIM);
        if !self.status.is_empty() {
            cv.text_clip(w / 2 - 40, sy + 5, &self.status, 0x7DC4A0, ((w / 2) / 8) as usize);
        }
        let mem = format!("Used {}", fm::human_size(self.vfs_used_bytes as u64));
        cv.text(w - mem.len() as i32 * 8 - 10, sy + 5, &mem, DIM);

        // ---- right-click context menu
        if let Some((rx, ry, rw, rh)) = self.menu_rect(w, h) {
            let on_item = self.menu.map(|m| m.on_item).unwrap_or(false);
            let items = if on_item { FILE_ITEM_MENU } else { FILE_BG_MENU };
            cv.fill_rounded(rx - 1, ry - 1, rw + 2, rh + 2, 6, BORDER);
            cv.fill_rounded(rx, ry, rw, rh, 6, PANEL);
            for (idx, lbl) in items.iter().enumerate() {
                let iy = ry + 4 + idx as i32 * 24;
                if in_rect(self.mouse, rx, iy, rw, 24) {
                    cv.fill_rect(rx + 2, iy, rw - 4, 24, 0x2B3A57);
                }
                cv.text(rx + 10, iy + 4, lbl, TEXT);
            }
        }

        // ---- prompts (modal)
        if !matches!(self.prompt, Prompt::None) {
            cv.fill_rect_alpha(0, 0, w, h, 0x000000, 120);
            let (px, py, pw, ph) = prompt_rect(w, h);
            cv.fill_rounded(px - 1, py - 1, pw + 2, ph + 2, 10, BORDER);
            cv.fill_rounded(px, py, pw, ph, 10, PANEL);
            match &self.prompt {
                Prompt::NewFile(s) | Prompt::NewFolder(s) | Prompt::Rename(_, s) => {
                    let title = match &self.prompt {
                        Prompt::NewFile(_) => "New file (e.g. main.c, app.py, hello.rs)",
                        Prompt::NewFolder(_) => "New folder",
                        _ => "Rename",
                    };
                    cv.text_clip(px + 16, py + 14, title, TEXT, ((pw - 32) / 8) as usize);
                    cv.fill_rounded(px + 15, py + 44, pw - 30, 30, 5, ACCENT);
                    cv.fill_rounded(px + 16, py + 45, pw - 32, 28, 5, 0x18181A);
                    cv.text_clip(px + 24, py + 52, s, TEXT, ((pw - 48) / 8) as usize);
                    let cxp = px + 24 + (s.len().min(((pw - 48) / 8) as usize) as i32) * 8;
                    cv.fill_rect(cxp, py + 50, 2, 18, ACCENT);
                    cv.text(px + 16, py + ph - 28, "Enter to confirm, Esc to cancel", DIM);
                }
                Prompt::ConfirmDelete => {
                    cv.text(px + 16, py + 14, "Delete selected items?", TEXT);
                    cv.text(px + 16, py + 42, &format!("{} item(s) will be removed.", self.selected.len()), DIM);
                    for (bx, label, primary) in [(px + pw - 170, "Delete", true), (px + pw - 90, "Cancel", false)] {
                        cv.fill_rounded(bx, py + ph - 40, 70, 28, 5, if primary { BAD } else { PANEL_HI });
                        cv.text(bx + (70 - label.len() as i32 * 8) / 2, py + ph - 33, label, 0xFFFFFF);
                    }
                }
                Prompt::None => {}
            }
        }
    }
}

fn draw_kind_icon(cv: &mut Canvas, x: i32, y: i32, kind: Kind) {
    match kind {
        Kind::Folder => {
            cv.fill_rounded(x, y + 3, 16, 12, 2, 0xD98BC0);
            cv.fill_rect(x, y + 1, 7, 4, 0xD98BC0);
            cv.fill_rounded(x + 1, y + 6, 14, 8, 1, 0xE8A8D4);
        }
        Kind::Executable => cv.fill_rounded(x, y + 1, 16, 14, 3, 0x5DD28A),
        Kind::Library => cv.fill_rounded(x, y + 1, 16, 14, 3, 0xB88AF2),
        Kind::Package => cv.fill_rounded(x, y + 1, 16, 14, 3, 0xF29D3D),
        Kind::Image => cv.fill_rounded(x, y + 1, 16, 14, 3, 0x4C8DFF),
        _ => {
            cv.fill_rounded(x + 2, y, 12, 16, 2, 0xC9D3F2);
            cv.fill_rect(x + 4, y + 5, 8, 1, 0x56649A);
            cv.fill_rect(x + 4, y + 8, 8, 1, 0x56649A);
            cv.fill_rect(x + 4, y + 11, 6, 1, 0x56649A);
        }
    }
}

fn draw_big_icon(cv: &mut Canvas, x: i32, y: i32, kind: Kind) {
    match kind {
        Kind::Folder => {
            cv.fill_rounded(x, y + 6, 32, 24, 4, 0xD98BC0);
            cv.fill_rect(x, y + 2, 14, 8, 0xD98BC0);
            cv.fill_rounded(x + 2, y + 12, 28, 16, 3, 0xE8A8D4);
        }
        Kind::Executable => cv.fill_rounded(x, y + 2, 32, 28, 6, 0x5DD28A),
        Kind::Library => cv.fill_rounded(x, y + 2, 32, 28, 6, 0xB88AF2),
        Kind::Package => cv.fill_rounded(x, y + 2, 32, 28, 6, 0xF29D3D),
        Kind::Image => cv.fill_rounded(x, y + 2, 32, 28, 6, 0x4C8DFF),
        _ => {
            cv.fill_rounded(x + 5, y, 22, 32, 3, 0xC9D3F2);
            for r in 0..5 {
                cv.fill_rect(x + 9, y + 8 + r * 4, 14, 1, 0x56649A);
            }
        }
    }
}
