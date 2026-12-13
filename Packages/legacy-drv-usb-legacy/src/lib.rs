#![no_std]

//! LegacyOS USB 1.0 / 1.1 / 2.0 Host Controller Driver (`drv_usb_legacy.kl`).
//! Supports:
//! - UHCI (`0C:03:00`) — USB 1.0 / 1.1 Low-Speed (1.5 Mbps) & Full-Speed (12 Mbps)
//! - OHCI (`0C:03:10`) — USB 1.0 / 1.1 Low-Speed & Full-Speed MMIO
//! - EHCI (`0C:03:20`) — USB 2.0 High-Speed (480 Mbps) MMIO + Companion Ports

extern crate alloc;

use alloc::vec::Vec;

pub const USB_CLASS: u8 = 0x0C;
pub const USB_SUBCLASS: u8 = 0x03;
pub const PROGIF_UHCI: u8 = 0x00;
pub const PROGIF_OHCI: u8 = 0x10;
pub const PROGIF_EHCI: u8 = 0x20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbLegacyKind {
    UhciUsb1,
    OhciUsb1,
    EhciUsb2,
}

#[derive(Debug, Clone, Copy)]
pub struct EhciControllerInfo {
    pub cap_length: u8,
    pub hci_version: u16,
    pub num_ports: u8,
    pub num_companions: u8,
    pub addr_64bit: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct UsbLegacyPortStatus {
    pub port: u8,
    pub connected: bool,
    pub enabled: bool,
    pub low_or_companion: bool,
    pub high_speed_usb2: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct OhciControllerInfo {
    pub revision: u8,
    pub num_ports: u8,
}

pub fn classify_usb_legacy(class_code: u8, subclass: u8, prog_if: u8) -> Option<UsbLegacyKind> {
    if class_code != USB_CLASS || subclass != USB_SUBCLASS {
        return None;
    }
    match prog_if {
        PROGIF_UHCI => Some(UsbLegacyKind::UhciUsb1),
        PROGIF_OHCI => Some(UsbLegacyKind::OhciUsb1),
        PROGIF_EHCI => Some(UsbLegacyKind::EhciUsb2),
        _ => None,
    }
}

/// Probes USB 2.0 EHCI capability registers & connected ports via BAR0 MMIO.
///
/// # Safety
/// `bar0_virt` must map at least 4 KiB of EHCI BAR0 MMIO.
pub unsafe fn probe_ehci_mmio(bar0_virt: *const u8) -> (EhciControllerInfo, Vec<UsbLegacyPortStatus>) {
    let cap_length = core::ptr::read_volatile(bar0_virt);
    let hci_version = core::ptr::read_volatile(bar0_virt.add(0x02) as *const u16);
    let hcsparams = core::ptr::read_volatile(bar0_virt.add(0x04) as *const u32);
    let hccparams = core::ptr::read_volatile(bar0_virt.add(0x08) as *const u32);

    let num_ports = (hcsparams & 0x0F) as u8;
    let num_companions = ((hcsparams >> 12) & 0x0F) as u8;
    let addr_64bit = (hccparams & 1) != 0;

    let mut ports = Vec::new();
    let op_base = (cap_length as usize).max(0x20);
    for idx in 0..num_ports.min(16) {
        let portsc = core::ptr::read_volatile(bar0_virt.add(op_base + 0x44 + (idx as usize) * 4) as *const u32);
        let connected = (portsc & (1 << 0)) != 0;
        let enabled = (portsc & (1 << 2)) != 0;
        let owner_companion = (portsc & (1 << 13)) != 0;
        if connected {
            ports.push(UsbLegacyPortStatus {
                port: idx + 1,
                connected,
                enabled,
                low_or_companion: owner_companion,
                high_speed_usb2: enabled && !owner_companion,
            });
        }
    }

    (
        EhciControllerInfo {
            cap_length,
            hci_version,
            num_ports,
            num_companions,
            addr_64bit,
        },
        ports,
    )
}

/// Probes USB 1.0/1.1 OHCI `HcRevision`, `HcRhDescriptorA`, and `HcRhPortStatus`.
///
/// # Safety
/// `bar0_virt` must map at least 4 KiB of OHCI BAR0 MMIO.
pub unsafe fn probe_ohci_mmio(bar0_virt: *const u8) -> (OhciControllerInfo, Vec<UsbLegacyPortStatus>) {
    let rev = (core::ptr::read_volatile(bar0_virt) & 0xFF) as u8;
    let rh_a = core::ptr::read_volatile(bar0_virt.add(0x48) as *const u32);
    let num_ports = (rh_a & 0xFF).min(15) as u8;
    let mut ports = Vec::new();
    for idx in 0..num_ports {
        let p = core::ptr::read_volatile(bar0_virt.add(0x54 + (idx as usize) * 4) as *const u32);
        let connected = (p & (1 << 0)) != 0;
        let enabled = (p & (1 << 1)) != 0;
        let low_speed = (p & (1 << 9)) != 0;
        if connected {
            ports.push(UsbLegacyPortStatus {
                port: idx + 1,
                connected,
                enabled,
                low_or_companion: low_speed,
                high_speed_usb2: false,
            });
        }
    }
    (OhciControllerInfo { revision: rev, num_ports }, ports)
}

#[no_mangle]
pub extern "C" fn drv_usb_legacy_match(class_code: u8, subclass: u8, prog_if: u8) -> bool {
    classify_usb_legacy(class_code, subclass, prog_if).is_some()
}
