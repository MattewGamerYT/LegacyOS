//! Graphics Accelerator & GPU/Display Benchmark Tester (`id = "gputest"`).
//!
//! Probes real PCI GPU/VBE/EDID/Vulkan capability state and runs `_rdtsc()`-timed 2D blend,
//! `ColorLut` grading, and 3D software cube rasterizer workloads with live frame-time histogram.

use super::apps::App;
use super::client::{Canvas, InputEvent};
use super::shell::{MEASURED_FPS, MEASURED_FRAME_US};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use legacy_lib_display::{ColorLut, Profile};
use legacy_lib_math::{cos_q16, fx_mul, sin_q16, FX_ONE};
use legacy_lib_vulkan::{VkPhysicalDeviceType, VulkanBackendMode};
use legacy_lib_wayland::{BUTTON_LEFT, Rect};

const C_BG: u32 = 0x13161E;
const C_PANEL: u32 = 0x1B1F2B;
const C_BORDER: u32 = 0x2F3748;
const C_TEXT: u32 = 0xECF0F8;
const C_MUTED: u32 = 0x9AA5BA;
const C_ACCENT: u32 = 0x4EA3FF;
const C_GREEN: u32 = 0x5AD68D;
const C_AMBER: u32 = 0xF5B94E;

#[derive(Clone, Copy)]
struct BenchStats {
    blend_us: u64,
    blend_mpix_s: u64,
    lut_us: u64,
    lut_mpix_s: u64,
    cube_us: u64,
    cube_fps: u32,
}

pub struct GpuTester {
    angle_x: u16,
    angle_y: u16,
    animate: bool,
    mouse: (i32, i32),
    last_w: i32,
    last_h: i32,
    stats: BenchStats,
    history_us: Vec<u32>,
    hw_lines: Vec<String>,
    offscreen: Vec<u32>,
    buttons: [Rect; 5],
    dirty: bool,
}

impl GpuTester {
    pub fn new() -> Self {
        let mut g = Self {
            angle_x: 7000,
            angle_y: 4000,
            animate: true,
            mouse: (0, 0),
            last_w: 760,
            last_h: 520,
            stats: BenchStats {
                blend_us: 0,
                blend_mpix_s: 0,
                lut_us: 0,
                lut_mpix_s: 0,
                cube_us: 0,
                cube_fps: 0,
            },
            history_us: Vec::with_capacity(60),
            hw_lines: Vec::new(),
            offscreen: vec![0xFF20_3040; 256 * 192],
            buttons: [Rect::default(); 5],
            dirty: true,
        };
        g.probe_hw();
        g.run_blend_bench();
        g.run_lut_bench();
        g
    }

    fn probe_hw(&mut self) {
        self.hw_lines.clear();
        let disp = crate::gfx::probe_display_hardware();
        let vk = crate::gfx::probe_vulkan_runtime();
        let geom = crate::gfx::geometry();
        let edid = crate::gfx::monitor();
        let devs = unsafe { scan_display_pci() };
        let link_str = devs
            .first()
            .and_then(|(b, d, f)| unsafe { crate::hal::pci_read_pcie_link(*b, *d, *f) })
            .map(|(gen, w)| format!("PCIe Gen{} x{}", gen, w))
            .unwrap_or_else(|| String::from("Legacy/Virtual Bus"));

        self.hw_lines.push(format!(
            "GPU: {} ({:04x}:{:04x}) | {}",
            disp.pci_display_name, disp.pci_vendor_id, disp.pci_device_id, link_str
        ));
        let vbe = disp
            .bochs_vbe_id
            .map(|v| format!("0x{:04X}", v))
            .unwrap_or_else(|| String::from("None"));
        self.hw_lines.push(format!(
            "BAR0: 0x{:X} | VBE ID: {} | HW Modeset: {}",
            disp.bar0_phys,
            vbe,
            if disp.hardware_modeset_supported { "YES" } else { "NO (GOP)" }
        ));
        self.hw_lines.push(format!("Scanout: {}", disp.active_scanout_mode));
        if let Some(g) = geom {
            self.hw_lines.push(format!(
                "Active GOP FB: {}x{} {}bpp (pitch {} B)",
                g.width, g.height, g.bpp, g.pitch_bytes
            ));
        }
        if let Some(e) = edid {
            let pref = e
                .preferred()
                .map(|m| format!("{}x{}@{}", m.h_active, m.v_active, m.refresh_text()))
                .unwrap_or_else(|| String::from("unknown"));
            self.hw_lines.push(format!(
                "EDID Monitor: {} {} | Pref: {}",
                e.manufacturer_str(),
                e.name.as_deref().unwrap_or("(unnamed)"),
                pref
            ));
        } else {
            self.hw_lines.push(String::from("EDID Monitor: none provided by firmware"));
        }
        let dev_kind = match vk.device_type {
            VkPhysicalDeviceType::IntegratedGpu => "Integrated",
            VkPhysicalDeviceType::DiscreteGpu => "Discrete",
            VkPhysicalDeviceType::VirtualGpu => "Virtual",
            VkPhysicalDeviceType::Cpu => "CPU",
            VkPhysicalDeviceType::Other => "Other",
        };
        let backend = match vk.backend_mode {
            VulkanBackendMode::SoftwareGopRasterizer => "SoftwareGopRasterizer",
            VulkanBackendMode::VirtualBoxVmsvga => "VirtualBoxVmsvga",
            VulkanBackendMode::AmdRdnaHardwareIcd => "AmdRdnaHardwareIcd",
        };
        self.hw_lines.push(format!(
            "Vulkan Probe: {} [{}] | Backend: {} | HW ICD: {}",
            vk.device_name,
            dev_kind,
            backend,
            if vk.icd_implemented { "YES" } else { "NO (CPU Raster)" }
        ));
    }

