#![no_std]

//! LegacyOS Intel e1000e / I21x / I219 Gigabit Ethernet driver (`drv_e1000e.kl`).
//! Covers the PCIe Intel GbE families that share the 8257x register map: 82574L, I210/I211,
//! I217/I218/I219. The 82540/82545 PCI-X parts stay in `drv_e1000.kl`.

pub const PCI_VENDOR_INTEL: u16 = 0x8086;

pub const REG_CTRL: usize = 0x0000;
pub const REG_STATUS: usize = 0x0008;
pub const REG_RAL0: usize = 0x5400;
pub const REG_RAH0: usize = 0x5404;
pub const REG_GPRC: usize = 0x4074;
pub const REG_GPTC: usize = 0x4080;

pub const STATUS_FD: u32 = 1 << 0;
pub const STATUS_LU: u32 = 1 << 1;
pub const STATUS_SPEED_SHIFT: u32 = 6;
pub const STATUS_SPEED_MASK: u32 = 0x3 << STATUS_SPEED_SHIFT;
pub const CTRL_SLU: u32 = 1 << 6;
pub const CTRL_RST: u32 = 1 << 26;

/// (device id, marketing name)
pub const DEVICES: &[(u16, &str)] = &[
    (0x10D3, "Intel 82574L Gigabit Ethernet"),
    (0x10F6, "Intel 82574LA Gigabit Ethernet"),
    (0x1533, "Intel I210 Gigabit Ethernet"),
    (0x1536, "Intel I210 Gigabit Fiber"),
    (0x1539, "Intel I211 Gigabit Ethernet"),
    (0x153A, "Intel I217-LM Gigabit Ethernet"),
    (0x153B, "Intel I217-V Gigabit Ethernet"),
    (0x15A0, "Intel I218-LM Gigabit Ethernet"),
    (0x15A1, "Intel I218-V Gigabit Ethernet"),
    (0x15B7, "Intel I219-LM Gigabit Ethernet"),
    (0x15B8, "Intel I219-V Gigabit Ethernet"),
    (0x15D7, "Intel I219-LM Gigabit Ethernet"),
    (0x15D8, "Intel I219-V Gigabit Ethernet"),
    (0x0D4F, "Intel I219-V Gigabit Ethernet"),
    (0x15F9, "Intel I219-LM Gigabit Ethernet"),
    (0x15FA, "Intel I219-V Gigabit Ethernet"),
    (0x1A1E, "Intel I219-LM Gigabit Ethernet"),
    (0x1A1F, "Intel I219-V Gigabit Ethernet"),
    (0x15FB, "Intel I219-LM Gigabit Ethernet"),
    (0x15FC, "Intel I219-V Gigabit Ethernet"),
    (0x15BB, "Intel I219-LM Gigabit Ethernet"),
    (0x15BC, "Intel I219-V Gigabit Ethernet"),
];

pub fn device_name(device: u16) -> Option<&'static str> {
    DEVICES.iter().find(|(d, _)| *d == device).map(|(_, n)| *n)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct E1000eInfo {
    pub mac: [u8; 6],
    pub link_up: bool,
    pub full_duplex: bool,
    pub speed_mbps: u16,
    pub good_rx_packets: u32,
    pub good_tx_packets: u32,
}

pub fn decode_status(status: u32) -> (bool, bool, u16) {
    let speed = match (status & STATUS_SPEED_MASK) >> STATUS_SPEED_SHIFT {
        0 => 10,
        1 => 100,
        _ => 1000,
    };
    (status & STATUS_LU != 0, status & STATUS_FD != 0, speed)
}

pub fn decode_mac(ral: u32, rah: u32) -> [u8; 6] {
    [ral as u8, (ral >> 8) as u8, (ral >> 16) as u8, (ral >> 24) as u8, rah as u8, (rah >> 8) as u8]
}

/// # Safety
/// `mmio` must be the mapped BAR0 of an e1000e-family controller (at least 0x5800 bytes).
pub unsafe fn probe_e1000e_mmio(mmio: *mut u8) -> E1000eInfo {
    let rd = |o: usize| core::ptr::read_volatile(mmio.add(o) as *const u32);
    let status = rd(REG_STATUS);
    let (link_up, full_duplex, speed_mbps) = decode_status(status);
    E1000eInfo {
        mac: decode_mac(rd(REG_RAL0), rd(REG_RAH0)),
        link_up,
        full_duplex,
        speed_mbps,
        good_rx_packets: rd(REG_GPRC),
        good_tx_packets: rd(REG_GPTC),
    }
}

/// Sets Link-Up so the MAC follows the PHY.
///
/// # Safety
/// `mmio` must be the mapped BAR0.
pub unsafe fn set_link_up(mmio: *mut u8) {
    let p = mmio.add(REG_CTRL) as *mut u32;
    let v = core::ptr::read_volatile(p);
    if v & CTRL_SLU == 0 {
        core::ptr::write_volatile(p, v | CTRL_SLU);
    }
}

#[no_mangle]
pub extern "C" fn drv_e1000e_match(vendor: u16, device: u16) -> bool {
    vendor == PCI_VENDOR_INTEL && device_name(device).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_decode() {
        assert_eq!(decode_status(STATUS_LU | STATUS_FD | (2 << STATUS_SPEED_SHIFT)), (true, true, 1000));
        assert_eq!(decode_status(STATUS_LU | (1 << STATUS_SPEED_SHIFT)), (true, false, 100));
        assert_eq!(decode_status(0), (false, false, 10));
    }

    #[test]
    fn mac_decode() {
        assert_eq!(decode_mac(0x7856_3412, 0x0000_BC9A), [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC]);
    }

    #[test]
    fn id_table_is_sane() {
        assert!(drv_e1000e_match(0x8086, 0x15B8));
        assert!(drv_e1000e_match(0x8086, 0x10D3));
        assert!(!drv_e1000e_match(0x8086, 0x100E)); // 82540EM belongs to drv_e1000
        assert!(!drv_e1000e_match(0x10EC, 0x15B8));
        let mut ids: std::vec::Vec<u16> = DEVICES.iter().map(|d| d.0).collect();
        ids.sort();
        let n = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), n, "duplicate device id in table");
    }

    #[test]
    fn probe_offsets() {
        let mut regs = std::vec![0u8; 0x5800];
        regs[REG_STATUS..REG_STATUS + 4].copy_from_slice(&(STATUS_LU | STATUS_FD | (2 << STATUS_SPEED_SHIFT)).to_le_bytes());
        regs[REG_RAL0..REG_RAL0 + 4].copy_from_slice(&0x2211_0000u32.to_le_bytes());
        regs[REG_RAH0..REG_RAH0 + 4].copy_from_slice(&0x0000_4433u32.to_le_bytes());
        let i = unsafe { probe_e1000e_mmio(regs.as_mut_ptr()) };
        assert_eq!(i.mac, [0, 0, 0x11, 0x22, 0x33, 0x44]);
        assert!(i.link_up && i.full_duplex && i.speed_mbps == 1000);
    }
}

#[cfg(test)]
extern crate std;
