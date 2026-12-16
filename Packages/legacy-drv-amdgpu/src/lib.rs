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
    PolarisGcn4,
    RenoirVega,
    Navi14Rdna1,
    Rdna2,
    Rdna3,
    UnknownAmd,
}

pub fn classify_amd_gpu(device_id: u16) -> AmdGpuGeneration {
    match device_id {
        0x67DF | 0x67FF | 0x67EF | 0x699F => AmdGpuGeneration::PolarisGcn4,
        PCI_DEV_RENOIR | PCI_DEV_RENOIR_ALT | 0x15DD | 0x15D8 | 0x164C | 0x687F => AmdGpuGeneration::RenoirVega,
        PCI_DEV_NAVI14 | PCI_DEV_NAVI10 | 0x7341 | 0x7347 | 0x731E | 0x7312 => AmdGpuGeneration::Navi14Rdna1,
        0x73BF | 0x73DF | 0x73E3 | 0x73EF | 0x73FF | 0x743F | 0x1681 | 0x164E | 0x1506 => AmdGpuGeneration::Rdna2,
        0x744C | 0x747E | 0x7480 | 0x15BF | 0x15C8 | 0x1900 => AmdGpuGeneration::Rdna3,
        _ => AmdGpuGeneration::UnknownAmd,
    }
}

/// Marketing name from device id and PCI revision. The revision is what separates, for example, the
/// RX 5500 XT (rev 0xC7) from the 5500 and 5500M that share device id 0x7340.
pub fn amd_gpu_name(device_id: u16, revision: u8) -> &'static str {
    match device_id {
        0x67DF => "AMD Radeon RX 470/480/570/580/590 (Polaris 10/20)",
        0x67FF | 0x67EF => "AMD Radeon RX 460/560 (Polaris 11/21)",
        0x699F => "AMD Radeon RX 550 (Polaris 12)",
        0x687F => "AMD Radeon RX Vega 56 / Vega 64",
        0x15DD => "AMD Radeon Vega Graphics (Raven Ridge)",
        0x15D8 => "AMD Radeon Vega Graphics (Picasso)",
        0x164C => "AMD Radeon Graphics (Lucienne, Vega)",
        PCI_DEV_NAVI14 => match revision {
            0xC7 => "AMD Radeon RX 5500 XT (Navi 14)",
            0xC5 => "AMD Radeon RX 5500M (Navi 14)",
            0xC1 | 0xC3 => "AMD Radeon RX 5500M / Pro 5500M (Navi 14)",
            _ => "AMD Radeon RX 5500 series (Navi 14)",
        },
        0x7341 | 0x7347 => "AMD Radeon Pro / RX 5300-5500 (Navi 14)",
        PCI_DEV_NAVI10 | 0x731E | 0x7312 => "AMD Radeon RX 5600 / 5700 series (Navi 10)",
        PCI_DEV_RENOIR | PCI_DEV_RENOIR_ALT => "AMD Radeon Graphics (Renoir/Cezanne, Vega)",
        0x164E => "AMD Radeon Graphics (Raphael, RDNA2)",
        0x1681 => "AMD Radeon Graphics (Rembrandt, RDNA2)",
        0x1506 => "AMD Radeon 610M Graphics (Mendocino, RDNA2)",
        0x15BF | 0x15C8 | 0x1900 => "AMD Radeon 740M/760M/780M (Phoenix/Hawk Point, RDNA3)",
        0x73BF => "AMD Radeon RX 6800 / 6900 (Navi 21)",
        0x73DF => "AMD Radeon RX 6700 XT (Navi 22)",
        0x73E3 | 0x73EF | 0x73FF => "AMD Radeon RX 6600 / 6650 XT (Navi 23)",
        0x743F => "AMD Radeon RX 6400 / 6500 XT (Navi 24)",
        0x744C => "AMD Radeon RX 7900 XT / XTX (Navi 31)",
        0x747E => "AMD Radeon RX 7700 XT / 7800 XT (Navi 32)",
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
        (0x73FF, _) => Some(28),
        (0x73E3, _) => Some(32),
        (0x73DF, _) => Some(40),
        (0x743F, _) => Some(16),
        (0x7480, _) => Some(32),
        (0x1681, _) => Some(12),
        (0x164E, _) => Some(2),
        (0x1506, _) => Some(2),
        (0x15BF, _) => Some(12),
        _ => None,
    }
}

