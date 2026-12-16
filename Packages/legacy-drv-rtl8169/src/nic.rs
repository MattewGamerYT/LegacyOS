//! The MMIO side of the RTL8168/8111 packet path: programs the descriptor rings and moves frames.
//!
//! The caller provides DMA memory (descriptor rings plus packet buffers) and the mapped register BAR.
//! Bring-up follows the order used by the Linux driver: reset, unlock config registers, program
//! ring addresses and receive/transmit configuration, enable. See `ring::HW_INIT_NOTE` for what a
//! cold chip additionally needs.

use crate::ring::*;
use core::ptr::{read_volatile, write_volatile};

pub const RING_ENTRIES: usize = 16;

/// DMA memory the driver works on. All pointers must be valid for the whole life of the `Nic`.
pub struct DmaMem {
    pub tx_desc: *mut Desc,
    pub tx_desc_phys: u64,
    pub rx_desc: *mut Desc,
    pub rx_desc_phys: u64,
    /// One packet buffer per ring slot (each at least `RX_BUF_SIZE` bytes). They need not be
    /// contiguous, so a page allocator that hands out single pages is enough.
    pub tx_bufs: [BufPtr; RING_ENTRIES],
    pub rx_bufs: [BufPtr; RING_ENTRIES],
}

#[derive(Clone, Copy)]
pub struct BufPtr {
    pub virt: *mut u8,
    pub phys: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NicError {
    ResetTimeout,
    Tx(TxError),
}

pub struct Nic {
    mmio: *mut u8,
    device_id: u16,
    mem: DmaMem,
    tx: TxQueue,
    rx: RxQueue,
    pub tx_frames: u64,
    pub rx_frames: u64,
    pub rx_errors: u64,
}

unsafe impl Send for Nic {}

impl Nic {
    #[inline]
    unsafe fn r8(&self, o: usize) -> u8 {
        read_volatile(self.mmio.add(o))
    }
    #[inline]
    unsafe fn w8(&self, o: usize, v: u8) {
        write_volatile(self.mmio.add(o), v)
    }
    #[inline]
    unsafe fn r16(&self, o: usize) -> u16 {
        read_volatile(self.mmio.add(o) as *const u16)
    }
    #[inline]
    unsafe fn w16(&self, o: usize, v: u16) {
        write_volatile(self.mmio.add(o) as *mut u16, v)
    }
    #[inline]
    unsafe fn r32(&self, o: usize) -> u32 {
        read_volatile(self.mmio.add(o) as *const u32)
    }
    #[inline]
    unsafe fn w32(&self, o: usize, v: u32) {
        write_volatile(self.mmio.add(o) as *mut u32, v)
    }

    /// Resets the controller, restores MAC, wakes/configures the MII PHY, clears RTL8111G/H RX gates,
    /// and starts the DMA rings.
    ///
    /// # Safety
    /// `mmio` maps the BAR (at least 0x100 bytes) and `mem` is exclusively owned DMA memory.
    pub unsafe fn start(mmio: *mut u8, mem: DmaMem) -> Result<Self, NicError> {
        Self::start_for_device(mmio, mem, crate::PCI_DEV_RTL8168)
    }

