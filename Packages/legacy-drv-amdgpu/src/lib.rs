#![no_std]

//! LegacyOS AMD graphics identification (`drv_amdgpu.kl`).
//!
//! Identifies AMD Radeon GPUs and Ryzen APU graphics from PCI config space (vendor, device and
//! *revision*) and reports only what can be established from that. Bringing the GPU's own engines
//! up (command processor, memory controller, display engine) needs signed firmware images that
//! LegacyOS does not carry, so [`AmdGpuProbeInfo::engines_active`] is always `false` and graphics
//! run through the UEFI framebuffer. Nothing here pretends otherwise.

pub const PCI_VENDOR_AMD: u16 = 0x1002;

pub const PCI_DEV_NAVI14: u16 = 0x7340;
pub const PCI_DEV_NAVI10: u16 = 0x731F;
pub const PCI_DEV_RENOIR: u16 = 0x1636;
pub const PCI_DEV_RENOIR_ALT: u16 = 0x1638;

/// Kept for callers that used the earlier constant names.
pub const PCI_DEV_RX5500XT_NAVI14: u16 = PCI_DEV_NAVI14;
pub const PCI_DEV_NAVI10_RDNA1: u16 = PCI_DEV_NAVI10;
pub const PCI_DEV_RENOIR_VEGA: u16 = PCI_DEV_RENOIR;
pub const PCI_DEV_RENOIR_VEGA_ALT: u16 = PCI_DEV_RENOIR_ALT;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmdGpuGeneration {
    RenoirVega,
    Navi14Rdna1,
    Rdna2,
    Rdna3,
    UnknownAmd,
}

pub fn classify_amd_gpu(device_id: u16) -> AmdGpuGeneration {
    match device_id {
        PCI_DEV_NAVI14 | PCI_DEV_NAVI10 | 0x7341 | 0x7347 | 0x731E | 0x7312 => AmdGpuGeneration::Navi14Rdna1,
        PCI_DEV_RENOIR | PCI_DEV_RENOIR_ALT | 0x164E => AmdGpuGeneration::RenoirVega,
        0x73BF | 0x73DF | 0x73FF | 0x1681 => AmdGpuGeneration::Rdna2,
        0x744C | 0x7480 | 0x15BF => AmdGpuGeneration::Rdna3,
        _ => AmdGpuGeneration::UnknownAmd,
    }
}

/// Marketing name from device id and PCI revision. The revision is what separates, for example, the
/// RX 5500 XT (rev 0xC7) from the 5500 and 5500M that share device id 0x7340.
pub fn amd_gpu_name(device_id: u16, revision: u8) -> &'static str {
    match device_id {
        PCI_DEV_NAVI14 => match revision {
            0xC5 | 0xCF | 0xC7 if revision == 0xC7 => "AMD Radeon RX 5500 XT (Navi 14)",
            0xC5 => "AMD Radeon RX 5500M (Navi 14)",
            0xC1 | 0xC3 => "AMD Radeon RX 5500M / Pro 5500M (Navi 14)",
            _ => "AMD Radeon RX 5500 series (Navi 14)",
        },
        PCI_DEV_NAVI10 => "AMD Radeon RX 5600 / 5700 series (Navi 10)",
        PCI_DEV_RENOIR | PCI_DEV_RENOIR_ALT => "AMD Radeon Graphics (Renoir, Vega)",
        0x164E => "AMD Radeon Graphics (Raphael, RDNA2)",
        0x1681 => "AMD Radeon Graphics (Rembrandt, RDNA2)",
        0x15BF => "AMD Radeon Graphics (Phoenix, RDNA3)",
        0x73BF => "AMD Radeon RX 6800 / 6900 (Navi 21)",
        0x73DF => "AMD Radeon RX 6700 XT (Navi 22)",
        0x73FF => "AMD Radeon RX 6600 (Navi 23)",
        0x744C => "AMD Radeon RX 7900 (Navi 31)",
        0x7480 => "AMD Radeon RX 7600 (Navi 33)",
        _ => "AMD Radeon display controller",
    }
}

/// Compatibility wrapper for call sites that do not have the revision.
pub fn amd_gpu_display_name(device_id: u16) -> &'static str {
    amd_gpu_name(device_id, 0)
}

/// Compute units, where the part has a fixed configuration. `None` when it varies by SKU.
pub fn compute_units(device_id: u16, revision: u8) -> Option<u16> {
    match (device_id, revision) {
        (PCI_DEV_NAVI14, 0xC7) => Some(22), // RX 5500 XT: 1408 stream processors / 64
        // Renoir is configured per SKU: the Ryzen 7 4700G/4750G has 8 CUs (revision 0xC4).
        (PCI_DEV_RENOIR | PCI_DEV_RENOIR_ALT, 0xC4) => Some(8),
        _ => None,
    }
}

