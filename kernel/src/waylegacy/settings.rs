//! System Settings: Display, Audio, Accessibility, Network, Appearance, Devices, System.
//!
//! Persisted values live in `/etc/rc.conf`. Every control here changes something real: display
//! changes reconfigure the compositor's output stage, audio changes write HD Audio codec verbs,
//! accessibility changes alter the live input filters.

use super::a11y;
use super::apps::*;
use super::client::*;
use super::display::{available_presets, DisplayConfig};
use super::ui::{strings, theme, Action, Ui};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use legacy_lib_a11y::Settings as A11y;
use legacy_lib_cfg::{get_kv_value, set_kv_value};
use legacy_lib_display::{
    aspect_ratio_label, gcd_u32, height_for_aspect, refresh_label, validate_size, ScaleQuality,
    ASPECT_PRESETS, PROFILES, REFRESH_RATES, REFRESH_UNLIMITED,
};

pub fn cfg_get(key: &str) -> Option<String> {
    let rc = crate::vfs::VFS.lock().read("/etc/rc.conf").and_then(|b| String::from_utf8(b).ok())?;
    get_kv_value(&rc, key)
}

pub fn cfg_set_vfs_only(key: &str, val: &str) {
    let mut v = crate::vfs::VFS.lock();
    let out = v.read("/etc/rc.conf").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
    let updated = set_kv_value(&out, key, val, true);
    if updated != out {
        v.write("/etc/rc.conf", updated.into_bytes());
    }
}

pub fn cfg_set(key: &str, val: &str) {
    cfg_set_many(&[(key, val)]);
}

pub fn cfg_set_many(pairs: &[(&str, &str)]) {
    {
        let mut v = crate::vfs::VFS.lock();
        let mut out = v.read("/etc/rc.conf").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
        for &(key, val) in pairs {
            out = set_kv_value(&out, key, val, true);
        }
        v.write("/etc/rc.conf", out.into_bytes());
    }
    let _ = crate::persist::sync_vfs();
}

pub fn cfg_u32(key: &str, def: u32) -> u32 {
    cfg_get(key).and_then(|s| s.trim().parse().ok()).unwrap_or(def)
}

pub const WALLPAPERS: [&str; 4] = ["Lakefront Dusk", "Cosmic Cliffs", "Forest Dusk", "Graphite"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Display,
    Audio,
    Accessibility,
    Network,
    Appearance,
    Devices,
    System,
}

const PAGES: [(Page, &str); 7] = [
    (Page::Display, "Display"),
    (Page::Audio, "Audio"),
    (Page::Accessibility, "Accessibility"),
    (Page::Network, "Network"),
    (Page::Appearance, "Appearance"),
    (Page::Devices, "Devices"),
    (Page::System, "System"),
];

const SIDEBAR_W: i32 = 168;

pub struct Settings {
    page: Page,
    ui: Ui,
    scroll: i32,
    pub wallpaper_changed: Option<usize>,
    pub display_changed: Option<DisplayConfig>,
    status: String,
    status_ok: bool,
    net: crate::hal::NetHardwareSnapshot,
    net_info: Option<crate::net::NetStatusSnapshot>,
    net_status_msg: String,
    net_status_ok: bool,
    disp: DisplayConfig,
    display_save_dirty: bool,
    hw: crate::gfx::DisplayHardwareCaps,
    hw_profile: crate::hal::HardwareProfile,
    detail: crate::hal::DetailedHardware,
    monitor: Option<legacy_lib_edid::Edid>,
    pci_devs: Vec<crate::hal::PciFunction>,
    a11y: A11y,
    native: (u32, u32),
    bpp: u32,
    custom_w: String,
    custom_h: String,
    aspect_idx: usize,
    lock_proportion: bool,
    audio_cache: Vec<crate::audio::PortInfo>,
    audio_poll: u64,
    mic_testing: bool,
    tone_on: bool,
    last_tick: u64,
}

impl Settings {
    pub fn new(hw_profile: crate::hal::HardwareProfile) -> Self {
        let (nw, nh, bpp) = crate::gfx::geometry()
            .map(|g| (g.width as u32, g.height as u32, g.bpp as u32))
            .unwrap_or((1280, 800, 32));
        let disp = DisplayConfig::load(nw, nh);
        let cpu = crate::hal::cpu_info();
        let pci_devs = unsafe { crate::hal::scan_pci() };
        let detail = crate::hal::detect_detailed_components(cpu, &pci_devs);
        crate::audio::init();
        let initial_aspect = ASPECT_PRESETS
            .iter()
            .position(|&(_, ax, ay)| {
                if ax == 0 || ay == 0 {
                    false
                } else {
                    let g = gcd_u32(disp.render_w, disp.render_h);
                    (disp.render_w / g, disp.render_h / g) == (ax, ay)
                }
            })
            .unwrap_or(0);
        Self {
            page: Page::Display,
            ui: Ui::new(),
            scroll: 0,
            wallpaper_changed: None,
            display_changed: None,
            status: String::new(),
            status_ok: true,
            net: crate::hal::probe_network_hardware(),
            net_info: crate::net::snapshot(),
            net_status_msg: String::new(),
            net_status_ok: true,
            custom_w: disp.render_w.to_string(),
            custom_h: disp.render_h.to_string(),
            aspect_idx: initial_aspect,
            lock_proportion: initial_aspect != 0,
            disp,
            display_save_dirty: false,
            hw: crate::gfx::probe_display_hardware(),
            hw_profile,
            detail,
            monitor: crate::gfx::monitor(),
            pci_devs,
            a11y: a11y::load(),
            native: (nw, nh),
            bpp,
            audio_cache: crate::audio::ports(),
            audio_poll: 0,
            mic_testing: false,
            tone_on: false,
            last_tick: 0,
        }
    }

