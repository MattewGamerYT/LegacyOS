//! Accessibility runtime: persisted settings plus the live input filters that apply them.

use super::settings::{cfg_get, cfg_set, cfg_u32};
use alloc::string::ToString;
use legacy_lib_a11y::{KeyRepeat, ModKey, PointerFilter, Settings, SlowKeys, StickyKeys};

pub fn load() -> Settings {
    let b = |k: &str, d: bool| cfg_get(k).map(|v| v.trim() == "1").unwrap_or(d);
    let d = Settings::default();
    Settings {
        sticky_keys: b("a11y_sticky", d.sticky_keys),
        slow_keys_ms: cfg_u32("a11y_slow_ms", d.slow_keys_ms as u32) as u16,
        repeat_enabled: b("a11y_repeat", d.repeat_enabled),
        repeat_delay_ms: cfg_u32("a11y_repeat_delay", d.repeat_delay_ms as u32) as u16,
        repeat_rate_hz: cfg_u32("a11y_repeat_rate", d.repeat_rate_hz as u32) as u8,
        pointer_speed: cfg_u32("a11y_ptr_speed", d.pointer_speed as u32) as u16,
        pointer_accel: b("a11y_ptr_accel", d.pointer_accel),
        swap_buttons: b("a11y_swap", d.swap_buttons),
        cursor_scale: cfg_u32("a11y_cursor", d.cursor_scale as u32) as u16,
        ui_scale: cfg_u32("a11y_ui_scale", d.ui_scale as u32) as u16,
        high_contrast: b("a11y_contrast", d.high_contrast),
        reduce_motion: b("a11y_motion", d.reduce_motion),
        mono_audio: b("a11y_mono", d.mono_audio),
        flash_on_alert: b("a11y_flash", d.flash_on_alert),
    }
    .clamped()
}

pub fn save(s: &Settings) {
    let f = |v: bool| if v { "1" } else { "0" };
    cfg_set("a11y_sticky", f(s.sticky_keys));
    cfg_set("a11y_slow_ms", &s.slow_keys_ms.to_string());
    cfg_set("a11y_repeat", f(s.repeat_enabled));
    cfg_set("a11y_repeat_delay", &s.repeat_delay_ms.to_string());
    cfg_set("a11y_repeat_rate", &s.repeat_rate_hz.to_string());
    cfg_set("a11y_ptr_speed", &s.pointer_speed.to_string());
    cfg_set("a11y_ptr_accel", f(s.pointer_accel));
    cfg_set("a11y_swap", f(s.swap_buttons));
    cfg_set("a11y_cursor", &s.cursor_scale.to_string());
    cfg_set("a11y_ui_scale", &s.ui_scale.to_string());
    cfg_set("a11y_contrast", f(s.high_contrast));
    cfg_set("a11y_motion", f(s.reduce_motion));
    cfg_set("a11y_mono", f(s.mono_audio));
    cfg_set("a11y_flash", f(s.flash_on_alert));
}

/// Live filters. Owned by the shell; rebuilt when settings change.
pub struct Filters {
    pub settings: Settings,
    pub sticky: StickyKeys,
    pub repeat: KeyRepeat,
    pub slow: SlowKeys,
    pub pointer: PointerFilter,
}

impl Filters {
    pub fn new(settings: Settings) -> Self {
        Self { settings, sticky: StickyKeys::new(), repeat: KeyRepeat::new(), slow: SlowKeys::new(), pointer: PointerFilter::new() }
    }

    pub fn set(&mut self, s: Settings) {
        let s = s.clamped();
        if !s.sticky_keys {
            self.sticky.clear();
        }
        self.settings = s;
    }
}

/// Maps a PS/2 set-1 scancode to a modifier, if it is one.
pub fn modifier_of(scancode: u8, extended: bool) -> Option<ModKey> {
    match (scancode, extended) {
        (0x2A, false) | (0x36, false) => Some(ModKey::Shift),
        (0x1D, _) => Some(ModKey::Ctrl),
        (0x38, _) => Some(ModKey::Alt),
        _ => None,
    }
}

/// Keys that must never auto-repeat: modifiers and locks.
pub fn is_repeatable(scancode: u8, extended: bool) -> bool {
    modifier_of(scancode, extended).is_none() && !matches!((scancode, extended), (0x3A, false) | (0x45, false) | (0x46, false) | (0x5B, true) | (0x5C, true))
}
