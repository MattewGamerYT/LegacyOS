#![no_std]

//! LegacyOS NVIDIA GeForce / Quadro / RTX GPU Probe Driver (`drv_nvidia.kl`).
//! Matches PCI vendor `0x10DE`, decodes `NV_PMC_BOOT_0` (`+0x000000`) architecture IDs,
//! and provides UEFI GOP / software rasterizer fallback compatibility for NVIDIA systems.

pub const PCI_VENDOR_NVIDIA: u16 = 0x10DE;
pub const NV_PMC_BOOT_0: usize = 0x0000_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NvidiaArch {
    KeplerOrOlder,
    Maxwell,
    Pascal,
    Volta,
    Turing,
    Ampere,
    AdaLovelace,
    Blackwell,
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub struct NvidiaGpuInfo {
    pub device_id: u16,
    pub pmc_boot_0: u32,
    pub chipset_id: u16,
    pub arch: NvidiaArch,
    pub gop_scanout_active: bool,
}

pub fn classify_nvidia_pmc_boot0(boot0: u32) -> (u16, NvidiaArch) {
    let chipset = ((boot0 >> 20) & 0x1FF) as u16;
    let arch = match chipset & 0x1F0 {
        0x0E0 | 0x0F0 | 0x100 => NvidiaArch::KeplerOrOlder,
        0x110 | 0x120 => NvidiaArch::Maxwell,
        0x130 => NvidiaArch::Pascal,
        0x140 => NvidiaArch::Volta,
        0x160 => NvidiaArch::Turing,
        0x170 => NvidiaArch::Ampere,
        0x190 => NvidiaArch::AdaLovelace,
        0x1B0 | 0x1C0 => NvidiaArch::Blackwell,
        _ => NvidiaArch::Unknown,
    };
    (chipset, arch)
}

pub fn classify_nvidia_device_hint(device_id: u16) -> NvidiaArch {
    match device_id >> 8 {
        0x1B | 0x1C | 0x1D => NvidiaArch::Pascal,
        0x1E | 0x1F | 0x21 => NvidiaArch::Turing,
        0x22 | 0x24 | 0x25 => NvidiaArch::Ampere,
        0x26 | 0x27 | 0x28 => NvidiaArch::AdaLovelace,
        0x2B | 0x2C => NvidiaArch::Blackwell,
        _ => NvidiaArch::Unknown,
    }
}

/// Inspects NVIDIA PCI BAR0 `NV_PMC_BOOT_0` if mapped, or classifies by PCI device ID.
///
/// # Safety
/// `bar0_virt` may be null or point to mapped MMIO BAR0 (>= 4 KiB).
pub unsafe fn probe_nvidia_mmio(device_id: u16, bar0_virt: *const u8) -> NvidiaGpuInfo {
    let boot0 = if !bar0_virt.is_null() {
        core::ptr::read_volatile(bar0_virt.add(NV_PMC_BOOT_0) as *const u32)
    } else {
        0
    };
    let (chipset_id, mut arch) = classify_nvidia_pmc_boot0(boot0);
    if arch == NvidiaArch::Unknown {
        arch = classify_nvidia_device_hint(device_id);
    }
    NvidiaGpuInfo {
        device_id,
        pmc_boot_0: boot0,
        chipset_id,
        arch,
        gop_scanout_active: true,
    }
}

#[no_mangle]
pub extern "C" fn drv_nvidia_match(vendor: u16, class_code: u8) -> bool {
    vendor == PCI_VENDOR_NVIDIA && class_code == 0x03
}
