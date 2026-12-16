//! Display configuration and the output stage between the compositor's render buffer and the
//! real framebuffer. Settings edits a [`DisplayConfig`]; the shell applies it.

use super::settings::{cfg_get, cfg_set_many, cfg_u32};
use alloc::format;
use alloc::string::ToString;
use legacy_lib_display::{validate_size, ColorLut, Grade, Profile, ScaleQuality, PRESETS};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DisplayConfig {
    pub render_w: u32,
    pub render_h: u32,
    pub quality: u8,
    pub refresh_hz: u32,
    pub profile: u8,
    pub brightness: u8,
    pub contrast: u8,
    pub gamma_x100: u16,
    pub temperature: i8,
    pub saturation: u8,
    /// Keep the aspect ratio (letterbox) instead of stretching to fill the screen.
    pub keep_aspect: bool,
    pub show_fps: bool,
}

impl DisplayConfig {
    pub fn load(native_w: u32, native_h: u32) -> Self {
        let rw = cfg_u32("de_render_w", native_w);
        let rh = cfg_u32("de_render_h", native_h);
        let (render_w, render_h) = match validate_size(rw, rh) {
            Ok((w, h)) => (w, h),
            _ => (native_w, native_h),
        };
        let profile = cfg_u32("de_profile", 0).min(6) as u8;
        let g = Profile::from_index(profile).grade();
        Self {
            render_w,
            render_h,
            quality: cfg_u32("de_quality", 1).min(1) as u8,
            refresh_hz: legacy_lib_display::sanitize_refresh(cfg_u32("de_refresh_hz", 60)),
            profile,
            brightness: cfg_u32("de_brightness", g.brightness as u32).clamp(20, 100) as u8,
            contrast: cfg_u32("de_contrast", g.contrast as u32).clamp(50, 150) as u8,
            gamma_x100: cfg_u32("de_gamma", g.gamma_x100 as u32).clamp(50, 250) as u16,
            temperature: cfg_get("de_temperature").and_then(|s| s.trim().parse::<i32>().ok()).unwrap_or(g.temperature as i32).clamp(-100, 100) as i8,
            saturation: cfg_u32("de_saturation", g.saturation as u32).clamp(0, 200) as u8,
            keep_aspect: cfg_u32("de_keep_aspect", 1) != 0,
            show_fps: cfg_u32("de_show_fps", 0) != 0,
        }
    }

    pub fn save(&self) {
        let rw = self.render_w.to_string();
        let rh = self.render_h.to_string();
        let q = self.quality.to_string();
        let hz = self.refresh_hz.to_string();
        let prof = self.profile.to_string();
        let br = self.brightness.to_string();
        let ct = self.contrast.to_string();
        let gm = self.gamma_x100.to_string();
        let tp = self.temperature.to_string();
        let sat = self.saturation.to_string();
        let ka = if self.keep_aspect { "1" } else { "0" };
        let sf = if self.show_fps { "1" } else { "0" };
        cfg_set_many(&[
            ("de_render_w", &rw),
            ("de_render_h", &rh),
            ("de_quality", &q),
            ("de_refresh_hz", &hz),
            ("de_profile", &prof),
            ("de_brightness", &br),
            ("de_contrast", &ct),
            ("de_gamma", &gm),
            ("de_temperature", &tp),
            ("de_saturation", &sat),
            ("de_keep_aspect", ka),
            ("de_show_fps", sf),
        ]);
    }

    pub fn grade(&self) -> Grade {
        Grade { brightness: self.brightness, contrast: self.contrast, gamma_x100: self.gamma_x100, temperature: self.temperature, saturation: self.saturation }.clamped()
    }

    pub fn lut(&self) -> ColorLut {
        ColorLut::new(self.grade())
    }

    pub fn scale_quality(&self) -> ScaleQuality {
        ScaleQuality::from_index(self.quality)
    }

    /// Applies a built-in profile's grade (brightness is kept: it is the user's own setting).
    pub fn apply_profile(&mut self, idx: u8) {
        self.profile = idx.min(6);
        let g = Profile::from_index(self.profile).grade();
        self.contrast = g.contrast;
        self.gamma_x100 = g.gamma_x100;
        self.temperature = g.temperature;
        self.saturation = g.saturation;
        if g.brightness < 100 {
            self.brightness = self.brightness.min(g.brightness);
        }
    }

    pub fn resolution_label(&self) -> alloc::string::String {
        format!("{} x {}", self.render_w, self.render_h)
    }

    /// Index into [`PRESETS`] for the current render size, or `None` when it is a custom size.
    pub fn preset_index(&self) -> Option<usize> {
        PRESETS.iter().position(|&(w, h, _)| w == self.render_w && h == self.render_h)
    }
}

/// Returns all valid display presets (the scaler handles both downscaling and upscaling).
pub fn available_presets(_native_w: u32, _native_h: u32) -> alloc::vec::Vec<(u32, u32, &'static str)> {
    PRESETS.iter().copied().filter(|&(w, h, _)| validate_size(w, h).is_ok()).collect()
}
