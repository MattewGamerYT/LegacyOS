#![no_std]

//! LegacyOS Compositor Primitives & Live In-OS Theme Engine (`liblegacy_ui.kl`).

use legacy_lib_gfx::{fill_rect_alpha, fill_rect_fast, SurfaceDesc};

pub const UI_ABI_VERSION: u32 = 0x0001_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsoleTheme {
    pub name: &'static str,
    pub fg: u32,
    pub bg: u32,
    pub header_fg: u32,
    pub header_bg: u32,
    pub accent: u32,
    pub panel_bg: u32,
}

pub const THEME_NORD: ConsoleTheme = ConsoleTheme {
    name: "nord",
    fg: 0x00_D8DEE9,
    bg: 0x00_090D16,
    header_fg: 0x00_E5E9F0,
    header_bg: 0x00_131B2E,
    accent: 0x00_38BDF8,
    panel_bg: 0x00_111827,
};

pub const THEME_MIDNIGHT: ConsoleTheme = ConsoleTheme {
    name: "midnight",
    fg: 0x00_E2E8F0,
    bg: 0x00_05050A,
    header_fg: 0x00_F8FAFC,
    header_bg: 0x00_1E1B4B,
    accent: 0x00_818CF8,
    panel_bg: 0x00_0F172A,
};

pub const THEME_AMBER: ConsoleTheme = ConsoleTheme {
    name: "amber",
    fg: 0x00_FBBF24,
    bg: 0x00_0C0802,
    header_fg: 0x00_FEF3C7,
    header_bg: 0x00_291A05,
    accent: 0x00_F59E0B,
    panel_bg: 0x00_1C1304,
};

pub const THEME_CRIMSON: ConsoleTheme = ConsoleTheme {
    name: "crimson",
    fg: 0x00_F1F5F9,
    bg: 0x00_12070B,
    header_fg: 0x00_FFE4E6,
    header_bg: 0x00_3B0A1A,
    accent: 0x00_FB7185,
    panel_bg: 0x00_1F0D14,
};

pub const THEME_OCEAN: ConsoleTheme = ConsoleTheme {
    name: "ocean",
    fg: 0x00_CFFAFE,
    bg: 0x00_04151F,
    header_fg: 0x00_ECFEFF,
    header_bg: 0x00_0B3948,
    accent: 0x00_2DD4BF,
    panel_bg: 0x00_082836,
};

pub const THEME_FREEBSD_VT: ConsoleTheme = ConsoleTheme {
    name: "legacy-vt",
    fg: 0x00_D4D4D4,
    bg: 0x00_000000,
    header_fg: 0x00_FFFFFF,
    header_bg: 0x00_000000,
    accent: 0x00_E5E5E5,
    panel_bg: 0x00_111318,
};

pub const BUILTIN_THEMES: [ConsoleTheme; 6] = [
    THEME_FREEBSD_VT,
    THEME_NORD,
    THEME_MIDNIGHT,
    THEME_AMBER,
    THEME_CRIMSON,
    THEME_OCEAN,
];

pub fn theme_by_name(name: &str) -> Option<ConsoleTheme> {
    if name.eq_ignore_ascii_case("freebsd-vt") || name.eq_ignore_ascii_case("classic") {
        return Some(THEME_FREEBSD_VT);
    }
    BUILTIN_THEMES
        .iter()
        .copied()
        .find(|t| t.name.eq_ignore_ascii_case(name))
}

#[derive(Debug, Clone, Copy)]
pub struct UiRect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl UiRect {
    pub const fn new(x: usize, y: usize, w: usize, h: usize) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, px: usize, py: usize) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

/// Draws a crisp 1-2px border around a rectangular UI panel.
///
/// # Safety
/// `surf.ptr` must point to valid 32-bpp framebuffer memory.
pub unsafe fn draw_rect_border(surf: &SurfaceDesc, r: UiRect, color: u32, thickness: usize) {
    if r.w == 0 || r.h == 0 || thickness == 0 {
        return;
    }
    fill_rect_fast(surf, r.x, r.y, r.w, thickness, color);
    fill_rect_fast(surf, r.x, r.y + r.h.saturating_sub(thickness), r.w, thickness, color);
    fill_rect_fast(surf, r.x, r.y, thickness, r.h, color);
    fill_rect_fast(surf, r.x + r.w.saturating_sub(thickness), r.y, thickness, r.h, color);
}

/// Draws a filled glass panel with subtle alpha sheen and border.
///
/// # Safety
/// `surf.ptr` must point to valid 32-bpp framebuffer memory.
pub unsafe fn draw_glass_panel(
    surf: &SurfaceDesc,
    r: UiRect,
    bg_color: u32,
    border_color: u32,
    sheen_alpha: u8,
) {
    fill_rect_fast(surf, r.x, r.y, r.w, r.h, bg_color);
    fill_rect_alpha(surf, r.x + 1, r.y + 1, r.w.saturating_sub(2), 26.min(r.h), 0x00_FFFFFF, sheen_alpha);
    draw_rect_border(surf, r, border_color, 1);
}

#[no_mangle]
pub extern "C" fn ui_abi_version() -> u32 {
    UI_ABI_VERSION
}