    fn push_display(&mut self, persist_now: bool) {
        self.display_changed = Some(self.disp);
        if persist_now {
            self.disp.save();
            self.display_save_dirty = false;
        } else {
            self.display_save_dirty = true;
        }
    }

    fn push_a11y(&mut self) {
        a11y::save(&self.a11y);
        PENDING_A11Y.lock().replace(self.a11y);
    }
}

/// Handed from Settings to the shell (the shell owns the live input filters).
pub static PENDING_A11Y: spin::Mutex<Option<A11y>> = spin::Mutex::new(None);

impl App for Settings {
    fn id(&self) -> &'static str { "settings" }
    fn title(&self) -> String { format!("Settings - {}", PAGES.iter().find(|(p, _)| *p == self.page).map(|p| p.1).unwrap_or("")) }
    fn size(&self) -> (i32, i32) { (780, 540) }

    fn event(&mut self, ev: InputEvent, _w: i32, h: i32) -> bool {
        if let InputEvent::PointerAxis { axis: 0, delta } = ev {
            self.scroll = (self.scroll + delta * 36).max(0);
            self.ui.dirty = true;
        }
        if let InputEvent::Key { code, pressed: true, .. } = &ev {
            // Arrow keys scroll the page when no text field has focus.
            if self.ui.focus_id == 0 {
                match *code {
                    0x50 => self.scroll += 40,
                    0x48 => self.scroll -= 40,
                    0x51 => self.scroll += h - 80,
                    0x49 => self.scroll -= h - 80,
                    _ => {}
                }
                self.scroll = self.scroll.max(0);
            }
        }
        if let InputEvent::PointerButton { button: 0x110, pressed: true } = &ev {
            // clicking outside a text field removes its focus
            self.ui.focus_id = 0;
        }
        self.ui.event(&ev)
    }

    fn tick(&mut self, t: u64) -> bool {
        let mut redraw = self.ui.dirty;
        if self.display_save_dirty && !self.ui.down {
            self.disp.save();
            self.display_save_dirty = false;
        }
        // Live-updating pages poll hardware periodically.
        let poll_interval = if self.page == Page::Network { 100 } else { 300 };
        if t >= self.audio_poll + poll_interval {
            self.audio_poll = t;
            match self.page {
                Page::Audio => {
                    let new_ports = crate::audio::ports();
                    if self.mic_testing || new_ports.len() != self.audio_cache.len() {
                        redraw = true;
                    }
                    self.audio_cache = new_ports;
                }
                Page::Network => {
                    let n = crate::hal::probe_network_hardware();
                    let s = crate::net::snapshot();
                    let s_changed = s.as_ref().map(|x| (x.ip, x.link_up, x.tx_frames, x.rx_frames))
                        != self.net_info.as_ref().map(|x| (x.ip, x.link_up, x.tx_frames, x.rx_frames));
                    if n.ethernet_up != self.net.ethernet_up
                        || n.ethernet_link_known != self.net.ethernet_link_known
                        || n.ethernet_speed_mbps != self.net.ethernet_speed_mbps
                        || n.ethernet_mac != self.net.ethernet_mac
                        || n.has_ethernet != self.net.has_ethernet
                        || s_changed
                    {
                        redraw = true;
                    }
                    self.net = n;
                    self.net_info = s;
                }
                _ => {}
            }
        }
        self.last_tick = t;
        redraw
    }

    fn paint(&mut self, cv: &mut Canvas) {
        use theme::*;
        cv.clear(BG);
        self.ui.begin();
        let ui = &mut self.ui;
        cv.fill_rect(0, 0, SIDEBAR_W, cv.h, PANEL);
        cv.fill_rect(SIDEBAR_W, 0, 1, cv.h, BORDER);
        let names: Vec<&str> = PAGES.iter().map(|p| p.1).collect();
        let cur = PAGES.iter().position(|p| p.0 == self.page).unwrap_or(0);
        if let Action::Chose(i) = ui.sidebar(cv, 0, 14, SIDEBAR_W, &names, cur) {
            if PAGES[i].0 != self.page {
                self.page = PAGES[i].0;
                self.scroll = 0;
                ui.close_dropdown();
                if self.page == Page::Network {
                    let _ = crate::net::init_active_nic();
                    self.net_info = crate::net::snapshot();
                    self.net = crate::hal::probe_network_hardware();
                }
                if self.page != Page::Audio {
                    if self.mic_testing {
                        crate::audio::stop_capture();
                        self.mic_testing = false;
                    }
                    if self.tone_on {
                        crate::audio::stop_tone();
                        self.tone_on = false;
                    }
                }
            }
        }
        // Content area (scrolls vertically).
        let x = SIDEBAR_W + 28;
        let w = cv.w - SIDEBAR_W - 56;
        let mut y = 20 - self.scroll;
        match self.page {
            Page::Display => self.page_display(cv, x, &mut y, w),
            Page::Audio => self.page_audio(cv, x, &mut y, w),
            Page::Accessibility => self.page_a11y(cv, x, &mut y, w),
            Page::Network => self.page_network(cv, x, &mut y, w),
            Page::Appearance => self.page_appearance(cv, x, &mut y, w),
            Page::Devices => self.page_devices(cv, x, &mut y, w),
            Page::System => self.page_system(cv, x, &mut y, w),
        }
        // Clamp scrolling to the content height.
        let content_h = y + self.scroll;
        let max_scroll = (content_h - cv.h + 24).max(0);
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
        if max_scroll > 0 {
            let track = cv.h - 16;
            let thumb = (track * cv.h / content_h.max(1)).max(24);
            let ty = 8 + (track - thumb) * self.scroll / max_scroll.max(1);
            cv.fill_rounded(cv.w - 8, ty, 4, thumb, 2, 0x55555B);
        }
        self.ui.end(cv);
        // Pull pending accessibility / display state forward so the next frame sees it.
        if let Some(p) = PENDING_A11Y.lock().as_ref() {
            let _ = p;
        }
    }
}

