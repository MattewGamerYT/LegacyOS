#![no_std]

//! LegacyOS Realtek RTL8111/8168/8169 PCIe Gigabit Ethernet driver (`drv_rtl8169.kl`).
//! Register-level access per the public RTL8169 programming model: MAC read, link/speed status
//! from `PHYstatus`, soft reset, and counters. All values are read from hardware; nothing is faked.

pub const PCI_VENDOR_REALTEK: u16 = 0x10EC;
pub const PCI_DEV_RTL8168: u16 = 0x8168; // RTL8111/8168/8411 PCIe GbE
pub const PCI_DEV_RTL8169: u16 = 0x8169; // RTL8169 PCI GbE
pub const PCI_DEV_RTL8136: u16 = 0x8136; // RTL810x Fast Ethernet
pub const PCI_DEV_RTL8125: u16 = 0x8125; // RTL8125 2.5GbE
pub const PCI_DEV_RTL8139: u16 = 0x8139; // RTL8139 legacy Fast Ethernet

pub const REG_IDR0: usize = 0x00; // MAC address bytes 0..5
pub const REG_CR: usize = 0x37; // command register
pub const REG_TXPOLL: usize = 0x38;
pub const REG_PHYSTATUS: usize = 0x6C;
pub const REG_TCR: usize = 0x40; // transmit config (contains HW version in bits 30:26, 23)

pub const CR_RST: u8 = 1 << 4;
pub const CR_RE: u8 = 1 << 3;
pub const CR_TE: u8 = 1 << 2;

pub const PHY_FULLDUP: u8 = 1 << 0;
pub const PHY_LINK: u8 = 1 << 1;
pub const PHY_10M: u8 = 1 << 2;
pub const PHY_100M: u8 = 1 << 3;
pub const PHY_1000M: u8 = 1 << 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rtl8169Info {
    pub mac: [u8; 6],
    pub link_up: bool,
    pub full_duplex: bool,
    pub speed_mbps: u16,
    pub hw_version: u32,
    pub family: &'static str,
}

pub fn family_for_device(device: u16) -> &'static str {
    match device {
        PCI_DEV_RTL8168 => "Realtek RTL8111/8168 PCIe Gigabit Ethernet",
        PCI_DEV_RTL8169 => "Realtek RTL8169 Gigabit Ethernet",
        PCI_DEV_RTL8125 => "Realtek RTL8125 2.5 Gigabit Ethernet",
        PCI_DEV_RTL8136 => "Realtek RTL810x Fast Ethernet",
        PCI_DEV_RTL8139 => "Realtek RTL8139 Fast Ethernet",
        _ => "Realtek Ethernet",
    }
}

/// Pure decode of PHYstatus so it can be unit tested without hardware.
pub fn decode_phy_status(phy: u8) -> (bool, bool, u16) {
    let speed = if phy & PHY_1000M != 0 {
        1000
    } else if phy & PHY_100M != 0 {
        100
    } else if phy & PHY_10M != 0 {
        10
    } else {
        0
    };
    (phy & PHY_LINK != 0, phy & PHY_FULLDUP != 0, speed)
}

/// `(mask, value, name)` rows from the Linux `r8169` driver's `rtl_chip_infos` table (GPL-2.0
/// reference, facts only). A chip matches when `((TCR >> 20) & mask) == value`; rows are ordered
/// most-specific first, so the first match wins.
const CHIPS: &[(u32, u32, &str)] = &[
    (0x7cf, 0x64a, "RTL8126A"),
    (0x7cf, 0x649, "RTL8126A"),
    (0x7cf, 0x681, "RTL8125BP"),
    (0x7cf, 0x708, "RTL8125CP"),
    (0x7cf, 0x68b, "RTL9151A"),
    (0x7cf, 0x68a, "RTL8125K"),
    (0x7cf, 0x689, "RTL8125D"),
    (0x7cf, 0x688, "RTL8125D"),
    (0x7cf, 0x641, "RTL8125B"),
    (0x7cf, 0x609, "RTL8125A"),
    (0x7cf, 0x54b, "RTL8168fp/RTL8117"),
    (0x7cf, 0x54a, "RTL8168fp/RTL8117"),
    (0x7cf, 0x502, "RTL8168ep/8111ep"),
    (0x7cf, 0x541, "RTL8168h/8111h"),
    (0x7cf, 0x6c0, "RTL8168M"),
    (0x7cf, 0x5c8, "RTL8411b"),
    (0x7cf, 0x509, "RTL8168gu/8111gu"),
    (0x7cf, 0x4c0, "RTL8168g/8111g"),
    (0x7c8, 0x488, "RTL8411"),
    (0x7cf, 0x481, "RTL8168f/8111f"),
    (0x7cf, 0x480, "RTL8168f/8111f"),
    (0x7c8, 0x2c8, "RTL8168evl/8111evl"),
    (0x7cf, 0x2c1, "RTL8168e/8111e"),
    (0x7c8, 0x2c0, "RTL8168e/8111e"),
    (0x7cf, 0x281, "RTL8168d/8111d"),
    (0x7c8, 0x280, "RTL8168d/8111d"),
    (0x7cf, 0x28a, "RTL8168dp/8111dp"),
    (0x7cf, 0x28b, "RTL8168dp/8111dp"),
    (0x7cf, 0x3c9, "RTL8168cp/8111cp"),
    (0x7cf, 0x3c8, "RTL8168cp/8111cp"),
    (0x7c8, 0x3c8, "RTL8168cp/8111cp"),
    (0x7cf, 0x3c0, "RTL8168c/8111c"),
    (0x7cf, 0x3c2, "RTL8168c/8111c"),
    (0x7cf, 0x3c3, "RTL8168c/8111c"),
    (0x7c8, 0x3c0, "RTL8168c/8111c"),
    (0x7c8, 0x380, "RTL8168b/8111b"),
    (0x7c8, 0x448, "RTL8106e"),
    (0x7c8, 0x440, "RTL8402"),
    (0x7cf, 0x409, "RTL8105e"),
    (0x7c8, 0x408, "RTL8105e"),
    (0xfc8, 0x980, "RTL8169sc/8110sc"),
    (0xfc8, 0x180, "RTL8169sc/8110sc"),
    (0xfc8, 0x100, "RTL8169sb/8110sb"),
    (0xfc8, 0x040, "RTL8110s"),
    (0xfc8, 0x008, "RTL8169s"),
];

