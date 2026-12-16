use alloc::string::String;
use alloc::vec::Vec;
use x86_64::instructions::port::Port;

pub const VENDOR_AMD: u16 = 0x1002;
pub const VENDOR_AMD_HOST: u16 = 0x1022;
pub const VENDOR_INTEL: u16 = 0x8086;
pub const VENDOR_NVIDIA: u16 = 0x10DE;
pub const VENDOR_VIRTUALBOX: u16 = 0x80EE;
pub const VENDOR_VMWARE: u16 = 0x15AD;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareProfile {
    VirtualBox,
    AmdBareMetal,
    NvidiaGeneric,
    GenericX86_64,
}

#[derive(Debug, Clone)]
pub struct PlatformReport {
    pub profile: HardwareProfile,
    pub profile_name: &'static str,
    pub hypervisor_sig: String,
    pub gpu_driver: &'static str,
    pub net_driver: &'static str,
    pub storage_driver: &'static str,
    pub usb_driver: &'static str,
}

#[derive(Debug, Clone)]
pub struct DetailedHardware {
    pub environment: &'static str,
    pub board_chipset: String,
    pub gpu_name: &'static str,
    pub nic_names: Vec<String>,
    pub storage_names: Vec<String>,
    pub audio_names: Vec<String>,
    pub usb_names: Vec<String>,
}

pub fn pci_vendor_name(vendor_id: u16) -> &'static str {
    match vendor_id {
        VENDOR_AMD | VENDOR_AMD_HOST => "AMD",
        VENDOR_INTEL => "Intel",
        VENDOR_NVIDIA => "NVIDIA",
        VENDOR_VIRTUALBOX => "VirtualBox",
        VENDOR_VMWARE => "VMware",
        0x1AF4 => "VirtIO",
        _ => "PCI",
    }
}

#[derive(Debug, Clone)]
pub struct CpuTopology {
    pub vendor: String,
    pub brand: String,
    pub logical_cores: u32,
    pub is_hypervisor: bool,
    pub hypervisor_sig: String,
    pub has_avx2: bool,
    pub has_x2apic: bool,
    pub tsc_mhz: u32,
}

#[derive(Debug, Clone)]
pub struct PciFunction {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class_code: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub revision: u8,
    pub bar0_phys: u64,
    pub bar5_phys: u64,
    pub irq_line: u8,
    pub description: &'static str,
}

/// Calibrates approximate TSC MHz via CPUID 0x16 or PIT channel 2 (~5 ms gate).
pub fn calibrate_tsc_mhz() -> u32 {
    let max_basic = core::arch::x86_64::__cpuid(0).eax;
    if max_basic >= 0x16 {
        let c16 = core::arch::x86_64::__cpuid(0x16);
        if c16.eax != 0 {
            return c16.eax;
        }
    }

    unsafe {
        let mut port61 = Port::<u8>::new(0x61);
        let orig = port61.read();
        port61.write((orig & !0x02) | 0x01);

        Port::<u8>::new(0x43).write(0xB0);
        let count: u16 = 5966;
        Port::<u8>::new(0x42).write((count & 0xFF) as u8);
        Port::<u8>::new(0x42).write((count >> 8) as u8);

        let start = core::arch::x86_64::_rdtsc();
        let mut guard = 0u32;
        while (port61.read() & 0x20) == 0 && guard < 10_000_000 {
            guard += 1;
            core::hint::spin_loop();
        }
        let end = core::arch::x86_64::_rdtsc();
        port61.write(orig & !0x03);

        let delta = end.saturating_sub(start);
        let mhz = (delta / 5000) as u32;
        mhz.clamp(100, 10000)
    }
}

static CPU_CACHE: spin::Once<CpuTopology> = spin::Once::new();

/// CPU identity computed once. `detect_cpu` issues a dozen CPUID instructions (each one a VM exit
/// under a hypervisor) and busy-waits ~50 ms on the PIT to calibrate the TSC, so interactive code
/// such as the desktop must never call it per frame.
pub fn cpu_info() -> &'static CpuTopology {
    CPU_CACHE.call_once(detect_cpu)
}

pub fn detect_cpu() -> CpuTopology {
    let c0 = core::arch::x86_64::__cpuid(0);
    let mut vendor_bytes = [0u8; 12];
    vendor_bytes[0..4].copy_from_slice(&c0.ebx.to_le_bytes());
    vendor_bytes[4..8].copy_from_slice(&c0.edx.to_le_bytes());
    vendor_bytes[8..12].copy_from_slice(&c0.ecx.to_le_bytes());
    let vendor = String::from(core::str::from_utf8(&vendor_bytes).unwrap_or("Unknown"));

    let c1 = core::arch::x86_64::__cpuid(1);
    let has_x2apic = (c1.ecx & (1 << 21)) != 0;
    let is_hypervisor = (c1.ecx & (1 << 31)) != 0;
    let logical_cores = ((c1.ebx >> 16) & 0xFF).max(1);

    let hypervisor_sig = if is_hypervisor {
        let hv = core::arch::x86_64::__cpuid(0x4000_0000);
        let mut hv_bytes = [0u8; 12];
        hv_bytes[0..4].copy_from_slice(&hv.ebx.to_le_bytes());
        hv_bytes[4..8].copy_from_slice(&hv.ecx.to_le_bytes());
        hv_bytes[8..12].copy_from_slice(&hv.edx.to_le_bytes());
        String::from(
            core::str::from_utf8(&hv_bytes)
                .unwrap_or("Hypervisor")
                .trim_matches(char::from(0)),
        )
    } else {
        String::from("BareMetal")
    };

    let c7 = core::arch::x86_64::__cpuid_count(7, 0);
    let has_avx2 = (c7.ebx & (1 << 5)) != 0;

    let max_ext = core::arch::x86_64::__cpuid(0x8000_0000).eax;
    let mut brand_bytes = [0u8; 48];
    if max_ext >= 0x8000_0004 {
        for i in 0..3u32 {
            let res = core::arch::x86_64::__cpuid(0x8000_0002 + i);
            let off = (i as usize) * 16;
            brand_bytes[off..off + 4].copy_from_slice(&res.eax.to_le_bytes());
            brand_bytes[off + 4..off + 8].copy_from_slice(&res.ebx.to_le_bytes());
            brand_bytes[off + 8..off + 12].copy_from_slice(&res.ecx.to_le_bytes());
            brand_bytes[off + 12..off + 16].copy_from_slice(&res.edx.to_le_bytes());
        }
    }
    let brand = String::from(
        core::str::from_utf8(&brand_bytes)
            .unwrap_or("x86_64 CPU")
            .trim_matches(char::from(0))
            .trim(),
    );

    CpuTopology {
        vendor,
        brand,
        logical_cores,
        is_hypervisor,
        hypervisor_sig,
        has_avx2,
        has_x2apic,
        tsc_mhz: calibrate_tsc_mhz(),
    }
}