impl Settings {
    // ---------------------------------------------------------------- Display
    fn page_display(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, w: i32) {
        use theme::*;
        let mut ui_owned = core::mem::take(&mut self.ui);
        let ui = &mut ui_owned;
        ui.heading(cv, x, y, "Display");
        let (nw, nh) = self.native;
        let hw = &self.hw;
        ui.label(cv, x, y, &format!("{}   (PCI {:04x}:{:04x})", hw.pci_display_name, hw.pci_vendor_id, hw.pci_device_id), DIM);
        let ratio_str = aspect_ratio_label(self.disp.render_w, self.disp.render_h);
        ui.label(
            cv,
            x,
            y,
            &format!(
                "Scanout {} x {} @ {} bpp   Desktop {} x {} ({})",
                nw, nh, self.bpp, self.disp.render_w, self.disp.render_h, ratio_str
            ),
            DIM,
        );
        ui.label(cv, x, y, hw.active_scanout_mode, if hw.hardware_modeset_supported { GOOD } else { WARN });
        match &self.monitor {
            Some(e) => {
                let name = e.name.clone().unwrap_or_else(|| alloc::format!("{} monitor", e.manufacturer_str()));
                ui.label(cv, x, y, &format!("Monitor: {} ({} x {} cm, EDID {}.{})", name, e.width_cm, e.height_cm, e.version.0, e.version.1), DIM);
                if let Some(m) = e.preferred() {
                    ui.label(cv, x, y, &format!("Monitor preferred mode: {} x {} @ {} Hz", m.h_active, m.v_active, m.refresh_text()), GOOD);
                }
                if let Some((lo, hi, _, _, _)) = e.range {
                    ui.label(cv, x, y, &format!("Monitor supports {} to {} Hz (its own report)", lo, hi), DIM);
                }
            }
            None => ui.label(cv, x, y, "Monitor: the firmware did not provide EDID, so its refresh rate is unknown.", WARN),
        }
        ui.separator(cv, x, y, w);

        // Resolution preset
        let presets = available_presets(nw, nh);
        let mut items: Vec<String> = presets.iter().map(|p| p.2.to_string()).collect();
        items.push(String::from("Custom size..."));
        let custom_idx = items.len() - 1;
        let sel = self.disp.preset_index().and_then(|pi| {
            let p = legacy_lib_display::PRESETS[pi];
            presets.iter().position(|q| q.0 == p.0 && q.1 == p.1)
        }).unwrap_or(custom_idx);
        if let Action::Chose(i) = ui.dropdown(cv, x, y, w, "Resolution", &items, sel) {
            if i < presets.len() {
                self.disp.render_w = presets[i].0;
                self.disp.render_h = presets[i].1;
                self.custom_w = self.disp.render_w.to_string();
                self.custom_h = self.disp.render_h.to_string();
                self.status_ok = true;
                self.status = format!("Resolution {} x {} applied.", presets[i].0, presets[i].1);
                self.push_display(true);
            } else {
                self.status_ok = true;
                self.status = String::from("Enter a width and height below, then press Apply.");
            }
        }
        // Aspect Ratio selector + Lock proportion
        let aspects: Vec<String> = ASPECT_PRESETS.iter().map(|a| a.0.to_string()).collect();
        if let Action::Chose(ai) = ui.dropdown(cv, x, y, w, "Proportion / Aspect", &aspects, self.aspect_idx) {
            self.aspect_idx = ai;
            let (ax, ay) = match ai {
                0 => (0, 0),
                1 => {
                    let g = gcd_u32(nw, nh);
                    (nw / g, nh / g)
                }
                k => (ASPECT_PRESETS[k].1, ASPECT_PRESETS[k].2),
            };
            if ax > 0 && ay > 0 {
                self.lock_proportion = true;
                let cw = self.custom_w.trim().parse::<u32>().unwrap_or(self.disp.render_w).clamp(640, 7680);
                let ch = height_for_aspect(cw, ax, ay);
                if let Ok((vw, vh)) = validate_size(cw, ch) {
                    self.custom_w = vw.to_string();
                    self.custom_h = vh.to_string();
                    self.disp.render_w = vw;
                    self.disp.render_h = vh;
                    self.status_ok = true;
                    self.status = format!("Proportion {}:{} -> {} x {}", ax, ay, vw, vh);
                    self.push_display(true);
                }
            } else {
                self.lock_proportion = false;
            }
        }
        if let Action::Toggled(lock) = ui.toggle(cv, x, y, w, "Lock proportion when editing custom width", self.lock_proportion) {
            self.lock_proportion = lock;
            if lock && self.aspect_idx == 0 {
                self.aspect_idx = 1; // default to Native monitor ratio if Free was selected
            }
        }
        // Custom size fields (always visible so any proportion such as 1090 x 1080 or locked ratio can be typed).
        cv.text(x, *y + 6, "Custom size", TEXT);
        let fx = x + w / 2;
        let a = ui.text_field(cv, fx, *y, 78, &mut self.custom_w, 1, true);
        cv.text(fx + 84, *y + 6, "x", DIM);
        let b = ui.text_field(cv, fx + 100, *y, 78, &mut self.custom_h, 2, true);
        let apply = ui.button(cv, fx + 190, *y, 70, "Apply", true);
        *y += 38;
        if a == Action::Text && self.lock_proportion {
            let (ax, ay) = match self.aspect_idx {
                1 => {
                    let g = gcd_u32(nw, nh);
                    (nw / g, nh / g)
                }
                k if k < ASPECT_PRESETS.len() && ASPECT_PRESETS[k].1 > 0 => {
                    (ASPECT_PRESETS[k].1, ASPECT_PRESETS[k].2)
                }
                _ => {
                    let g = gcd_u32(self.disp.render_w, self.disp.render_h);
                    (self.disp.render_w / g, self.disp.render_h / g)
                }
            };
            if let Ok(cw) = self.custom_w.trim().parse::<u32>() {
                if cw >= 320 && ax > 0 && ay > 0 {
                    self.custom_h = height_for_aspect(cw, ax, ay).to_string();
                }
            }
        }
        if apply == Action::Clicked || a == Action::Submitted || b == Action::Submitted {
            let (cw, ch) = (self.custom_w.trim().parse::<u32>().unwrap_or(0), self.custom_h.trim().parse::<u32>().unwrap_or(0));
            match validate_size(cw, ch) {
                Ok((cw, ch)) => {
                    self.disp.render_w = cw;
                    self.disp.render_h = ch;
                    self.custom_w = cw.to_string();
                    self.custom_h = ch.to_string();
                    self.status_ok = true;
                    self.status = format!("Applied {} x {} ({}).", cw, ch, aspect_ratio_label(cw, ch));
                    self.push_display(true);
                }
                Err(e) => {
                    self.status_ok = false;
                    self.status = String::from(e);
                }
            }
        }
        let keep = ui.toggle(cv, x, y, w, "Keep aspect ratio (black bars instead of stretching)", self.disp.keep_aspect);
        if let Action::Toggled(v) = keep {
            self.disp.keep_aspect = v;
            self.push_display(true);
        }
        let qs = strings(&[ScaleQuality::Nearest.label(), ScaleQuality::Bilinear.label()]);
        if let Action::Chose(i) = ui.dropdown(cv, x, y, w, "Scaling quality", &qs, self.disp.quality as usize) {
            self.disp.quality = i as u8;
            self.push_display(true);
        }
        let rates: Vec<String> = REFRESH_RATES.iter().map(|&r| refresh_label(r)).collect();
        let ri = REFRESH_RATES.iter().position(|&r| r == self.disp.refresh_hz).unwrap_or(3);
        if let Action::Chose(i) = ui.dropdown(cv, x, y, w, "Frame rate limit (Unlimited = no cap)", &rates, ri) {
            self.disp.refresh_hz = REFRESH_RATES[i];
            self.push_display(true);
        }
        let got = super::shell::MEASURED_FPS.load(core::sync::atomic::Ordering::Relaxed);
        let ft_us = super::shell::MEASURED_FRAME_US.load(core::sync::atomic::Ordering::Relaxed);
        let unlimited = self.disp.refresh_hz == REFRESH_UNLIMITED;
        let line = if unlimited {
            format!("Achieved: {} fps ({} us/frame, no limit)", got, ft_us)
        } else {
            format!("Achieved: {} fps ({} us/frame, limit {})", got, ft_us, refresh_label(self.disp.refresh_hz))
        };
        ui.label(cv, x, y, &line, if unlimited || got + got / 8 >= self.disp.refresh_hz { GOOD } else { WARN });
        ui.label(cv, x, y, "TSC frame pacer targets 30..240 Hz directly; firmware sets monitor EDID.", DIM);
        ui.separator(cv, x, y, w);

        // Colour
        let profs: Vec<String> = PROFILES.iter().map(|p| p.label().to_string()).collect();
        if let Action::Chose(i) = ui.dropdown(cv, x, y, w, "Colour profile", &profs, self.disp.profile as usize) {
            self.disp.apply_profile(i as u8);
            self.push_display(true);
        }
        let mut changed = false;
        if let Action::Slider(v) = ui.slider(cv, x, y, w, "Brightness", self.disp.brightness as i32, 20, 100, "%") {
            self.disp.brightness = v as u8;
            changed = true;
        }
        if let Action::Slider(v) = ui.slider(cv, x, y, w, "Contrast", self.disp.contrast as i32, 50, 150, "%") {
            self.disp.contrast = v as u8;
            changed = true;
        }
        if let Action::Slider(v) = ui.slider(cv, x, y, w, "Gamma", self.disp.gamma_x100 as i32, 50, 250, "") {
            self.disp.gamma_x100 = v as u16;
            changed = true;
        }
        if let Action::Slider(v) = ui.slider(cv, x, y, w, "Colour temperature (cool to warm)", self.disp.temperature as i32, -100, 100, "") {
            self.disp.temperature = v as i8;
            changed = true;
        }
        if let Action::Slider(v) = ui.slider(cv, x, y, w, "Saturation", self.disp.saturation as i32, 0, 200, "%") {
            self.disp.saturation = v as u8;
            changed = true;
        }
        if changed {
            let persist_now = !ui.down;
            self.push_display(persist_now);
        }
        if let Action::Toggled(v) = ui.toggle(cv, x, y, w, "Show frame rate in the dock", self.disp.show_fps) {
            self.disp.show_fps = v;
            self.push_display(true);
        }
        if ui.button(cv, x, *y, 160, "Reset display", false) == Action::Clicked {
            let (rw, rh) = self.native;
            self.disp = DisplayConfig { render_w: rw, render_h: rh, quality: 1, refresh_hz: 60, profile: 0, brightness: 100, contrast: 100, gamma_x100: 100, temperature: 0, saturation: 100, keep_aspect: true, show_fps: false };
            self.custom_w = rw.to_string();
            self.custom_h = rh.to_string();
            self.status_ok = true;
            self.status = String::from("Display reset to defaults.");
            self.push_display(true);
        }
        *y += 38;
        if !self.status.is_empty() {
            let st = self.status.clone();
            ui.label(cv, x, y, &st, if self.status_ok { GOOD } else { BAD });
        }
        self.ui = ui_owned;
    }

