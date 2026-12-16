//! Browsy Web Browser — native WayLegacy HTTP/1.0 & local HTML browser.
//!
//! Fetches real `http://` resources over `crate::net::http_get`, reads `file:///` paths from the
//! LegacyOS VFS, and renders `about:legacyos` / `about:net` diagnostic pages with a real HTML
//! parser, link hitboxes, scroll wheel + keyboard navigation, URL bar editing, and history.

use super::apps::App;
use super::client::{Canvas, InputEvent};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use legacy_lib_wayland::{BUTTON_LEFT, BUTTON_RIGHT, Rect};

const C_BG: u32 = 0x16181F;
const C_BAR: u32 = 0x20232D;
const C_URL_BG: u32 = 0x101218;
const C_URL_FOCUSED: u32 = 0x5C9EFF;
const C_BORDER: u32 = 0x353A48;
const C_BTN: u32 = 0x2A2F3D;
const C_BTN_TEXT: u32 = 0xE6EAF2;
const C_PAGE_BG: u32 = 0xF7F8FB;
const C_INK: u32 = 0x1C2029;
const C_MUTED: u32 = 0x5E6676;
const C_LINK: u32 = 0x1D5FD6;
const C_CODE_BG: u32 = 0xE9ECF4;
const C_RULE: u32 = 0xCBD2E0;
const C_STATUS_BG: u32 = 0x1D2028;
const C_STATUS_FG: u32 = 0xAEB7C7;
const C_ERR: u32 = 0xB82E2E;

const TOOLBAR_H: i32 = 38;
const STATUS_H: i32 = 24;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineStyle {
    H1,
    H2,
    Body,
    Bold,
    Link,
    Code,
    Rule,
}

#[derive(Clone)]
struct Span {
    text: String,
    style: LineStyle,
    href: Option<String>,
}

#[derive(Clone)]
struct DocLine {
    spans: Vec<Span>,
    indent: i32,
    gap_after: i32,
    is_rule: bool,
}

#[derive(Clone)]
struct LinkBox {
    rect: Rect,
    href: String,
}

#[derive(Clone)]
struct ContextMenu {
    x: i32,
    y: i32,
}

const MENU_ITEMS: &[&str] = &[
    "Back",
    "Reload",
    "Home (about:legacyos)",
    "Network Status (about:net)",
    "Open /etc/motd",
];

pub struct Browsy {
    url_input: String,
    current_url: String,
    page_title: String,
    doc_lines: Vec<DocLine>,
    raw_html_cache: String,
    links: Vec<LinkBox>,
    history: Vec<String>,
    hist_idx: usize,
    scroll_y: i32,
    content_h: i32,
    url_focused: bool,
    status: String,
    hover_href: Option<String>,
    mouse: (i32, i32),
    last_w: i32,
    menu: Option<ContextMenu>,
    http_retry_url: Option<String>,
    http_retry_btn: Option<Rect>,
    dirty: bool,
}

impl Browsy {
    pub fn new() -> Self {
        let mut b = Self {
            url_input: String::from("about:legacyos"),
            current_url: String::from("about:legacyos"),
            page_title: String::from("Browsy"),
            doc_lines: Vec::new(),
            raw_html_cache: String::new(),
            links: Vec::new(),
            history: Vec::new(),
            hist_idx: 0,
            scroll_y: 0,
            content_h: 0,
            url_focused: false,
            status: String::from("Ready"),
            hover_href: None,
            mouse: (0, 0),
            last_w: 820,
            menu: None,
            http_retry_url: None,
            http_retry_btn: None,
            dirty: true,
        };
        b.navigate("about:legacyos", true);
        b
    }

    fn layout_width(&self, win_w: i32) -> usize {
        let px = (win_w - 40).max(240);
        (px / 8) as usize
    }