    fn run_blend_bench(&mut self) {
        let tsc_mhz = crate::hal::cpu_info().tsc_mhz.max(100) as u64;
        let len = self.offscreen.len();
        let src_col = 0x883A_9CE8u32;
        let a = (src_col >> 24) & 0xFF;
        let inv_a = 255 - a;
        let sr = ((src_col >> 16) & 0xFF) * a;
        let sg = ((src_col >> 8) & 0xFF) * a;
        let sb = (src_col & 0xFF) * a;

        let t0 = unsafe { core::arch::x86_64::_rdtsc() };
        for pass in 0..16u32 {
            let xor_tint = pass << 2;
            for px in self.offscreen.iter_mut() {
                let d = *px;
                let dr = ((d >> 16) & 0xFF) * inv_a;
                let dg = ((d >> 8) & 0xFF) * inv_a;
                let db = (d & 0xFF) * inv_a;
                let r = ((sr + dr) >> 8) ^ xor_tint;
                let g = (sg + dg) >> 8;
                let b = (sb + db) >> 8;
                *px = 0xFF00_0000 | ((r & 0xFF) << 16) | ((g & 0xFF) << 8) | (b & 0xFF);
            }
        }
        core::hint::black_box(&self.offscreen[0]);
        let dt_us = (unsafe { core::arch::x86_64::_rdtsc() }.saturating_sub(t0) / tsc_mhz).max(1);
        let total_px = (len as u64) * 16;
        self.stats.blend_us = dt_us;
        self.stats.blend_mpix_s = total_px / dt_us;
    }

    fn run_lut_bench(&mut self) {
        let tsc_mhz = crate::hal::cpu_info().tsc_mhz.max(100) as u64;
        let lut = ColorLut::new(Profile::Vivid.grade());
        let len = self.offscreen.len();
        let t0 = unsafe { core::arch::x86_64::_rdtsc() };
        for _ in 0..8 {
            for px in self.offscreen.iter_mut() {
                *px = lut.apply(*px);
            }
        }
        core::hint::black_box(&self.offscreen[0]);
        let dt_us = (unsafe { core::arch::x86_64::_rdtsc() }.saturating_sub(t0) / tsc_mhz).max(1);
        let total_px = (len as u64) * 8;
        self.stats.lut_us = dt_us;
        self.stats.lut_mpix_s = total_px / dt_us;
    }
}

unsafe fn scan_display_pci() -> Vec<(u8, u8, u8)> {
    crate::hal::scan_pci()
        .into_iter()
        .filter(|d| d.class_code == 0x03)
        .map(|d| (d.bus, d.dev, d.func))
        .collect()
}