    // ---------------------------------------------------------------- Audio
    fn page_audio(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, w: i32) {
        use theme::*;
        let mut ui_owned = core::mem::take(&mut self.ui);
        let ui = &mut ui_owned;
        ui.heading(cv, x, y, "Audio");
        if !crate::audio::available() {
            ui.label(cv, x, y, "No HD Audio controller with a working codec was found.", BAD);
            ui.label(cv, x, y, "Only the PC speaker (beep) is available.", DIM);
            if ui.button(cv, x, *y, 160, "Test PC speaker", false) == Action::Clicked {
                crate::arch::play_pcspkr_beep(880, 250);
            }
            *y += 36;
            self.ui = ui_owned;
            return;
        }
        ui.label(cv, x, y, &crate::audio::label(), DIM);
        for c in crate::audio::codec_summary() {
            ui.label(cv, x, y, &c, DIM);
        }
        ui.separator(cv, x, y, w);

        let vol = crate::arch::get_audio_volume() as i32;
        if let Action::Slider(v) = ui.slider(cv, x, y, w, "Output volume", vol, 0, 100, "%") {
            crate::audio::set_volume(v as u8);
            cfg_set("audio_volume", &v.to_string());
        }
        let muted = crate::arch::is_audio_muted();
        if let Action::Toggled(m) = ui.toggle(cv, x, y, w, "Mute output", muted) {
            crate::audio::set_muted(m);
        }
        ui.separator(cv, x, y, w);

        // Output devices
        ui.label(cv, x, y, "Output device  (choose where sound comes out)", TEXT);
        let outs: Vec<&crate::audio::PortInfo> = self.audio_cache.iter().filter(|p| p.is_output).collect();
        let rows: Vec<(String, String, bool)> = outs.iter().map(|p| (p.label.to_string(), port_detail(p), p.selected)).collect();
        if let Action::Chose(i) = ui.list(cv, x, y, w, &rows) {
            let p = outs[i];
            if crate::audio::select_port(p.codec, p.nid, true) {
                self.status = format!("Output: {}", p.label);
            } else {
                self.status = format!("{} cannot be used for output.", p.label);
            }
            self.audio_cache = crate::audio::ports();
        }
        if ui.button(cv, x, *y + 4, 150, if self.tone_on { "Stop test tone" } else { "Play test tone" }, true) == Action::Clicked {
            if self.tone_on {
                crate::audio::stop_tone();
                self.tone_on = false;
            } else {
                self.tone_on = crate::audio::start_tone(440);
                if !self.tone_on {
                    self.status = String::from("Could not start the output stream.");
                }
            }
        }
        *y += 44;
        ui.separator(cv, x, y, w);

        // Input devices
        ui.label(cv, x, y, "Input device  (microphone / line in)", TEXT);
        let ins: Vec<&crate::audio::PortInfo> = self.audio_cache.iter().filter(|p| !p.is_output).collect();
        let rows: Vec<(String, String, bool)> = ins.iter().map(|p| (p.label.to_string(), port_detail(p), p.selected)).collect();
        if rows.is_empty() {
            ui.label(cv, x, y, "No input ports found on this codec.", DIM);
        } else if let Action::Chose(i) = ui.list(cv, x, y, w, &rows) {
            let p = ins[i];
            if crate::audio::select_port(p.codec, p.nid, false) {
                self.status = format!("Input: {}", p.label);
                if self.mic_testing {
                    crate::audio::stop_capture();
                    self.mic_testing = crate::audio::start_capture();
                }
            } else {
                self.status = format!("{} cannot be used for input.", p.label);
            }
            self.audio_cache = crate::audio::ports();
        }
        *y += 6;
        let gain = crate::audio::mic_gain() as i32;
        if let Action::Slider(v) = ui.slider(cv, x, y, w, "Input volume (microphone gain)", gain, 0, 100, "%") {
            crate::audio::set_mic_gain(v as u8);
        }
        if ui.button(cv, x, *y, 170, if self.mic_testing { "Stop microphone test" } else { "Test microphone" }, false) == Action::Clicked {
            if self.mic_testing {
                crate::audio::stop_capture();
                self.mic_testing = false;
            } else {
                self.mic_testing = crate::audio::start_capture();
                if !self.mic_testing {
                    self.status = String::from("Could not start capture on this input.");
                }
            }
        }
        *y += 38;
        if self.mic_testing {
            let (peak, rms) = crate::audio::input_level().unwrap_or((0, 0));
            ui.meter(cv, x, y, w, "Input level (live from the capture buffer)", rms.max(peak / 2));
        }
        if !self.status.is_empty() {
            let st = self.status.clone();
            ui.label(cv, x, y, &st, GOOD);
        }
        self.ui = ui_owned;
    }