/// Automatically detects whether LegacyOS is running inside VirtualBox, on an AMD Build
/// (highest-optimization target), on an NVIDIA desktop, or on a generic x86_64 machine,
/// and selects the best driver stack.
pub fn detect_hardware_profile(cpu: &CpuTopology, pci: &[PciFunction]) -> PlatformReport {
    let has_vbox_pci = pci
        .iter()
        .any(|d| d.vendor_id == VENDOR_VIRTUALBOX || legacy_drv_vbox::drv_vbox_match(d.vendor_id, d.device_id));
    let has_amd_gpu = pci
        .iter()
        .any(|d| legacy_drv_amdgpu::drv_amdgpu_match(d.vendor_id, d.device_id));
    let has_amd_chipset = pci
        .iter()
        .any(|d| d.vendor_id == VENDOR_AMD_HOST || d.vendor_id == VENDOR_AMD);
    let has_nvidia_gpu = pci
        .iter()
        .any(|d| legacy_drv_nvidia::drv_nvidia_match(d.vendor_id, d.class_code));

    let has_xhci = pci
        .iter()
        .any(|d| legacy_drv_xhci::drv_xhci_match(d.class_code, d.subclass, d.prog_if));
    let has_usb_leg = pci
        .iter()
        .any(|d| legacy_drv_usb_legacy::drv_usb_legacy_match(d.class_code, d.subclass, d.prog_if));

    let usb_driver = match (has_xhci, has_usb_leg) {
        (true, true) => "drv_xhci.kl (3.0/3.1) + drv_usb_legacy.kl (1.0/1.1/2.0)",
        (true, false) => "drv_xhci.kl (USB 2.0/3.0/3.1)",
        (false, true) => "drv_usb_legacy.kl (USB 1.0/1.1/2.0)",
        (false, false) => "drv_generic.kl (USB Fallback)",
    };

    let detect_net_driver = || -> &'static str {
        if pci.iter().any(|d| legacy_drv_e1000::drv_e1000_match(d.vendor_id, d.device_id)) {
            "drv_e1000.kl (82540EM/82543GC/82545EM)"
        } else if pci.iter().any(|d| legacy_drv_e1000e::drv_e1000e_match(d.vendor_id, d.device_id)) {
            "drv_e1000e.kl (PCIe GbE)"
        } else if pci.iter().any(|d| legacy_drv_rtl8169::drv_rtl8169_match(d.vendor_id, d.device_id)) {
            "drv_rtl8169.kl (RTL8111/8168 GbE)"
        } else if pci.iter().any(|d| legacy_drv_pcnet::drv_pcnet_match(d.vendor_id, d.device_id)) {
            "drv_pcnet.kl (AMD PCnet-FAST III)"
        } else if pci.iter().any(|d| {
            legacy_drv_virtio::drv_virtio_match(d.vendor_id, d.device_id)
                && matches!(
                    legacy_drv_virtio::classify_virtio_device(d.device_id),
                    legacy_drv_virtio::VirtioDeviceKind::Network
                )
        }) {
            "drv_virtio.kl (VirtIO-Net)"
        } else {
            "drv_generic.kl (PCI NIC)"
        }
    };

    if has_vbox_pci || cpu.hypervisor_sig.contains("VBox") {
        let net_drv = detect_net_driver();
        return PlatformReport {
            profile: HardwareProfile::VirtualBox,
            profile_name: "Oracle VirtualBox VM (VMMDev + VBE/VMSVGA + e1000/PCnet/VirtIO + AHCI)",
            hypervisor_sig: cpu.hypervisor_sig.clone(),
            gpu_driver: "drv_vbox.kl + UEFI GOP",
            net_driver: net_drv,
            storage_driver: "drv_ahci.kl + drv_ata.kl",
            usb_driver,
        };
    }

    if !cpu.is_hypervisor && (has_amd_gpu || has_amd_chipset || cpu.vendor == "AuthenticAMD") {
        return PlatformReport {
            profile: HardwareProfile::AmdBareMetal,
            profile_name: "AMD Bare-Metal Build (AMDGPU + Zen Optimized)",
            hypervisor_sig: cpu.hypervisor_sig.clone(),
            gpu_driver: if has_amd_gpu {
                "drv_amdgpu.kl (RDNA/Vega Optimized) + drv_hdmi.kl"
            } else if has_nvidia_gpu {
                "drv_nvidia.kl (GeForce/RTX Probe) + AMD Zen Host"
            } else {
                "drv_generic.kl + AMD Zen Host"
            },
            net_driver: detect_net_driver(),
            storage_driver: "drv_nvme.kl + drv_ahci.kl",
            usb_driver,
        };
    }

    if has_nvidia_gpu {
        return PlatformReport {
            profile: HardwareProfile::NvidiaGeneric,
            profile_name: "x86_64 PC + NVIDIA GPU (drv_nvidia.kl + Generic)",
            hypervisor_sig: cpu.hypervisor_sig.clone(),
            gpu_driver: "drv_nvidia.kl (GeForce/RTX Probe) + UEFI GOP",
            net_driver: detect_net_driver(),
            storage_driver: "drv_nvme.kl + drv_ahci.kl + drv_generic.kl",
            usb_driver,
        };
    }

    let profile_name = if cpu.is_hypervisor {
        if cpu.hypervisor_sig.contains("KVM") || cpu.hypervisor_sig.contains("TCG") {
            "QEMU/KVM Virtual Machine (VirtIO + Generic x86_64)"
        } else if cpu.hypervisor_sig.contains("VMware") {
            "VMware Virtual Machine (Generic x86_64)"
        } else {
            "x86_64 Hypervisor Guest (Universal Drivers)"
        }
    } else if cpu.vendor == "GenuineIntel" {
        "Intel Bare-Metal PC (UEFI GOP + Generic x86_64)"
    } else {
        "Generic x86_64 Machine (Universal Fallback Drivers)"
    };

    PlatformReport {
        profile: HardwareProfile::GenericX86_64,
        profile_name,
        hypervisor_sig: cpu.hypervisor_sig.clone(),
        gpu_driver: "drv_generic.kl (UEFI GOP)",
        net_driver: detect_net_driver(),
        storage_driver: "drv_ahci.kl + drv_nvme.kl + drv_ata.kl",
        usb_driver,
    }
}

