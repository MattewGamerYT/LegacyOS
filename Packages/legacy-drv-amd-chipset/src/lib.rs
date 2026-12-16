#![no_std]

//! LegacyOS AMD platform identification (`drv_amd_chipset.kl`).
//!
//! Names the AMD chipset, FCH, and CPU-integrated functions found on AM4/AM5 boards and Ryzen APUs,
//! and provides AMD FCH PMIO (`0xCD6`/`0xCD7`) register offsets for SMBus/ACPI discovery.

pub const PCI_VENDOR_AMD_CPU: u16 = 0x1022;

pub const FCH_PMIO_INDEX: u16 = 0x0CD6;
pub const FCH_PMIO_DATA: u16 = 0x0CD7;
pub const FCH_PMIO_SMBUS_ADDR_LO: u8 = 0x00;
pub const FCH_PMIO_SMBUS_ADDR_HI: u8 = 0x01;
pub const FCH_PMIO_ACPI_PM1_EVT_LO: u8 = 0x60;
pub const FCH_PMIO_ACPI_PM1_EVT_HI: u8 = 0x61;

/// Decodes AMD FCH SMBus I/O base address from PMIO registers `0x00..=0x01`.
pub fn decode_fch_smbus_base(lo: u8, hi: u8) -> Option<u16> {
    let raw = u16::from_le_bytes([lo, hi]);
    if raw == 0xFFFF || (raw & 0x0001) == 0 {
        return None;
    }
    let base = raw & 0xFFE0;
    if base == 0 { None } else { Some(base) }
}

/// `(device id, name)`, verified against pci.ids / Linux kernel AMD FCH & Zen tables.
const KNOWN: &[(u16, &str)] = &[
    (0x1450, "AMD Family 17h Zen Root Complex"),
    (0x1451, "AMD Family 17h Zen IOMMU"),
    (0x1457, "AMD Family 17h Zen HD Audio Controller"),
    (0x145A, "AMD Family 17h Zen PSP 10.0"),
    (0x1480, "AMD Starship/Matisse Root Complex (Zen 2)"),
    (0x1481, "AMD Starship/Matisse IOMMU"),
    (0x1486, "AMD Starship/Matisse PSP 11.0"),
    (0x1487, "AMD Starship/Matisse HD Audio Controller"),
    (0x14B5, "AMD Rembrandt Root Complex (Zen 3+)"),
    (0x14B6, "AMD Rembrandt IOMMU"),
    (0x14D8, "AMD Raphael/Granite Ridge Root Complex (AM5)"),
    (0x14D9, "AMD Raphael/Granite Ridge IOMMU"),
    (0x14E8, "AMD Phoenix Root Complex (Zen 4)"),
    (0x15DF, "AMD Renoir/Cezanne PSP / Cryptographic Coprocessor"),
    (0x15E3, "AMD Family 17h/19h HD Audio Controller"),
    (0x1630, "AMD Renoir/Cezanne Root Complex"),
    (0x1631, "AMD Renoir/Cezanne IOMMU"),
    (0x1649, "AMD Rembrandt/Raphael PSP"),
    (0x43B7, "AMD 300 Series chipset SATA controller (AHCI)"),
    (0x43BB, "AMD 300 Series chipset USB 3.1 xHCI controller"),
    (0x43C8, "AMD 400 Series chipset SATA controller (AHCI)"),
    (0x43D5, "AMD 400 Series chipset USB 3.1 xHCI controller"),
    (0x43EB, "AMD 500 Series chipset SATA controller (AHCI)"),
    (0x43EC, "AMD A520 chipset USB 3.1 xHCI controller"),
    (0x43ED, "AMD B550/X570 chipset USB 3.2 xHCI controller"),
    (0x43EE, "AMD 500 Series chipset USB 3.1 xHCI controller"),
    (0x43F6, "AMD 600 Series chipset SATA controller (AHCI)"),
    (0x43F7, "AMD 600 Series chipset USB 3.2 xHCI controller"),
    (0x7901, "AMD FCH SATA Controller (AHCI mode)"),
    (0x790B, "AMD FCH SMBus Controller"),
    (0x790E, "AMD FCH LPC / ISA Bridge"),
    (0x7914, "AMD FCH USB 3.0 xHCI Host Controller"),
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
        assert!(chipset_name(0x1022, 0x790B).unwrap().contains("SMBus"));
        assert!(chipset_name(0x1022, 0x14D8).unwrap().contains("AM5"));
        assert_eq!(chipset_name(0x8086, 0x43EC), None);
        assert_eq!(chipset_name(0x1022, 0x0001), None);
    }

    #[test]
    fn fch_smbus_decode() {
        // Enabled at I/O 0x0B00 (low bit set)
        assert_eq!(decode_fch_smbus_base(0x01, 0x0B), Some(0x0B00));
        assert_eq!(decode_fch_smbus_base(0x00, 0x0B), None);
        assert_eq!(decode_fch_smbus_base(0xFF, 0xFF), None);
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
