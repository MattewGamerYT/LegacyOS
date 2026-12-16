#![no_std]

//! LegacyOS Intel e1000e / I21x / I219 Gigabit Ethernet driver (`drv_e1000e.kl`).
//! Covers the PCIe Intel GbE families that share the 8257x register map: 82574L, I210/I211,
//! I217/I218/I219. The 82540/82545 PCI-X parts stay in `drv_e1000.kl`.

pub const PCI_VENDOR_INTEL: u16 = 0x8086;

pub const REG_CTRL: usize = 0x0000;
pub const REG_STATUS: usize = 0x0008;
pub const REG_EERD: usize = 0x0014;
pub const REG_CTRL_EXT: usize = 0x0018;
pub const REG_MDIC: usize = 0x0020;
pub const REG_ICR: usize = 0x00C0;
pub const REG_IMC: usize = 0x00D8;
pub const REG_RCTL: usize = 0x0100;
pub const REG_TCTL: usize = 0x0400;
pub const REG_TIPG: usize = 0x0410;
pub const REG_RDBAL: usize = 0x2800;
pub const REG_RDBAH: usize = 0x2804;
pub const REG_RDLEN: usize = 0x2808;
pub const REG_RDH: usize = 0x2810;
pub const REG_RDT: usize = 0x2818;
pub const REG_RXDCTL: usize = 0x2828;
pub const REG_TDBAL: usize = 0x3800;
pub const REG_TDBAH: usize = 0x3804;
pub const REG_TDLEN: usize = 0x3808;
pub const REG_TDH: usize = 0x3810;
pub const REG_TDT: usize = 0x3818;
pub const REG_TXDCTL: usize = 0x3828;
pub const REG_MTA0: usize = 0x5200;
pub const REG_RAL0: usize = 0x5400;
pub const REG_RAH0: usize = 0x5404;
pub const REG_GPRC: usize = 0x4074;
pub const REG_GPTC: usize = 0x4080;

pub const RING_ENTRIES: usize = 16;
pub const RX_BUF_SIZE: usize = 2048;

pub const STATUS_FD: u32 = 1 << 0;
pub const STATUS_LU: u32 = 1 << 1;
pub const STATUS_SPEED_SHIFT: u32 = 6;
pub const STATUS_SPEED_MASK: u32 = 0x3 << STATUS_SPEED_SHIFT;
pub const CTRL_GIO_MASTER_DISABLE: u32 = 1 << 2;
pub const CTRL_LRST: u32 = 1 << 3;
pub const CTRL_ASDE: u32 = 1 << 5;
pub const CTRL_SLU: u32 = 1 << 6;
pub const CTRL_FRCSPD: u32 = 1 << 11;
pub const CTRL_FRCDPLX: u32 = 1 << 12;
pub const CTRL_RST: u32 = 1 << 26;
pub const CTRL_PHY_RST: u32 = 1 << 31;
pub const CTRL_EXT_DRV_LOAD: u32 = 1 << 28;

pub const RCTL_EN: u32 = 1 << 1;
pub const RCTL_UPE: u32 = 1 << 3;
pub const RCTL_MPE: u32 = 1 << 4;
pub const RCTL_BAM: u32 = 1 << 15;
pub const RCTL_SECRC: u32 = 1 << 26;
pub const RAH_AV: u32 = 1 << 31;