    // ---------------------------------------------------------------- Accessibility
    fn page_a11y(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, w: i32) {
        use theme::*;
        let mut ui_owned = core::mem::take(&mut self.ui);
        let ui = &mut ui_owned;
        let mut changed = false;
        ui.heading(cv, x, y, "Accessibility");
        ui.label(cv, x, y, "Pointer", TEXT);
        if let Action::Slider(v) = ui.slider(cv, x, y, w, "Pointer speed", self.a11y.pointer_speed as i32, 25, 400, "%") {
            self.a11y.pointer_speed = v as u16;
            changed = true;
        }
        if let Action::Toggled(v) = ui.toggle(cv, x, y, w, "Pointer acceleration", self.a11y.pointer_accel) {
            self.a11y.pointer_accel = v;
            changed = true;
        }
        if let Action::Toggled(v) = ui.toggle(cv, x, y, w, "Left-handed mouse (swap buttons)", self.a11y.swap_buttons) {
            self.a11y.swap_buttons = v;
            changed = true;
        }
        let sizes = strings(&["Normal", "Large (150%)", "Extra large (200%)", "Huge (300%)"]);
        let si = match self.a11y.cursor_scale { 150 => 1, 200 => 2, 300 => 3, _ => 0 };
        if let Action::Chose(i) = ui.dropdown(cv, x, y, w, "Cursor size", &sizes, si) {
            self.a11y.cursor_scale = [100, 150, 200, 300][i];
            changed = true;
        }
        if let Action::Toggled(v) = ui.toggle(cv, x, y, w, "High contrast cursor", self.a11y.high_contrast) {
            self.a11y.high_contrast = v;
            changed = true;
        }
        ui.separator(cv, x, y, w);
        ui.label(cv, x, y, "Keyboard", TEXT);
        if let Action::Toggled(v) = ui.toggle(cv, x, y, w, "Sticky keys (Shift, Ctrl, Alt stay on for the next key)", self.a11y.sticky_keys) {
            self.a11y.sticky_keys = v;
            changed = true;
        }
        let slow = strings(&["Off", "100 ms", "300 ms", "500 ms", "1 second", "2 seconds"]);
        let slow_vals = [0u16, 100, 300, 500, 1000, 2000];
        let sli = slow_vals.iter().position(|&v| v == self.a11y.slow_keys_ms).unwrap_or(0);
        if let Action::Chose(i) = ui.dropdown(cv, x, y, w, "Slow keys (ignore brief presses)", &slow, sli) {
            self.a11y.slow_keys_ms = slow_vals[i];
            changed = true;
        }
        if let Action::Toggled(v) = ui.toggle(cv, x, y, w, "Repeat keys while held", self.a11y.repeat_enabled) {
            self.a11y.repeat_enabled = v;
            changed = true;
        }
        if let Action::Slider(v) = ui.slider(cv, x, y, w, "Repeat delay", self.a11y.repeat_delay_ms as i32, 150, 1500, " ms") {
            self.a11y.repeat_delay_ms = v as u16;
            changed = true;
        }
        if let Action::Slider(v) = ui.slider(cv, x, y, w, "Repeat rate", self.a11y.repeat_rate_hz as i32, 2, 60, " /s") {
            self.a11y.repeat_rate_hz = v as u8;
            changed = true;
        }
        ui.separator(cv, x, y, w);
        ui.label(cv, x, y, "Audio and motion", TEXT);
        if let Action::Toggled(v) = ui.toggle(cv, x, y, w, "Mono audio (mix both channels together)", self.a11y.mono_audio) {
            self.a11y.mono_audio = v;
            changed = true;
        }
        if let Action::Toggled(v) = ui.toggle(cv, x, y, w, "Reduce motion", self.a11y.reduce_motion) {
            self.a11y.reduce_motion = v;
            changed = true;
        }
        if let Action::Toggled(v) = ui.toggle(cv, x, y, w, "Flash the screen on alerts", self.a11y.flash_on_alert) {
            self.a11y.flash_on_alert = v;
            changed = true;
        }
        if ui.button(cv, x, *y + 6, 170, "Restore defaults", false) == Action::Clicked {
            self.a11y = A11y::default();
            changed = true;
        }
        *y += 44;
        if changed {
            self.a11y = self.a11y.clamped();
            self.push_a11y();
        }
        self.ui = ui_owned;
    }