pub fn detect_detailed_components(cpu: &CpuTopology, pci: &[PciFunction]) -> DetailedHardware {
    let profile = detect_hardware_profile(cpu, pci);
    let environment = if profile.profile == HardwareProfile::VirtualBox {
        "Oracle VirtualBox Guest VM"
    } else if cpu.is_hypervisor {
        if cpu.hypervisor_sig.contains("KVM") || cpu.hypervisor_sig.contains("TCG") {
            "QEMU / KVM Virtual Machine"
        } else if cpu.hypervisor_sig.contains("VMware") {
            "VMware Virtual Machine"
        } else {
            "Virtual Machine (Hypervisor)"
        }
    } else {
        "Bare-Metal Physical PC"
    };

    let host_bridge = pci
        .iter()
        .find(|d| d.class_code == 0x06 && d.subclass == 0x00)
        .map(|d| alloc::format!("{} {:04x}:{:04x}", pci_vendor_name(d.vendor_id), d.vendor_id, d.device_id));
    let lpc_bridge = pci
        .iter()
        .find(|d| d.class_code == 0x06 && d.subclass == 0x01)
        .map(|d| d.description);
    let board_chipset = match (host_bridge, lpc_bridge) {
        (Some(h), Some(l)) => alloc::format!("{} | {}", h, l),
        (Some(h), None) => h,
        (None, Some(l)) => String::from(l),
        (None, None) => String::from(environment),
    };

    let gpu_name = pci
        .iter()
        .find(|d| d.class_code == 0x03)
        .map(|d| d.description)
        .unwrap_or("UEFI GOP Framebuffer");

    let mut nic_names = Vec::new();
    let mut storage_names = Vec::new();
    let mut audio_names = Vec::new();
    let mut usb_names = Vec::new();
    for d in pci {
        if d.class_code == 0x02 {
            nic_names.push(alloc::format!("{} ({:04x}:{:04x})", d.description, d.vendor_id, d.device_id));
        } else if d.class_code == 0x01 {
            storage_names.push(alloc::format!("{} ({:04x}:{:04x})", d.description, d.vendor_id, d.device_id));
        } else if d.class_code == 0x04 {
            audio_names.push(alloc::format!("{} ({:04x}:{:04x})", d.description, d.vendor_id, d.device_id));
        } else if d.class_code == 0x0C && d.subclass == 0x03 {
            usb_names.push(alloc::format!("{} ({:04x}:{:04x})", d.description, d.vendor_id, d.device_id));
        }
    }

    DetailedHardware {
        environment,
        board_chipset,
        gpu_name,
        nic_names,
        storage_names,
        audio_names,
        usb_names,
    }
}

pub fn bind_pci_driver(d: &PciFunction, profile: HardwareProfile) -> &'static str {
    if profile == HardwareProfile::VirtualBox && legacy_drv_vbox::drv_vbox_match(d.vendor_id, d.device_id) {
        return "drv_vbox.kl [priority:VBox]";
    }
    if legacy_drv_amdgpu::drv_amdgpu_match(d.vendor_id, d.device_id) {
        return "drv_amdgpu.kl [priority:AMD]";
    }
    if legacy_drv_nvidia::drv_nvidia_match(d.vendor_id, d.class_code) {
        return "drv_nvidia.kl";
    }
    if legacy_drv_e1000::drv_e1000_match(d.vendor_id, d.device_id) {
        return "drv_e1000.kl";
    }
    if legacy_drv_e1000e::drv_e1000e_match(d.vendor_id, d.device_id) {
        return "drv_e1000e.kl";
    }
    if legacy_drv_rtl8169::drv_rtl8169_match(d.vendor_id, d.device_id) {
        return "drv_rtl8169.kl";
    }
    if legacy_drv_pcnet::drv_pcnet_match(d.vendor_id, d.device_id) {
        return "drv_pcnet.kl";
    }
    if legacy_drv_wifi::drv_wifi_match(d.class_code, d.subclass) {
        return "drv_wifi.kl (identify only, firmware required)";
    }
    if legacy_drv_ahci::drv_ahci_match(d.class_code, d.subclass, d.prog_if) {
        return "drv_ahci.kl";
    }
    if legacy_drv_ata::drv_ata_match(d.class_code, d.subclass) {
        return "drv_ata.kl";
    }
    if legacy_drv_nvme::drv_nvme_match(d.class_code, d.subclass, d.prog_if) {
        return "drv_nvme.kl";
    }
    if legacy_drv_hdmi::drv_hdmi_audio_match(d.vendor_id, d.device_id) {
        return "drv_hdmi.kl";
    }
    if legacy_drv_hda::drv_hda_match(d.class_code, d.subclass) {
        return "drv_hda.kl";
    }
    if legacy_drv_xhci::drv_xhci_match(d.class_code, d.subclass, d.prog_if) {
        return "drv_xhci.kl (USB 3.0/3.1)";
    }
    if legacy_drv_usb_legacy::drv_usb_legacy_match(d.class_code, d.subclass, d.prog_if) {
        return "drv_usb_legacy.kl (USB 1.x/2.0)";
    }
    if legacy_drv_vbox::drv_vbox_match(d.vendor_id, d.device_id) {
        return "drv_vbox.kl";
    }
    if legacy_drv_virtio::drv_virtio_match(d.vendor_id, d.device_id) {
        return "drv_virtio.kl";
    }
    if legacy_drv_acpi_ec::drv_smbus_match(d.vendor_id, d.device_id) {
        return "drv_acpi_ec.kl";
    }
    if legacy_drv_generic::drv_generic_match(d.class_code) {
        return "drv_generic.kl";
    }
    "(unbound)"
}

pub unsafe fn pci_read_u32(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
    let addr: u32 = 0x8000_0000
        | ((bus as u32) << 16)
        | (((dev as u32) & 0x1F) << 11)
        | (((func as u32) & 0x07) << 8)
        | ((offset as u32) & 0xFC);
    Port::<u32>::new(0x0CF8).write(addr);
    Port::<u32>::new(0x0CFC).read()
}

pub unsafe fn pci_write_u32(bus: u8, dev: u8, func: u8, offset: u8, value: u32) {
    let addr: u32 = 0x8000_0000
        | ((bus as u32) << 16)
        | (((dev as u32) & 0x1F) << 11)
        | (((func as u32) & 0x07) << 8)
        | ((offset as u32) & 0xFC);
    Port::<u32>::new(0x0CF8).write(addr);
    Port::<u32>::new(0x0CFC).write(value);
}