    /// Starts the Realtek controller tailored for the detected PCI `device_id` (RTL8168/8169/8136/8125/8126).
    ///
    /// # Safety
    /// `mmio` maps the BAR (at least 0x100 bytes) and `mem` is exclusively owned DMA memory.
    pub unsafe fn start_for_device(mmio: *mut u8, mem: DmaMem, device_id: u16) -> Result<Self, NicError> {
        let n = Self {
            mmio,
            device_id,
            mem,
            tx: TxQueue::new(RING_ENTRIES),
            rx: RxQueue::new(RING_ENTRIES),
            tx_frames: 0,
            rx_frames: 0,
            rx_errors: 0,
        };

        // Preserve hardware MAC read from IDR0..5 before issuing soft reset (some RTL8111 revs clear it).
        let mut saved_mac = [0u8; 6];
        for (i, b) in saved_mac.iter_mut().enumerate() {
            *b = n.r8(REG_IDR0 + i);
        }

        // Exit DASH/firmware Out-Of-Band (OOB) hold if firmware left NOW_IS_OOB set.
        let mcu = n.r8(REG_MCU);
        if (mcu & NOW_IS_OOB) != 0 {
            n.w8(REG_MCU, mcu & !NOW_IS_OOB);
            for _ in 0..10_000u32 {
                core::hint::spin_loop();
            }
        }

        n.w16(REG_INTR_MASK, 0);
        n.w16(REG_INTR_STATUS, 0xFFFF);

        n.w8(REG_CHIP_CMD, CMD_RESET);
        let mut ok = false;
        for _ in 0..2_000_000u32 {
            if n.r8(REG_CHIP_CMD) & CMD_RESET == 0 {
                ok = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !ok {
            return Err(NicError::ResetTimeout);
        }

        // Rings: TX descriptors start owned by software; RX descriptors are all handed to the NIC.
        for i in 0..RING_ENTRIES {
            let last = i + 1 == RING_ENTRIES;
            write_volatile(n.mem.tx_desc.add(i), Desc { opts1: if last { RING_END } else { 0 }, opts2: 0, addr: n.mem.tx_bufs[i].phys });
            write_volatile(n.mem.rx_desc.add(i), Desc { opts1: rx_opts1(RX_BUF_SIZE, last), opts2: 0, addr: n.mem.rx_bufs[i].phys });
        }

        n.w8(REG_CFG9346, CFG9346_UNLOCK);
        if saved_mac != [0; 6] && saved_mac != [0xFF; 6] {
            for (i, b) in saved_mac.iter().enumerate() {
                n.w8(REG_IDR0 + i, *b);
            }
        }
        // Clear any leftover Wake-on-LAN / ClkReq / ASPM sleep gates and accept all multicast hashes.
        let cfg1 = n.r8(REG_CONFIG1);
        n.w8(REG_CONFIG1, cfg1 & !0x03);
        let cfg2 = n.r8(REG_CONFIG2);
        n.w8(REG_CONFIG2, cfg2 & !0x80);
        let cfg3 = n.r8(REG_CONFIG3);
        n.w8(REG_CONFIG3, cfg3 & !0x30);
        let cfg5 = n.r8(REG_CONFIG5);
        n.w8(REG_CONFIG5, cfg5 & !0x07);
        n.w32(REG_MAR0, 0xFFFF_FFFF);
        n.w32(REG_MAR4, 0xFFFF_FFFF);
        // Critical on RTL8168G/H/EP/FP: power-on MISC has RXDV_GATED_EN (bit 19) set, dropping all RX frames.
        let misc = n.r32(REG_MISC);
        if (misc & (MISC_RXDV_GATED_EN | MISC_PWM_EN)) != 0 {
            n.w32(REG_MISC, misc & !(MISC_RXDV_GATED_EN | MISC_PWM_EN));
        }
        // Keep standard 16-byte descriptors (no C+ RX chksum/VLAN offload) with PCI Multiple R/W.
        n.w16(REG_CPLUS_CMD, CPLUS_MUL_RW);
        n.w32(REG_RX_MISSED, 0);
        n.w16(REG_RX_MAX_SIZE, RX_BUF_SIZE as u16 - 1);
        n.w8(REG_MAX_TX_PACKET, 0x3F); // 8-bit MaxTxPacketSize (0x3F = 8064B max)
        n.w32(REG_TX_DESC_LO, n.mem.tx_desc_phys as u32);
        n.w32(REG_TX_DESC_HI, (n.mem.tx_desc_phys >> 32) as u32);
        n.w32(REG_RX_DESC_LO, n.mem.rx_desc_phys as u32);
        n.w32(REG_RX_DESC_HI, (n.mem.rx_desc_phys >> 32) as u32);

        // Select PHY page 0, wake cold Realtek PHY out of power-down/isolate, and ensure 10/100/1000 AN.
        n.wake_phy_internal(true);

        n.w8(REG_CHIP_CMD, CMD_RX_ENABLE | CMD_TX_ENABLE);
        // TxConfig: max DMA burst (7 << 8) and standard inter-frame gap (3 << 24).
        n.w32(REG_TX_CONFIG, (7 << 8) | (3 << 24));
        // RxConfig: accept broadcast (3), multicast (2), physical match (1), all phys (0);
        // unlimited DMA burst (7 << 8), no FIFO threshold (7 << 13).
        n.w32(REG_RX_CONFIG, 0x0F | (7 << 8) | (7 << 13));
        n.w16(REG_INTR_STATUS, 0xFFFF);
        n.w16(REG_INTR_MASK, 0); // polled: no interrupts
        n.w8(REG_CFG9346, CFG9346_LOCK);
        let _ = n.r16(REG_CPLUS_CMD);
        let _ = n.r32(REG_RX_CONFIG);
        Ok(n)
    }

    unsafe fn wake_phy_internal(&self, allow_an_restart: bool) {
        if !crate::is_2500m_device(self.device_id) {
            let _ = crate::phy_write(self.mmio, crate::MII_PAGSR, 0x0000);
        }
        if let Some(mut bmcr) = crate::mii_read_for_device(self.mmio, self.device_id, crate::MII_BMCR) {
            if bmcr != 0xFFFF {
                let bad_bits = crate::BMCR_PDOWN | crate::BMCR_ISOLATE | crate::BMCR_LOOPBACK;
                let had_bad = (bmcr & bad_bits) != 0;
                if had_bad {
                    // Clear Power-Down / Isolate FIRST so the analog PHY PLL wakes before AN configuration.
                    bmcr &= !bad_bits;
                    let _ = crate::mii_write_for_device(self.mmio, self.device_id, crate::MII_BMCR, bmcr);
                    for _ in 0..80_000u32 {
                        core::hint::spin_loop();
                    }
                }
                let mut changed_adv = false;
                if let Some(adv) = crate::mii_read_for_device(self.mmio, self.device_id, crate::MII_ADVERTISE) {
                    if (adv & 0x01E1) != 0x01E1 {
                        let _ = crate::mii_write_for_device(self.mmio, self.device_id, crate::MII_ADVERTISE, adv | 0x01E1);
                        changed_adv = true;
                    }
                }
                if self.device_id != crate::PCI_DEV_RTL8136 {
                    if let Some(ctrl1000) = crate::mii_read_for_device(self.mmio, self.device_id, crate::MII_CTRL1000) {
                        if (ctrl1000 & 0x0300) != 0x0300 {
                            let _ = crate::mii_write_for_device(self.mmio, self.device_id, crate::MII_CTRL1000, ctrl1000 | 0x0300);
                            changed_adv = true;
                        }
                    }
                }
                let _ = crate::mii_read_for_device(self.mmio, self.device_id, crate::MII_BMSR);
                let bmsr = crate::mii_read_for_device(self.mmio, self.device_id, crate::MII_BMSR).unwrap_or(0);
                let phy_up = (self.r8(REG_PHY_STATUS) & 0x02) != 0 || (bmsr & crate::BMSR_LSTATUS) != 0;
                // Only restart auto-negotiation on initial wake, when AN was off, when PDOWN was cleared, or when adv changed.
                // Never clobber an active Gigabit AN handshake mid-flight.
                let need_an = had_bad
                    || changed_adv
                    || (bmcr & crate::BMCR_ANENABLE) == 0
                    || (allow_an_restart && !phy_up && (bmsr & crate::BMSR_ANEGCOMPLETE) == 0);
                if need_an {
                    let target = (bmcr & !bad_bits) | crate::BMCR_ANENABLE | crate::BMCR_ANRESTART;
                    let _ = crate::mii_write_for_device(self.mmio, self.device_id, crate::MII_BMCR, target);
                }
            }
        }
    }

    /// Wakes the PHY if the link is currently reported down, without resetting DMA rings or clobbering active AN.
    pub fn wake_phy_if_down(&self) -> bool {
        if self.link_status().0 {
            return true;
        }
        unsafe {
            let mcu = self.r8(REG_MCU);
            if (mcu & NOW_IS_OOB) != 0 {
                self.w8(REG_MCU, mcu & !NOW_IS_OOB);
            }
            self.w8(REG_CFG9346, CFG9346_UNLOCK);
            let misc = self.r32(REG_MISC);
            if (misc & (MISC_RXDV_GATED_EN | MISC_PWM_EN)) != 0 {
                self.w32(REG_MISC, misc & !(MISC_RXDV_GATED_EN | MISC_PWM_EN));
            }
            self.wake_phy_internal(false);
            self.w8(REG_CFG9346, CFG9346_LOCK);
        }
        self.link_status().0
    }

    /// Reads current PHY link state `(link_up, full_duplex, speed_mbps)` directly from BAR MMIO,
    /// falling back to a double-read of MII `BMSR` if `PHYSTATUS` has not latched.
    pub fn link_status(&self) -> (bool, bool, u16) {
        let decoded = if crate::is_2500m_device(self.device_id) {
            let phy16 = unsafe { self.r16(REG_PHY_STATUS) };
            crate::decode_phy_status_u16(phy16)
        } else {
            let phy = unsafe { self.r8(REG_PHY_STATUS) };
            crate::decode_phy_status(phy)
        };
        if decoded.0 {
            return decoded;
        }
        let mii = unsafe { crate::probe_rtl8169_phy_for_device(self.mmio, self.device_id) };
        crate::decode_mii_link(&mii)
    }

    /// Reads full MMIO summary (`mac`, `link_up`, `speed_mbps`, `family`) on demand.
    pub fn probe_info(&self, device_id: u16) -> crate::Rtl8169Info {
        unsafe { crate::probe_rtl8169_mmio(self.mmio, device_id) }
    }

    /// Reads MII PHY ID and auto-negotiation status registers via `PHYAR` / `GPHY_OCP`.
    pub fn phy_details(&self) -> crate::RtlPhyDetails {
        unsafe { crate::probe_rtl8169_phy_for_device(self.mmio, self.device_id) }
    }

    /// Sends one Ethernet frame (without FCS).
    pub fn send(&mut self, frame: &[u8]) -> Result<(), NicError> {
        // Reclaim finished slots first so a busy sender does not see a falsely full ring.
        let tx_desc = self.mem.tx_desc;
        self.tx.reclaim(|i| unsafe { read_volatile(tx_desc.add(i)).owned_by_nic() });
        let (slot, opts1) = self.tx.reserve(frame.len()).map_err(NicError::Tx)?;
        unsafe {
            let buf = self.mem.tx_bufs[slot].virt;
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buf, frame.len());
            // Zero the padding so short frames do not leak old buffer contents onto the wire.
            let padded = padded_len(frame.len());
            if padded > frame.len() {
                core::ptr::write_bytes(buf.add(frame.len()), 0, padded - frame.len());
            }
            let d = self.mem.tx_desc.add(slot);
            let addr = self.mem.tx_bufs[slot].phys;
            write_volatile(d, Desc { opts1: read_volatile(d).opts1 & RING_END, opts2: 0, addr });
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            // The OWN bit is written last: the NIC must never see a half-built descriptor.
            write_volatile(&mut (*d).opts1, opts1);
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            if crate::is_2500m_device(self.device_id) {
                self.w8(REG_TX_POLL_8125, TX_POLL_8125_NPQ);
            } else {
                self.w8(REG_TX_POLL, TX_POLL_NPQ);
            }
        }
        self.tx_frames += 1;
        Ok(())
    }

    /// Copies the next received frame into `out` and returns its length, or `None` if none is waiting.
    pub fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        loop {
            let rx_desc = self.mem.rx_desc;
            let (slot, res) = self.rx.poll(|i| unsafe { read_volatile(rx_desc.add(i)).opts1 })?;
            let mut got = None;
            match res {
                RxResult::Frame(len) if len <= out.len() => {
                    unsafe { core::ptr::copy_nonoverlapping(self.mem.rx_bufs[slot].virt, out.as_mut_ptr(), len) };
                    self.rx_frames += 1;
                    got = Some(len);
                }
                _ => self.rx_errors += 1,
            }
            // Give the buffer back to the NIC.
            unsafe {
                let d = self.mem.rx_desc.add(slot);
                write_volatile(&mut (*d).opts2, 0);
                core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
                write_volatile(&mut (*d).opts1, self.rx.recycle_word(slot));
            }
            if got.is_some() {
                return got;
            }
        }
    }
}