    fn navigate(&mut self, raw_url: &str, push_hist: bool) {
        let url = normalize_url(raw_url);
        self.menu = None;
        self.url_input = url.clone();
        self.current_url = url.clone();
        self.scroll_y = 0;
        self.http_retry_url = None;
        self.http_retry_btn = None;
        self.hover_href = None;

        if push_hist {
            if self.hist_idx + 1 < self.history.len() {
                self.history.truncate(self.hist_idx + 1);
            }
            if self.history.last().map(String::as_str) != Some(url.as_str()) {
                self.history.push(url.clone());
                self.hist_idx = self.history.len().saturating_sub(1);
            }
        }

        if url == "about:legacyos" || url == "about:home" {
            self.page_title = String::from("Browsy Start");
            self.raw_html_cache = build_home_html();
            self.status = String::from("Local page: about:legacyos");
        } else if url == "about:net" {
            self.page_title = String::from("Network Diagnostics");
            self.raw_html_cache = build_net_html();
            self.status = String::from("Live kernel network diagnostics");
        } else if let Some(path) = url.strip_prefix("file://") {
            let clean = if path.is_empty() { "/" } else { path };
            match crate::vfs::VFS.lock().read(clean) {
                Some(bytes) => {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    self.page_title = String::from(clean);
                    if clean.ends_with(".html") || clean.ends_with(".htm") {
                        self.raw_html_cache = text;
                    } else {
                        self.raw_html_cache = format!(
                            "<html><head><title>{}</title></head><body><h2>{}</h2><pre>{}</pre></body></html>",
                            escape_html(clean),
                            escape_html(clean),
                            escape_html(&text)
                        );
                    }
                    self.status = format!("Loaded local file: {} ({} bytes)", clean, self.raw_html_cache.len());
                }
                None => {
                    self.page_title = String::from("File Error");
                    self.raw_html_cache = format!(
                        "<html><body><h1>Cannot open local file</h1><p>{}: not found in VFS</p><p><a href=\"about:legacyos\">Return Home</a></p></body></html>",
                        escape_html(clean)
                    );
                    self.status = format!("File not found: {}", clean);
                }
            }
        } else if url.starts_with("https://") {
            let http_alt = format!("http://{}", &url["https://".len()..]);
            self.http_retry_url = Some(http_alt.clone());
            self.page_title = String::from("HTTPS Not Implemented");
            self.raw_html_cache = format!(
                "<html><body><h1>HTTPS (TLS 1.2/1.3) is not implemented in Stage-1</h1>\
                 <p>Browsy's kernel TCP/IPv4 stack supports plain HTTP/1.0, DNS A lookup, ARP, and local files, \
                 but TLS/X.509 cryptography is not present yet.</p>\
                 <p>Requested: <b>{}</b></p>\
                 <p>You can test the unencrypted HTTP endpoint instead: <a href=\"{}\">{}</a></p>\
                 <p><a href=\"about:net\">Check Network Diagnostics</a> | <a href=\"about:legacyos\">Home</a></p></body></html>",
                escape_html(&url),
                escape_html(&http_alt),
                escape_html(&http_alt),
            );
            self.status = String::from("TLS/HTTPS unsupported; try http://");
        } else if url.starts_with("http://") {
            let tsc_mhz = crate::hal::cpu_info().tsc_mhz.max(100);
            let t0 = unsafe { core::arch::x86_64::_rdtsc() };
            match crate::net::http_get(&url, tsc_mhz) {
                Ok(resp) => {
                    let dt_ms = unsafe { core::arch::x86_64::_rdtsc() }.saturating_sub(t0) / (tsc_mhz as u64 * 1000);
                    let body_str = String::from_utf8_lossy(&resp.body).into_owned();
                    let ct = resp.content_type.to_ascii_lowercase();
                    if ct.contains("html") || body_str.contains("<html") || body_str.contains("<HTML") || body_str.contains("<body") {
                        self.raw_html_cache = body_str;
                    } else {
                        self.raw_html_cache = format!(
                            "<html><head><title>{}</title></head><body><h2>{} ({})</h2><pre>{}</pre></body></html>",
                            escape_html(&resp.final_url),
                            escape_html(&resp.final_url),
                            escape_html(&resp.content_type),
                            escape_html(&body_str),
                        );
                    }
                    self.page_title = extract_html_title(&self.raw_html_cache).unwrap_or_else(|| resp.final_url.clone());
                    self.status = format!(
                        "HTTP {} {} | {} bytes | {} ms",
                        resp.status_code,
                        resp.status_text,
                        resp.body.len(),
                        dt_ms
                    );
                }
                Err(err) => {
                    self.page_title = String::from("Connection Failed");
                    self.raw_html_cache = format!(
                        "<html><body><h1>HTTP Request Failed</h1>\
                         <p><b>URL:</b> {}</p>\
                         <p><b>Error:</b> {}</p>\
                         <hr/>\
                         <p><a href=\"about:net\">Inspect Network / DHCP Status</a> | <a href=\"about:legacyos\">Return Home</a></p></body></html>",
                        escape_html(&url),
                        escape_html(&err),
                    );
                    self.status = format!("Error: {}", err);
                }
            }
        } else {
            self.page_title = String::from("Unsupported Scheme");
            self.raw_html_cache = format!(
                "<html><body><h1>Unsupported URL</h1><p>{}</p><p>Use http://, file:///, or about:legacyos.</p></body></html>",
                escape_html(&url)
            );
            self.status = String::from("Unsupported scheme");
        }

        self.relayout(self.last_w);
        self.dirty = true;
    }