pub unsafe fn pci_read_bar64(bus: u8, dev: u8, func: u8, bar_offset: u8) -> u64 {
    let lo = pci_read_u32(bus, dev, func, bar_offset);
    if lo == 0 || lo == 0xFFFF_FFFF || (lo & 0x01) != 0 {
        return 0;
    }
    let bar_type = (lo >> 1) & 0x03;
    let phys_lo = (lo & 0xFFFF_FFF0) as u64;
    if bar_type == 0x02 && bar_offset <= 0x20 {
        let hi = pci_read_u32(bus, dev, func, bar_offset + 4) as u64;
        (hi << 32) | phys_lo
    } else {
        phys_lo
    }
}

pub unsafe fn pci_read_io_bar(bus: u8, dev: u8, func: u8, bar_offset: u8) -> u16 {
    let lo = pci_read_u32(bus, dev, func, bar_offset);
    if lo == 0 || lo == 0xFFFF_FFFF || (lo & 0x01) == 0 {
        return 0;
    }
    (lo & 0xFFFC) as u16
}

/// Scans BAR0..BAR5 (`0x10..=0x24`) for the first valid PCI I/O BAR.
pub unsafe fn pci_find_io_bar(bus: u8, dev: u8, func: u8) -> u16 {
    for off in [0x10u8, 0x14, 0x18, 0x1C, 0x20, 0x24] {
        let port = pci_read_io_bar(bus, dev, func, off);
        if port != 0 {
            return port;
        }
    }
    0
}

/// Scans BAR0..BAR5 (`0x10..=0x24`) for the first valid PCI MMIO BAR.
pub unsafe fn pci_find_mmio_bar(bus: u8, dev: u8, func: u8) -> u64 {
    let mut off = 0x10u8;
    while off <= 0x24 {
        let lo = pci_read_u32(bus, dev, func, off);
        if lo != 0 && lo != 0xFFFF_FFFF && (lo & 0x01) == 0 {
            let addr = pci_read_bar64(bus, dev, func, off);
            if addr != 0 {
                return addr;
            }
        }
        let bar_type = (lo >> 1) & 0x03;
        off += if (lo & 0x01) == 0 && bar_type == 0x02 { 8 } else { 4 };
    }
    0
}

pub unsafe fn pci_enable_mmio_busmaster(bus: u8, dev: u8, func: u8) {
    let cmd_sts = pci_read_u32(bus, dev, func, 0x04);
    let new_cmd = (cmd_sts & 0xFFFF) | 0x0006;
    if new_cmd != (cmd_sts & 0xFFFF) {
        pci_write_u32(bus, dev, func, 0x04, (cmd_sts & 0xFFFF_0000) | new_cmd);
    }
}

pub unsafe fn pci_enable_io_busmaster(bus: u8, dev: u8, func: u8) {
    let cmd_sts = pci_read_u32(bus, dev, func, 0x04);
    let new_cmd = (cmd_sts & 0xFFFF) | 0x0005;
    if new_cmd != (cmd_sts & 0xFFFF) {
        pci_write_u32(bus, dev, func, 0x04, (cmd_sts & 0xFFFF_0000) | new_cmd);
    }
}

pub unsafe fn pci_enable_all_busmaster(bus: u8, dev: u8, func: u8) {
    let cmd_sts = pci_read_u32(bus, dev, func, 0x04);
    let new_cmd = (cmd_sts & 0xFFFF) | 0x0007;
    if new_cmd != (cmd_sts & 0xFFFF) {
        pci_write_u32(bus, dev, func, 0x04, (cmd_sts & 0xFFFF_0000) | new_cmd);
    }
}

/// Ensures PCI Power Management capability (`0x01`) is in D0 (`PMCSR[1:0] == 0`) so cold
/// UEFI/BIOS-parked Ethernet controllers respond to MMIO/PHY/DMA cycles.
pub unsafe fn pci_ensure_d0(bus: u8, dev: u8, func: u8) {
    let cmd_sts = pci_read_u32(bus, dev, func, 0x04);
    let status = (cmd_sts >> 16) as u16;
    if (status & (1 << 4)) == 0 {
        return;
    }
    let mut cap_ptr = (pci_read_u32(bus, dev, func, 0x34) & 0xFC) as u8;
    for _ in 0..32u8 {
        if cap_ptr < 0x40 {
            break;
        }
        let cap_hdr = pci_read_u32(bus, dev, func, cap_ptr);
        let cap_id = (cap_hdr & 0xFF) as u8;
        let next = ((cap_hdr >> 8) & 0xFC) as u8;
        if cap_id == 0x01 {
            let pmcsr = pci_read_u32(bus, dev, func, cap_ptr.saturating_add(4));
            if (pmcsr & 0x03) != 0 {
                pci_write_u32(bus, dev, func, cap_ptr.saturating_add(4), pmcsr & !0x03);
                for _ in 0..50_000u32 {
                    core::hint::spin_loop();
                }
            }
            return;
        }
        if next == cap_ptr {
            break;
        }
        cap_ptr = next;
    }
}

/// Reads the negotiated PCI Express `(gen, width)` from PCIe Capability ID `0x10` Link Status (`+0x12`).
pub unsafe fn pci_read_pcie_link(bus: u8, dev: u8, func: u8) -> Option<(u8, u8)> {
    let cmd_sts = pci_read_u32(bus, dev, func, 0x04);
    let status = (cmd_sts >> 16) as u16;
    if (status & (1 << 4)) == 0 {
        return None;
    }
    let mut cap_ptr = (pci_read_u32(bus, dev, func, 0x34) & 0xFC) as u8;
    for _ in 0..32u8 {
        if cap_ptr < 0x40 {
            break;
        }
        let cap_hdr = pci_read_u32(bus, dev, func, cap_ptr);
        let cap_id = (cap_hdr & 0xFF) as u8;
        let next = ((cap_hdr >> 8) & 0xFC) as u8;
        if cap_id == 0x10 {
            let link_sts = (pci_read_u32(bus, dev, func, cap_ptr.saturating_add(0x10)) >> 16) as u16;
            let gen = (link_sts & 0x0F) as u8;
            let width = ((link_sts >> 4) & 0x3F) as u8;
            if gen != 0 && width != 0 {
                return Some((gen, width));
            }
            return None;
        }
        if next == cap_ptr {
            break;
        }
        cap_ptr = next;
    }
    None
}

