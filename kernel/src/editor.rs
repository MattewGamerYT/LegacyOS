use alloc::format;
use alloc::string::String;
use legacy_lib_cfg::get_kv_value;
use legacy_lib_gfx::{fill_rect_fast, SurfaceDesc};
use legacy_lib_tui::TextEditorDoc;
use legacy_lib_ui::theme_by_name;

use crate::arch::{
    drain_input_buffers, is_raw_key_mode, pop_key_event, set_raw_key_mode, KEY_CTRL_S, KEY_CTRL_X,
    KEY_DOWN, KEY_ESC, KEY_LEFT, KEY_RIGHT, KEY_UP,
};
use crate::fb_console::{self, draw_text_on_surface, CELL_H, CELL_W};
use crate::gfx;
use crate::vfs::VFS;

/// Launches a full-screen interactive in-OS editor (`nano <path>`) directly on the framebuffer.
pub fn run_text_editor(path: &str) {
    let Some(geom) = gfx::geometry() else {
        crate::kprintln!("[editor] Framebuffer required for interactive nano editor.");
        return;
    };
    if geom.bpp < 32 {
        crate::kprintln!("[editor] Requires 32-bpp framebuffer.");
        return;
    }

    let initial = {
        let vfs = VFS.lock();
        match vfs.read(path) {
            Some(bytes) => match core::str::from_utf8(&bytes) {
                Ok(s) => String::from(s),
                Err(_) => {
                    crate::kprintln!("[editor] '{}' is a binary file; cannot edit as UTF-8 text.", path);
                    return;
                }
            },
            None => String::new(),
        }
    };

    let mut doc = TextEditorDoc::from_str(&initial);
    let mut status_msg = String::from("Ctrl+S: Save to VFS | Ctrl+X / Esc: Exit | Arrows: Move");

    let surf = SurfaceDesc {
        ptr: geom.addr as *mut u32,
        width: geom.width,
        height: geom.height,
        pitch_pixels: geom.pitch_bytes / 4,
    };

    let was_raw = is_raw_key_mode();
    set_raw_key_mode(false);
    drain_input_buffers();
    fb_console::mark_tui_framebuffer_used();

    let visible_rows = ((geom.height.saturating_sub(CELL_H * 3)) / CELL_H).max(4);
    let max_cols = ((geom.width.saturating_sub(CELL_W * 6)) / CELL_W).max(16);

    loop {
        doc.ensure_visible(visible_rows);
        render_editor(&surf, path, &doc, visible_rows, max_cols, &status_msg);

        let ev = loop {
            if let Some(k) = pop_key_event() {
                break k;
            }
            x86_64::instructions::hlt();
        };

        match ev {
            KEY_ESC | KEY_CTRL_X => break,
            KEY_CTRL_S => {
                let saved = doc.serialize();
                VFS.lock().write(path, saved.as_bytes().to_vec());
                let _ = crate::persist::sync_vfs();
                doc.dirty = false;
                if path == "/etc/rc.conf" {
                    if let Some(host) = get_kv_value(&saved, "hostname") {
                        fb_console::set_hostname(&host);
                    }
                    if let Some(tname) = get_kv_value(&saved, "console_theme") {
                        if let Some(theme) = theme_by_name(&tname) {
                            fb_console::apply_theme(theme);
                        }
                    }
                    if let Some(km) = get_kv_value(&saved, "keymap") {
                        let _ = crate::arch::set_keymap(&km);
                    }
                    status_msg = format!("Saved {} ({} B) & applied live!", path, saved.len());
                } else {
                    status_msg = format!("Saved {} ({} B) to kernel VFS.", path, saved.len());
                }
            }
            KEY_UP => doc.move_up(),
            KEY_DOWN => doc.move_down(),
            KEY_LEFT => doc.move_left(),
            KEY_RIGHT => doc.move_right(),
            b'\n' => doc.insert_newline(),
            b'\x08' => doc.backspace(),
            b'\t' => {
                doc.insert_char(' ');
                doc.insert_char(' ');
            }
            c if (0x20..=0x7E).contains(&c) => {
                doc.insert_char(c as char);
            }
            _ => {}
        }
    }

    set_raw_key_mode(was_raw);
    drain_input_buffers();
    fb_console::restore_console_view();
}

fn render_editor(
    surf: &SurfaceDesc,
    path: &str,
    doc: &TextEditorDoc,
    visible_rows: usize,
    max_cols: usize,
    status_msg: &str,
) {
    let theme = fb_console::current_theme();
    unsafe {
        fill_rect_fast(surf, 0, 0, surf.width, surf.height, theme.bg);
        // Header bar
        fill_rect_fast(surf, 0, 0, surf.width, CELL_H + 6, theme.header_bg);
        let mod_flag = if doc.dirty { " [Modified]" } else { "" };
        let hdr = format!(
            " LegacyOS Nano (liblegacy_tui.kl) | File: {}{} | Ln {}/{} Col {} ",
            path,
            mod_flag,
            doc.cursor_row + 1,
            doc.lines.len(),
            doc.cursor_col + 1
        );
        draw_text_on_surface(surf, CELL_W, 3, &hdr, theme.header_fg, None);

        // Text lines
        for screen_r in 0..visible_rows {
            let doc_r = doc.scroll_row + screen_r;
            let py = (screen_r + 1) * CELL_H + 8;
            if doc_r < doc.lines.len() {
                let lnum = format!("{:3} ", doc_r + 1);
                draw_text_on_surface(surf, 4, py, &lnum, theme.accent, None);

                let line_str = &doc.lines[doc_r];
                let view: String = line_str.chars().take(max_cols).collect();
                draw_text_on_surface(surf, CELL_W * 5, py, &view, theme.fg, None);

                if doc_r == doc.cursor_row {
                    let cx = CELL_W * (5 + doc.cursor_col.min(max_cols));
                    let ch_at = line_str
                        .as_bytes()
                        .get(doc.cursor_col)
                        .copied()
                        .unwrap_or(b' ');
                    let mut one = [ch_at];
                    if let Ok(s) = core::str::from_utf8(&mut one) {
                        draw_text_on_surface(surf, cx, py, s, theme.bg, Some(theme.accent));
                    }
                }
            } else {
                draw_text_on_surface(surf, 12, py, "~", theme.accent, None);
            }
        }

        // Footer bar
        let foot_y = surf.height.saturating_sub(CELL_H + 8);
        fill_rect_fast(surf, 0, foot_y, surf.width, CELL_H + 8, theme.header_bg);
        draw_text_on_surface(surf, CELL_W, foot_y + 4, status_msg, theme.header_fg, None);
    }
}