/// True for integrated graphics that borrow system memory instead of having their own VRAM.
pub fn uses_system_memory(device_id: u16) -> bool {
    matches!(classify_amd_gpu(device_id), AmdGpuGeneration::RenoirVega) && device_id != 0x687F
        || matches!(device_id, 0x164E | 0x1681 | 0x1506 | 0x15BF | 0x15C8 | 0x1900)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmdGpuProbeInfo {
    pub generation: AmdGpuGeneration,
    pub name: &'static str,
    pub revision: u8,
    pub compute_units: Option<u16>,
    /// Carve-out size when it could be read from the hardware, otherwise `None`.
    pub vram_mib: Option<u32>,
    /// Raw `GRBM_STATUS` register (`0x8010`) read from BAR5 MMIO when accessible.
    pub grbm_status: Option<u32>,
    /// True if `GRBM_STATUS` reports `GUI_ACTIVE` (bit 31).
    pub gui_active: bool,
    pub integrated: bool,
    /// Always `false`: the GPU's 3D/compute command engines are not started (they need signed firmware).
    pub engines_active: bool,
}

/// Register holding the memory size in MiB (`CONFIG_MEMSIZE`, dword 0x150A on GFX8/9/10/11 parts).
pub const MM_CONFIG_MEMSIZE: usize = 0x150A * 4;
/// Graphics Register Bus Manager status (`GRBM_STATUS`, dword 0x2004).
pub const MM_GRBM_STATUS: usize = 0x8010;
pub const GRBM_GUI_ACTIVE: u32 = 1 << 31;
pub const GRBM_CP_BUSY: u32 = 1 << 29;

/// Decodes a PCI Expansion ROM / AtomBIOS header (`0x55 0xAA` + `"ATOM"` table signature).
pub fn parse_atombios_header(rom: &[u8]) -> Option<(u16, u16)> {
    if rom.len() < 0x50 || rom[0] != 0x55 || rom[1] != 0xAA {
        return None;
    }
    let hdr_off = u16::from_le_bytes([rom[0x48], rom[0x49]]) as usize;
    if hdr_off + 16 > rom.len() || &rom[hdr_off + 4..hdr_off + 8] != b"ATOM" {
        return None;
    }
    let table_len = u16::from_le_bytes([rom[hdr_off], rom[hdr_off + 1]]);
    let master_cmd_off = u16::from_le_bytes([rom[hdr_off + 12], rom[hdr_off + 13]]);
    Some((table_len, master_cmd_off))
}

/// Identifies the GPU. `mmio` may be null; when non-null, `CONFIG_MEMSIZE` and `GRBM_STATUS` are read.
///
/// # Safety
/// A non-null `mmio` must point at the mapped register BAR (BAR5 on Polaris/Vega/Navi), at least
/// `MM_GRBM_STATUS + 4` bytes long.
pub unsafe fn probe_amdgpu_info(device_id: u16, revision: u8, mmio: *const u8) -> AmdGpuProbeInfo {
    let (vram_mib, grbm_status, gui_active) = if mmio.is_null() {
        (None, None, false)
    } else {
        let raw_mem = core::ptr::read_volatile(mmio.add(MM_CONFIG_MEMSIZE) as *const u32);
        let mem = if raw_mem == 0 || raw_mem == 0xFFFF_FFFF || raw_mem > (1 << 18) {
            None
        } else {
            Some(raw_mem)
        };
        let raw_grbm = core::ptr::read_volatile(mmio.add(MM_GRBM_STATUS) as *const u32);
        if raw_grbm == 0xFFFF_FFFF {
            (mem, None, false)
        } else {
            (mem, Some(raw_grbm), (raw_grbm & GRBM_GUI_ACTIVE) != 0)
        }
    };
    AmdGpuProbeInfo {
        generation: classify_amd_gpu(device_id),
        name: amd_gpu_name(device_id, revision),
        revision,
        compute_units: compute_units(device_id, revision),
        vram_mib,
        grbm_status,
        gui_active,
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
        assert_eq!(compute_units(0x1636, 0x00), None);
        assert!(uses_system_memory(0x1636));
        assert!(!uses_system_memory(0x7340));
        assert!(!uses_system_memory(0x687F)); // discrete Vega 56/64
        assert_eq!(classify_amd_gpu(0x1636), AmdGpuGeneration::RenoirVega);
        assert_eq!(classify_amd_gpu(0x67DF), AmdGpuGeneration::PolarisGcn4);
        assert_eq!(classify_amd_gpu(0x747E), AmdGpuGeneration::Rdna3);
    }

    #[test]
    fn matching_is_exact_not_a_vague_range() {
        assert!(drv_amdgpu_match(0x1002, 0x7340));
        assert!(drv_amdgpu_match(0x1002, 0x1636));
        assert!(drv_amdgpu_match(0x1002, 0x67DF));
        assert!(drv_amdgpu_match(0x1002, 0x747E));
        assert!(!drv_amdgpu_match(0x8086, 0x7340));
        assert!(!drv_amdgpu_match(0x1002, 0x7777));
        assert!(!drv_amdgpu_match(0x1002, 0x1500));
        assert!(!drv_amdgpu_match(0x1002, 0xAAF0));
    }

    #[test]
    fn probe_without_registers_reports_unknown_vram() {
        let i = unsafe { probe_amdgpu_info(0x7340, 0xC7, core::ptr::null()) };
        assert_eq!(i.vram_mib, None);
        assert_eq!(i.grbm_status, None);
        assert!(!i.gui_active);
        assert!(!i.engines_active);
        assert!(!i.integrated);
    }

    #[test]
    fn probe_reads_config_memsize_and_grbm() {
        let mut regs = std::vec![0u8; MM_GRBM_STATUS + 8];
        regs[MM_CONFIG_MEMSIZE..MM_CONFIG_MEMSIZE + 4].copy_from_slice(&8192u32.to_le_bytes());
        regs[MM_GRBM_STATUS..MM_GRBM_STATUS + 4].copy_from_slice(&GRBM_GUI_ACTIVE.to_le_bytes());
        let ok = unsafe { probe_amdgpu_info(0x7340, 0xC7, regs.as_ptr()) };
        assert_eq!(ok.vram_mib, Some(8192));
        assert_eq!(ok.grbm_status, Some(GRBM_GUI_ACTIVE));
        assert!(ok.gui_active);
        regs[MM_CONFIG_MEMSIZE..MM_CONFIG_MEMSIZE + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        regs[MM_GRBM_STATUS..MM_GRBM_STATUS + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let bad = unsafe { probe_amdgpu_info(0x7340, 0xC7, regs.as_ptr()) };
        assert_eq!(bad.vram_mib, None);
        assert_eq!(bad.grbm_status, None);
    }

    #[test]
    fn atombios_parser_validates_signature() {
        let mut rom = [0u8; 0x80];
        rom[0] = 0x55;
        rom[1] = 0xAA;
        rom[0x48..0x4A].copy_from_slice(&0x60u16.to_le_bytes());
        rom[0x60..0x62].copy_from_slice(&0x200u16.to_le_bytes());
        rom[0x64..0x68].copy_from_slice(b"ATOM");
        rom[0x6C..0x6E].copy_from_slice(&0x140u16.to_le_bytes());
        assert_eq!(parse_atombios_header(&rom), Some((0x200, 0x140)));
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
