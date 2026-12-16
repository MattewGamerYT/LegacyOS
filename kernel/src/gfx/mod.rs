use core::sync::atomic::Ordering;
use legacy_drv_amdgpu::{classify_amd_gpu, drv_amdgpu_match, probe_amdgpu_info};
use legacy_drv_nvidia::drv_nvidia_match;
use legacy_drv_vbox::drv_vbox_match;
use legacy_lib_gfx::{fill_rect_alpha, fill_rect_fast, pack_argb, SurfaceDesc};
use legacy_lib_vulkan::{
    validate_spirv_module, VkPhysicalDeviceInfo, VkPhysicalDeviceType, VulkanBackendMode,
    SAMPLE_SPIRV_WORDS, VK_API_VERSION_1_3,
};
use limine::framebuffer::Framebuffer;
use spin::Mutex;

use crate::arch::KERNEL_TICKS;
use crate::hal::scan_pci;

#[derive(Debug, Clone, Copy)]
pub struct FbGeometry {
    pub addr: usize,
    pub width: usize,
    pub height: usize,
    pub pitch_bytes: usize,
    pub bpp: usize,
}

static FB_GEOM: Mutex<Option<FbGeometry>> = Mutex::new(None);

pub fn init(fb: &Framebuffer<'_>) {
    let w = fb.width() as usize;
    let h = fb.height() as usize;
    *FB_GEOM.lock() = Some(FbGeometry {
        addr: fb.addr() as usize,
        width: w,
        height: h,
        pitch_bytes: fb.pitch() as usize,
        bpp: fb.bpp() as usize,
    });
    crate::arch::clamp_mouse_bounds(w as i64, h as i64);
}

pub fn geometry() -> Option<FbGeometry> {
    *FB_GEOM.lock()
}

#[derive(Debug, Clone)]
pub struct DisplayHardwareCaps {
    pub pci_display_name: &'static str,
    pub pci_vendor_id: u16,
    pub pci_device_id: u16,
    pub bar0_phys: u64,
    pub bochs_vbe_id: Option<u16>,
    pub hardware_edid_present: bool,
    pub hardware_modeset_supported: bool,
    pub active_scanout_mode: &'static str,
}

/// Probes PCI display controllers and Bochs/VirtualBox VBE I/O registers (`0x1CE`/`0x1CF`)
/// without fabricating monitor EDID or active high-refresh KMS scanout.
pub fn probe_display_hardware() -> DisplayHardwareCaps {
    let devs = unsafe { scan_pci() };
    let vbe_id = unsafe {
        let mut idx = x86_64::instructions::port::Port::<u16>::new(0x01CE);
        let mut dat = x86_64::instructions::port::Port::<u16>::new(0x01CF);
        idx.write(0);
        let id = dat.read();
        if (0xB0C0..=0xB0C6).contains(&id) {
            Some(id)
        } else {
            None
        }
    };

    for d in &devs {
        if d.class_code == 0x03 {
            let active_scanout_mode = if drv_amdgpu_match(d.vendor_id, d.device_id) {
                "UEFI GOP Fixed Timing (AMDGPU DCN modeset/165Hz NOT IMPLEMENTED)"
            } else if drv_nvidia_match(d.vendor_id, d.class_code) {
                "UEFI GOP Fixed Timing (NVIDIA KMS modeset NOT IMPLEMENTED)"
            } else if d.vendor_id == legacy_drv_vbox::PCI_VENDOR_VMWARE && d.device_id == legacy_drv_vbox::PCI_DEV_VMSVGA {
                "UEFI GOP + VirtualBox/VMware VMSVGA II FIFO/I/O detected (host-controlled refresh)"
            } else if vbe_id.is_some() {
                "UEFI GOP + Bochs/VBox VBE I/O detected (host-controlled refresh)"
            } else {
                "UEFI GOP Fixed Timing (hardware modeset NOT IMPLEMENTED)"
            };
            return DisplayHardwareCaps {
                pci_display_name: d.description,
                pci_vendor_id: d.vendor_id,
                pci_device_id: d.device_id,
                bar0_phys: d.bar0_phys,
                bochs_vbe_id: vbe_id,
                hardware_edid_present: false,
                hardware_modeset_supported: false,
                active_scanout_mode,
            };
        }
    }

    DisplayHardwareCaps {
        pci_display_name: "UEFI GOP Framebuffer",
        pci_vendor_id: 0,
        pci_device_id: 0,
        bar0_phys: 0,
        bochs_vbe_id: vbe_id,
        hardware_edid_present: false,
        hardware_modeset_supported: false,
        active_scanout_mode: "UEFI GOP Fixed Timing (hardware modeset NOT IMPLEMENTED)",
    }
}