/// True for integrated graphics that borrow system memory instead of having their own VRAM.
pub fn uses_system_memory(device_id: u16) -> bool {
    matches!(classify_amd_gpu(device_id), AmdGpuGeneration::RenoirVega) || matches!(device_id, 0x164E | 0x1681 | 0x15BF)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmdGpuProbeInfo {
    pub generation: AmdGpuGeneration,
    pub name: &'static str,
    pub revision: u8,
    pub compute_units: Option<u16>,
    /// Carve-out size when it could be read from the hardware, otherwise `None`.
    pub vram_mib: Option<u32>,
    pub integrated: bool,
    /// Always `false`: the GPU's engines are not started (they need signed firmware).
    pub engines_active: bool,
}

/// Register holding the memory size in MiB (`CONFIG_MEMSIZE`, dword 0x150A on GFX9/GFX10 parts).
pub const MM_CONFIG_MEMSIZE: usize = 0x150A * 4;

/// Identifies the GPU. `mmio` may be null; when it is not, `CONFIG_MEMSIZE` is read for VRAM.
///
/// # Safety
/// A non-null `mmio` must point at the mapped register BAR (BAR5 on Navi, BAR5 on Renoir), at
/// least `MM_CONFIG_MEMSIZE + 4` bytes long.
pub unsafe fn probe_amdgpu_info(device_id: u16, revision: u8, mmio: *const u8) -> AmdGpuProbeInfo {
    let vram_mib = if mmio.is_null() {
        None
    } else {
        let raw = core::ptr::read_volatile(mmio.add(MM_CONFIG_MEMSIZE) as *const u32);
        // An unpowered or unreachable aperture reads as all ones or zero: report "unknown" instead.
        if raw == 0 || raw == 0xFFFF_FFFF || raw > 1 << 18 { None } else { Some(raw) }
    };
    AmdGpuProbeInfo {
        generation: classify_amd_gpu(device_id),
        name: amd_gpu_name(device_id, revision),
        revision,
        compute_units: compute_units(device_id, revision),
        vram_mib,
        integrated: uses_system_memory(device_id),
        engines_active: false,
    }
}

pub fn status_text(info: &AmdGpuProbeInfo) -> &'static str {
    if info.integrated {
        "Integrated graphics. Display runs through the UEFI framebuffer; 3D engines need AMD firmware that LegacyOS does not include."
    } else {
        "Discrete graphics. Display runs through the UEFI framebuffer; 3D engines need AMD firmware that LegacyOS does not include."
    }
}

#[no_mangle]
pub extern "C" fn drv_amdgpu_match(vendor: u16, device: u16) -> bool {
    vendor == PCI_VENDOR_AMD && classify_amd_gpu(device) != AmdGpuGeneration::UnknownAmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rx5500xt_is_told_apart_by_revision() {
        assert_eq!(amd_gpu_name(0x7340, 0xC7), "AMD Radeon RX 5500 XT (Navi 14)");
        assert_ne!(amd_gpu_name(0x7340, 0xC5), "AMD Radeon RX 5500 XT (Navi 14)");
        assert!(amd_gpu_name(0x7340, 0x00).contains("5500"));
        assert_eq!(compute_units(0x7340, 0xC7), Some(22));
        assert_eq!(compute_units(0x7340, 0xC5), None);
    }

    #[test]
    fn ryzen_4750g_igpu() {
        assert!(amd_gpu_name(0x1636, 0xC4).contains("Renoir"));
        assert_eq!(compute_units(0x1636, 0xC4), Some(8));
        assert_eq!(compute_units(0x1636, 0x00), None); // other Renoir SKUs differ
        assert!(uses_system_memory(0x1636));
        assert!(!uses_system_memory(0x7340));
        assert_eq!(classify_amd_gpu(0x1636), AmdGpuGeneration::RenoirVega);
    }

    #[test]
    fn matching_is_exact_not_a_vague_range() {
        assert!(drv_amdgpu_match(0x1002, 0x7340));
        assert!(drv_amdgpu_match(0x1002, 0x1636));
        assert!(!drv_amdgpu_match(0x8086, 0x7340));
        // The old matcher accepted any id whose top nibble was 7 or whose high byte was 0x15/0x16;
        // that claimed unrelated devices (such as audio functions) as GPUs.
        assert!(!drv_amdgpu_match(0x1002, 0x7777));
        assert!(!drv_amdgpu_match(0x1002, 0x1500));
        assert!(!drv_amdgpu_match(0x1002, 0xAAF0)); // HDMI audio function
    }

    #[test]
    fn probe_without_registers_reports_unknown_vram() {
        let i = unsafe { probe_amdgpu_info(0x7340, 0xC7, core::ptr::null()) };
        assert_eq!(i.vram_mib, None);
        assert!(!i.engines_active);
        assert!(!i.integrated);
    }

    #[test]
    fn probe_reads_config_memsize_and_rejects_garbage() {
        let mut regs = std::vec![0u8; MM_CONFIG_MEMSIZE + 8];
        regs[MM_CONFIG_MEMSIZE..MM_CONFIG_MEMSIZE + 4].copy_from_slice(&8192u32.to_le_bytes());
        assert_eq!(unsafe { probe_amdgpu_info(0x7340, 0xC7, regs.as_ptr()) }.vram_mib, Some(8192));
        regs[MM_CONFIG_MEMSIZE..MM_CONFIG_MEMSIZE + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        assert_eq!(unsafe { probe_amdgpu_info(0x7340, 0xC7, regs.as_ptr()) }.vram_mib, None);
        regs[MM_CONFIG_MEMSIZE..MM_CONFIG_MEMSIZE + 4].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(unsafe { probe_amdgpu_info(0x7340, 0xC7, regs.as_ptr()) }.vram_mib, None);
    }

    #[test]
    fn status_text_is_honest() {
        let d = unsafe { probe_amdgpu_info(0x7340, 0xC7, core::ptr::null()) };
        let i = unsafe { probe_amdgpu_info(0x1636, 0xC4, core::ptr::null()) };
        assert!(status_text(&d).starts_with("Discrete"));
        assert!(status_text(&i).starts_with("Integrated"));
        assert!(status_text(&d).contains("firmware"));
    }
}

#[cfg(test)]
extern crate std;