#[derive(Debug, Clone)]
pub struct NetHardwareSnapshot {
    pub has_ethernet: bool,
    pub ethernet_up: bool,
    pub ethernet_speed_mbps: u16,
    pub ethernet_name: &'static str,
    pub ethernet_mac: [u8; 6],
    pub ethernet_link_known: bool,
    pub has_wifi_hw: bool,
    pub wifi_name: &'static str,
    pub wifi_status: &'static str,
    pub has_bluetooth_pci: bool,
}

/// Probes live PCI network hardware. Link state is only reported when a driver actually read it
/// from the controller's registers (`ethernet_link_known`); an unrecognised NIC is listed but its
/// link state is never invented.
pub fn probe_network_hardware() -> NetHardwareSnapshot {
    let devs = unsafe { scan_pci() };
    let mut snap = NetHardwareSnapshot {
        has_ethernet: false,
        ethernet_up: false,
        ethernet_speed_mbps: 0,
        ethernet_name: "None",
        ethernet_mac: [0; 6],
        ethernet_link_known: false,
        has_wifi_hw: false,
        wifi_name: "No Wireless Card",
        wifi_status: "",
        has_bluetooth_pci: false,
    };

    if let Some(active) = crate::net::snapshot() {
        snap.has_ethernet = true;
        snap.ethernet_name = active.driver_name;
        snap.ethernet_up = active.link_up;
        snap.ethernet_speed_mbps = if active.link_up { active.speed_mbps } else { 0 };
        snap.ethernet_mac = active.mac;
        snap.ethernet_link_known = true;
        if active.link_up {
            // Fast path: active NIC is online; still scan for Wi-Fi / BT below.
        }
    } else if let Some((info, _phy)) = crate::rtlnic::device_info() {
        snap.has_ethernet = true;
        snap.ethernet_name = info.family;
        snap.ethernet_up = info.link_up;
        snap.ethernet_speed_mbps = if info.link_up { info.speed_mbps } else { 0 };
        snap.ethernet_mac = info.mac;
        snap.ethernet_link_known = true;
    }

    let apply_eth_probe = |snap: &mut NetHardwareSnapshot, name: &'static str, up: bool, spd: u16, mac: [u8; 6]| {
        if !snap.ethernet_link_known || (up && !snap.ethernet_up) {
            snap.has_ethernet = true;
            snap.ethernet_name = name;
            snap.ethernet_up = up;
            snap.ethernet_speed_mbps = if up { spd } else { 0 };
            snap.ethernet_mac = mac;
            snap.ethernet_link_known = true;
        }
    };

    for d in &devs {
        if !snap.ethernet_up && legacy_drv_e1000::drv_e1000_match(d.vendor_id, d.device_id) {
            let bar = if d.bar0_phys != 0 {
                d.bar0_phys
            } else {
                unsafe { pci_find_mmio_bar(d.bus, d.dev, d.func) }
            };
            if bar != 0 {
                unsafe {
                    pci_ensure_d0(d.bus, d.dev, d.func);
                    pci_enable_mmio_busmaster(d.bus, d.dev, d.func);
                }
                if let Some(mmio) = unsafe { crate::mem::map_mmio_pages(bar, 32) } {
                    unsafe { legacy_drv_e1000::enable_e1000_link(mmio) };
                    let i = unsafe { legacy_drv_e1000::probe_e1000_mmio(mmio) };
                    apply_eth_probe(&mut snap, legacy_drv_e1000::device_name(d.device_id), i.link_up, i.speed_mbps, i.mac);
                }
            }
        } else if !snap.ethernet_up && legacy_drv_e1000e::drv_e1000e_match(d.vendor_id, d.device_id) {
            let bar = if d.bar0_phys != 0 {
                d.bar0_phys
            } else {
                unsafe { pci_find_mmio_bar(d.bus, d.dev, d.func) }
            };
            if bar != 0 {
                unsafe {
                    pci_ensure_d0(d.bus, d.dev, d.func);
                    pci_enable_mmio_busmaster(d.bus, d.dev, d.func);
                }
                if let Some(mmio) = unsafe { crate::mem::map_mmio_pages(bar, 32) } {
                    unsafe {
                        legacy_drv_e1000e::set_link_up(mmio);
                        let _ = legacy_drv_e1000e::ensure_phy_link(mmio);
                    }
                    let mut i = unsafe { legacy_drv_e1000e::probe_e1000e_mmio(mmio) };
                    if !i.link_up && unsafe { legacy_drv_e1000e::mdic_phy_link_up(mmio) } {
                        i.link_up = true;
                        if i.speed_mbps == 0 {
                            i.speed_mbps = 1000;
                        }
                    }
                    apply_eth_probe(
                        &mut snap,
                        legacy_drv_e1000e::device_name(d.device_id).unwrap_or("Intel Gigabit Ethernet"),
                        i.link_up,
                        i.speed_mbps,
                        i.mac,
                    );
                }
            }
        } else if !snap.ethernet_up && legacy_drv_rtl8169::drv_rtl8169_match(d.vendor_id, d.device_id) {
            let bar = unsafe { crate::rtlnic::resolve_rtl_mmio_bar(d) };
            if bar != 0 {
                unsafe {
                    pci_ensure_d0(d.bus, d.dev, d.func);
                    pci_enable_all_busmaster(d.bus, d.dev, d.func);
                }
                if let Some(mmio) = unsafe { crate::mem::map_mmio_pages(bar, 2) } {
                    let i = unsafe { legacy_drv_rtl8169::probe_rtl8169_mmio(mmio, d.device_id) };
                    let mut link_up = i.link_up;
                    let mut speed = i.speed_mbps;
                    if !link_up {
                        let phy = unsafe { legacy_drv_rtl8169::probe_rtl8169_phy_for_device(mmio, d.device_id) };
                        if phy.mdio_ok && (phy.bmsr & legacy_drv_rtl8169::BMSR_LSTATUS) != 0 {
                            let (_, _, spd) = legacy_drv_rtl8169::decode_mii_link(&phy);
                            link_up = true;
                            if speed == 0 {
                                speed = spd;
                            }
                        }
                    }
                    apply_eth_probe(&mut snap, i.family, link_up, speed, i.mac);
                }
            }
        } else if !snap.ethernet_up && legacy_drv_pcnet::drv_pcnet_match(d.vendor_id, d.device_id) {
            let io_base = unsafe { pci_find_io_bar(d.bus, d.dev, d.func) };
            if io_base != 0 {
                unsafe {
                    pci_ensure_d0(d.bus, d.dev, d.func);
                    pci_enable_io_busmaster(d.bus, d.dev, d.func);
                }
                let mut mac = [0u8; 6];
                for (idx, b) in mac.iter_mut().enumerate() {
                    *b = unsafe { Port::<u8>::new(io_base + idx as u16).read() };
                }
                let up = unsafe {
                    Port::<u32>::new(io_base + legacy_drv_pcnet::PORT_RDP32).write(0);
                    let mut m_up = None;
                    for phy in [30u32, 0u32] {
                        Port::<u32>::new(io_base + legacy_drv_pcnet::PORT_RAP32)
                            .write(legacy_drv_pcnet::BCR_MII_ADDR);
                        Port::<u32>::new(io_base + legacy_drv_pcnet::PORT_BDP32).write((phy << 5) | 1);
                        Port::<u32>::new(io_base + legacy_drv_pcnet::PORT_RAP32)
                            .write(legacy_drv_pcnet::BCR_MII_DATA);
                        let _ = Port::<u32>::new(io_base + legacy_drv_pcnet::PORT_BDP32).read();
                        let bmsr = Port::<u32>::new(io_base + legacy_drv_pcnet::PORT_BDP32).read();
                        if bmsr != 0 && bmsr != 0xFFFF {
                            m_up = Some((bmsr & (1 << 2)) != 0);
                            break;
                        }
                    }
                    m_up.unwrap_or_else(|| {
                        Port::<u32>::new(io_base + legacy_drv_pcnet::PORT_RAP32)
                            .write(legacy_drv_pcnet::BCR_LNKST);
                        (Port::<u32>::new(io_base + legacy_drv_pcnet::PORT_BDP32).read() & 0x8000) == 0
                    })
                };
                apply_eth_probe(&mut snap, "AMD PCnet-FAST III (Am79C973)", up, 100, mac);
            }
        } else if !snap.ethernet_up
            && legacy_drv_virtio::drv_virtio_match(d.vendor_id, d.device_id)
            && matches!(
                legacy_drv_virtio::classify_virtio_device(d.device_id),
                legacy_drv_virtio::VirtioDeviceKind::Network
            )
        {
            let io_base = unsafe { pci_find_io_bar(d.bus, d.dev, d.func) };
            if io_base != 0 {
                unsafe {
                    pci_ensure_d0(d.bus, d.dev, d.func);
                    pci_enable_io_busmaster(d.bus, d.dev, d.func);
                }
                let feat = unsafe { Port::<u32>::new(io_base + legacy_drv_virtio::VIRTIO_REG_DEV_FEATURES).read() };
                let mut mac = [0u8; 6];
                if (feat & legacy_drv_virtio::VIRTIO_NET_F_MAC) != 0 {
                    for (idx, b) in mac.iter_mut().enumerate() {
                        *b = unsafe { Port::<u8>::new(io_base + legacy_drv_virtio::VIRTIO_NET_MAC0 + idx as u16).read() };
                    }
                }
                let up = if (feat & legacy_drv_virtio::VIRTIO_NET_F_STATUS) != 0 {
                    (unsafe { Port::<u16>::new(io_base + legacy_drv_virtio::VIRTIO_NET_STATUS).read() } & 1) != 0
                } else {
                    true
                };
                apply_eth_probe(&mut snap, "VirtIO PCI Network Adapter", up, 1000, mac);
            }
        } else if legacy_drv_wifi::drv_wifi_match(d.class_code, d.subclass) {
            let a = legacy_drv_wifi::identify(d.vendor_id, d.device_id);
            snap.has_wifi_hw = true;
            snap.wifi_name = a.family;
            snap.wifi_status = legacy_drv_wifi::status_text(&a);
        } else if d.class_code == 0x02 && d.subclass == 0x00 && !snap.has_ethernet {
            snap.has_ethernet = true;
            snap.ethernet_name = d.description;
        }
    }
    snap
}