    fn relayout(&mut self, win_w: i32) {
        self.last_w = win_w;
        let cols = self.layout_width(win_w);
        self.doc_lines = parse_html_to_lines(&self.raw_html_cache, cols, &self.current_url);
        let mut h = 24i32;
        for l in &self.doc_lines {
            h += line_height(l) + l.gap_after;
        }
        self.content_h = h + 32;
    }

    fn go_back(&mut self) {
        if self.hist_idx > 0 {
            self.hist_idx -= 1;
            let u = self.history[self.hist_idx].clone();
            self.navigate(&u, false);
        }
    }

    fn go_forward(&mut self) {
        if self.hist_idx + 1 < self.history.len() {
            self.hist_idx += 1;
            let u = self.history[self.hist_idx].clone();
            self.navigate(&u, false);
        }
    }

    fn toolbar_rects(&self, w: i32) -> (Rect, Rect, Rect, Rect, Rect, Rect) {
        let back = Rect::new(8, 6, 36, 26);
        let fwd = Rect::new(48, 6, 36, 26);
        let reload = Rect::new(88, 6, 48, 26);
        let home = Rect::new(140, 6, 46, 26);
        let go_w = 42;
        let url_x = 192;
        let url_w = (w - url_x - go_w - 14).max(120);
        let url = Rect::new(url_x, 6, url_w, 26);
        let go = Rect::new(url.right() + 6, 6, go_w, 26);
        (back, fwd, reload, home, url, go)
    }

    fn menu_rect(&self, w: i32, h: i32) -> Option<Rect> {
        let m = self.menu.as_ref()?;
        let mw = 230;
        let mh = MENU_ITEMS.len() as i32 * 24 + 8;
        let mx = m.x.clamp(4, (w - mw - 4).max(4));
        let my = m.y.clamp(TOOLBAR_H + 2, (h - STATUS_H - mh - 4).max(TOOLBAR_H + 2));
        Some(Rect::new(mx, my, mw, mh))
    }

    fn clamp_scroll(&mut self, view_h: i32) {
        let max_s = (self.content_h - view_h).max(0);
        self.scroll_y = self.scroll_y.clamp(0, max_s);
    }
}

