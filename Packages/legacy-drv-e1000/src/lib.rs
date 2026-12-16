#![no_std]

//! LegacyOS Intel 82540EM/82543GC/82545EM (`e1000`) Gigabit Ethernet Driver (`drv_e1000.kl`).
//! Supports VirtualBox PRO/1000 MT Desktop (`8086:100E`), PRO/1000 T Server (`8086:1004`),
//! PRO/1000 MT Server (`8086:100F`), and `82547EI` (`8086:1019`) with persistent 16-entry
//! TX/RX DMA descriptor rings.

pub const PCI_VENDOR_INTEL: u16 = 0x8086;
pub const PCI_DEV_82543GC: u16 = 0x1004;
pub const PCI_DEV_82540EM: u16 = 0x100E;
pub const PCI_DEV_82545EM: u16 = 0x100F;
pub const PCI_DEV_82547EI: u16 = 0x1019;

pub const RING_ENTRIES: usize = 16;
pub const RX_BUF_SIZE: usize = 2048;

/// e1000 MMIO Register Offsets.
pub const REG_CTRL: usize = 0x0000;
pub const REG_STATUS: usize = 0x0008;
pub const REG_EERD: usize = 0x0014;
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
pub const REG_GPRC: usize = 0x4074;
pub const REG_GPTC: usize = 0x4080;
pub const REG_TPR: usize = 0x40D0;
pub const REG_TPT: usize = 0x40D4;
pub const REG_MTA0: usize = 0x5200;
pub const REG_RAL0: usize = 0x5400;
pub const REG_RAH0: usize = 0x5404;

pub const STATUS_FULL_DUPLEX: u32 = 1 << 0;
pub const STATUS_LINK_UP: u32 = 1 << 1;

pub const CTRL_LRST: u32 = 1 << 3;
pub const CTRL_ASDE: u32 = 1 << 5;
pub const CTRL_SLU: u32 = 1 << 6;
pub const CTRL_FRCSPD: u32 = 1 << 11;
pub const CTRL_FRCDPLX: u32 = 1 << 12;
pub const CTRL_RST: u32 = 1 << 26;
pub const CTRL_PHY_RST: u32 = 1 << 31;

pub const RCTL_EN: u32 = 1 << 1;
pub const RCTL_UPE: u32 = 1 << 3;
pub const RCTL_MPE: u32 = 1 << 4;
pub const RCTL_BAM: u32 = 1 << 15;
pub const RCTL_SECRC: u32 = 1 << 26;

pub const RAH_AV: u32 = 1 << 31;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct E1000RxDesc {
    pub buffer_addr: u64,
    pub length: u16,
    pub checksum: u16,
    pub status: u8,
    pub errors: u8,
    pub special: u16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct E1000TxDesc {
    pub buffer_addr: u64,
    pub length: u16,
    pub cso: u8,
    pub cmd: u8,
    pub status: u8,
    pub css: u8,
    pub special: u16,
}

#[derive(Debug, Clone, Copy)]
pub struct E1000Info {
    pub mac: [u8; 6],
    pub link_up: bool,
    pub full_duplex: bool,
    pub speed_mbps: u16,
    pub good_rx_packets: u32,
    pub good_tx_packets: u32,
    pub total_rx_packets: u32,
    pub total_tx_packets: u32,
}

#[derive(Clone, Copy)]
pub struct BufPtr {
    pub virt: *mut u8,
    pub phys: u64,
}

pub struct DmaMem {
    pub tx_desc: *mut E1000TxDesc,
    pub tx_desc_phys: u64,
    pub rx_desc: *mut E1000RxDesc,
    pub rx_desc_phys: u64,
    pub tx_bufs: [BufPtr; RING_ENTRIES],
    pub rx_bufs: [BufPtr; RING_ENTRIES],
}

pub fn device_name(device: u16) -> &'static str {
    match device {
        PCI_DEV_82543GC | 0x1001 => "Intel PRO/1000 T Server (82543GC)",
        PCI_DEV_82540EM | 0x1015 | 0x1016 => "Intel PRO/1000 MT Desktop (82540EM)",
        PCI_DEV_82545EM | 0x1026 => "Intel PRO/1000 MT Server (82545EM)",
        PCI_DEV_82547EI => "Intel PRO/1000 CT (82547EI)",
        0x1008 | 0x1009 | 0x100C | 0x100D => "Intel PRO/1000 XT/MT (82544)",
        0x1013 | 0x1018 | 0x1076 | 0x1078 | 0x107C => "Intel PRO/1000 GT/MT (82541)",
        0x1010 => "Intel PRO/1000 Dual Server (82546EB)",
        _ => "Intel PRO/1000 Gigabit Ethernet",
    }
}