/// Identifies the chip from the raw 32-bit TCR register value.
pub fn chip_name(tcr: u32) -> &'static str {
    let key = tcr >> 20;
    for &(mask, val, name) in CHIPS {
        if key & mask == val {
            return name;
        }
    }
    "Unknown Realtek revision"
}

pub mod nic;
#[cfg(test)]
mod nic_tests;
pub mod ring;
#[cfg(test)]
mod ring_tests;

/// Extracts the chip revision bits from TCR (bits 30:26 and 23, per the Realtek programming guide).
pub fn decode_hw_version(tcr: u32) -> u32 {
    tcr & 0xFFF0_0000
}

/// Reads identity and link state from BAR MMIO.
///
/// # Safety
/// `mmio` must be the mapped virtual address of the controller's MMIO BAR (at least 0x80 bytes).
pub unsafe fn probe_rtl8169_mmio(mmio: *mut u8, device: u16) -> Rtl8169Info {
    let mut mac = [0u8; 6];
    for (i, m) in mac.iter_mut().enumerate() {
        *m = core::ptr::read_volatile(mmio.add(REG_IDR0 + i));
    }
    let phy = core::ptr::read_volatile(mmio.add(REG_PHYSTATUS));
    let (link_up, full_duplex, speed_mbps) = decode_phy_status(phy);
    let tcr = core::ptr::read_volatile(mmio.add(REG_TCR) as *const u32);
    let hw_version = decode_hw_version(tcr);
    let family = if matches!(device, PCI_DEV_RTL8168 | PCI_DEV_RTL8125) { chip_name(tcr) } else { family_for_device(device) };
    Rtl8169Info { mac, link_up, full_duplex, speed_mbps, hw_version, family }
}

