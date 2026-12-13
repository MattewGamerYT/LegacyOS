#![no_std]

//! LegacyOS USB 3.0 & USB 3.1 (Gen1 5Gbps / Gen2 10Gbps) xHCI Driver (`drv_xhci.kl`).
//! Matches PCI Class 0C:03:30, decodes CAPLENGTH, HCIVERSION, HCSPARAMS1,
//! walks Extended Protocol Capabilities (xECP) for USB 2.0 / 3.0 / 3.1 root-hub ranges,
//! and inspects PORTSC port speed IDs.

extern crate alloc;

use alloc::vec::Vec;

pub const USB_CLASS: u8 = 0x0C;
pub const USB_SUBCLASS: u8 = 0x03;
pub const XHCI_PROGIF: u8 = 0x30;

pub const REG_CAPLENGTH: usize = 0x00;
pub const REG_HCIVERSION: usize = 0x02;
pub const REG_HCSPARAMS1: usize = 0x04;
pub const REG_HCCPARAMS1: usize = 0x10;

#[derive(Debug, Clone, Copy)]
pub struct XhciProtocolRange {
    pub major: u8,
    pub minor: u8,
    pub port_offset: u8,
    pub port_count: u8,
}

#[derive(Debug, Clone, Copy)]
pub struct XhciControllerInfo {
    pub cap_length: u8,
    pub hci_version: u16,
    pub max_slots: u8,
    pub max_interrupters: u16,
    pub max_ports: u8,
    pub ac64: bool,
    pub has_usb2_ports: bool,
    pub has_usb30_ports: bool,
    pub has_usb31_ports: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct XhciPortStatus {
    pub port: u8,
    pub connected: bool,
    pub enabled: bool,
    pub link_state: u8,
    pub speed_id: u8,
}

pub fn xhci_speed_label(speed_id: u8) -> &'static str {
    match speed_id {
        1 => "USB 1.1 Full-Speed (12 Mbps)",
        2 => "USB 1.0 Low-Speed (1.5 Mbps)",
        3 => "USB 2.0 High-Speed (480 Mbps)",
        4 => "USB 3.0 SuperSpeed (5 Gbps)",
        5 => "USB 3.1 SuperSpeed+ (10 Gbps)",
        6 => "USB 3.2 SuperSpeed+ (20 Gbps)",
        _ => "USB Unknown Speed",
    }
}

/// Walks xHCI Supported Protocol Extended Capabilities (`xECP`, cap ID = 2) to detect USB 2.0 / 3.0 / 3.1 support.
///
/// # Safety
/// `bar0_virt` must map at least 16 KiB of xHCI MMIO space.
pub unsafe fn scan_xhci_protocols(bar0_virt: *const u8) -> Vec<XhciProtocolRange> {
    let hccparams1 = core::ptr::read_volatile(bar0_virt.add(REG_HCCPARAMS1) as *const u32);
    let mut xecp_dwords = ((hccparams1 >> 16) & 0xFFFF) as usize;
    let mut off = xecp_dwords * 4;
    let mut out = Vec::new();
    let mut steps = 0usize;

    while xecp_dwords != 0 && off < 16384 && steps < 32 {
        steps += 1;
        let hdr = core::ptr::read_volatile(bar0_virt.add(off) as *const u32);
        let cap_id = (hdr & 0xFF) as u8;
        let next_dwords = ((hdr >> 8) & 0xFF) as usize;
        if cap_id == 2 && off + 12 <= 16384 {
            let minor = ((hdr >> 16) & 0xFF) as u8;
            let major = ((hdr >> 24) & 0xFF) as u8;
            let w2 = core::ptr::read_volatile(bar0_virt.add(off + 8) as *const u32);
            let port_offset = (w2 & 0xFF) as u8;
            let port_count = ((w2 >> 8) & 0xFF) as u8;
            out.push(XhciProtocolRange {
                major,
                minor,
                port_offset,
                port_count,
            });
        }
        if next_dwords == 0 {
            break;
        }
        xecp_dwords = next_dwords;
        off += next_dwords * 4;
    }
    out
}

/// Probes xHCI capability registers and USB 2.0/3.0/3.1 protocol capabilities from BAR0 MMIO.
///
/// # Safety
/// `bar0_virt` must point to mapped MMIO memory for xHCI BAR0 (at least 16 KiB).
pub unsafe fn probe_xhci_mmio(bar0_virt: *const u8) -> XhciControllerInfo {
    let cap_length = core::ptr::read_volatile(bar0_virt.add(REG_CAPLENGTH));
    let hci_version = core::ptr::read_volatile(bar0_virt.add(REG_HCIVERSION) as *const u16);
    let hcsparams1 = core::ptr::read_volatile(bar0_virt.add(REG_HCSPARAMS1) as *const u32);
    let hccparams1 = core::ptr::read_volatile(bar0_virt.add(REG_HCCPARAMS1) as *const u32);

    let protos = scan_xhci_protocols(bar0_virt);
    let mut has_usb2 = false;
    let mut has_usb30 = false;
    let mut has_usb31 = false;
    for p in &protos {
        if p.major == 2 {
            has_usb2 = true;
        } else if p.major >= 3 {
            has_usb30 = true;
            if p.minor >= 0x10 {
                has_usb31 = true;
            }
        }
    }
    if hci_version >= 0x0110 {
        has_usb31 = true;
        has_usb30 = true;
    } else if hci_version >= 0x0100 {
        has_usb30 = true;
    }

    XhciControllerInfo {
        cap_length,
        hci_version,
        max_slots: (hcsparams1 & 0xFF) as u8,
        max_interrupters: ((hcsparams1 >> 8) & 0x07FF) as u16,
        max_ports: ((hcsparams1 >> 24) & 0xFF) as u8,
        ac64: (hccparams1 & 1) != 0,
        has_usb2_ports: has_usb2 || hci_version >= 0x0096,
        has_usb30_ports: has_usb30,
        has_usb31_ports: has_usb31,
    }
}

/// Reads `PORTSC` status registers for active root hub USB ports.
///
/// # Safety
/// `bar0_virt` must map enough MMIO space for operational registers (`cap_length + 0x400 + max_ports * 0x10`).
pub unsafe fn probe_xhci_ports(
    bar0_virt: *const u8,
    cap_length: u8,
    max_ports: u8,
) -> Vec<XhciPortStatus> {
    let mut out = Vec::new();
    let cap_ports = max_ports.min(32);
    let op_base = (cap_length as usize).max(0x20);
    for idx in 0..cap_ports {
        let portsc_off = op_base + 0x400 + (idx as usize) * 0x10;
        let portsc = core::ptr::read_volatile(bar0_virt.add(portsc_off) as *const u32);
        let connected = (portsc & (1 << 0)) != 0;
        let enabled = (portsc & (1 << 1)) != 0;
        let link_state = ((portsc >> 5) & 0x0F) as u8;
        let speed_id = ((portsc >> 10) & 0x0F) as u8;
        if connected {
            out.push(XhciPortStatus {
                port: idx + 1,
                connected,
                enabled,
                link_state,
                speed_id,
            });
        }
    }
    out
}

#[no_mangle]
pub extern "C" fn drv_xhci_match(class_code: u8, subclass: u8, prog_if: u8) -> bool {
    class_code == USB_CLASS && subclass == USB_SUBCLASS && prog_if == XHCI_PROGIF
}
