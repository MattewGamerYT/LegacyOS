#![no_std]

//! LegacyOS AMD platform identification (`drv_amd_chipset.kl`).
//!
//! Names the AMD chipset and CPU-integrated functions found on AM4 boards (A520, B550, X570 and
//! the Ryzen 4000G/5000G APUs). Storage, USB and audio on these boards are driven by the generic
//! class drivers (AHCI, NVMe, xHCI, HD Audio) which bind by PCI class code, so this crate only
//! improves what the Devices page reports. The id table contains only entries that were checked
//! against published PCI id data; everything else falls back to its class name instead of a guess.

pub const PCI_VENDOR_AMD_CPU: u16 = 0x1022;

/// `(device id, name)`, verified against pci.ids / device databases.
const KNOWN: &[(u16, &str)] = &[
    (0x43EB, "AMD 500 Series chipset SATA controller (AHCI)"),
    (0x43EC, "AMD A520 chipset USB 3.1 xHCI controller"),
];

pub fn chipset_name(vendor: u16, device: u16) -> Option<&'static str> {
    if vendor != PCI_VENDOR_AMD_CPU {
        return None;
    }
    KNOWN.iter().find(|(d, _)| *d == device).map(|(_, n)| *n)
}

/// Functions that belong to the AMD platform even when the exact id is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformRole {
    SataAhci,
    Nvme,
    Usb,
    HdAudio,
    PcieBridge,
    HostBridge,
    Other,
}

/// Classifies an AMD (`1022`) function from its PCI class code.
pub fn role(vendor: u16, class: u8, subclass: u8, prog_if: u8) -> Option<PlatformRole> {
    if vendor != PCI_VENDOR_AMD_CPU {
        return None;
    }
    Some(match (class, subclass, prog_if) {
        (0x01, 0x06, 0x01) => PlatformRole::SataAhci,
        (0x01, 0x08, 0x02) => PlatformRole::Nvme,
        (0x0C, 0x03, _) => PlatformRole::Usb,
        (0x04, 0x03, _) => PlatformRole::HdAudio,
        (0x06, 0x04, _) => PlatformRole::PcieBridge,
        (0x06, 0x00, _) => PlatformRole::HostBridge,
        _ => PlatformRole::Other,
    })
}

pub fn role_label(r: PlatformRole) -> &'static str {
    match r {
        PlatformRole::SataAhci => "AMD SATA controller (AHCI)",
        PlatformRole::Nvme => "AMD NVMe controller",
        PlatformRole::Usb => "AMD USB controller",
        PlatformRole::HdAudio => "AMD HD Audio controller",
        PlatformRole::PcieBridge => "AMD PCIe bridge",
        PlatformRole::HostBridge => "AMD host bridge",
        PlatformRole::Other => "AMD platform device",
    }
}

#[no_mangle]
pub extern "C" fn drv_amd_chipset_match(vendor: u16) -> bool {
    vendor == PCI_VENDOR_AMD_CPU
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_ids_and_vendor_filter() {
        assert!(chipset_name(0x1022, 0x43EC).unwrap().contains("A520"));
        assert!(chipset_name(0x1022, 0x43EB).unwrap().contains("SATA"));
        assert_eq!(chipset_name(0x8086, 0x43EC), None);
        assert_eq!(chipset_name(0x1022, 0x0001), None);
    }

    #[test]
    fn role_by_class_code() {
        assert_eq!(role(0x1022, 0x01, 0x06, 0x01), Some(PlatformRole::SataAhci));
        assert_eq!(role(0x1022, 0x01, 0x08, 0x02), Some(PlatformRole::Nvme));
        assert_eq!(role(0x1022, 0x0C, 0x03, 0x30), Some(PlatformRole::Usb));
        assert_eq!(role(0x1022, 0x04, 0x03, 0x00), Some(PlatformRole::HdAudio));
        assert_eq!(role(0x1022, 0x06, 0x04, 0x00), Some(PlatformRole::PcieBridge));
        assert_eq!(role(0x1022, 0x06, 0x00, 0x00), Some(PlatformRole::HostBridge));
        assert_eq!(role(0x1022, 0x0B, 0x40, 0x00), Some(PlatformRole::Other));
        assert_eq!(role(0x8086, 0x01, 0x06, 0x01), None);
        assert_eq!(role_label(PlatformRole::Nvme), "AMD NVMe controller");
    }

    #[test]
    fn id_table_has_no_duplicates() {
        for (i, (a, _)) in KNOWN.iter().enumerate() {
            assert!(KNOWN[i + 1..].iter().all(|(b, _)| a != b));
        }
    }
}