/// Reads one 16-bit word from the e1000 EEPROM via `REG_EERD`.
///
/// # Safety
/// `mmio_base` must point to the mapped virtual address of PCI BAR0.
pub unsafe fn read_eeprom_u16(mmio_base: *mut u8, word_addr: u8) -> Option<u16> {
    let eerd = mmio_base.add(REG_EERD) as *mut u32;
    core::ptr::write_volatile(eerd, 1u32 | ((word_addr as u32) << 8));
    for _ in 0..10_000 {
        let val = core::ptr::read_volatile(eerd);
        if (val & (1 << 4)) != 0 {
            return Some((val >> 16) as u16);
        }
        core::hint::spin_loop();
    }
    None
}

/// Reads MAC address, link status, and hardware TX/RX MIB counters from e1000 MMIO BAR0.
///
/// # Safety
/// `mmio_base` must point to the mapped virtual address of PCI BAR0.
pub unsafe fn probe_e1000_mmio(mmio_base: *mut u8) -> E1000Info {
    let status = core::ptr::read_volatile(mmio_base.add(REG_STATUS) as *const u32);
    let ral = core::ptr::read_volatile(mmio_base.add(REG_RAL0) as *const u32);
    let rah = core::ptr::read_volatile(mmio_base.add(REG_RAH0) as *const u32);

    let mut mac = [
        (ral & 0xFF) as u8,
        ((ral >> 8) & 0xFF) as u8,
        ((ral >> 16) & 0xFF) as u8,
        ((ral >> 24) & 0xFF) as u8,
        (rah & 0xFF) as u8,
        ((rah >> 8) & 0xFF) as u8,
    ];

    if mac == [0; 6] || mac == [0xFF; 6] {
        if let (Some(w0), Some(w1), Some(w2)) = (
            read_eeprom_u16(mmio_base, 0),
            read_eeprom_u16(mmio_base, 1),
            read_eeprom_u16(mmio_base, 2),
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

    let link_up = (status & STATUS_LINK_UP) != 0;
    let full_duplex = (status & STATUS_FULL_DUPLEX) != 0;
    let speed_mbps = match (status >> 6) & 0x3 {
        0 => 10,
        1 => 100,
        _ => 1000,
    };

    E1000Info {
        mac,
        link_up,
        full_duplex,
        speed_mbps,
        good_rx_packets: core::ptr::read_volatile(mmio_base.add(REG_GPRC) as *const u32),
        good_tx_packets: core::ptr::read_volatile(mmio_base.add(REG_GPTC) as *const u32),
        total_rx_packets: core::ptr::read_volatile(mmio_base.add(REG_TPR) as *const u32),
        total_tx_packets: core::ptr::read_volatile(mmio_base.add(REG_TPT) as *const u32),
    }
}

/// Ensures Intel e1000 link auto-speed detection & Set-Link-Up (SLU) are enabled.
///
/// # Safety
/// `mmio_base` must point to mapped e1000 BAR0 MMIO.
pub unsafe fn enable_e1000_link(mmio_base: *mut u8) {
    let ctrl_ptr = mmio_base.add(REG_CTRL) as *mut u32;
    let ctrl = core::ptr::read_volatile(ctrl_ptr);
    let desired = (ctrl | CTRL_ASDE | CTRL_SLU) & !(CTRL_LRST | CTRL_PHY_RST | CTRL_FRCSPD | CTRL_FRCDPLX);
    if desired != ctrl {
        core::ptr::write_volatile(ctrl_ptr, desired);
    }
}

/// Persistent 16-descriptor TX+RX ring engine for Intel e1000 (VirtualBox NAT, Bridged, Host-Only).
pub struct E1000Nic {
    mmio: *mut u8,
    mem: DmaMem,
    pub mac: [u8; 6],
    tx_tail: usize,
    rx_next: usize,
    pub tx_frames: u64,
    pub rx_frames: u64,
}

unsafe impl Send for E1000Nic {}

impl E1000Nic {
    #[inline]
    unsafe fn w32(&self, o: usize, v: u32) {
        core::ptr::write_volatile(self.mmio.add(o) as *mut u32, v);
    }

    #[inline]
    unsafe fn r32(&self, o: usize) -> u32 {
        core::ptr::read_volatile(self.mmio.add(o) as *const u32)
    }

    /// Resets the controller, initializes RX/TX rings, programs `RAL0`/`RAH0 | RAH_AV`, clears MTA,
    /// and starts polling RX+TX.
    ///
    /// # Safety
    /// `mmio` maps e1000 BAR0 (>= 0x6000 bytes) and `mem` provides owned DMA pages.
    pub unsafe fn start(mmio: *mut u8, mem: DmaMem) -> Result<Self, &'static str> {
        let pre_info = probe_e1000_mmio(mmio);
        let mut nic = Self {
            mmio,
            mem,
            mac: pre_info.mac,
            tx_tail: 0,
            rx_next: 0,
            tx_frames: 0,
            rx_frames: 0,
        };

        // Mask interrupts, stop TX/RX, and perform a clean MAC reset so PXE/UEFI state is cleared.
        nic.w32(REG_IMC, 0xFFFF_FFFF);
        let _ = nic.r32(REG_ICR);
        nic.w32(REG_RCTL, 0);
        nic.w32(REG_TCTL, 0);

        let ctrl0 = nic.r32(REG_CTRL);
        nic.w32(REG_CTRL, ctrl0 | CTRL_RST);
        for _ in 0..200_000 {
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
        enable_e1000_link(mmio);
        for _ in 0..200_000 {
            if (nic.r32(REG_STATUS) & STATUS_LINK_UP) != 0 {
                break;
            }
            core::hint::spin_loop();
        }

        let info = probe_e1000_mmio(mmio);
        if info.mac != [0; 6] && info.mac != [0xFF; 6] {
            nic.mac = info.mac;
        }

        // Explicitly program RAL0/RAH0 with Address-Valid (bit 31) so unicast replies always match.
        let ral = (nic.mac[0] as u32)
            | ((nic.mac[1] as u32) << 8)
            | ((nic.mac[2] as u32) << 16)
            | ((nic.mac[3] as u32) << 24);
        let rah = (nic.mac[4] as u32) | ((nic.mac[5] as u32) << 8) | RAH_AV;
        nic.w32(REG_RAL0, ral);
        nic.w32(REG_RAH0, rah);

        // Zero multicast table array (128 dwords)
        for i in 0..128usize {
            nic.w32(REG_MTA0 + i * 4, 0);
        }

        for i in 0..RING_ENTRIES {
            core::ptr::write_volatile(
                nic.mem.rx_desc.add(i),
                E1000RxDesc {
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
                E1000TxDesc {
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
        nic.w32(REG_RDLEN, (RING_ENTRIES * core::mem::size_of::<E1000RxDesc>()) as u32);
        nic.w32(REG_RDH, 0);
        nic.w32(REG_RDT, (RING_ENTRIES - 1) as u32);
        nic.w32(REG_RXDCTL, 0x0101_0000);
        nic.w32(REG_RCTL, RCTL_EN | RCTL_UPE | RCTL_MPE | RCTL_BAM | RCTL_SECRC);
        // Re-commit RDT after RCTL_EN so hardware & hypervisors arm the RX ring reliably.
        nic.w32(REG_RDT, (RING_ENTRIES - 1) as u32);

        nic.w32(REG_TDBAL, nic.mem.tx_desc_phys as u32);
        nic.w32(REG_TDBAH, (nic.mem.tx_desc_phys >> 32) as u32);
        nic.w32(REG_TDLEN, (RING_ENTRIES * core::mem::size_of::<E1000TxDesc>()) as u32);
        nic.w32(REG_TDH, 0);
        nic.w32(REG_TDT, 0);
        nic.w32(REG_TXDCTL, (1 << 25) | 0x0101_0000);
        nic.w32(REG_TIPG, 10 | (8 << 10) | (6 << 20));
        nic.w32(REG_TCTL, (1 << 1) | (1 << 3) | (0x0F << 4) | (0x40 << 12));
        Ok(nic)
    }

    pub fn wake_link(&self) -> bool {
        unsafe {
            enable_e1000_link(self.mmio);
            (self.r32(REG_STATUS) & STATUS_LINK_UP) != 0
        }
    }

    pub fn probe_info(&self) -> E1000Info {
        unsafe { probe_e1000_mmio(self.mmio) }
    }

    pub fn send(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        if frame.len() < 14 || frame.len() > 1518 {
            return Err("e1000 frame size out of range");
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
                E1000TxDesc {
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
        Err("e1000 TX descriptor DD timeout")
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

/// Programs a temporary TX ring in a caller-provided 4 KiB DMA page (`page_virt`/`page_phys`)
/// and transmits one live Ethernet frame over hardware/VirtualBox e1000.
///
/// # Safety
/// `mmio_base` must map e1000 BAR0 and `page_virt`/`page_phys` must be a valid 4 KiB page.
pub unsafe fn transmit_e1000_frame(
    mmio_base: *mut u8,
    page_virt: *mut u8,
    page_phys: u64,
    frame: &[u8],
) -> Result<(), &'static str> {
    if frame.is_empty() || frame.len() > 1518 {
        return Err("frame length out of range");
    }
    core::ptr::write_bytes(page_virt, 0, 4096);

    let ring_phys = page_phys;
    let pkt_phys = page_phys + 0x400;
    core::ptr::copy_nonoverlapping(frame.as_ptr(), page_virt.add(0x400), frame.len());

    let tx_desc = page_virt as *mut E1000TxDesc;
    core::ptr::write_volatile(
        tx_desc,
        E1000TxDesc {
            buffer_addr: pkt_phys,
            length: frame.len().max(60) as u16,
            cso: 0,
            cmd: 0x0B, // EOP (1) | IFCS (2) | RS (8)
            status: 0,
            css: 0,
            special: 0,
        },
    );

    enable_e1000_link(mmio_base);
    core::ptr::write_volatile(mmio_base.add(REG_TCTL) as *mut u32, 0);
    core::ptr::write_volatile(mmio_base.add(REG_TDBAL) as *mut u32, ring_phys as u32);
    core::ptr::write_volatile(mmio_base.add(REG_TDBAH) as *mut u32, (ring_phys >> 32) as u32);
    core::ptr::write_volatile(mmio_base.add(REG_TDLEN) as *mut u32, 128);
    core::ptr::write_volatile(mmio_base.add(REG_TDH) as *mut u32, 0);
    core::ptr::write_volatile(mmio_base.add(REG_TDT) as *mut u32, 0);
    core::ptr::write_volatile(
        mmio_base.add(REG_TCTL) as *mut u32,
        (1 << 1) | (1 << 3) | (0x10 << 4) | (0x40 << 12),
    );
    core::ptr::write_volatile(
        mmio_base.add(REG_TIPG) as *mut u32,
        10 | (8 << 10) | (6 << 20),
    );
    core::ptr::write_volatile(mmio_base.add(REG_TDT) as *mut u32, 1);

    for _ in 0..200_000 {
        let sts = core::ptr::read_volatile(core::ptr::addr_of!((*tx_desc).status));
        if (sts & 0x01) != 0 {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err("e1000 TX descriptor DD timeout")
}

/// Legacy single-page probe helper: scans all 8 RX descriptor slots so prior unsolicited frames
/// do not mask the reply. Prefer `E1000Nic` for full networking.
///
/// # Safety
/// `mmio_base` must map e1000 BAR0 and `page_virt`/`page_phys` must be a valid 4 KiB page.
pub unsafe fn probe_e1000_gateway_arp(
    mmio_base: *mut u8,
    page_virt: *mut u8,
    page_phys: u64,
    frame: &[u8],
) -> Result<(bool, [u8; 64], u16), &'static str> {
    if frame.is_empty() || frame.len() > 512 {
        return Err("probe frame length out of range");
    }
    core::ptr::write_bytes(page_virt, 0, 4096);

    let tx_ring_phys = page_phys;
    let rx_ring_phys = page_phys + 0x100;
    let tx_pkt_phys = page_phys + 0x400;
    let rx_buf_phys = page_phys + 0x800;

    core::ptr::copy_nonoverlapping(frame.as_ptr(), page_virt.add(0x400), frame.len());

    let rx_desc_base = page_virt.add(0x100) as *mut E1000RxDesc;
    for i in 0..8usize {
        core::ptr::write_volatile(
            rx_desc_base.add(i),
            E1000RxDesc {
                buffer_addr: rx_buf_phys,
                length: 0,
                checksum: 0,
                status: 0,
                errors: 0,
                special: 0,
            },
        );
    }

    let tx_desc = page_virt as *mut E1000TxDesc;
    core::ptr::write_volatile(
        tx_desc,
        E1000TxDesc {
            buffer_addr: tx_pkt_phys,
            length: frame.len().max(60) as u16,
            cso: 0,
            cmd: 0x0B,
            status: 0,
            css: 0,
            special: 0,
        },
    );

    enable_e1000_link(mmio_base);
    core::ptr::write_volatile(mmio_base.add(REG_RCTL) as *mut u32, 0);
    core::ptr::write_volatile(mmio_base.add(REG_TCTL) as *mut u32, 0);

    core::ptr::write_volatile(mmio_base.add(REG_RDBAL) as *mut u32, rx_ring_phys as u32);
    core::ptr::write_volatile(mmio_base.add(REG_RDBAH) as *mut u32, (rx_ring_phys >> 32) as u32);
    core::ptr::write_volatile(mmio_base.add(REG_RDLEN) as *mut u32, 128);
    core::ptr::write_volatile(mmio_base.add(REG_RDH) as *mut u32, 0);
    core::ptr::write_volatile(mmio_base.add(REG_RDT) as *mut u32, 7);
    core::ptr::write_volatile(
        mmio_base.add(REG_RCTL) as *mut u32,
        RCTL_EN | RCTL_UPE | RCTL_MPE | RCTL_BAM | RCTL_SECRC,
    );

    core::ptr::write_volatile(mmio_base.add(REG_TDBAL) as *mut u32, tx_ring_phys as u32);
    core::ptr::write_volatile(mmio_base.add(REG_TDBAH) as *mut u32, (tx_ring_phys >> 32) as u32);
    core::ptr::write_volatile(mmio_base.add(REG_TDLEN) as *mut u32, 128);
    core::ptr::write_volatile(mmio_base.add(REG_TDH) as *mut u32, 0);
    core::ptr::write_volatile(mmio_base.add(REG_TDT) as *mut u32, 0);
    core::ptr::write_volatile(
        mmio_base.add(REG_TCTL) as *mut u32,
        (1 << 1) | (1 << 3) | (0x10 << 4) | (0x40 << 12),
    );
    core::ptr::write_volatile(
        mmio_base.add(REG_TIPG) as *mut u32,
        10 | (8 << 10) | (6 << 20),
    );
    core::ptr::write_volatile(mmio_base.add(REG_TDT) as *mut u32, 1);

    let mut tx_done = false;
    for _ in 0..200_000 {
        if (core::ptr::read_volatile(core::ptr::addr_of!((*tx_desc).status)) & 0x01) != 0 {
            tx_done = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !tx_done {
        return Err("e1000 TX descriptor DD timeout");
    }

    let mut rx_preview = [0u8; 64];
    for _ in 0..1_200_000 {
        for i in 0..8usize {
            let d = rx_desc_base.add(i);
            let rsts = core::ptr::read_volatile(core::ptr::addr_of!((*d).status));
            if (rsts & 0x01) != 0 {
                let rlen = core::ptr::read_volatile(core::ptr::addr_of!((*d).length));
                let copy_len = (rlen as usize).min(64);
                core::ptr::copy_nonoverlapping(page_virt.add(0x800), rx_preview.as_mut_ptr(), copy_len);
                return Ok((true, rx_preview, rlen));
            }
        }
        core::hint::spin_loop();
    }

    Ok((false, rx_preview, 0))
}

#[no_mangle]
pub extern "C" fn drv_e1000_match(vendor: u16, device: u16) -> bool {
    vendor == PCI_VENDOR_INTEL
        && matches!(
            device,
            0x1000
                | 0x1001
                | PCI_DEV_82543GC
                | 0x1008
                | 0x1009
                | 0x100C
                | 0x100D
                | PCI_DEV_82540EM
                | PCI_DEV_82545EM
                | 0x1010
                | 0x1013
                | 0x1015
                | 0x1016
                | 0x1018
                | PCI_DEV_82547EI
                | 0x1026
                | 0x1076
                | 0x1078
                | 0x107C
        )
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_virtualbox_e1000_models() {
        assert!(drv_e1000_match(0x8086, 0x1004));
        assert!(drv_e1000_match(0x8086, 0x100E));
        assert!(drv_e1000_match(0x8086, 0x100F));
        assert!(drv_e1000_match(0x8086, 0x1019));
        assert!(!drv_e1000_match(0x1022, 0x100E));
    }
}