/// The monitor's own description of itself, read from the EDID the firmware handed to the bootloader.
static MONITOR: spin::Mutex<Option<legacy_lib_edid::Edid>> = spin::Mutex::new(None);

/// Copies and decodes the EDID block. Called once at boot, before the bootloader memory could be
/// reused; nothing is printed here because the console is not ready yet (see [`report_monitor`]).
pub fn record_edid(raw: Option<&[u8]>) {
    let status = match raw {
        None => MonitorStatus::NotProvided,
        Some(b) => match legacy_lib_edid::parse(b) {
            Ok(e) => {
                *MONITOR.lock() = Some(e);
                MonitorStatus::Decoded
            }
            Err(err) => MonitorStatus::Invalid(err),
        },
    };
    *MONITOR_STATUS.lock() = Some(status);
}

#[derive(Debug, Clone, Copy)]
enum MonitorStatus {
    NotProvided,
    Invalid(legacy_lib_edid::EdidError),
    Decoded,
}

static MONITOR_STATUS: spin::Mutex<Option<MonitorStatus>> = spin::Mutex::new(None);

/// Prints what was learned about the monitor. Call once the console and serial output are up.
pub fn report_monitor() {
    match *MONITOR_STATUS.lock() {
        None | Some(MonitorStatus::NotProvided) => crate::kprintln!("monitor: no EDID from the firmware (refresh rate unknown)"),
        Some(MonitorStatus::Invalid(e)) => crate::kprintln!("monitor: EDID present but invalid ({:?})", e),
        Some(MonitorStatus::Decoded) => {
            if let Some(e) = monitor() {
                crate::kprintln!(
                    "monitor: {} {} | preferred {}",
                    e.manufacturer_str(),
                    e.name.as_deref().unwrap_or("(no name)"),
                    e.preferred().map(|m| alloc::format!("{}x{}@{} Hz", m.h_active, m.v_active, m.refresh_text())).unwrap_or_else(|| alloc::string::String::from("none"))
                );
            }
        }
    }
}

pub fn monitor() -> Option<legacy_lib_edid::Edid> {
    MONITOR.lock().clone()
}

pub fn probe_vulkan_runtime() -> VkPhysicalDeviceInfo {
    let devs = unsafe { scan_pci() };

    for d in &devs {
        if drv_amdgpu_match(d.vendor_id, d.device_id) {
            let info = unsafe { probe_amdgpu_info(d.device_id, d.revision, core::ptr::null()) };
            let name = info.name;
            return VkPhysicalDeviceInfo {
                api_version: VK_API_VERSION_1_3,
                vendor_id: d.vendor_id as u32,
                device_id: d.device_id as u32,
                device_type: if info.integrated {
                    VkPhysicalDeviceType::IntegratedGpu
                } else {
                    VkPhysicalDeviceType::DiscreteGpu
                },
                backend_mode: VulkanBackendMode::SoftwareGopRasterizer,
                icd_implemented: false,
                max_image_dimension_2d: 16384,
                max_compute_workgroup_invocations: 1024,
                hardware_raytracing: false,
                device_name: name,
            };
        }
    }

    for d in &devs {
        if drv_nvidia_match(d.vendor_id, d.class_code) {
            return VkPhysicalDeviceInfo {
                api_version: VK_API_VERSION_1_3,
                vendor_id: d.vendor_id as u32,
                device_id: d.device_id as u32,
                device_type: VkPhysicalDeviceType::DiscreteGpu,
                backend_mode: VulkanBackendMode::SoftwareGopRasterizer,
                icd_implemented: false,
                max_image_dimension_2d: 16384,
                max_compute_workgroup_invocations: 1024,
                hardware_raytracing: false,
                device_name: "NVIDIA GeForce/RTX (UEFI GOP CPU Surface - No Vulkan ICD)",
            };
        }
    }

    for d in &devs {
        if drv_vbox_match(d.vendor_id, d.device_id) && d.class_code == 0x03 {
            return VkPhysicalDeviceInfo {
                api_version: VK_API_VERSION_1_3,
                vendor_id: d.vendor_id as u32,
                device_id: d.device_id as u32,
                device_type: VkPhysicalDeviceType::VirtualGpu,
                backend_mode: VulkanBackendMode::VirtualBoxVmsvga,
                icd_implemented: false,
                max_image_dimension_2d: 8192,
                max_compute_workgroup_invocations: 256,
                hardware_raytracing: false,
                device_name: "VirtualBox VMSVGA (UEFI GOP CPU Surface - No Vulkan ICD)",
            };
        }
    }

    let _ = classify_amd_gpu(0);
    VkPhysicalDeviceInfo {
        api_version: VK_API_VERSION_1_3,
        vendor_id: 0x0000,
        device_id: 0x0000,
        device_type: VkPhysicalDeviceType::Cpu,
        backend_mode: VulkanBackendMode::SoftwareGopRasterizer,
        icd_implemented: false,
        max_image_dimension_2d: 4096,
        max_compute_workgroup_invocations: 128,
        hardware_raytracing: false,
        device_name: "UEFI GOP CPU 2D Surface (Vulkan ICD NOT IMPLEMENTED)",
    }
}