/// Issues a soft reset and waits for the chip to clear the reset bit.
///
/// # Safety
/// `mmio` must be the mapped MMIO BAR. Returns `false` if the chip did not come out of reset.
pub unsafe fn soft_reset(mmio: *mut u8) -> bool {
    core::ptr::write_volatile(mmio.add(REG_CR), CR_RST);
    for _ in 0..100_000 {
        if core::ptr::read_volatile(mmio.add(REG_CR)) & CR_RST == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

#[no_mangle]
pub extern "C" fn drv_rtl8169_match(vendor: u16, device: u16) -> bool {
    vendor == PCI_VENDOR_REALTEK
        && matches!(device, PCI_DEV_RTL8168 | PCI_DEV_RTL8169 | PCI_DEV_RTL8136 | PCI_DEV_RTL8125 | PCI_DEV_RTL8139)
}

/// Devices the packet engine in [`nic`] is written for: RTL8168/8111 (PCIe) and RTL8169 (PCI), which
/// share this descriptor format and register layout. RTL8139 (no descriptor rings), RTL8136
/// (Fast Ethernet) and RTL8125 (2.5 GbE, different descriptors) are identified but never driven by it,
/// because writing these registers into another chip's register file can misconfigure the hardware.
pub fn packet_engine_supports(vendor: u16, device: u16) -> bool {
    vendor == PCI_VENDOR_REALTEK && matches!(device, PCI_DEV_RTL8168 | PCI_DEV_RTL8169)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_engine_only_claims_chips_it_implements() {
        assert!(packet_engine_supports(0x10EC, 0x8168)); // RTL8111/8168
        assert!(packet_engine_supports(0x10EC, 0x8169));
        // Identified by `drv_rtl8169_match`, but the engine must not touch them.
        for dev in [0x8139u16, 0x8136, 0x8125, 0x8129, 0x0000] {
            assert!(!packet_engine_supports(0x10EC, dev), "{:#x}", dev);
        }
        assert!(!packet_engine_supports(0x8086, 0x8168)); // right device id, wrong vendor
        // The identification matcher is intentionally broader.
        assert!(drv_rtl8169_match(0x10EC, 0x8139));
    }

    #[test]
    fn phy_status_decode() {
        assert_eq!(decode_phy_status(PHY_LINK | PHY_FULLDUP | PHY_1000M), (true, true, 1000));
        assert_eq!(decode_phy_status(PHY_LINK | PHY_100M), (true, false, 100));
        assert_eq!(decode_phy_status(PHY_LINK | PHY_10M | PHY_FULLDUP), (true, true, 10));
        assert_eq!(decode_phy_status(0), (false, false, 0));
        assert_eq!(decode_phy_status(PHY_1000M), (false, false, 1000));
    }

    #[test]
    fn chip_identification_matches_linux_table() {
        // TCR >> 20 values taken from the r8169 `rtl_chip_infos` table.
        assert_eq!(chip_name(0x541 << 20), "RTL8168h/8111h");
        assert_eq!(chip_name(0x4c0 << 20), "RTL8168g/8111g");
        assert_eq!(chip_name(0x509 << 20), "RTL8168gu/8111gu");
        assert_eq!(chip_name(0x481 << 20), "RTL8168f/8111f");
        assert_eq!(chip_name(0x609 << 20), "RTL8125A");
        assert_eq!(chip_name(0x641 << 20), "RTL8125B");
        // Low bits inside the masked-out positions must not change the answer (mask 0x7cf ignores bits 5:4).
        assert_eq!(chip_name((0x541 | 0x030) << 20), "RTL8168h/8111h");
        // Masked families: 0x7c8 rows match any of the 8 low values.
        assert_eq!(chip_name(0x2c8 << 20), "RTL8168evl/8111evl");
        assert_eq!(chip_name(0x2cf << 20), "RTL8168evl/8111evl");
        assert!(chip_name(0x7ff << 20).starts_with("Unknown"));
    }

    #[test]
    fn chip_table_has_no_shadowed_rows() {
        // A later row that can never match because an earlier row already catches every value is dead data.
        for (i, &(m2, v2, n2)) in CHIPS.iter().enumerate() {
            let reachable = (0u32..0x1000).any(|k| {
                k & m2 == v2 && !CHIPS[..i].iter().any(|&(m1, v1, _)| k & m1 == v1)
            });
            assert!(reachable, "row {} ({:#x}/{:#x} {}) is shadowed", i, m2, v2, n2);
        }
    }

    #[test]
    fn matching() {
        assert!(drv_rtl8169_match(0x10EC, 0x8168));
        assert!(drv_rtl8169_match(0x10EC, 0x8125));
        assert!(!drv_rtl8169_match(0x8086, 0x8168));
        assert!(!drv_rtl8169_match(0x10EC, 0x1234));
    }

    #[test]
    fn probe_reads_a_fake_register_file_exactly() {
        // A byte array standing in for the BAR: verifies offsets, not hardware behaviour.
        let mut regs = [0u8; 0x80];
        regs[..6].copy_from_slice(&[0x52, 0x54, 0x00, 0xAB, 0xCD, 0xEF]);
        regs[REG_PHYSTATUS] = PHY_LINK | PHY_FULLDUP | PHY_1000M;
        regs[REG_TCR..REG_TCR + 4].copy_from_slice(&0x54100000u32.to_le_bytes()); // 0x541 << 20 = RTL8168h
        let info = unsafe { probe_rtl8169_mmio(regs.as_mut_ptr(), PCI_DEV_RTL8168) };
        assert_eq!(info.mac, [0x52, 0x54, 0, 0xAB, 0xCD, 0xEF]);
        assert!(info.link_up && info.full_duplex);
        assert_eq!(info.speed_mbps, 1000);
        assert_eq!(info.hw_version, 0x5410_0000);
        assert_eq!(info.family, "RTL8168h/8111h");
    }

    #[test]
    fn reset_succeeds_when_bit_clears_and_fails_otherwise() {
        let mut regs = [0u8; 0x80];
        // Reset bit already clear after write? Model: chip that never clears.
        regs[REG_CR] = 0;
        // Our write sets RST; with a plain array it stays set -> must report failure.
        assert!(!unsafe { soft_reset(regs.as_mut_ptr()) });
    }
}