/// (device id, marketing name)
pub const DEVICES: &[(u16, &str)] = &[
    (0x1049, "Intel 82566MM Gigabit Ethernet"),
    (0x104A, "Intel 82566DM Gigabit Ethernet"),
    (0x104B, "Intel 82566DC Gigabit Ethernet"),
    (0x104C, "Intel 82562V Fast Ethernet"),
    (0x104D, "Intel 82566MC Gigabit Ethernet"),
    (0x105E, "Intel 82571EB Dual Gigabit Ethernet"),
    (0x105F, "Intel 82571EB Fiber Gigabit Ethernet"),
    (0x1060, "Intel 82571EB SerDes Gigabit Ethernet"),
    (0x107D, "Intel 82572EI Gigabit Ethernet"),
    (0x107E, "Intel 82572EI Fiber Gigabit Ethernet"),
    (0x107F, "Intel 82572EI SerDes Gigabit Ethernet"),
    (0x108B, "Intel 82573V Gigabit Ethernet"),
    (0x108C, "Intel 82573E Gigabit Ethernet"),
    (0x1096, "Intel 82563EB Gigabit Ethernet"),
    (0x109A, "Intel 82573L Gigabit Ethernet"),
    (0x10B9, "Intel 82572EI Gigabit Ethernet"),
    (0x10BD, "Intel 82566DM-2 Gigabit Ethernet"),
    (0x10BF, "Intel 82567LF Gigabit Ethernet"),
    (0x10C0, "Intel 82562V-2 Fast Ethernet"),
    (0x10C2, "Intel 82562G-2 Fast Ethernet"),
    (0x10C3, "Intel 82562GT-2 Fast Ethernet"),
    (0x10C4, "Intel 82562GT Fast Ethernet"),
    (0x10C5, "Intel 82562G Fast Ethernet"),
    (0x10CC, "Intel 82567LM-2 Gigabit Ethernet"),
    (0x10CD, "Intel 82567LF-2 Gigabit Ethernet"),
    (0x10CE, "Intel 82567V-2 Gigabit Ethernet"),
    (0x10D3, "Intel 82574L Gigabit Ethernet"),
    (0x10DE, "Intel 82567LM-3 Gigabit Ethernet"),
    (0x10DF, "Intel 82567LF-3 Gigabit Ethernet"),
    (0x10F5, "Intel 82567LM Gigabit Ethernet"),
    (0x10EA, "Intel 82577LM Gigabit Ethernet"),
    (0x10EB, "Intel 82577LC Gigabit Ethernet"),
    (0x10EF, "Intel 82578DM Gigabit Ethernet"),
    (0x10F0, "Intel 82578DC Gigabit Ethernet"),
    (0x10F6, "Intel 82574LA Gigabit Ethernet"),
    (0x1502, "Intel 82579LM Gigabit Ethernet"),
    (0x1503, "Intel 82579V Gigabit Ethernet"),
    (0x1533, "Intel I210 Gigabit Ethernet"),
    (0x1536, "Intel I210 Gigabit Fiber"),
    (0x1539, "Intel I211 Gigabit Ethernet"),
    (0x153A, "Intel I217-LM Gigabit Ethernet"),
    (0x153B, "Intel I217-V Gigabit Ethernet"),
    (0x1559, "Intel I218-V Gigabit Ethernet"),
    (0x155A, "Intel I218-LM Gigabit Ethernet"),
    (0x156F, "Intel I219-LM Gigabit Ethernet"),
    (0x1570, "Intel I219-V Gigabit Ethernet"),
    (0x15A0, "Intel I218-LM Gigabit Ethernet"),
    (0x15A1, "Intel I218-V Gigabit Ethernet"),
    (0x15B7, "Intel I219-LM Gigabit Ethernet"),
    (0x15B8, "Intel I219-V Gigabit Ethernet"),
    (0x15B9, "Intel I219-LM Gigabit Ethernet"),
    (0x15BB, "Intel I219-LM Gigabit Ethernet"),
    (0x15BC, "Intel I219-V Gigabit Ethernet"),
    (0x15BD, "Intel I219-LM Gigabit Ethernet"),
    (0x15BE, "Intel I219-V Gigabit Ethernet"),
    (0x15D6, "Intel I219-V Gigabit Ethernet"),
    (0x15D7, "Intel I219-LM Gigabit Ethernet"),
    (0x15D8, "Intel I219-V Gigabit Ethernet"),
    (0x15DF, "Intel I219-LM Gigabit Ethernet"),
    (0x15E0, "Intel I219-V Gigabit Ethernet"),
    (0x15E1, "Intel I219-LM Gigabit Ethernet"),
    (0x15E2, "Intel I219-V Gigabit Ethernet"),
    (0x15E3, "Intel I219-LM Gigabit Ethernet"),
    (0x0D4C, "Intel I219-LM Gigabit Ethernet"),
    (0x0D4D, "Intel I219-V Gigabit Ethernet"),
    (0x0D4E, "Intel I219-LM Gigabit Ethernet"),
    (0x0D4F, "Intel I219-V Gigabit Ethernet"),
    (0x0D53, "Intel I219-LM Gigabit Ethernet"),
    (0x0D55, "Intel I219-V Gigabit Ethernet"),
    (0x15F4, "Intel I219-LM Gigabit Ethernet"),
    (0x15F5, "Intel I219-V Gigabit Ethernet"),
    (0x15F9, "Intel I219-LM Gigabit Ethernet"),
    (0x15FA, "Intel I219-V Gigabit Ethernet"),
    (0x15FB, "Intel I219-LM Gigabit Ethernet"),
    (0x15FC, "Intel I219-V Gigabit Ethernet"),
    (0x1A1C, "Intel I219-LM Gigabit Ethernet"),
    (0x1A1D, "Intel I219-V Gigabit Ethernet"),
    (0x1A1E, "Intel I219-LM Gigabit Ethernet"),
    (0x1A1F, "Intel I219-V Gigabit Ethernet"),
    (0x0DC5, "Intel I219-LM Gigabit Ethernet"),
    (0x0DC6, "Intel I219-V Gigabit Ethernet"),
    (0x0DC7, "Intel I219-LM Gigabit Ethernet"),
    (0x0DC8, "Intel I219-V Gigabit Ethernet"),
    (0x550A, "Intel I219-LM Gigabit Ethernet"),
    (0x550B, "Intel I219-V Gigabit Ethernet"),
    (0x550C, "Intel I219-LM Gigabit Ethernet"),
    (0x550D, "Intel I219-V Gigabit Ethernet"),
    (0x57A0, "Intel I219-LM Gigabit Ethernet"),
    (0x57A1, "Intel I219-V Gigabit Ethernet"),
];