#[derive(Debug, Clone, Copy)]
pub struct GfxBenchResult {
    pub width: usize,
    pub height: usize,
    pub pixels_drawn: usize,
    pub rdtsc_cycles: u64,
    pub pit_ticks: u64,
    pub spirv_valid: bool,
    pub spirv_version_major: u8,
    pub spirv_version_minor: u8,
}

/// Validates SPIR-V shader header and executes a 64-bit accelerated GOP surface + alpha pass.
pub fn run_gfx_vulkan_benchmark() -> Option<GfxBenchResult> {
    let geom = geometry()?;
    if geom.bpp < 32 || geom.width < 200 || geom.height < 160 {
        return None;
    }

    let spirv = validate_spirv_module(&SAMPLE_SPIRV_WORDS);
    let (spirv_valid, spirv_major, spirv_minor) = match spirv {
        Ok(h) => (true, h.version_major, h.version_minor),
        Err(_) => (false, 0, 0),
    };

    let surf = SurfaceDesc {
        ptr: geom.addr as *mut u32,
        width: geom.width,
        height: geom.height,
        pitch_pixels: geom.pitch_bytes / 4,
    };

    let box_w = 240.min(geom.width / 3);
    let box_h = 84.min(geom.height / 6);
    let x0 = geom.width - box_w - 20;
    let y0 = 28;

    let tick_start = KERNEL_TICKS.load(Ordering::Relaxed);
    let tsc_start = unsafe { core::arch::x86_64::_rdtsc() };

    unsafe {
        // 1. 64-bit fast span fills (base card + accent strips)
        fill_rect_fast(&surf, x0, y0, box_w, box_h, pack_argb(19, 27, 46, 255));
        fill_rect_fast(&surf, x0, y0, box_w, 6, pack_argb(56, 189, 248, 255));
        fill_rect_fast(&surf, x0 + 12, y0 + 18, box_w - 24, 18, pack_argb(16, 185, 129, 255));
        // 2. Alpha-blended Liquid Glass panel overlay
        fill_rect_alpha(
            &surf,
            x0 + 8,
            y0 + 42,
            box_w - 16,
            30,
            pack_argb(248, 250, 252, 255),
            64,
        );
    }

    let tsc_end = unsafe { core::arch::x86_64::_rdtsc() };
    let tick_end = KERNEL_TICKS.load(Ordering::Relaxed);

    Some(GfxBenchResult {
        width: geom.width,
        height: geom.height,
        pixels_drawn: box_w * box_h + (box_w - 16) * 30,
        rdtsc_cycles: tsc_end.saturating_sub(tsc_start),
        pit_ticks: tick_end.saturating_sub(tick_start),
        spirv_valid,
        spirv_version_major: spirv_major,
        spirv_version_minor: spirv_minor,
    })
}