impl App for GpuTester {
    fn id(&self) -> &'static str {
        "gputest"
    }

    fn title(&self) -> String {
        String::from("Graphics Accelerator & Tester")
    }

    fn size(&self) -> (i32, i32) {
        (760, 520)
    }

    fn event(&mut self, ev: InputEvent, w: i32, h: i32) -> bool {
        self.last_w = w;
        self.last_h = h;
        match ev {
            InputEvent::PointerMotion { x, y } => {
                self.mouse = (x, y);
                false
            }
            InputEvent::PointerButton { button: BUTTON_LEFT, pressed: true } => {
                let (mx, my) = self.mouse;
                if self.buttons[0].contains(mx, my) {
                    self.run_blend_bench();
                    self.run_lut_bench();
                    self.dirty = true;
                    return true;
                }
                if self.buttons[1].contains(mx, my) {
                    self.run_blend_bench();
                    self.dirty = true;
                    return true;
                }
                if self.buttons[2].contains(mx, my) {
                    self.run_lut_bench();
                    self.dirty = true;
                    return true;
                }
                if self.buttons[3].contains(mx, my) {
                    self.animate = !self.animate;
                    self.dirty = true;
                    return true;
                }
                if self.buttons[4].contains(mx, my) {
                    self.probe_hw();
                    self.dirty = true;
                    return true;
                }
                false
            }
            InputEvent::Key { code, pressed: true, .. } => {
                match code {
                    0x39 => {
                        self.animate = !self.animate;
                        self.dirty = true;
                        true
                    }
                    0x13 => {
                        self.run_blend_bench();
                        self.run_lut_bench();
                        self.dirty = true;
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn tick(&mut self, _ticks: u64) -> bool {
        if self.animate {
            self.angle_x = self.angle_x.wrapping_add(480);
            self.angle_y = self.angle_y.wrapping_add(740);
            return true;
        }
        let d = self.dirty;
        self.dirty = false;
        d
    }

    fn paint(&mut self, cv: &mut Canvas) {
        let w = cv.w;
        let h = cv.h;
        cv.clear(C_BG);

        // Header + action buttons
        cv.fill_rect(0, 0, w, 44, C_PANEL);
        cv.fill_rect(0, 43, w, 1, C_BORDER);
        let labels = [
            "Run All",
            "2D Blend",
            "ColorLUT",
            if self.animate { "Pause 3D" } else { "Resume 3D" },
            "Re-probe HW",
        ];
        let mut bx = 12i32;
        for (idx, lbl) in labels.iter().enumerate() {
            let bw = (lbl.len() as i32 * 8 + 18).max(82);
            let r = Rect::new(bx, 8, bw, 28);
            self.buttons[idx] = r;
            let bg = if idx == 0 { 0x2658A8 } else { 0x272D3D };
            cv.fill_rounded(r.x, r.y, r.w, r.h, 4, bg);
            cv.rect_outline(r.x, r.y, r.w, r.h, C_BORDER);
            cv.text(r.x + 9, r.y + 6, lbl, C_TEXT);
            bx += bw + 8;
        }

        // Left viewport: live 3D software cube rasterizer
        let vp = Rect::new(12, 56, 332, (h - 70).max(200));
        cv.fill_rounded(vp.x, vp.y, vp.w, vp.h, 6, 0x0D1017);
        cv.rect_outline(vp.x, vp.y, vp.w, vp.h, C_BORDER);
        cv.text(vp.x + 10, vp.y + 8, "3D Wireframe + Filled Cube (Q16.16)", C_ACCENT);

        let tsc_mhz = crate::hal::cpu_info().tsc_mhz.max(100) as u64;
        let t0 = unsafe { core::arch::x86_64::_rdtsc() };
        draw_cube_viewport(cv, vp, self.angle_x, self.angle_y);
        let cube_us = (unsafe { core::arch::x86_64::_rdtsc() }.saturating_sub(t0) / tsc_mhz).max(1);
        self.stats.cube_us = cube_us;
        self.stats.cube_fps = (1_000_000 / cube_us).min(9999) as u32;
        if self.history_us.len() >= 56 {
            self.history_us.remove(0);
        }
        self.history_us.push(cube_us.min(99_999) as u32);

        let stats_y = vp.bottom() - 78;
        cv.text(
            vp.x + 10,
            stats_y,
            &format!("Cube pass: {} us ({} pass/s)", self.stats.cube_us, self.stats.cube_fps),
            C_GREEN,
        );
        let comp_fps = MEASURED_FPS.load(Ordering::Relaxed);
        let comp_us = MEASURED_FRAME_US.load(Ordering::Relaxed);
        cv.text(
            vp.x + 10,
            stats_y + 18,
            &format!("Compositor: {} FPS | {} us/frame", comp_fps, comp_us),
            C_TEXT,
        );

        // Mini frame-time histogram at bottom of 3D panel
        let hist_y = vp.bottom() - 36;
        let max_h = *self.history_us.iter().max().unwrap_or(&100).max(&100);
        for (i, &us) in self.history_us.iter().enumerate() {
            let bh = ((us as i32 * 26) / max_h as i32).clamp(2, 26);
            let col = if us < 4000 { C_GREEN } else if us < 12000 { C_AMBER } else { 0xFF6B6B };
            cv.fill_rect(vp.x + 10 + i as i32 * 5, hist_y + (26 - bh), 4, bh, col);
        }

        // Right column: hardware capabilities + throughput benchmarks
        let rx = vp.right() + 12;
        let rw = (w - rx - 12).max(200);
        let hw_h = 200;
        cv.fill_rounded(rx, 56, rw, hw_h, 6, C_PANEL);
        cv.rect_outline(rx, 56, rw, hw_h, C_BORDER);
        cv.text(rx + 12, 66, "Detected Display & Accelerator Hardware", C_ACCENT);
        let max_chars = ((rw - 24) / 8).max(16) as usize;
        for (i, line) in self.hw_lines.iter().enumerate() {
            let ly = 90 + i as i32 * 22;
            if ly + 18 < 56 + hw_h {
                cv.text_clip(rx + 12, ly, line, C_TEXT, max_chars);
            }
        }

        let by = 56 + hw_h + 12;
        let bh = (h - by - 12).max(140);
        cv.fill_rounded(rx, by, rw, bh, 6, C_PANEL);
        cv.rect_outline(rx, by, rw, bh, C_BORDER);
        cv.text(rx + 12, by + 10, "CPU/GOP Accelerator Benchmarks (rdtsc)", C_ACCENT);

        let lines = [
            (
                format!("2D Alpha Blend (256x192 x16): {} us  ({} MPix/s)", self.stats.blend_us, self.stats.blend_mpix_s),
                C_GREEN,
            ),
            (
                format!("ColorLUT Vivid (256x192 x8):  {} us  ({} MPix/s)", self.stats.lut_us, self.stats.lut_mpix_s),
                C_GREEN,
            ),
            (
                format!("3D Face+Edge Rasterizer:      {} us/frame", self.stats.cube_us),
                C_TEXT,
            ),
            (
                format!("Live Compositor Measured:     {} FPS ({} us)", comp_fps, comp_us),
                C_AMBER,
            ),
            (
                String::from("Keys: [Space] Pause/Resume 3D   [R] Re-run Benchmarks"),
                C_MUTED,
            ),
        ];
        for (i, (txt, col)) in lines.iter().enumerate() {
            let ly = by + 38 + i as i32 * 26;
            if ly + 18 < by + bh {
                cv.text_clip(rx + 12, ly, txt, *col, max_chars);
            }
        }
    }
}

fn draw_cube_viewport(cv: &mut Canvas, vp: Rect, ax: u16, ay: u16) {
    let sx = sin_q16(ax);
    let cx = cos_q16(ax);
    let sy = sin_q16(ay);
    let cy = cos_q16(ay);

    let verts: [(i32, i32, i32); 8] = [
        (-FX_ONE, -FX_ONE, -FX_ONE),
        (FX_ONE, -FX_ONE, -FX_ONE),
        (FX_ONE, FX_ONE, -FX_ONE),
        (-FX_ONE, FX_ONE, -FX_ONE),
        (-FX_ONE, -FX_ONE, FX_ONE),
        (FX_ONE, -FX_ONE, FX_ONE),
        (FX_ONE, FX_ONE, FX_ONE),
        (-FX_ONE, FX_ONE, FX_ONE),
    ];

    let mid_x = vp.x + vp.w / 2;
    let mid_y = vp.y + (vp.h - 86) / 2 + 12;
    let mut proj = [(0i32, 0i32, 0i32); 8];

    for (i, &(vx, vy, vz)) in verts.iter().enumerate() {
        // Rotate around Y then X in Q16.16
        let x1 = fx_mul(vx, cy) + fx_mul(vz, sy);
        let z1 = -fx_mul(vx, sy) + fx_mul(vz, cy);
        let y2 = fx_mul(vy, cx) - fx_mul(z1, sx);
        let z2 = fx_mul(vy, sx) + fx_mul(z1, cx);

        let depth = (4 * FX_ONE + z2).max(FX_ONE);
        let scale = 220i64;
        let px = mid_x + (((x1 as i64) * scale) / (depth as i64)) as i32;
        let py = mid_y + (((y2 as i64) * scale) / (depth as i64)) as i32;
        proj[i] = (px, py, z2);
    }

    let faces: [([usize; 4], u32); 6] = [
        ([0, 3, 2, 1], 0x367AF5),
        ([4, 5, 6, 7], 0x4ED495),
        ([0, 1, 5, 4], 0xF0A040),
        ([2, 3, 7, 6], 0x9F6BF5),
        ([0, 4, 7, 3], 0x42C2E8),
        ([1, 2, 6, 5], 0xEB5E7A),
    ];

    for (quad, col) in faces {
        let p0 = proj[quad[0]];
        let p1 = proj[quad[1]];
        let p2 = proj[quad[2]];
        let p3 = proj[quad[3]];
        let cross = (p1.0 - p0.0) * (p2.1 - p0.1) - (p1.1 - p0.1) * (p2.0 - p0.0);
        if cross > 0 {
            fill_tri(cv, vp, (p0.0, p0.1), (p1.0, p1.1), (p2.0, p2.1), col);
            fill_tri(cv, vp, (p0.0, p0.1), (p2.0, p2.1), (p3.0, p3.1), col);
            draw_line(cv, vp, p0.0, p0.1, p1.0, p1.1, 0xF2F6FF);
            draw_line(cv, vp, p1.0, p1.1, p2.0, p2.1, 0xF2F6FF);
            draw_line(cv, vp, p2.0, p2.1, p3.0, p3.1, 0xF2F6FF);
            draw_line(cv, vp, p3.0, p3.1, p0.0, p0.1, 0xF2F6FF);
        }
    }
}

fn draw_line(cv: &mut Canvas, clip: Rect, mut x0: i32, mut y0: i32, x1: i32, y1: i32, col: u32) {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    let cw = cv.w;
    let ch = cv.h;
    loop {
        if x0 >= clip.x && x0 < clip.right() && y0 >= clip.y && y0 < clip.bottom() && x0 >= 0 && x0 < cw && y0 >= 0 && y0 < ch {
            cv.px[y0 as usize * cw as usize + x0 as usize] = col;
        }
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

fn fill_tri(cv: &mut Canvas, clip: Rect, mut a: (i32, i32), mut b: (i32, i32), mut c: (i32, i32), col: u32) {
    if a.1 > b.1 { core::mem::swap(&mut a, &mut b); }
    if b.1 > c.1 { core::mem::swap(&mut b, &mut c); }
    if a.1 > b.1 { core::mem::swap(&mut a, &mut b); }
    if c.1 == a.1 {
        return;
    }
    let y_min = a.1.max(clip.y).max(0);
    let y_max = c.1.min(clip.bottom() - 1).min(cv.h - 1);
    let cw = cv.w;
    for y in y_min..=y_max {
        let mut x1 = a.0 + ((c.0 - a.0) * (y - a.1)) / (c.1 - a.1);
        let mut x2 = if y < b.1 && b.1 != a.1 {
            a.0 + ((b.0 - a.0) * (y - a.1)) / (b.1 - a.1)
        } else if c.1 != b.1 {
            b.0 + ((c.0 - b.0) * (y - b.1)) / (c.1 - b.1)
        } else {
            b.0
        };
        if x1 > x2 {
            core::mem::swap(&mut x1, &mut x2);
        }
        let xs = x1.max(clip.x).max(0);
        let xe = x2.min(clip.right() - 1).min(cw - 1);
        if xs <= xe {
            let row = y as usize * cw as usize;
            cv.px[row + xs as usize..=row + xe as usize].fill(col);
        }
    }
}
