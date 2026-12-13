#![no_std]

//! LegacyOS accessibility core (`liblegacy_a11y.kl`): the pure logic behind sticky keys, key
//! auto-repeat, slow keys, pointer acceleration and button swapping. The compositor feeds it raw
//! input and acts on what it returns, so behaviour is identical on every machine and testable
//! without hardware.

pub const A11Y_ABI_VERSION: u32 = 0x0001_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub sticky_keys: bool,
    pub slow_keys_ms: u16,
    pub repeat_enabled: bool,
    pub repeat_delay_ms: u16,
    pub repeat_rate_hz: u8,
    /// 25..=400 (100 = unchanged)
    pub pointer_speed: u16,
    pub pointer_accel: bool,
    pub swap_buttons: bool,
    /// 100, 150, 200, 300 (percent)
    pub cursor_scale: u16,
    /// Scale UI text and widgets: 100, 125, 150, 200.
    pub ui_scale: u16,
    pub high_contrast: bool,
    pub reduce_motion: bool,
    pub mono_audio: bool,
    pub flash_on_alert: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sticky_keys: false,
            slow_keys_ms: 0,
            repeat_enabled: true,
            repeat_delay_ms: 500,
            repeat_rate_hz: 25,
            pointer_speed: 100,
            pointer_accel: true,
            swap_buttons: false,
            cursor_scale: 100,
            ui_scale: 100,
            high_contrast: false,
            reduce_motion: false,
            mono_audio: false,
            flash_on_alert: false,
        }
    }
}

impl Settings {
    pub fn clamped(mut self) -> Self {
        self.slow_keys_ms = self.slow_keys_ms.min(2000);
        self.repeat_delay_ms = self.repeat_delay_ms.clamp(150, 1500);
        self.repeat_rate_hz = self.repeat_rate_hz.clamp(2, 60);
        self.pointer_speed = self.pointer_speed.clamp(25, 400);
        self.cursor_scale = match self.cursor_scale {
            0..=124 => 100,
            125..=174 => 150,
            175..=249 => 200,
            _ => 300,
        };
        self.ui_scale = match self.ui_scale {
            0..=112 => 100,
            113..=137 => 125,
            138..=174 => 150,
            _ => 200,
        };
        self
    }
}