pub fn device_name(device: u16) -> Option<&'static str> {
    DEVICES.iter().find(|(d, _)| *d == device).map(|(_, n)| *n)
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct E1000eRxDesc {
    pub buffer_addr: u64,
    pub length: u16,
    pub checksum: u16,
    pub status: u8,
    pub errors: u8,
    pub special: u16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct E1000eTxDesc {
    pub buffer_addr: u64,
    pub length: u16,
    pub cso: u8,
    pub cmd: u8,
    pub status: u8,
    pub css: u8,
    pub special: u16,
}

#[derive(Clone, Copy)]
pub struct BufPtr {
    pub virt: *mut u8,
    pub phys: u64,
}

pub struct DmaMem {
    pub tx_desc: *mut E1000eTxDesc,
    pub tx_desc_phys: u64,
    pub rx_desc: *mut E1000eRxDesc,
    pub rx_desc_phys: u64,
    pub tx_bufs: [BufPtr; RING_ENTRIES],
    pub rx_bufs: [BufPtr; RING_ENTRIES],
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

/// Reads an NVM word using the 8257x/e1000e `EERD` layout (`START=bit 0`, `DONE=bit 1`, `ADDR=bits 15:2`).
///
/// # Safety
/// `mmio` must point to mapped e1000e BAR0 MMIO.
pub unsafe fn read_eeprom_u16(mmio: *mut u8, word_addr: u8) -> Option<u16> {
    let eerd = mmio.add(REG_EERD) as *mut u32;
    core::ptr::write_volatile(eerd, 1u32 | ((word_addr as u32) << 2));
    for _ in 0..10_000 {
        let val = core::ptr::read_volatile(eerd);
        if (val & (1 << 1)) != 0 {
            return Some((val >> 16) as u16);
        }
        core::hint::spin_loop();
    }
    None
}

/// # Safety
/// `mmio` must be the mapped BAR0 of an e1000e-family controller (at least 0x5800 bytes).
pub unsafe fn probe_e1000e_mmio(mmio: *mut u8) -> E1000eInfo {
    let rd = |o: usize| core::ptr::read_volatile(mmio.add(o) as *const u32);
    let status = rd(REG_STATUS);
    let (link_up, full_duplex, speed_mbps) = decode_status(status);
    let mut mac = decode_mac(rd(REG_RAL0), rd(REG_RAH0));
    if mac == [0; 6] || mac == [0xFF; 6] {
        if let (Some(w0), Some(w1), Some(w2)) = (
            read_eeprom_u16(mmio, 0),
            read_eeprom_u16(mmio, 1),
            read_eeprom_u16(mmio, 2),
        ) {
            mac = [
                (w0 & 0xFF) as u8,
                (w0 >> 8) as u8,
                (w1 & 0xFF) as u8,
                (w1 >> 8) as u8,
                (w2 & 0xFF) as u8,
                (w2 >> 8) as u8,
            ];
        }
    }
    E1000eInfo {
        mac,
        link_up,
        full_duplex,
        speed_mbps,
        good_rx_packets: rd(REG_GPRC),
        good_tx_packets: rd(REG_GPTC),
    }
}

/// Sets Link-Up and ASDE (clearing GIO_MASTER_DISABLE, LRST, PHY_RST, FRCSPD, FRCDPLX) and marks DRV_LOAD.
///
/// # Safety
/// `mmio` must be the mapped BAR0.
pub unsafe fn set_link_up(mmio: *mut u8) {
    let p = mmio.add(REG_CTRL) as *mut u32;
    let v = core::ptr::read_volatile(p);
    let desired = (v | CTRL_SLU | CTRL_ASDE)
        & !(CTRL_GIO_MASTER_DISABLE | CTRL_LRST | CTRL_PHY_RST | CTRL_FRCSPD | CTRL_FRCDPLX);
    if desired != v {
        core::ptr::write_volatile(p, desired);
    }
    let ext = mmio.add(REG_CTRL_EXT) as *mut u32;
    let ev = core::ptr::read_volatile(ext);
    if (ev & CTRL_EXT_DRV_LOAD) == 0 {
        core::ptr::write_volatile(ext, ev | CTRL_EXT_DRV_LOAD);
    }
}

/// Reads a 16-bit MII PHY register via `REG_MDIC` (`0x0020`).
///
/// # Safety
/// `mmio` must point to mapped e1000e BAR0 MMIO.
pub unsafe fn mdic_read(mmio: *mut u8, phy_addr: u8, reg: u8) -> Option<u16> {
    let mdic = mmio.add(REG_MDIC) as *mut u32;
    let cmd = (2u32 << 26) | (((phy_addr as u32) & 0x1F) << 21) | (((reg as u32) & 0x1F) << 16);
    core::ptr::write_volatile(mdic, cmd);
    for _ in 0..100_000u32 {
        let v = core::ptr::read_volatile(mdic);
        if (v & (1 << 28)) != 0 {
            if (v & (1 << 30)) != 0 {
                return None;
            }
            return Some((v & 0xFFFF) as u16);
        }
        core::hint::spin_loop();
    }
    None
}

/// Writes a 16-bit MII PHY register via `REG_MDIC` (`0x0020`).
///
/// # Safety
/// `mmio` must point to mapped e1000e BAR0 MMIO.
pub unsafe fn mdic_write(mmio: *mut u8, phy_addr: u8, reg: u8, val: u16) -> bool {
    let mdic = mmio.add(REG_MDIC) as *mut u32;
    let cmd = (1u32 << 26)
        | (((phy_addr as u32) & 0x1F) << 21)
        | (((reg as u32) & 0x1F) << 16)
        | (val as u32);
    core::ptr::write_volatile(mdic, cmd);
    for _ in 0..100_000u32 {
        let v = core::ptr::read_volatile(mdic);
        if (v & (1 << 28)) != 0 {
            return (v & (1 << 30)) == 0;
        }
        core::hint::spin_loop();
    }
    false
}

/// Checks MII `BMSR` via `REG_MDIC` across PHY addresses `[1, 2, 0]` to detect link-up before `STATUS_LU` latches.
///
/// # Safety
/// `mmio` must point to mapped e1000e BAR0 MMIO.
pub unsafe fn mdic_phy_link_up(mmio: *mut u8) -> bool {
    for phy in [1u8, 2, 0] {
        if let Some(bmcr) = mdic_read(mmio, phy, 0) {
            if bmcr != 0 && bmcr != 0xFFFF {
                let _ = mdic_read(mmio, phy, 1);
                let bmsr = mdic_read(mmio, phy, 1).unwrap_or(0);
                return (bmsr & (1 << 2)) != 0;
            }
        }
    }
    false
}

unsafe fn ensure_phy_link_inner(mmio: *mut u8, force_an_restart: bool) -> bool {
    set_link_up(mmio);
    if (core::ptr::read_volatile(mmio.add(REG_STATUS) as *const u32) & STATUS_LU) != 0 {
        return true;
    }
    for phy in [1u8, 2, 0] {
        if let Some(mut bmcr) = mdic_read(mmio, phy, 0) {
            if bmcr != 0 && bmcr != 0xFFFF {
                let bad = (1u16 << 14) | (1u16 << 11) | (1u16 << 10); // LOOPBACK | PDOWN | ISOLATE
                let had_bad = (bmcr & bad) != 0;
                if had_bad {
                    bmcr &= !bad;
                    let _ = mdic_write(mmio, phy, 0, bmcr);
                    for _ in 0..50_000u32 {
                        core::hint::spin_loop();
                    }
                }
                let _ = mdic_read(mmio, phy, 1);
                let bmsr = mdic_read(mmio, phy, 1).unwrap_or(0);
                if (bmsr & (1 << 2)) != 0 {
                    return true;
                }
                let an_en = 1u16 << 12;
                let an_restart = 1u16 << 9;
                if had_bad || (bmcr & an_en) == 0 || (force_an_restart && (bmsr & (1 << 5)) == 0) {
                    let _ = mdic_write(mmio, phy, 0, (bmcr & !bad) | an_en | an_restart);
                }
                break;
            }
        }
    }
    (core::ptr::read_volatile(mmio.add(REG_STATUS) as *const u32) & STATUS_LU) != 0
}

/// Ensures MAC link bits and integrated PHY auto-negotiation are awake; returns live link-up state.
///
/// # Safety
/// `mmio` must point to mapped e1000e BAR0 MMIO.
pub unsafe fn ensure_phy_link(mmio: *mut u8) -> bool {
    ensure_phy_link_inner(mmio, false)
}

/// Persistent 16-descriptor TX+RX ring engine for Intel 82574L / I210 / I211 / I217 / I218 / I219 (`e1000e`).
pub struct E1000eNic {
    mmio: *mut u8,
    mem: DmaMem,
    pub mac: [u8; 6],
    tx_tail: usize,
    rx_next: usize,
    pub tx_frames: u64,
    pub rx_frames: u64,
}

unsafe impl Send for E1000eNic {}

impl E1000eNic {
    #[inline]
    unsafe fn w32(&self, o: usize, v: u32) {
        core::ptr::write_volatile(self.mmio.add(o) as *mut u32, v);
    }

    #[inline]
    unsafe fn r32(&self, o: usize) -> u32 {
        core::ptr::read_volatile(self.mmio.add(o) as *const u32)
    }

    /// Resets the e1000e controller, programs RX/TX descriptor rings, and enables polling packet I/O.
    ///
    /// # Safety
    /// `mmio` must map e1000e BAR0 (>= 0x6000 bytes) and `mem` provides owned DMA pages.
    pub unsafe fn start(mmio: *mut u8, mem: DmaMem) -> Result<Self, &'static str> {
        let pre = probe_e1000e_mmio(mmio);
        let mut nic = Self {
            mmio,
            mem,
            mac: pre.mac,
            tx_tail: 0,
            rx_next: 0,
            tx_frames: 0,
            rx_frames: 0,
        };

        nic.w32(REG_IMC, 0xFFFF_FFFF);
        let _ = nic.r32(REG_ICR);
        nic.w32(REG_RCTL, 0);
        nic.w32(REG_TCTL, 0);

        let ctrl0 = nic.r32(REG_CTRL);
        nic.w32(REG_CTRL, ctrl0 | CTRL_RST);
        for _ in 0..250_000 {
            if (nic.r32(REG_CTRL) & CTRL_RST) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        for _ in 0..10_000 {
            core::hint::spin_loop();
        }

        nic.w32(REG_IMC, 0xFFFF_FFFF);
        let _ = nic.r32(REG_ICR);
        let _ = ensure_phy_link_inner(mmio, true);
        for _ in 0..250_000 {
            if (nic.r32(REG_STATUS) & STATUS_LU) != 0 {
                break;
            }
            core::hint::spin_loop();
        }

        let info = probe_e1000e_mmio(mmio);
        if info.mac != [0; 6] && info.mac != [0xFF; 6] {
            nic.mac = info.mac;
        }

        let ral = (nic.mac[0] as u32)
            | ((nic.mac[1] as u32) << 8)
            | ((nic.mac[2] as u32) << 16)
            | ((nic.mac[3] as u32) << 24);
        let rah = (nic.mac[4] as u32) | ((nic.mac[5] as u32) << 8) | RAH_AV;
        nic.w32(REG_RAL0, ral);
        nic.w32(REG_RAH0, rah);

        for i in 0..128usize {
            nic.w32(REG_MTA0 + i * 4, 0);
        }

        for i in 0..RING_ENTRIES {
            core::ptr::write_volatile(
                nic.mem.rx_desc.add(i),
                E1000eRxDesc {
                    buffer_addr: nic.mem.rx_bufs[i].phys,
                    length: 0,
                    checksum: 0,
                    status: 0,
                    errors: 0,
                    special: 0,
                },
            );
            core::ptr::write_volatile(
                nic.mem.tx_desc.add(i),
                E1000eTxDesc {
                    buffer_addr: nic.mem.tx_bufs[i].phys,
                    length: 0,
                    cso: 0,
                    cmd: 0,
                    status: 0x01,
                    css: 0,
                    special: 0,
                },
            );
        }
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);

        nic.w32(REG_RDBAL, nic.mem.rx_desc_phys as u32);
        nic.w32(REG_RDBAH, (nic.mem.rx_desc_phys >> 32) as u32);
        nic.w32(REG_RDLEN, (RING_ENTRIES * core::mem::size_of::<E1000eRxDesc>()) as u32);
        nic.w32(REG_RDH, 0);
        nic.w32(REG_RDT, (RING_ENTRIES - 1) as u32);
        nic.w32(REG_RXDCTL, (1 << 25) | 0x0101_0000);
        nic.w32(REG_RCTL, RCTL_EN | RCTL_UPE | RCTL_MPE | RCTL_BAM | RCTL_SECRC);
        // Re-commit RDT after RCTL_EN per 82574L/I219 SDM.
        nic.w32(REG_RDT, (RING_ENTRIES - 1) as u32);

        nic.w32(REG_TDBAL, nic.mem.tx_desc_phys as u32);
        nic.w32(REG_TDBAH, (nic.mem.tx_desc_phys >> 32) as u32);
        nic.w32(REG_TDLEN, (RING_ENTRIES * core::mem::size_of::<E1000eTxDesc>()) as u32);
        nic.w32(REG_TDH, 0);
        nic.w32(REG_TDT, 0);
        nic.w32(REG_TXDCTL, (1 << 25) | 0x0101_0000);
        nic.w32(REG_TIPG, 10 | (8 << 10) | (6 << 20));
        nic.w32(REG_TCTL, (1 << 1) | (1 << 3) | (0x0F << 4) | (0x40 << 12) | (1 << 24));
        Ok(nic)
    }

    pub fn wake_link(&self) -> bool {
        unsafe { ensure_phy_link_inner(self.mmio, false) }
    }

    pub fn probe_info(&self) -> E1000eInfo {
        let mut info = unsafe { probe_e1000e_mmio(self.mmio) };
        if !info.link_up && unsafe { mdic_phy_link_up(self.mmio) } {
            unsafe { set_link_up(self.mmio) };
            info = unsafe { probe_e1000e_mmio(self.mmio) };
            info.link_up = true;
            if info.speed_mbps == 0 {
                info.speed_mbps = 1000;
            }
        }
        info
    }

    pub fn send(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        if frame.len() < 14 || frame.len() > 1518 {
            return Err("e1000e frame size out of range");
        }
        let slot = self.tx_tail;
        let next = (slot + 1) % RING_ENTRIES;
        unsafe {
            let buf = self.mem.tx_bufs[slot].virt;
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buf, frame.len());
            let padded = frame.len().max(60);
            if padded > frame.len() {
                core::ptr::write_bytes(buf.add(frame.len()), 0, padded - frame.len());
            }
            let d = self.mem.tx_desc.add(slot);
            core::ptr::write_volatile(
                d,
                E1000eTxDesc {
                    buffer_addr: self.mem.tx_bufs[slot].phys,
                    length: padded as u16,
                    cso: 0,
                    cmd: 0x0B, // EOP | IFCS | RS
                    status: 0,
                    css: 0,
                    special: 0,
                },
            );
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            self.tx_tail = next;
            self.w32(REG_TDT, next as u32);

            for _ in 0..800_000 {
                if (core::ptr::read_volatile(core::ptr::addr_of!((*d).status)) & 0x01) != 0 {
                    self.tx_frames += 1;
                    return Ok(());
                }
                core::hint::spin_loop();
            }
        }
        Err("e1000e TX descriptor DD timeout")
    }

    pub fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        loop {
            let slot = self.rx_next;
            unsafe {
                let d = self.mem.rx_desc.add(slot);
                let sts = core::ptr::read_volatile(core::ptr::addr_of!((*d).status));
                if (sts & 0x01) == 0 {
                    return None;
                }
                let rlen = core::ptr::read_volatile(core::ptr::addr_of!((*d).length)) as usize;
                let rerr = core::ptr::read_volatile(core::ptr::addr_of!((*d).errors));
                let got = if rerr == 0 && rlen >= 14 && rlen <= out.len() && rlen <= RX_BUF_SIZE {
                    core::ptr::copy_nonoverlapping(self.mem.rx_bufs[slot].virt, out.as_mut_ptr(), rlen);
                    self.rx_frames += 1;
                    Some(rlen)
                } else {
                    None
                };
                core::ptr::write_volatile(&mut (*d).status, 0);
                core::ptr::write_volatile(&mut (*d).errors, 0);
                core::ptr::write_volatile(&mut (*d).length, 0);
                core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
                self.rx_next = (slot + 1) % RING_ENTRIES;
                self.w32(REG_RDT, slot as u32);
                if got.is_some() {
                    return got;
                }
            }
        }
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
