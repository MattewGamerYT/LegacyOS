//! Dock/launcher icon artwork, drawn procedurally at 24x24 into the compositor backbuffer.
//! Every icon is plain geometry (no bitmaps embedded), in the flat coloured-tile style of Orbital.

use super::render::Renderer;
use legacy_lib_wayland::Rect;

pub const ICON: i32 = 24;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Logo,
    Terminal,
    Files,
    Editor,
    Browsy,
    GpuTest,
    Monitor,
    Settings,
    About,
    Calc,
}

pub fn icon_for(app_id: &str) -> Icon {
    match app_id {
        "terminal" => Icon::Terminal,
        "files" => Icon::Files,
        "editor" => Icon::Editor,
        "browsy" => Icon::Browsy,
        "gputest" => Icon::GpuTest,
        "monitor" => Icon::Monitor,
        "settings" => Icon::Settings,
        "calc" => Icon::Calc,
        _ => Icon::About,
    }
}

fn px(r: &mut Renderer, c: &Rect, x: i32, y: i32, w: i32, h: i32, col: u32) {
    r.fill_rect_pub(Rect::new(x, y, w, h), c, col);
}

pub fn draw(r: &mut Renderer, clip: &Rect, icon: Icon, x: i32, y: i32) {
    let c = clip;
    match icon {
        Icon::Logo => {
            // Round badge: light ring, dark centre, "OS" monogram.
            r.fill_rounded_pub(Rect::new(x - 1, y - 1, 26, 26), 13, c, 0xF2F2F2, 255);
            r.fill_rounded_pub(Rect::new(x + 1, y + 1, 22, 22), 11, c, 0x1C1C1E, 255);
            // "OS" monogram: an O ring and an S built from two arcs.
            r.fill_rounded_pub(Rect::new(x + 4, y + 7, 9, 10), 4, c, 0xF2F2F2, 255);
            r.fill_rounded_pub(Rect::new(x + 6, y + 9, 5, 6), 2, c, 0x1C1C1E, 255);
            px(r, c, x + 14, y + 7, 6, 2, 0xF2F2F2);
            px(r, c, x + 14, y + 7, 2, 5, 0xF2F2F2);
            px(r, c, x + 14, y + 11, 6, 2, 0xF2F2F2);
            px(r, c, x + 18, y + 11, 2, 6, 0xF2F2F2);
            px(r, c, x + 14, y + 15, 6, 2, 0xF2F2F2);
        }
        Icon::Terminal => {
            r.fill_rounded_pub(Rect::new(x, y, 24, 24), 4, c, 0x26262A, 255);
            px(r, c, x + 4, y + 8, 2, 2, 0xF2F2F2);
            px(r, c, x + 6, y + 10, 2, 2, 0xF2F2F2);
            px(r, c, x + 4, y + 12, 2, 2, 0xF2F2F2);
            px(r, c, x + 10, y + 15, 8, 2, 0xF2F2F2);
        }
        Icon::Files => {
            r.fill_rounded_pub(Rect::new(x, y + 2, 24, 20), 3, c, 0xD98BC0, 255);
            px(r, c, x, y + 2, 10, 4, 0xD98BC0);
            r.fill_rounded_pub(Rect::new(x + 1, y + 7, 22, 14), 2, c, 0xE8A8D4, 255);
        }
        Icon::Editor => {
            r.fill_rounded_pub(Rect::new(x + 3, y, 18, 24), 3, c, 0xB9C8F2, 255);
            for i in 0..5 {
                px(r, c, x + 7, y + 5 + i * 3, 10, 1, 0x56649A);
            }
        }
        Icon::Browsy => {
            r.fill_rounded_pub(Rect::new(x, y, 24, 24), 12, c, 0x2A78E4, 255);
            r.fill_rounded_pub(Rect::new(x + 3, y + 3, 18, 18), 9, c, 0x54A5FF, 255);
            px(r, c, x + 3, y + 11, 18, 2, 0xE8F3FF);
            px(r, c, x + 11, y + 3, 2, 18, 0xE8F3FF);
            r.fill_rounded_pub(Rect::new(x + 7, y + 7, 10, 10), 5, c, 0x1D54B5, 255);
            r.fill_rounded_pub(Rect::new(x + 9, y + 9, 6, 6), 3, c, 0x8CE3B8, 255);
        }
        Icon::GpuTest => {
            r.fill_rounded_pub(Rect::new(x, y, 24, 24), 5, c, 0x252A38, 255);
            px(r, c, x + 6, y + 5, 12, 4, 0x58D1FF);
            px(r, c, x + 4, y + 9, 8, 10, 0x3A9CE8);
            px(r, c, x + 12, y + 9, 8, 10, 0x7A68F0);
            px(r, c, x + 9, y + 11, 6, 5, 0xFFE073);
        }
        Icon::Monitor => {
            r.fill_rounded_pub(Rect::new(x, y, 24, 24), 5, c, 0x3A3A40, 255);
            px(r, c, x + 4, y + 14, 3, 6, 0x5DD28A);
            px(r, c, x + 9, y + 8, 3, 12, 0x5DD28A);
            px(r, c, x + 14, y + 11, 3, 9, 0x5DD28A);
            px(r, c, x + 19, y + 5, 2, 15, 0x5DD28A);
        }
        Icon::Settings => {
            r.fill_rounded_pub(Rect::new(x, y, 24, 24), 12, c, 0xF29D3D, 255);
            r.fill_rounded_pub(Rect::new(x + 6, y + 6, 12, 12), 6, c, 0xFFE0B0, 255);
            r.fill_rounded_pub(Rect::new(x + 9, y + 9, 6, 6), 3, c, 0xF29D3D, 255);
            for (dx, dy) in [(10, 0), (10, 20), (0, 10), (20, 10)] {
                px(r, c, x + dx, y + dy, 4, 4, 0xF29D3D);
            }
        }
        Icon::Calc => {
            r.fill_rounded_pub(Rect::new(x + 1, y, 22, 24), 3, c, 0xE9E9EC, 255);
            px(r, c, x + 4, y + 3, 16, 5, 0x3A3A40);
            for row in 0..3 {
                for col in 0..3 {
                    px(r, c, x + 5 + col * 6, y + 11 + row * 4, 4, 3, if col == 2 { 0xF29D3D } else { 0x77777D });
                }
            }
        }
        Icon::About => {
            r.fill_rounded_pub(Rect::new(x, y, 24, 24), 12, c, 0x4C8DFF, 255);
            px(r, c, x + 11, y + 10, 3, 9, 0xFFFFFF);
            px(r, c, x + 11, y + 5, 3, 3, 0xFFFFFF);
        }
    }
}