impl App for Browsy {
    fn id(&self) -> &'static str {
        "browsy"
    }

    fn title(&self) -> String {
        if self.page_title.is_empty() {
            String::from("Browsy Web Browser")
        } else {
            format!("{} - Browsy", self.page_title)
        }
    }

    fn size(&self) -> (i32, i32) {
        (820, 560)
    }

    fn event(&mut self, ev: InputEvent, w: i32, h: i32) -> bool {
        if w != self.last_w {
            self.relayout(w);
        }
        let view_h = (h - TOOLBAR_H - STATUS_H).max(60);
        match ev {
            InputEvent::PointerMotion { x, y } => {
                self.mouse = (x, y);
                let mut new_hover = None;
                if y >= TOOLBAR_H && y < h - STATUS_H {
                    for lb in &self.links {
                        if lb.rect.contains(x, y) {
                            new_hover = Some(lb.href.clone());
                            break;
                        }
                    }
                }
                let changed = new_hover != self.hover_href || self.menu.is_some();
                self.hover_href = new_hover;
                if changed {
                    self.dirty = true;
                }
                changed
            }
            InputEvent::PointerAxis { delta, .. } => {
                let before = self.scroll_y;
                self.scroll_y -= delta * 36;
                self.clamp_scroll(view_h);
                if self.scroll_y != before {
                    self.dirty = true;
                    true
                } else {
                    false
                }
            }
            InputEvent::PointerButton { button, pressed: true } => {
                let (mx, my) = self.mouse;
                if button == BUTTON_RIGHT {
                    if my >= TOOLBAR_H && my < h - STATUS_H {
                        self.menu = Some(ContextMenu { x: mx, y: my });
                        self.dirty = true;
                        return true;
                    }
                    return false;
                }
                if button != BUTTON_LEFT {
                    return false;
                }
                if let Some(mr) = self.menu_rect(w, h) {
                    if mr.contains(mx, my) {
                        let row = ((my - mr.y - 4) / 24) as usize;
                        self.menu = None;
                        match row {
                            0 => self.go_back(),
                            1 => {
                                let cur = self.current_url.clone();
                                self.navigate(&cur, false);
                            }
                            2 => self.navigate("about:legacyos", true),
                            3 => self.navigate("about:net", true),
                            4 => self.navigate("file:///etc/motd", true),
                            _ => {}
                        }
                        self.dirty = true;
                        return true;
                    }
                    self.menu = None;
                    self.dirty = true;
                }

                let (back, fwd, reload, home, url_box, go) = self.toolbar_rects(w);
                if back.contains(mx, my) {
                    self.url_focused = false;
                    self.go_back();
                    return true;
                }
                if fwd.contains(mx, my) {
                    self.url_focused = false;
                    self.go_forward();
                    return true;
                }
                if reload.contains(mx, my) {
                    self.url_focused = false;
                    let cur = self.current_url.clone();
                    self.navigate(&cur, false);
                    return true;
                }
                if home.contains(mx, my) {
                    self.url_focused = false;
                    self.navigate("about:legacyos", true);
                    return true;
                }
                if url_box.contains(mx, my) {
                    self.url_focused = true;
                    self.dirty = true;
                    return true;
                }
                if go.contains(mx, my) {
                    self.url_focused = false;
                    let target = self.url_input.clone();
                    self.navigate(&target, true);
                    return true;
                }
                self.url_focused = false;
                if let Some(btn) = self.http_retry_btn {
                    if btn.contains(mx, my) {
                        if let Some(alt) = self.http_retry_url.clone() {
                            self.navigate(&alt, true);
                            return true;
                        }
                    }
                }
                if my >= TOOLBAR_H && my < h - STATUS_H {
                    for lb in &self.links {
                        if lb.rect.contains(mx, my) {
                            let target = lb.href.clone();
                            self.navigate(&target, true);
                            return true;
                        }
                    }
                }
                self.dirty = true;
                true
            }
            InputEvent::Key { code, pressed: true, ctrl, ascii, .. } => {
                if ctrl && code == 0x26 {
                    // Ctrl+L focuses URL bar
                    self.url_focused = true;
                    self.dirty = true;
                    return true;
                }
                if self.url_focused {
                    match code {
                        0x01 => {
                            self.url_focused = false;
                            self.url_input = self.current_url.clone();
                        }
                        0x0E => {
                            self.url_input.pop();
                        }
                        0x1C => {
                            self.url_focused = false;
                            let target = self.url_input.clone();
                            self.navigate(&target, true);
                        }
                        _ if ascii >= 0x20 && ascii < 0x7F => {
                            self.url_input.push(ascii as char);
                        }
                        _ => return false,
                    }
                    self.dirty = true;
                    return true;
                }

                match code {
                    0x148 => {
                        self.scroll_y -= 28;
                        self.clamp_scroll(view_h);
                    }
                    0x150 => {
                        self.scroll_y += 28;
                        self.clamp_scroll(view_h);
                    }
                    0x149 => {
                        self.scroll_y -= view_h - 32;
                        self.clamp_scroll(view_h);
                    }
                    0x151 => {
                        self.scroll_y += view_h - 32;
                        self.clamp_scroll(view_h);
                    }
                    0x0E => self.go_back(),
                    0x3F => {
                        let cur = self.current_url.clone();
                        self.navigate(&cur, false);
                    }
                    _ => return false,
                }
                self.dirty = true;
                true
            }
            _ => false,
        }
    }

    fn tick(&mut self, _ticks: u64) -> bool {
        let d = self.dirty;
        self.dirty = false;
        d
    }

    fn paint(&mut self, cv: &mut Canvas) {
        let w = cv.w;
        let h = cv.h;
        cv.clear(C_BG);

        // Top toolbar
        cv.fill_rect(0, 0, w, TOOLBAR_H, C_BAR);
        cv.fill_rect(0, TOOLBAR_H - 1, w, 1, C_BORDER);
        let (back, fwd, reload, home, url_box, go) = self.toolbar_rects(w);
        for (r, label, en) in [
            (back, " < ", self.hist_idx > 0),
            (fwd, " > ", self.hist_idx + 1 < self.history.len()),
            (reload, " Rld ", true),
            (home, " Home", true),
            (go, " Go ", true),
        ] {
            let bg = if en { C_BTN } else { 0x232630 };
            let fg = if en { C_BTN_TEXT } else { 0x6D7382 };
            cv.fill_rounded(r.x, r.y, r.w, r.h, 4, bg);
            cv.rect_outline(r.x, r.y, r.w, r.h, C_BORDER);
            let tx = r.x + (r.w - label.len() as i32 * 8) / 2;
            cv.text(tx.max(r.x + 2), r.y + 5, label, fg);
        }

        cv.fill_rounded(url_box.x, url_box.y, url_box.w, url_box.h, 4, C_URL_BG);
        cv.rect_outline(
            url_box.x,
            url_box.y,
            url_box.w,
            url_box.h,
            if self.url_focused { C_URL_FOCUSED } else { C_BORDER },
        );
        let max_url_chars = ((url_box.w - 16) / 8).max(4) as usize;
        let display_url = if self.url_input.chars().count() > max_url_chars && self.url_focused {
            let skip = self.url_input.chars().count() - max_url_chars;
            self.url_input.chars().skip(skip).collect::<String>()
        } else {
            self.url_input.clone()
        };
        cv.text_clip(url_box.x + 8, url_box.y + 5, &display_url, 0xF2F4F8, max_url_chars);
        if self.url_focused {
            let cx = url_box.x + 8 + display_url.chars().count() as i32 * 8;
            if cx + 2 < url_box.right() {
                cv.fill_rect(cx, url_box.y + 4, 2, 18, C_URL_FOCUSED);
            }
        }

        // Document viewport
        let view_top = TOOLBAR_H;
        let view_h = (h - TOOLBAR_H - STATUS_H).max(40);
        cv.fill_rect(0, view_top, w, view_h, C_PAGE_BG);

        self.links.clear();
        self.http_retry_btn = None;
        let mut y = view_top + 16 - self.scroll_y;
        let pad_x = 18i32;

        if self.http_retry_url.is_some() {
            let btn = Rect::new(pad_x, y, 220, 28);
            if btn.bottom() > view_top && btn.y < view_top + view_h {
                cv.fill_rounded(btn.x, btn.y, btn.w, btn.h, 4, C_LINK);
                cv.text(btn.x + 12, btn.y + 6, "Try plain HTTP (http://)", 0xFFFFFF);
                self.http_retry_btn = Some(btn);
            }
            y += 38;
        }

        for line in &self.doc_lines {
            let lh = line_height(line);
            if y + lh >= view_top && y < view_top + view_h {
                if line.is_rule {
                    cv.fill_rect(pad_x, y + 4, (w - pad_x * 2).max(40), 1, C_RULE);
                } else {
                    let is_code = line.spans.first().map_or(false, |s| s.style == LineStyle::Code);
                    if is_code {
                        cv.fill_rect(pad_x + line.indent - 4, y - 1, (w - pad_x * 2 - line.indent).max(40), lh + 2, C_CODE_BG);
                    }
                    let mut x = pad_x + line.indent;
                    for sp in &line.spans {
                        let col = match sp.style {
                            LineStyle::H1 => 0x111827,
                            LineStyle::H2 => 0x1E3A5F,
                            LineStyle::Bold => C_INK,
                            LineStyle::Link => C_LINK,
                            LineStyle::Code => 0x2B303B,
                            LineStyle::Body | LineStyle::Rule => C_INK,
                        };
                        let avail = ((w - 20 - x) / 8).max(0) as usize;
                        if avail > 0 && !sp.text.is_empty() {
                            cv.text_clip(x, y, &sp.text, col, avail);
                            let px_w = (sp.text.chars().count().min(avail) as i32) * 8;
                            if sp.style == LineStyle::H1 {
                                cv.fill_rect(x, y + 17, px_w, 2, 0x3A5BA0);
                            } else if sp.style == LineStyle::Link {
                                cv.fill_rect(x, y + 15, px_w, 1, C_LINK);
                                if let Some(ref href) = sp.href {
                                    self.links.push(LinkBox {
                                        rect: Rect::new(x, y, px_w.max(8), 18),
                                        href: href.clone(),
                                    });
                                }
                            }
                            x += px_w;
                        }
                    }
                }
            }
            y += lh + line.gap_after;
        }

        // Scrollbar
        if self.content_h > view_h {
            let sb_x = w - 8;
            cv.fill_rect(sb_x, view_top, 6, view_h, 0xE2E5EE);
            let thumb_h = ((view_h * view_h) / self.content_h.max(1)).clamp(20, view_h);
            let max_s = (self.content_h - view_h).max(1);
            let thumb_y = view_top + ((view_h - thumb_h) * self.scroll_y) / max_s;
            cv.fill_rounded(sb_x + 1, thumb_y, 4, thumb_h, 2, 0x8B95A8);
        }

        // Context menu
        if let Some(mr) = self.menu_rect(w, h) {
            cv.fill_rounded(mr.x, mr.y, mr.w, mr.h, 4, 0x22252E);
            cv.rect_outline(mr.x, mr.y, mr.w, mr.h, C_BORDER);
            for (i, label) in MENU_ITEMS.iter().enumerate() {
                let ry = mr.y + 4 + i as i32 * 24;
                if self.mouse.0 >= mr.x && self.mouse.0 < mr.right() && self.mouse.1 >= ry && self.mouse.1 < ry + 24 {
                    cv.fill_rect(mr.x + 2, ry, mr.w - 4, 24, 0x354B75);
                }
                cv.text(mr.x + 10, ry + 4, label, 0xF0F3F8);
            }
        }

        // Status bar
        let sy = h - STATUS_H;
        cv.fill_rect(0, sy, w, STATUS_H, C_STATUS_BG);
        cv.fill_rect(0, sy, w, 1, C_BORDER);
        let msg = if let Some(ref href) = self.hover_href {
            format!("Link: {}", href)
        } else {
            self.status.clone()
        };
        let fg = if msg.starts_with("Error:") || msg.contains("NOT IMPLEMENTED") {
            0xFF8A82
        } else {
            C_STATUS_FG
        };
        let _ = C_ERR;
        cv.text_clip(10, sy + 4, &msg, fg, ((w - 20) / 8).max(8) as usize);
    }
}