    // ---------------------------------------------------------------- Network
    fn page_network(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, w: i32) {
        use theme::*;
        let mut ui_owned = core::mem::take(&mut self.ui);
        let ui = &mut ui_owned;
        ui.heading(cv, x, y, "Network");
        let mut n = self.net.clone();
        ui.label(cv, x, y, "Ethernet", TEXT);
        if n.has_ethernet {
            let ifname = self.net_info.as_ref().map(|s| s.ifname).unwrap_or("nic0");
            ui.label(cv, x, y, &format!("{}  ({})", n.ethernet_name, ifname), DIM);
            if n.ethernet_link_known {
                let (txt, col) = if n.ethernet_up {
                    (format!("Connected, {} Mbps", n.ethernet_speed_mbps), GOOD)
                } else {
                    ("Cable unplugged".to_string(), BAD)
                };
                ui.label(cv, x, y, &txt, col);
                let m = n.ethernet_mac;
                ui.label(cv, x, y, &format!("MAC address {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5]), DIM);
                if let Some(ref s) = self.net_info {
                    if s.ip != [0; 4] {
                        ui.label(
                            cv, x, y,
                            &format!(
                                "IPv4 {}   Mask {}   ({})",
                                crate::net::format_ipv4(s.ip),
                                crate::net::format_ipv4(s.mask),
                                if s.dhcp_leased { "DHCP" } else { "Static" }
                            ),
                            GOOD,
                        );
                        ui.label(
                            cv, x, y,
                            &format!(
                                "Gateway {}   DNS {}",
                                crate::net::format_ipv4(s.gateway),
                                crate::net::format_ipv4(s.dns)
                            ),
                            DIM,
                        );
                    } else {
                        ui.label(cv, x, y, "IPv4 not assigned yet — press Renew DHCP below.", WARN);
                    }
                    ui.label(cv, x, y, &format!("Frames: TX {}   RX {}", s.tx_frames, s.rx_frames), DIM);
                }
            } else {
                ui.label(cv, x, y, "No driver for this controller: link state is unknown.", BAD);
            }
        } else {
            ui.label(cv, x, y, "No Ethernet controller found.", DIM);
        }
        let renew = ui.button(cv, x, *y + 4, 140, "Renew DHCP", true);
        let ping_gw = ui.button(cv, x + 152, *y + 4, 150, "Ping Gateway", false);
        *y += 42;
        if renew == Action::Clicked {
            let tsc = crate::hal::cpu_info().tsc_mhz;
            match crate::net::run_dhcp(tsc) {
                Ok(s) => {
                    self.net_status_ok = true;
                    self.net_status_msg = format!(
                        "DHCP OK: {} (gw {})",
                        crate::net::format_ipv4(s.ip),
                        crate::net::format_ipv4(s.gateway)
                    );
                    self.net_info = Some(s);
                    self.net = crate::hal::probe_network_hardware();
                    n = self.net.clone();
                }
                Err(e) => {
                    self.net_status_ok = false;
                    self.net_status_msg = e;
                    self.net_info = crate::net::snapshot();
                    self.net = crate::hal::probe_network_hardware();
                    n = self.net.clone();
                }
            }
        }
        if ping_gw == Action::Clicked {
            let tsc = crate::hal::cpu_info().tsc_mhz;
            let rep = crate::net::ping_host("gateway", 2, tsc);
            if let Some(err) = rep.fatal_err {
                self.net_status_ok = false;
                self.net_status_msg = err;
            } else if let Some(ok) = rep.samples.iter().find(|s| s.ok) {
                self.net_status_ok = true;
                self.net_status_msg = format!(
                    "Gateway {} reachable ({}/{} OK, {} us)",
                    crate::net::format_ipv4(rep.dst_ip),
                    rep.rx,
                    rep.tx,
                    ok.rtt_us
                );
                self.net_info = crate::net::snapshot();
            } else {
                self.net_status_ok = false;
                self.net_status_msg = format!("Gateway {} timed out.", crate::net::format_ipv4(rep.dst_ip));
            }
        }
        if !self.net_status_msg.is_empty() {
            let msg = self.net_status_msg.clone();
            let col = if self.net_status_ok { GOOD } else { BAD };
            ui.label(cv, x, y, &msg, col);
        }
        ui.separator(cv, x, y, w);
        ui.label(cv, x, y, "Wi-Fi", TEXT);
        if n.has_wifi_hw {
            ui.label(cv, x, y, n.wifi_name, DIM);
            ui.label(cv, x, y, n.wifi_status, BAD);
        } else {
            ui.label(cv, x, y, "No Wi-Fi adapter found.", DIM);
        }
        ui.separator(cv, x, y, w);
        ui.label(cv, x, y, "Bluetooth", TEXT);
        ui.label(cv, x, y, "HCI protocol is implemented; a USB transport is not connected yet.", DIM);
        self.ui = ui_owned;
    }

    // ---------------------------------------------------------------- Appearance
    fn page_appearance(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, w: i32) {
        use theme::*;
        let mut ui_owned = core::mem::take(&mut self.ui);
        let ui = &mut ui_owned;
        ui.heading(cv, x, y, "Appearance");
        ui.label(cv, x, y, "Wallpaper", TEXT);
        let cur = cfg_u32("de_wallpaper", 0) as usize;
        let tile_w = ((w - 20) / 2).min(220);
        for (i, n) in WALLPAPERS.iter().enumerate() {
            let px = x + (i as i32 % 2) * (tile_w + 20);
            let py = *y + (i as i32 / 2) * 96;
            let col = match i { 0 => 0x7A8FB0, 1 => 0x3B2A4A, 2 => 0x2F4A3A, _ => 0x30343C };
            cv.fill_rounded(px, py, tile_w, 86, 8, col);
            if i == cur {
                cv.rect_outline(px - 1, py - 1, tile_w + 2, 88, ACCENT);
                cv.rect_outline(px, py, tile_w, 86, ACCENT);
            }
            cv.text(px + 10, py + 62, n, 0xFFFFFF);
            let hover = super::ui::in_rect(ui.mouse, px, py, tile_w, 86);
            if hover && ui.pressed {
                cfg_set("de_wallpaper", &i.to_string());
                self.wallpaper_changed = Some(i);
            }
        }
        *y += 2 * 96 + 8;
        self.ui = ui_owned;
    }

    // ---------------------------------------------------------------- Devices
    fn page_devices(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, w: i32) {
        use theme::*;
        let mut ui_owned = core::mem::take(&mut self.ui);
        let ui = &mut ui_owned;
        ui.heading(cv, x, y, "Devices");
        ui.label(
            cv,
            x,
            y,
            &format!("{}  ({:?})   Root: {}", self.detail.environment, self.hw_profile, crate::persist::mounted_root_device()),
            GOOD,
        );
        ui.label(cv, x, y, "PCI devices and the auto-selected driver bound to each:", DIM);
        for d in self.pci_devs.iter() {
            let drv = crate::hal::bind_pci_driver(d, self.hw_profile);
            let line = format!("{:02x}:{:02x}.{}  {:04x}:{:04x}  {}", d.bus, d.dev, d.func, d.vendor_id, d.device_id, d.description);
            cv.text_clip(x, *y + 2, &line, TEXT, (w / 8) as usize);
            cv.text_clip(x + 24, *y + 18, drv, DIM, (w / 8) as usize - 3);
            *y += 40;
        }
        self.ui = ui_owned;
    }

    // ---------------------------------------------------------------- System
    fn page_system(&mut self, cv: &mut Canvas, x: i32, y: &mut i32, w: i32) {
        use theme::*;
        let mut ui_owned = core::mem::take(&mut self.ui);
        let ui = &mut ui_owned;
        ui.heading(cv, x, y, "System");
        let cpu = crate::hal::cpu_info();
        let mem = *crate::mem::MEMORY_SUMMARY.lock();
        let nics = if self.detail.nic_names.is_empty() { String::from("None detected") } else { self.detail.nic_names.join(", ") };
        let storage = if self.detail.storage_names.is_empty() { String::from("RAM Disk (LegacyFS)") } else { self.detail.storage_names.join(", ") };
        let audio = if self.detail.audio_names.is_empty() { crate::arch::detected_audio_hardware_label().to_string() } else { self.detail.audio_names.join(", ") };
        let usb = if self.detail.usb_names.is_empty() { String::from("None detected") } else { self.detail.usb_names.join(", ") };
        for (k, v) in [
            ("Environment", format!("{} ({:?})", self.detail.environment, self.hw_profile)),
            ("Operating system", String::from("LegacyOS (x86_64, Rust)")),
            ("Compositor", String::from("WayLegacy 1.0")),
            ("Board / Chipset", self.detail.board_chipset.clone()),
            ("Processor", cpu.brand.clone()),
            ("Logical cores", cpu.logical_cores.to_string()),
            ("Graphics GPU", self.detail.gpu_name.to_string()),
            ("Network NIC", nics),
            ("Storage", storage),
            ("Audio", audio),
            ("USB Controllers", usb),
            ("Root Volume", String::from(crate::persist::mounted_root_device())),
            ("Memory", format!("{} MiB usable", mem.usable_bytes / 1048576)),
            ("Hostname", cfg_get("hostname").unwrap_or_default()),
            ("License", String::from("MIT")),
        ] {
            cv.text(x, *y + 2, k, DIM);
            cv.text_clip(x + 180, *y + 2, &v, TEXT, ((w - 190) / 8) as usize);
            *y += 26;
        }
        self.ui = ui_owned;
    }
}

fn port_detail(p: &crate::audio::PortInfo) -> String {
    let state = match p.plugged {
        Some(true) => "plugged in",
        Some(false) => "nothing plugged in",
        None => "presence not detectable",
    };
    if p.color.is_empty() { state.to_string() } else { format!("{} jack, {}", p.color, state) }
}
