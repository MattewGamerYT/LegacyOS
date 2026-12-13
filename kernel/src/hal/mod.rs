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

    if has_vbox_pci || cpu.hypervisor_sig.contains("VBox") {
        return PlatformReport {
            profile: HardwareProfile::VirtualBox,
            profile_name: "Oracle VirtualBox VM (VMSVGA + e1000 + AHCI)",
            hypervisor_sig: cpu.hypervisor_sig.clone(),
            gpu_driver: "drv_vbox.kl + UEFI GOP",
            net_driver: "drv_e1000.kl (82540EM)",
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
            } else {
                "drv_generic.kl + AMD Zen Host"
            },
            net_driver: if pci.iter().any(|d| legacy_drv_e1000::drv_e1000_match(d.vendor_id, d.device_id)) {
                "drv_e1000.kl"
            } else {
                "drv_generic.kl (PCI NIC)"
            },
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
            net_driver: if pci.iter().any(|d| legacy_drv_e1000::drv_e1000_match(d.vendor_id, d.device_id)) {
                "drv_e1000.kl"
            } else {
                "drv_generic.kl (PCI NIC)"
            },
            storage_driver: "drv_nvme.kl + drv_ahci.kl + drv_generic.kl",
            usb_driver,
        };
    }

    PlatformReport {
        profile: HardwareProfile::GenericX86_64,
        profile_name: "Generic x86_64 Machine (Universal Fallback Drivers)",
        hypervisor_sig: cpu.hypervisor_sig.clone(),
        gpu_driver: "drv_generic.kl (UEFI GOP)",
        net_driver: if pci.iter().any(|d| legacy_drv_e1000::drv_e1000_match(d.vendor_id, d.device_id)) {
            "drv_e1000.kl"
        } else {
            "drv_generic.kl (NIC)"
        },
        storage_driver: "drv_ahci.kl + drv_nvme.kl + drv_ata.kl",
        usb_driver,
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

    for d in &devs {
        if snap.has_ethernet && snap.ethernet_link_known {
            // Already have a NIC with a real link reading; still scan for Wi-Fi below.
        }
        if !snap.ethernet_link_known && legacy_drv_e1000::drv_e1000_match(d.vendor_id, d.device_id) && d.bar0_phys != 0 {
            unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
            if let Some(mmio) = unsafe { crate::mem::map_mmio_pages(d.bar0_phys, 32) } {
                unsafe { legacy_drv_e1000::enable_e1000_link(mmio) };
                let i = unsafe { legacy_drv_e1000::probe_e1000_mmio(mmio) };
                snap.has_ethernet = true;
                snap.ethernet_name = "Intel 82540EM/82545EM Gigabit Ethernet";
                snap.ethernet_up = i.link_up;
                snap.ethernet_speed_mbps = if i.link_up { i.speed_mbps } else { 0 };
                snap.ethernet_mac = i.mac;
                snap.ethernet_link_known = true;
            }
        } else if !snap.ethernet_link_known && legacy_drv_e1000e::drv_e1000e_match(d.vendor_id, d.device_id) && d.bar0_phys != 0 {
            unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
            if let Some(mmio) = unsafe { crate::mem::map_mmio_pages(d.bar0_phys, 32) } {
                unsafe { legacy_drv_e1000e::set_link_up(mmio) };
                let i = unsafe { legacy_drv_e1000e::probe_e1000e_mmio(mmio) };
                snap.has_ethernet = true;
                snap.ethernet_name = legacy_drv_e1000e::device_name(d.device_id).unwrap_or("Intel Gigabit Ethernet");
                snap.ethernet_up = i.link_up;
                snap.ethernet_speed_mbps = if i.link_up { i.speed_mbps } else { 0 };
                snap.ethernet_mac = i.mac;
                snap.ethernet_link_known = true;
            }
        } else if !snap.ethernet_link_known && legacy_drv_rtl8169::drv_rtl8169_match(d.vendor_id, d.device_id) {
            // RTL8169 family exposes registers in BAR2 (MMIO) on PCIe parts, BAR0 (I/O) on older PCI.
            let bar = unsafe { pci_read_bar64(d.bus, d.dev, d.func, 0x18) };
            let bar = if bar != 0 { bar } else { d.bar0_phys };
            if bar != 0 {
                unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
                if let Some(mmio) = unsafe { crate::mem::map_mmio_pages(bar, 1) } {
                    let i = unsafe { legacy_drv_rtl8169::probe_rtl8169_mmio(mmio, d.device_id) };
                    snap.has_ethernet = true;
                    snap.ethernet_name = i.family;
                    snap.ethernet_up = i.link_up;
                    snap.ethernet_speed_mbps = if i.link_up { i.speed_mbps } else { 0 };
                    snap.ethernet_mac = i.mac;
                    snap.ethernet_link_known = true;
                }
            }
        } else if legacy_drv_wifi::drv_wifi_match(d.class_code, d.subclass) {
            let a = legacy_drv_wifi::identify(d.vendor_id, d.device_id);
            snap.has_wifi_hw = true;
            snap.wifi_name = a.family;
            snap.wifi_status = legacy_drv_wifi::status_text(&a);
        } else if d.class_code == 0x02 && d.subclass == 0x00 && !snap.has_ethernet {
            // An Ethernet controller we have no driver for: report it, but do not invent link state.
            snap.has_ethernet = true;
            snap.ethernet_name = d.description;
        }
    }
    snap
}

/// Reads ACPI Embedded Controller (`0x66`) & hypervisor status for honest power reporting.
pub fn probe_battery_ec() -> legacy_drv_acpi_ec::PowerHardwareStatus {
    let cpu = detect_cpu();
    let raw_ec = unsafe { Port::<u8>::new(legacy_drv_acpi_ec::EC_PORT_CMD_STS).read() };
    legacy_drv_acpi_ec::probe_power_hardware(raw_ec, cpu.is_hypervisor)
}

pub unsafe fn scan_pci() -> Vec<PciFunction> {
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
        return "Intel 82540EM Gigabit Ethernet (e1000)";
    }
    if legacy_drv_vbox::drv_vbox_match(vendor, device) {
        return "Oracle VirtualBox Guest / VMSVGA Device";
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
        return "AMD Radeon HDMI/DP Audio Controller";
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
    match (vendor, class, sub) {
        (VENDOR_AMD_HOST, 0x06, 0x00) => "AMD Zen Host Bridge",
        (_, 0x03, _) => "Display Controller (Generic GOP)",
        (_, 0x04, 0x01) => "ICH AC97 Audio Controller",
        (_, 0x02, 0x80) => "802.11 Wireless Network Adapter",
        (_, 0x02, _) => "Generic PCI Network Controller",
        (_, 0x0C, 0x03) => "Generic USB Host Controller",
        _ => "PCI/PCIe Device",
    }
}