/// Reads ACPI Embedded Controller (`0x66`) & hypervisor status for honest power reporting.
pub fn probe_battery_ec() -> legacy_drv_acpi_ec::PowerHardwareStatus {
    let cpu = cpu_info();
    let raw_ec = unsafe { Port::<u8>::new(legacy_drv_acpi_ec::EC_PORT_CMD_STS).read() };
    legacy_drv_acpi_ec::probe_power_hardware(raw_ec, cpu.is_hypervisor)
}

static PCI_CACHE: spin::Once<Vec<PciFunction>> = spin::Once::new();

/// Returns the cached PCI bus enumeration so interactive apps do not pay 8,192+ port exits per call.
pub unsafe fn scan_pci() -> Vec<PciFunction> {
    PCI_CACHE.call_once(|| scan_pci_raw()).clone()
}

/// Performs an uncached full PCI bus scan (256 buses x 32 slots).
pub unsafe fn rescan_pci() -> Vec<PciFunction> {
    scan_pci_raw()
}

unsafe fn scan_pci_raw() -> Vec<PciFunction> {
    let mut out = Vec::new();
    for bus in 0..=255u8 {
        for dev in 0..32u8 {
            let id0 = pci_read_u32(bus, dev, 0, 0x00);
            if (id0 & 0xFFFF) == 0xFFFF {
                continue;
            }
            let hdr = ((pci_read_u32(bus, dev, 0, 0x0C) >> 16) & 0xFF) as u8;
            let funcs = if (hdr & 0x80) != 0 { 8 } else { 1 };
            for func in 0..funcs {
                let id = pci_read_u32(bus, dev, func, 0x00);
                let vendor_id = (id & 0xFFFF) as u16;
                if vendor_id == 0xFFFF {
                    continue;
                }
                let device_id = ((id >> 16) & 0xFFFF) as u16;
                let class_reg = pci_read_u32(bus, dev, func, 0x08);
                let class_code = ((class_reg >> 24) & 0xFF) as u8;
                let subclass = ((class_reg >> 16) & 0xFF) as u8;
                let prog_if = ((class_reg >> 8) & 0xFF) as u8;
                let revision = (class_reg & 0xFF) as u8;
                let bar0_phys = pci_read_bar64(bus, dev, func, 0x10);
                let bar5_phys = pci_read_bar64(bus, dev, func, 0x24);
                let irq_line = (pci_read_u32(bus, dev, func, 0x3C) & 0xFF) as u8;

                out.push(PciFunction {
                    bus,
                    dev,
                    func,
                    vendor_id,
                    device_id,
                    class_code,
                    subclass,
                    prog_if,
                    revision,
                    bar0_phys,
                    bar5_phys,
                    irq_line,
                    description: describe_pci(vendor_id, device_id, revision, class_code, subclass, prog_if),
                });
            }
        }
    }
    out
}