// ------------------------------------------------------------------------ modifier latching

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Latch {
    #[default]
    Off,
    /// Applies to the next non-modifier key only.
    Once,
    /// Pressed twice in a row: stays on until pressed again.
    Locked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModKey {
    Shift,
    Ctrl,
    Alt,
}

/// Sticky keys: a tapped modifier stays active for the next key, a double tap locks it.
#[derive(Debug, Default)]
pub struct StickyKeys {
    shift: Latch,
    ctrl: Latch,
    alt: Latch,
    /// Modifier physically held right now (a held modifier never needs latching).
    held: Mods,
    /// Set when a modifier was used together with another key while held, so releasing it does not latch.
    used_while_held: Mods,
}

impl StickyKeys {
    pub fn new() -> Self {
        Self::default()
    }

    fn slot(&mut self, m: ModKey) -> (&mut Latch, bool, bool) {
        match m {
            ModKey::Shift => (&mut self.shift, self.held.shift, self.used_while_held.shift),
            ModKey::Ctrl => (&mut self.ctrl, self.held.ctrl, self.used_while_held.ctrl),
            ModKey::Alt => (&mut self.alt, self.held.alt, self.used_while_held.alt),
        }
    }

    pub fn modifier_down(&mut self, m: ModKey) {
        match m {
            ModKey::Shift => {
                self.held.shift = true;
                self.used_while_held.shift = false;
            }
            ModKey::Ctrl => {
                self.held.ctrl = true;
                self.used_while_held.ctrl = false;
            }
            ModKey::Alt => {
                self.held.alt = true;
                self.used_while_held.alt = false;
            }
        }
    }

    pub fn modifier_up(&mut self, m: ModKey) {
        let (_, _, used) = self.slot(m);
        let used = used;
        match m {
            ModKey::Shift => self.held.shift = false,
            ModKey::Ctrl => self.held.ctrl = false,
            ModKey::Alt => self.held.alt = false,
        }
        if used {
            return; // it did its job as a normal chord
        }
        let latch = match m {
            ModKey::Shift => &mut self.shift,
            ModKey::Ctrl => &mut self.ctrl,
            ModKey::Alt => &mut self.alt,
        };
        *latch = match *latch {
            Latch::Off => Latch::Once,
            Latch::Once => Latch::Locked,
            Latch::Locked => Latch::Off,
        };
    }

    /// A non-modifier key went down: returns the effective modifiers and consumes one-shot latches.
    pub fn key_down(&mut self) -> Mods {
        let eff = self.effective();
        self.used_while_held = self.held;
        if self.shift == Latch::Once {
            self.shift = Latch::Off;
        }
        if self.ctrl == Latch::Once {
            self.ctrl = Latch::Off;
        }
        if self.alt == Latch::Once {
            self.alt = Latch::Off;
        }
        eff
    }

    pub fn effective(&self) -> Mods {
        Mods {
            shift: self.held.shift || self.shift != Latch::Off,
            ctrl: self.held.ctrl || self.ctrl != Latch::Off,
            alt: self.held.alt || self.alt != Latch::Off,
        }
    }

    /// Latched (not physically held) modifiers, for an on-screen indicator.
    pub fn latched(&self) -> Mods {
        Mods { shift: self.shift != Latch::Off, ctrl: self.ctrl != Latch::Off, alt: self.alt != Latch::Off }
    }

    pub fn is_locked(&self, m: ModKey) -> bool {
        match m {
            ModKey::Shift => self.shift == Latch::Locked,
            ModKey::Ctrl => self.ctrl == Latch::Locked,
            ModKey::Alt => self.alt == Latch::Locked,
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

// ------------------------------------------------------------------------ key auto-repeat

/// Software typematic repeat. Time is in milliseconds from any monotonic clock.
#[derive(Debug, Default)]
pub struct KeyRepeat {
    active: Option<u32>,
    next_at: u64,
    started: bool,
}

impl KeyRepeat {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn press(&mut self, key: u32, now_ms: u64, s: &Settings) {
        self.active = Some(key);
        self.started = false;
        self.next_at = now_ms + s.repeat_delay_ms as u64;
    }

    pub fn release(&mut self, key: u32) {
        if self.active == Some(key) {
            self.active = None;
        }
    }

    pub fn cancel(&mut self) {
        self.active = None;
    }

    /// Returns the key to re-send if a repeat is due, and schedules the next one.
    pub fn poll(&mut self, now_ms: u64, s: &Settings) -> Option<u32> {
        let key = self.active?;
        if !s.repeat_enabled || now_ms < self.next_at {
            return None;
        }
        let interval = (1000 / s.repeat_rate_hz.max(1) as u64).max(1);
        self.started = true;
        // If we fell behind, jump ahead rather than emitting a burst.
        self.next_at = if now_ms > self.next_at + interval * 4 { now_ms + interval } else { self.next_at + interval };
        Some(key)
    }
}

// ------------------------------------------------------------------------ slow keys

/// Slow keys: a key only counts if held for at least `threshold_ms`.
#[derive(Debug, Default)]
pub struct SlowKeys {
    pending: Option<(u32, u64)>,
}

impl SlowKeys {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn press(&mut self, key: u32, now_ms: u64) {
        self.pending = Some((key, now_ms));
    }
    /// Returns the key once it has been held long enough (exactly once).
    pub fn poll(&mut self, now_ms: u64, threshold_ms: u16) -> Option<u32> {
        let (k, t) = self.pending?;
        if now_ms.saturating_sub(t) >= threshold_ms as u64 {
            self.pending = None;
            return Some(k);
        }
        None
    }
    /// Key released: returns `true` if it was released too early (the press is discarded).
    pub fn release(&mut self, key: u32) -> bool {
        if let Some((k, _)) = self.pending {
            if k == key {
                self.pending = None;
                return true;
            }
        }
        false
    }
}

// ------------------------------------------------------------------------ pointer

/// Converts a raw pointer delta to the delta to apply, using speed and an acceleration curve.
/// Carries sub-pixel remainders so slow speeds still move smoothly. Fixed point 24.8.
#[derive(Debug, Default)]
pub struct PointerFilter {
    rem_x: i32,
    rem_y: i32,
}

impl PointerFilter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn apply(&mut self, dx: i32, dy: i32, s: &Settings) -> (i32, i32) {
        let mag = isqrt((dx * dx + dy * dy) as u32) as i32;
        // Acceleration: x1.0 for slow motion rising smoothly to x2.5 for fast flicks.
        let accel_x256 = if s.pointer_accel { 256 + ((mag.min(30) - 3).max(0) * 256 * 3 / 2) / 27 } else { 256 };
        let gain = accel_x256 * s.pointer_speed as i32 / 100; // x256
        let fx = dx * gain + self.rem_x;
        let fy = dy * gain + self.rem_y;
        let (ox, oy) = (fx / 256, fy / 256);
        self.rem_x = fx - ox * 256;
        self.rem_y = fy - oy * 256;
        (ox, oy)
    }
}

fn isqrt(n: u32) -> u32 {
    if n < 2 {
        return n;
    }
    let mut x = n;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    x
}

/// Applies left-handed button mapping to a (left, right, middle) bitmask (bit0=left, bit1=right).
pub fn map_buttons(mask: u8, swap: bool) -> u8 {
    if !swap {
        return mask;
    }
    (mask & 0b100) | ((mask & 1) << 1) | ((mask & 2) >> 1)
}

#[no_mangle]
pub extern "C" fn a11y_abi_version() -> u32 {
    A11Y_ABI_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_clamp() {
        let s = Settings { repeat_delay_ms: 5, repeat_rate_hz: 200, pointer_speed: 9999, cursor_scale: 160, ui_scale: 130, slow_keys_ms: 60000, ..Settings::default() }.clamped();
        assert_eq!((s.repeat_delay_ms, s.repeat_rate_hz, s.pointer_speed, s.cursor_scale, s.ui_scale, s.slow_keys_ms), (150, 60, 400, 150, 125, 2000));
    }

    #[test]
    fn sticky_tap_applies_once() {
        let mut k = StickyKeys::new();
        k.modifier_down(ModKey::Shift);
        k.modifier_up(ModKey::Shift); // tap
        assert_eq!(k.latched(), Mods { shift: true, ..Default::default() });
        assert!(k.key_down().shift); // next key is shifted
        assert!(!k.key_down().shift); // and only that one
    }

    #[test]
    fn sticky_double_tap_locks_and_third_unlocks() {
        let mut k = StickyKeys::new();
        for _ in 0..2 {
            k.modifier_down(ModKey::Ctrl);
            k.modifier_up(ModKey::Ctrl);
        }
        assert!(k.is_locked(ModKey::Ctrl));
        assert!(k.key_down().ctrl && k.key_down().ctrl);
        k.modifier_down(ModKey::Ctrl);
        k.modifier_up(ModKey::Ctrl);
        assert!(!k.effective().ctrl);
    }

    #[test]
    fn held_chord_does_not_latch() {
        let mut k = StickyKeys::new();
        k.modifier_down(ModKey::Ctrl);
        assert!(k.key_down().ctrl); // Ctrl+C style chord
        k.modifier_up(ModKey::Ctrl);
        assert_eq!(k.latched(), Mods::default());
        assert!(!k.key_down().ctrl);
    }

    #[test]
    fn modifiers_combine_independently() {
        let mut k = StickyKeys::new();
        k.modifier_down(ModKey::Ctrl);
        k.modifier_up(ModKey::Ctrl);
        k.modifier_down(ModKey::Alt);
        k.modifier_up(ModKey::Alt);
        let m = k.key_down();
        assert!(m.ctrl && m.alt && !m.shift);
        assert_eq!(k.effective(), Mods::default());
    }

    #[test]
    fn repeat_timing() {
        let s = Settings { repeat_delay_ms: 400, repeat_rate_hz: 20, ..Settings::default() };
        let mut r = KeyRepeat::new();
        r.press(0x1E, 1000, &s);
        assert_eq!(r.poll(1399, &s), None);
        assert_eq!(r.poll(1400, &s), Some(0x1E));
        assert_eq!(r.poll(1449, &s), None);
        assert_eq!(r.poll(1450, &s), Some(0x1E)); // 20 Hz = every 50 ms
        r.release(0x1E);
        assert_eq!(r.poll(5000, &s), None);
    }

    #[test]
    fn repeat_no_burst_after_stall_and_new_key_replaces_old() {
        let s = Settings { repeat_delay_ms: 150, repeat_rate_hz: 50, ..Settings::default() };
        let mut r = KeyRepeat::new();
        r.press(1, 0, &s);
        assert_eq!(r.poll(10_000, &s), Some(1));
        // One poll after a 10 s stall must not owe dozens of repeats.
        assert_eq!(r.poll(10_000, &s), None);
        r.press(2, 10_001, &s);
        r.release(1); // releasing the old key must not stop the new one
        assert_eq!(r.poll(10_200, &s), Some(2));
        let off = Settings { repeat_enabled: false, ..s };
        assert_eq!(r.poll(99_999, &off), None);
    }

    #[test]
    fn slow_keys() {
        let mut sk = SlowKeys::new();
        sk.press(5, 100);
        assert_eq!(sk.poll(250, 300), None);
        assert_eq!(sk.poll(400, 300), Some(5));
        assert_eq!(sk.poll(500, 300), None); // reported exactly once
        sk.press(6, 1000);
        assert!(sk.release(6)); // released early: discarded
        assert!(!sk.release(6));
    }

    #[test]
    fn pointer_speed_and_subpixel_carry() {
        let slow = Settings { pointer_speed: 50, pointer_accel: false, ..Settings::default() };
        let mut f = PointerFilter::new();
        let mut total = 0;
        for _ in 0..10 {
            total += f.apply(1, 0, &slow).0;
        }
        assert_eq!(total, 5); // 10 counts at 50% speed = exactly 5 px, nothing lost
        let fast = Settings { pointer_speed: 200, pointer_accel: false, ..Settings::default() };
        assert_eq!(PointerFilter::new().apply(3, -4, &fast), (6, -8));
    }

    #[test]
    fn pointer_acceleration_curve() {
        let s = Settings::default();
        let slow = PointerFilter::new().apply(2, 0, &s).0;
        let fast = PointerFilter::new().apply(30, 0, &s).0;
        assert_eq!(slow, 2); // gentle motion is 1:1
        assert!(fast > 30 && fast <= 75, "{}", fast); // flicks travel further, bounded at 2.5x
        let off = Settings { pointer_accel: false, ..s };
        assert_eq!(PointerFilter::new().apply(30, 0, &off).0, 30);
    }

    #[test]
    fn button_swap() {
        assert_eq!(map_buttons(0b001, true), 0b010);
        assert_eq!(map_buttons(0b010, true), 0b001);
        assert_eq!(map_buttons(0b111, true), 0b111);
        assert_eq!(map_buttons(0b101, true), 0b110);
        assert_eq!(map_buttons(0b101, false), 0b101);
    }
}