fn line_height(l: &DocLine) -> i32 {
    if l.is_rule {
        10
    } else if l.spans.iter().any(|s| s.style == LineStyle::H1) {
        22
    } else {
        18
    }
}

fn normalize_url(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::from("about:legacyos");
    }
    if s.starts_with("http://") || s.starts_with("https://") || s.starts_with("file://") || s.starts_with("about:") {
        return String::from(s);
    }
    if s.starts_with('/') {
        return format!("file://{}", s);
    }
    format!("http://{}", s)
}

fn resolve_href(base_url: &str, href: &str) -> String {
    let h = href.trim();
    if h.starts_with("http://") || h.starts_with("https://") || h.starts_with("file://") || h.starts_with("about:") {
        return String::from(h);
    }
    if h.starts_with("//") {
        return format!("http:{}", h);
    }
    if let Some(rest) = base_url.strip_prefix("http://") {
        let host = rest.split('/').next().unwrap_or("");
        if h.starts_with('/') {
            return format!("http://{}{}", host, h);
        }
        if let Some(slash) = rest.rfind('/') {
            return format!("http://{}/{}", &rest[..slash], h);
        }
        return format!("http://{}/{}", host, h);
    }
    if let Some(path) = base_url.strip_prefix("file://") {
        if h.starts_with('/') {
            return format!("file://{}", h);
        }
        let dir = path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        return format!("file://{}/{}", dir, h);
    }
    String::from(h)
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let b = s.as_bytes();
    while i < b.len() {
        if b[i] == b'&' {
            if let Some(rel) = s[i..].find(';') {
                if rel <= 10 {
                    let ent = &s[i + 1..i + rel];
                    let rep = match ent {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" | "#39" => Some('\''),
                        "nbsp" => Some(' '),
                        _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
                        _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
                        _ => None,
                    };
                    if let Some(ch) = rep {
                        out.push(ch);
                        i += rel + 1;
                        continue;
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn extract_html_title(html: &str) -> Option<String> {
    let low = html.to_ascii_lowercase();
    let start = low.find("<title")?;
    let after_open = low[start..].find('>')? + start + 1;
    let end = low[after_open..].find("</title>")? + after_open;
    let t = decode_entities(html[after_open..end].trim());
    if t.is_empty() { None } else { Some(t) }
}

fn attr_value(tag_body: &str, attr_name: &str) -> Option<String> {
    let low = tag_body.to_ascii_lowercase();
    let idx = low.find(attr_name)?;
    let rest = tag_body[idx + attr_name.len()..].trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    if let Some(r) = rest.strip_prefix('"') {
        let end = r.find('"')?;
        Some(String::from(&r[..end]))
    } else if let Some(r) = rest.strip_prefix('\'') {
        let end = r.find('\'')?;
        Some(String::from(&r[..end]))
    } else {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        Some(String::from(&rest[..end]))
    }
}

fn parse_html_to_lines(html: &str, max_cols: usize, base_url: &str) -> Vec<DocLine> {
    let mut lines: Vec<DocLine> = Vec::new();
    let mut cur_spans: Vec<Span> = Vec::new();
    let mut cur_col = 0usize;
    let mut indent = 0i32;
    let mut style_stack: Vec<LineStyle> = vec![LineStyle::Body];
    let mut href_stack: Vec<Option<String>> = Vec::new();
    let mut in_pre = false;
    let mut skip_depth = 0usize;

    let flush = |lines: &mut Vec<DocLine>, spans: &mut Vec<Span>, col: &mut usize, ind: i32, gap: i32| {
        if !spans.is_empty() {
            lines.push(DocLine {
                spans: core::mem::take(spans),
                indent: ind,
                gap_after: gap,
                is_rule: false,
            });
            *col = 0;
        }
    };

    let push_word = |word: &str,
                     style: LineStyle,
                     href: &Option<String>,
                     lines: &mut Vec<DocLine>,
                     spans: &mut Vec<Span>,
                     col: &mut usize,
                     ind: i32| {
        if word.is_empty() {
            return;
        }
        let wlen = word.chars().count();
        let eff_cols = max_cols.saturating_sub((ind / 8) as usize).max(16);
        if *col > 0 && *col + 1 + wlen > eff_cols {
            lines.push(DocLine {
                spans: core::mem::take(spans),
                indent: ind,
                gap_after: 2,
                is_rule: false,
            });
            *col = 0;
        }
        if *col > 0 && word != "," && word != "." && word != ":" && word != ";" {
            if let Some(last) = spans.last_mut() {
                if last.style == style && last.href == *href {
                    last.text.push(' ');
                    *col += 1;
                } else {
                    spans.push(Span { text: String::from(" "), style, href: href.clone() });
                    *col += 1;
                }
            }
        }
        if let Some(last) = spans.last_mut() {
            if last.style == style && last.href == *href {
                last.text.push_str(word);
                *col += wlen;
                return;
            }
        }
        spans.push(Span { text: String::from(word), style, href: href.clone() });
        *col += wlen;
    };

    let b = html.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'<' {
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                }
            }
            if let Some(end) = html[i..].find('>') {
                let raw_tag = html[i + 1..i + end].trim();
                let tag_low = raw_tag.to_ascii_lowercase();
                let closing = tag_low.starts_with('/');
                let name = tag_low
                    .trim_start_matches('/')
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()
                    .unwrap_or("");
                match name {
                    "script" | "style" | "head" | "title" => {
                        if closing {
                            skip_depth = skip_depth.saturating_sub(1);
                        } else if !tag_low.ends_with('/') {
                            skip_depth += 1;
                        }
                    }
                    _ if skip_depth > 0 => {}
                    "br" => flush(&mut lines, &mut cur_spans, &mut cur_col, indent, 2),
                    "hr" => {
                        flush(&mut lines, &mut cur_spans, &mut cur_col, indent, 4);
                        lines.push(DocLine { spans: Vec::new(), indent: 0, gap_after: 6, is_rule: true });
                    }
                    "h1" => {
                        flush(&mut lines, &mut cur_spans, &mut cur_col, indent, 6);
                        if closing { style_stack.pop(); } else { style_stack.push(LineStyle::H1); }
                    }
                    "h2" | "h3" | "h4" => {
                        flush(&mut lines, &mut cur_spans, &mut cur_col, indent, 5);
                        if closing { style_stack.pop(); } else { style_stack.push(LineStyle::H2); }
                    }
                    "p" | "div" | "section" | "article" | "tr" => {
                        flush(&mut lines, &mut cur_spans, &mut cur_col, indent, 6);
                    }
                    "li" => {
                        flush(&mut lines, &mut cur_spans, &mut cur_col, indent, 3);
                        if !closing {
                            indent = 16;
                            cur_spans.push(Span { text: String::from("* "), style: LineStyle::Bold, href: None });
                            cur_col = 2;
                        } else {
                            indent = 0;
                        }
                    }
                    "ul" | "ol" => {
                        flush(&mut lines, &mut cur_spans, &mut cur_col, indent, 4);
                        if closing { indent = 0; }
                    }
                    "b" | "strong" => {
                        if closing { style_stack.pop(); } else { style_stack.push(LineStyle::Bold); }
                    }
                    "code" | "pre" => {
                        if name == "pre" {
                            flush(&mut lines, &mut cur_spans, &mut cur_col, indent, 4);
                            in_pre = !closing;
                        }
                        if closing { style_stack.pop(); } else { style_stack.push(LineStyle::Code); }
                    }
                    "a" => {
                        if closing {
                            if style_stack.last() == Some(&LineStyle::Link) { style_stack.pop(); }
                            href_stack.pop();
                        } else if let Some(h) = attr_value(raw_tag, "href") {
                            style_stack.push(LineStyle::Link);
                            href_stack.push(Some(resolve_href(base_url, &h)));
                        }
                    }
                    _ => {}
                }
                i += end + 1;
                continue;
            }
        }
        let next_tag = html[i..].find('<').map(|p| i + p).unwrap_or(b.len());
        let txt = decode_entities(&html[i..next_tag]);
        i = next_tag;
        if skip_depth > 0 {
            continue;
        }
        let style = *style_stack.last().unwrap_or(&LineStyle::Body);
        let href = href_stack.last().cloned().flatten();
        if in_pre {
            for raw_l in txt.split('\n') {
                let clean = raw_l.trim_end_matches('\r');
                lines.push(DocLine {
                    spans: vec![Span { text: String::from(clean), style: LineStyle::Code, href: None }],
                    indent: indent + 8,
                    gap_after: 1,
                    is_rule: false,
                });
            }
        } else {
            for word in txt.split_whitespace() {
                push_word(word, style, &href, &mut lines, &mut cur_spans, &mut cur_col, indent);
            }
        }
    }
    flush(&mut lines, &mut cur_spans, &mut cur_col, indent, 4);
    lines
}

fn build_home_html() -> String {
    let net_info = if let Some(s) = crate::net::snapshot() {
        format!(
            "NIC: {} ({}) | Link: {} | IPv4: {} | GW: {} | DNS: {}",
            s.ifname,
            s.driver_name,
            if s.link_up { "UP" } else { "DOWN" },
            crate::net::format_ipv4(s.ip),
            crate::net::format_ipv4(s.gateway),
            crate::net::format_ipv4(s.dns),
        )
    } else {
        String::from("NIC: probing or not configured — open about:net for details")
    };
    format!(
        "<html><head><title>Browsy Start</title></head><body>\
        <h1>Browsy Web Browser - LegacyOS</h1>\
        <p>Native HTTP/1.0, DNS, and local VFS HTML viewer running directly inside the LegacyOS kernel stack.</p>\
        <p><b>Live Network:</b> {}</p>\
        <hr/>\
        <h2>Bookmarks & Live Targets</h2>\
        <ul>\
        <li><a href=\"http://example.com/\">http://example.com/</a> (Plain HTTP test domain)</li>\
        <li><a href=\"http://neverssl.com/\">http://neverssl.com/</a> (HTTP-only web test)</li>\
        <li><a href=\"http://info.cern.ch/\">http://info.cern.ch/</a> (First HTTP website)</li>\
        <li><a href=\"about:net\">about:net</a> (Live Ethernet / DHCP / IPv4 Diagnostics)</li>\
        <li><a href=\"file:///etc/motd\">file:///etc/motd</a> (Local VFS MOTD)</li>\
        <li><a href=\"file:///etc/rc.conf\">file:///etc/rc.conf</a> (System Configuration)</li>\
        </ul>\
        <hr/>\
        <h2>Shortcuts</h2>\
        <pre>Ctrl+L : Focus URL bar   |   Mouse Wheel / PgUp / PgDn : Scroll\nBackspace : Back         |   Right-Click : Browser Menu</pre>\
        </body></html>",
        escape_html(&net_info)
    )
}

fn build_net_html() -> String {
    let hw = crate::hal::probe_network_hardware();
    if let Some(s) = crate::net::snapshot() {
        format!(
            "<html><head><title>about:net</title></head><body>\
            <h1>Network Diagnostics (Live)</h1>\
            <p><b>Interface:</b> {} ({})</p>\
            <p><b>MAC Address:</b> {}</p>\
            <p><b>Carrier Link:</b> {} ({} Mbps {})</p>\
            <p><b>IPv4 Address:</b> {} / {}</p>\
            <p><b>Gateway:</b> {} | <b>DNS:</b> {}</p>\
            <p><b>DHCP Lease:</b> {} | <b>Frames:</b> TX={} RX={}</p>\
            <hr/>\
            <p><a href=\"http://example.com/\">Test http://example.com/</a> | <a href=\"about:legacyos\">Home</a></p>\
            </body></html>",
            escape_html(s.ifname),
            escape_html(s.driver_name),
            crate::net::format_mac(s.mac),
            if s.link_up { "UP" } else { "DOWN" },
            s.speed_mbps,
            if s.full_duplex { "Full-Duplex" } else { "Half-Duplex" },
            crate::net::format_ipv4(s.ip),
            crate::net::format_ipv4(s.mask),
            crate::net::format_ipv4(s.gateway),
            crate::net::format_ipv4(s.dns),
            if s.dhcp_leased { "Active" } else { "None/Static" },
            s.tx_frames,
            s.rx_frames,
        )
    } else {
        format!(
            "<html><head><title>about:net</title></head><body>\
            <h1>Network Hardware Probe</h1>\
            <p><b>Detected Ethernet:</b> {} ({})</p>\
            <p><b>Note:</b> Run 'ifconfig dhcp' in Terminal or open About Hub -&gt; Re-run Net DHCP if no IP is assigned.</p>\
            <p><a href=\"about:legacyos\">Home</a></p>\
            </body></html>",
            escape_html(hw.ethernet_name),
            if hw.ethernet_up { "Link UP" } else { "Link DOWN" },
        )
    }
}