fn describe_pci(vendor: u16, device: u16, revision: u8, class: u8, sub: u8, prog_if: u8) -> &'static str {
    if legacy_drv_amdgpu::drv_amdgpu_match(vendor, device) {
        return legacy_drv_amdgpu::amd_gpu_name(device, revision);
    }
    if let Some(name) = legacy_drv_amd_chipset::chipset_name(vendor, device) {
        return name;
    }
    if legacy_drv_nvidia::drv_nvidia_match(vendor, class) {
        return "NVIDIA GeForce / RTX GPU (GOP)";
    }
    if legacy_drv_e1000::drv_e1000_match(vendor, device) {
        return legacy_drv_e1000::device_name(device);
    }
    if vendor == VENDOR_INTEL {
        if let Some(name) = legacy_drv_e1000e::device_name(device) {
            return name;
        }
    }
    if legacy_drv_rtl8169::drv_rtl8169_match(vendor, device) {
        return legacy_drv_rtl8169::family_for_device(device);
    }
    if legacy_drv_pcnet::drv_pcnet_match(vendor, device) {
        return "AMD PCnet-FAST III Ethernet (Am79C973)";
    }
    if legacy_drv_vbox::drv_vbox_match(vendor, device) {
        return legacy_drv_vbox::vbox_device_name(vendor, device);
    }
    if legacy_drv_virtio::drv_virtio_match(vendor, device) {
        return match legacy_drv_virtio::classify_virtio_device(device) {
            legacy_drv_virtio::VirtioDeviceKind::Network => "VirtIO PCI Network Adapter",
            legacy_drv_virtio::VirtioDeviceKind::Block => "VirtIO PCI Block Controller",
            legacy_drv_virtio::VirtioDeviceKind::Gpu => "VirtIO PCI Display Controller",
            _ => "VirtIO PCI Device",
        };
    }
    if legacy_drv_acpi_ec::drv_smbus_match(vendor, device) {
        return match legacy_drv_acpi_ec::classify_smbus(vendor, device) {
            legacy_drv_acpi_ec::SmbusChipset::IntelPiix4 => "Intel PIIX4 Power / SMBus Controller",
            legacy_drv_acpi_ec::SmbusChipset::AmdFch => "AMD FCH SMBus / ACPI Controller",
            _ => "SMBus Controller",
        };
    }
    if legacy_drv_ahci::drv_ahci_match(class, sub, prog_if) {
        return "AHCI SATA Storage Controller";
    }
    if legacy_drv_ata::drv_ata_match(class, sub) {
        return "IDE / ATA Storage Controller";
    }
    if legacy_drv_nvme::drv_nvme_match(class, sub, prog_if) {
        return "NVMe PCIe Storage Controller";
    }
    if legacy_drv_hdmi::drv_hdmi_audio_match(vendor, device) {
        return legacy_drv_hdmi::hdmi_audio_name(device);
    }
    if legacy_drv_hda::drv_hda_match(class, sub) {
        return "HD Audio Controller (HDA)";
    }
    if legacy_drv_xhci::drv_xhci_match(class, sub, prog_if) {
        return "USB 3.0 / 3.1 xHCI Host Controller";
    }
    if let Some(usb_kind) = legacy_drv_usb_legacy::classify_usb_legacy(class, sub, prog_if) {
        return match usb_kind {
            legacy_drv_usb_legacy::UsbLegacyKind::UhciUsb1 => "USB 1.0/1.1 UHCI Host Controller",
            legacy_drv_usb_legacy::UsbLegacyKind::OhciUsb1 => "USB 1.0/1.1 OHCI Host Controller",
            legacy_drv_usb_legacy::UsbLegacyKind::EhciUsb2 => "USB 2.0 EHCI High-Speed Controller",
        };
    }
    if vendor == VENDOR_AMD_HOST {
        if let Some(r) = legacy_drv_amd_chipset::role(vendor, class, sub, prog_if) {
            return legacy_drv_amd_chipset::role_label(r);
        }
    }
    match (vendor, class, sub) {
        (_, 0x03, _) => "Display Controller (Generic GOP)",
        (_, 0x04, 0x01) => "ICH AC97 Audio Controller",
        (_, 0x02, 0x80) => "802.11 Wireless Network Adapter",
        (_, 0x02, _) => "Generic PCI Network Controller",
        (_, 0x0C, 0x03) => "Generic USB Host Controller",
        _ => "PCI/PCIe Device",
    }
}

#[derive(Debug, Clone)]
pub struct VboxHardwareSnapshot {
    pub has_vmmdev: bool,
    pub vmmdev_io_port: u16,
    pub vmmdev_mmio: Option<legacy_drv_vbox::VmmDevMmioInfo>,
    pub guest_info_rc: Option<i32>,
    pub guest_info2_rc: Option<i32>,
    pub host_time_ms: Option<u64>,
    pub mouse_features: Option<u32>,
    pub display_req: Option<(u32, u32, u32)>,
    pub has_vmsvga: bool,
    pub vmsvga_io_base: u16,
    pub vmsvga_id: Option<u32>,
    pub vmsvga_vram_mib: Option<u32>,
    pub vmsvga_max_res: Option<(u32, u32)>,
    pub has_vbe: bool,
    pub vbe_id: Option<u16>,
    pub vbe_vram_mib: Option<u32>,
}

unsafe fn submit_vmmdev_req<T: Copy>(io_port: u16, dma_phys: u64, dma_virt: *mut u8, req: T) -> Option<T> {
    if io_port == 0 || dma_phys == 0 || dma_phys > (u32::MAX as u64) || core::mem::size_of::<T>() > 4096 {
        return None;
    }
    core::ptr::write_bytes(dma_virt, 0, core::mem::size_of::<T>());
    core::ptr::write_volatile(dma_virt as *mut T, req);
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    Port::<u32>::new(io_port).write(dma_phys as u32);
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    Some(core::ptr::read_volatile(dma_virt as *const T))
}

unsafe fn vmsvga_read_reg(io_base: u16, reg: u32) -> u32 {
    Port::<u32>::new(io_base).write(reg);
    Port::<u32>::new(io_base.saturating_add(1)).read()
}

/// Probes VirtualBox VMMDev (`80EE:CAFE`), Legacy VBE (`80EE:BEEF`), and VMSVGA II (`15AD:0405`) hardware.
pub fn probe_vbox_guest() -> Option<VboxHardwareSnapshot> {
    let devs = unsafe { scan_pci() };
    let mut has_any = false;
    let mut snap = VboxHardwareSnapshot {
        has_vmmdev: false,
        vmmdev_io_port: 0,
        vmmdev_mmio: None,
        guest_info_rc: None,
        guest_info2_rc: None,
        host_time_ms: None,
        mouse_features: None,
        display_req: None,
        has_vmsvga: false,
        vmsvga_io_base: 0,
        vmsvga_id: None,
        vmsvga_vram_mib: None,
        vmsvga_max_res: None,
        has_vbe: false,
        vbe_id: None,
        vbe_vram_mib: None,
    };

    for d in &devs {
        if d.vendor_id == VENDOR_VIRTUALBOX && d.device_id == legacy_drv_vbox::PCI_DEV_VBOX_GUEST {
            has_any = true;
            snap.has_vmmdev = true;
            unsafe {
                pci_enable_io_busmaster(d.bus, d.dev, d.func);
                pci_enable_mmio_busmaster(d.bus, d.dev, d.func);
            }
            let io_port = unsafe { pci_read_io_bar(d.bus, d.dev, d.func, 0x10) };
            let bar1_mmio = unsafe { pci_read_bar64(d.bus, d.dev, d.func, 0x14) };
            snap.vmmdev_io_port = io_port;
            if bar1_mmio != 0 {
                if let Some(mmio) = unsafe { crate::mem::map_mmio_pages(bar1_mmio, 1) } {
                    snap.vmmdev_mmio = Some(unsafe { legacy_drv_vbox::probe_vmmdev_mmio(mmio) });
                }
            }
            if io_port != 0 {
                if let Some((dma_phys, dma_virt)) = crate::mem::alloc_dma_page() {
                    unsafe {
                        if let Some(r) = submit_vmmdev_req(
                            io_port,
                            dma_phys,
                            dma_virt,
                            legacy_drv_vbox::VmmDevReqReportGuestInfo::new(legacy_drv_vbox::VMMDEV_OSTYPE_FREEBSD64),
                        ) {
                            snap.guest_info_rc = Some(r.header.rc);
                        }
                        if let Some(r2) = submit_vmmdev_req(
                            io_port,
                            dma_phys,
                            dma_virt,
                            legacy_drv_vbox::VmmDevReqReportGuestInfo2::new(0, 2, 0, b"LegacyOS 0.2.0-kernel"),
                        ) {
                            snap.guest_info2_rc = Some(r2.header.rc);
                        }
                        if let Some(rt) = submit_vmmdev_req(
                            io_port,
                            dma_phys,
                            dma_virt,
                            legacy_drv_vbox::VmmDevReqGetHostTime::new(),
                        ) {
                            if rt.header.rc >= 0 {
                                snap.host_time_ms = Some(rt.time_ms);
                            }
                        }
                        if let Some(rm) = submit_vmmdev_req(
                            io_port,
                            dma_phys,
                            dma_virt,
                            legacy_drv_vbox::VmmDevReqMouseStatus::get(),
                        ) {
                            if rm.header.rc >= 0 {
                                snap.mouse_features = Some(rm.mouse_features);
                            }
                        }
                        if let Some(rd) = submit_vmmdev_req(
                            io_port,
                            dma_phys,
                            dma_virt,
                            legacy_drv_vbox::VmmDevReqDisplayChange2::new(0, 0),
                        ) {
                            if rd.header.rc >= 0 && rd.xres > 0 && rd.yres > 0 {
                                snap.display_req = Some((rd.xres, rd.yres, rd.bpp));
                            }
                        }
                    }
                    crate::mem::free_dma_page(dma_phys);
                }
            }
        } else if d.vendor_id == VENDOR_VMWARE && d.device_id == legacy_drv_vbox::PCI_DEV_VMSVGA {
            has_any = true;
            snap.has_vmsvga = true;
            unsafe { pci_enable_io_busmaster(d.bus, d.dev, d.func) };
            let io_base = unsafe { pci_read_io_bar(d.bus, d.dev, d.func, 0x10) };
            snap.vmsvga_io_base = io_base;
            if io_base != 0 {
                unsafe {
                    Port::<u32>::new(io_base).write(legacy_drv_vbox::SVGA_REG_ID);
                    Port::<u32>::new(io_base.saturating_add(1)).write(0x9000_0002);
                    let id = Port::<u32>::new(io_base.saturating_add(1)).read();
                    if legacy_drv_vbox::svga_id_supported(id) {
                        snap.vmsvga_id = Some(id);
                        let vram = vmsvga_read_reg(io_base, legacy_drv_vbox::SVGA_REG_VRAM_SIZE);
                        let mw = vmsvga_read_reg(io_base, legacy_drv_vbox::SVGA_REG_MAX_WIDTH);
                        let mh = vmsvga_read_reg(io_base, legacy_drv_vbox::SVGA_REG_MAX_HEIGHT);
                        if vram > 0 && vram != 0xFFFF_FFFF {
                            snap.vmsvga_vram_mib = Some(vram / (1024 * 1024));
                        }
                        if mw > 0 && mh > 0 && mw < 32768 && mh < 32768 {
                            snap.vmsvga_max_res = Some((mw, mh));
                        }
                    }
                }
            }
        } else if d.vendor_id == VENDOR_VIRTUALBOX && d.device_id == legacy_drv_vbox::PCI_DEV_VBOX_GFX {
            has_any = true;
            snap.has_vbe = true;
        }
    }

    if snap.has_vbe || snap.has_vmmdev {
        unsafe {
            let mut idx = Port::<u16>::new(legacy_drv_vbox::VBE_DISPI_IOPORT_INDEX);
            let mut dat = Port::<u16>::new(legacy_drv_vbox::VBE_DISPI_IOPORT_DATA);
            idx.write(legacy_drv_vbox::VBE_DISPI_INDEX_ID);
            let id = dat.read();
            if (0xB0C0..=0xB0C6).contains(&id) {
                snap.has_vbe = true;
                snap.vbe_id = Some(id);
                idx.write(legacy_drv_vbox::VBE_DISPI_INDEX_VRAM_SIZE_64K);
                let vram64k = dat.read();
                let mib = legacy_drv_vbox::decode_vbe_vram_mib(vram64k);
                if mib > 0 {
                    snap.vbe_vram_mib = Some(mib);
                }
            }
        }
    }

    if has_any { Some(snap) } else { None }
}
