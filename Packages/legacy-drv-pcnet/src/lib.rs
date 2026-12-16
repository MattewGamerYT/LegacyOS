#![no_std]

//! LegacyOS AMD PCnet-PCI II / PCnet-FAST III Ethernet Driver (`drv_pcnet.kl`).
//! Supports VirtualBox default PCnet-FAST III (`1022:2000`) & Am79C971 (`1022:2001`)
//! using 32-bit DWIO (`SWSTYLE=2`) DMA descriptor rings.

pub const PCI_VENDOR_AMD: u16 = 0x1022;
pub const PCI_DEV_PCNET_II: u16 = 0x2000;
pub const PCI_DEV_PCNET_III: u16 = 0x2001;

pub const PCNET_RING_ENTRIES: usize = 16;
pub const PCNET_BUF_SIZE: usize = 2048;

pub const PORT_APROM0: u16 = 0x00;
pub const PORT_RDP32: u16 = 0x10;
pub const PORT_RAP32: u16 = 0x14;
pub const PORT_RESET16: u16 = 0x14;
pub const PORT_RESET32: u16 = 0x18;
pub const PORT_BDP32: u16 = 0x1C;

pub const CSR0_INIT: u32 = 1 << 0;
pub const CSR0_STRT: u32 = 1 << 1;
pub const CSR0_STOP: u32 = 1 << 2;
pub const CSR0_TDMD: u32 = 1 << 3;
pub const CSR0_TXON: u32 = 1 << 4;
pub const CSR0_RXON: u32 = 1 << 5;
pub const CSR0_IDON: u32 = 1 << 8;

pub const BCR_MSRDA: u32 = 2;
pub const BCR_LNKST: u32 = 4;
pub const BCR_SWSTYLE: u32 = 20;
pub const BCR_MII_ADDR: u32 = 33;
pub const BCR_MII_DATA: u32 = 34;

pub const DESC_OWN: u32 = 1 << 31;
pub const DESC_ERR: u32 = 1 << 30;
pub const DESC_STP: u32 = 1 << 25;
pub const DESC_ENP: u32 = 1 << 24;

#[repr(C, align(4))]
#[derive(Debug, Clone, Copy, Default)]
pub struct PcnetInitBlock {
    pub mode: u16,
    pub rlen_tlen_rsv: u8,
    pub tlen_upper: u8,
    pub padr: [u8; 6],
    pub reserved: u16,
    pub ladrf: [u8; 8],
    pub rdra: u32,
    pub tdra: u32,
}

#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, Default)]
pub struct PcnetRxDesc {
    pub addr: u32,
    pub flags_len: u32,
    pub msg_len_status: u32,
    pub reserved: u32,
}

#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, Default)]
pub struct PcnetTxDesc {
    pub addr: u32,
    pub flags_len: u32,
    pub status: u32,
    pub reserved: u32,
}

#[derive(Clone, Copy)]
pub struct PcnetBuf {
    pub virt: *mut u8,
    pub phys: u32,
}

pub struct PcnetDmaMem {
    pub init_block: *mut PcnetInitBlock,
    pub init_phys: u32,
    pub rx_desc: *mut PcnetRxDesc,
    pub rx_desc_phys: u32,
    pub tx_desc: *mut PcnetTxDesc,
    pub tx_desc_phys: u32,
    pub rx_bufs: [PcnetBuf; PCNET_RING_ENTRIES],
    pub tx_bufs: [PcnetBuf; PCNET_RING_ENTRIES],
}

pub trait PcnetIo {
    unsafe fn in8(&self, port: u16) -> u8;
    unsafe fn in16(&self, port: u16) -> u16;
    unsafe fn in32(&self, port: u16) -> u32;
    unsafe fn out32(&self, port: u16, val: u32);
}

#[no_mangle]
pub extern "C" fn drv_pcnet_match(vendor: u16, device: u16) -> bool {
    vendor == PCI_VENDOR_AMD && (device == PCI_DEV_PCNET_II || device == PCI_DEV_PCNET_III)
}

pub fn pcnet_rx_word(buf_len: usize) -> u32 {
    let twos = (-(buf_len as i32)) as u16;
    DESC_OWN | (twos as u32)
}

pub fn pcnet_tx_word(frame_len: usize) -> u32 {
    let padded = frame_len.max(60);
    let twos = (-(padded as i32)) as u16;
    DESC_OWN | DESC_STP | DESC_ENP | (twos as u32)
}

pub fn build_init_block(mac: [u8; 6], rx_desc_phys: u32, tx_desc_phys: u32) -> PcnetInitBlock {
    // rlen/tlen encode log2(16) = 4 in bits 7:4 of byte 2 (rlen) and byte 3 (tlen).
    PcnetInitBlock {
        mode: 0x0000,
        rlen_tlen_rsv: 4 << 4,
        tlen_upper: 4 << 4,
        padr: mac,
        reserved: 0,
        ladrf: [0xFF; 8],
        rdra: rx_desc_phys,
        tdra: tx_desc_phys,
    }
}

pub struct PcnetNic<I: PcnetIo> {
    io: I,
    io_base: u16,
    mem: PcnetDmaMem,
    pub mac: [u8; 6],
    tx_tail: usize,
    rx_tail: usize,
    pub tx_frames: u64,
    pub rx_frames: u64,
}

unsafe impl<I: PcnetIo + Send> Send for PcnetNic<I> {}

impl<I: PcnetIo> PcnetNic<I> {
    #[inline]
    unsafe fn write_csr(&self, csr: u32, val: u32) {
        self.io.out32(self.io_base + PORT_RAP32, csr);
        self.io.out32(self.io_base + PORT_RDP32, val);
    }

    #[inline]
    unsafe fn read_csr(&self, csr: u32) -> u32 {
        self.io.out32(self.io_base + PORT_RAP32, csr);
        self.io.in32(self.io_base + PORT_RDP32)
    }

    #[inline]
    unsafe fn write_bcr(&self, bcr: u32, val: u32) {
        self.io.out32(self.io_base + PORT_RAP32, bcr);
        self.io.out32(self.io_base + PORT_BDP32, val);
    }

    #[inline]
    unsafe fn read_bcr(&self, bcr: u32) -> u32 {
        self.io.out32(self.io_base + PORT_RAP32, bcr);
        self.io.in32(self.io_base + PORT_BDP32)
    }

    /// Resets the PCnet controller into 32-bit DWIO SWSTYLE=2 mode, loads the init block, and starts TX/RX.
    ///
    /// # Safety
    /// All DMA physical addresses in `mem` must be 32-bit (`<= u32::MAX`) and owned for the life of `PcnetNic`.
    pub unsafe fn start(io: I, io_base: u16, mem: PcnetDmaMem) -> Result<Self, &'static str> {
        // Reset in 16-bit WIO first, then issue a 32-bit write to RDP32 to enter DWIO cleanly.
        let _ = io.in16(io_base + PORT_RESET16);
        let _ = io.in32(io_base + PORT_RESET32);
        for _ in 0..20_000 {
            core::hint::spin_loop();
        }
        // Writing 0 to 32-bit RDP selects 32-bit DWIO mode.
        io.out32(io_base + PORT_RDP32, 0);

        let mut mac = [0u8; 6];
        for (i, b) in mac.iter_mut().enumerate() {
            *b = io.in8(io_base + PORT_APROM0 + i as u16);
        }

        let nic = Self {
            io,
            io_base,
            mem,
            mac,
            tx_tail: 0,
            rx_tail: 0,
            tx_frames: 0,
            rx_frames: 0,
        };

        // Enable 32-bit software style (SSIZE32=1, SWSTYLE=2).
        nic.write_bcr(BCR_SWSTYLE, 0x0102);
        // Enable auto-select media (ASEL) in BCR2.
        let bcr2 = nic.read_bcr(BCR_MSRDA);
        nic.write_bcr(BCR_MSRDA, bcr2 | 0x0002);

        for i in 0..PCNET_RING_ENTRIES {
            core::ptr::write_volatile(
                nic.mem.rx_desc.add(i),
                PcnetRxDesc {
                    addr: nic.mem.rx_bufs[i].phys,
                    flags_len: pcnet_rx_word(PCNET_BUF_SIZE),
                    msg_len_status: 0,
                    reserved: 0,
                },
            );
            core::ptr::write_volatile(
                nic.mem.tx_desc.add(i),
                PcnetTxDesc {
                    addr: nic.mem.tx_bufs[i].phys,
                    flags_len: 0,
                    status: 0,
                    reserved: 0,
                },
            );
        }

        core::ptr::write_volatile(
            nic.mem.init_block,
            build_init_block(mac, nic.mem.rx_desc_phys, nic.mem.tx_desc_phys),
        );
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);

        nic.write_csr(1, nic.mem.init_phys & 0xFFFF);
        nic.write_csr(2, (nic.mem.init_phys >> 16) & 0xFFFF);
        nic.write_csr(4, nic.read_csr(4) | (1 << 11)); // Auto-pad short TX frames to 64B w/ FCS
        nic.write_csr(0, CSR0_INIT);

        let mut idon = false;
        for _ in 0..500_000 {
            if (nic.read_csr(0) & CSR0_IDON) != 0 {
                idon = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !idon {
            return Err("PCnet CSR0 IDON timeout");
        }
        // Acknowledge IDON and start TX/RX (polled: keep IENA clear).
        nic.write_csr(0, CSR0_IDON | CSR0_STRT);
        for _ in 0..50_000 {
            if (nic.read_csr(0) & (CSR0_TXON | CSR0_RXON)) == (CSR0_TXON | CSR0_RXON) {
                break;
            }
            core::hint::spin_loop();
        }
        Ok(nic)
    }

    pub fn link_status(&self) -> (bool, bool, u16) {
        unsafe {
            // Am79C973 internal PHY (MII PHY 30, BMSR reg 1): BMSR bit 2 is latched-low, so read twice.
            for phy in [30u32, 0u32] {
                self.write_bcr(BCR_MII_ADDR, (phy << 5) | 1);
                let _ = self.read_bcr(BCR_MII_DATA);
                let bmsr = self.read_bcr(BCR_MII_DATA);
                if bmsr != 0 && bmsr != 0xFFFF {
                    let up = (bmsr & (1 << 2)) != 0;
                    return (up, true, 100);
                }
            }
            let csr0 = self.read_csr(0);
            let bcr4 = self.read_bcr(BCR_LNKST);
            let active = (csr0 & (CSR0_TXON | CSR0_RXON)) != 0 && (csr0 & CSR0_STOP) == 0;
            let led_up = (bcr4 & 0x8000) == 0;
            (active && led_up, true, 100)
        }
    }

    pub fn send(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        if frame.len() < 14 || frame.len() > 1518 {
            return Err("PCnet frame size out of range");
        }
        let slot = self.tx_tail;
        unsafe {
            let d = self.mem.tx_desc.add(slot);
            if (core::ptr::read_volatile(core::ptr::addr_of!((*d).flags_len)) & DESC_OWN) != 0 {
                return Err("PCnet TX ring busy");
            }
            let buf = self.mem.tx_bufs[slot].virt;
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buf, frame.len());
            let padded = frame.len().max(60);
            if padded > frame.len() {
                core::ptr::write_bytes(buf.add(frame.len()), 0, padded - frame.len());
            }
            core::ptr::write_volatile(&mut (*d).addr, self.mem.tx_bufs[slot].phys);
            core::ptr::write_volatile(&mut (*d).status, 0);
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            core::ptr::write_volatile(&mut (*d).flags_len, pcnet_tx_word(padded));
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            self.write_csr(0, CSR0_TDMD);

            for _ in 0..300_000 {
                if (core::ptr::read_volatile(core::ptr::addr_of!((*d).flags_len)) & DESC_OWN) == 0 {
                    self.tx_tail = (slot + 1) % PCNET_RING_ENTRIES;
                    self.tx_frames += 1;
                    return Ok(());
                }
                core::hint::spin_loop();
            }
        }
        Err("PCnet TX timeout")
    }

    pub fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        loop {
            let slot = self.rx_tail;
            unsafe {
                let d = self.mem.rx_desc.add(slot);
                let flags = core::ptr::read_volatile(core::ptr::addr_of!((*d).flags_len));
                if (flags & DESC_OWN) != 0 {
                    return None;
                }
                let mcnt = (core::ptr::read_volatile(core::ptr::addr_of!((*d).msg_len_status)) & 0x0FFF) as usize;
                let got = if (flags & DESC_ERR) == 0 && mcnt >= 18 {
                    let payload_len = mcnt - 4;
                    if payload_len <= out.len() {
                        core::ptr::copy_nonoverlapping(self.mem.rx_bufs[slot].virt, out.as_mut_ptr(), payload_len);
                        self.rx_frames += 1;
                        Some(payload_len)
                    } else {
                        None
                    }
                } else {
                    None
                };
                core::ptr::write_volatile(&mut (*d).msg_len_status, 0);
                core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
                core::ptr::write_volatile(&mut (*d).flags_len, pcnet_rx_word(PCNET_BUF_SIZE));
                self.rx_tail = (slot + 1) % PCNET_RING_ENTRIES;
                if got.is_some() {
                    return got;
                }
            }
        }
    }
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_virtualbox_pcnet_ids() {
        assert!(drv_pcnet_match(0x1022, 0x2000));
        assert!(drv_pcnet_match(0x1022, 0x2001));
        assert!(!drv_pcnet_match(0x8086, 0x100E));
    }

    #[test]
    fn encodes_swstyle2_descriptors_correctly() {
        let rx = pcnet_rx_word(2048);
        assert_ne!(rx & DESC_OWN, 0);
        assert_eq!((rx & 0xFFFF) as i16, -2048);
        let tx = pcnet_tx_word(42);
        assert_ne!(tx & (DESC_OWN | DESC_STP | DESC_ENP), 0);
        assert_eq!((tx & 0xFFFF) as i16, -60);
    }
}
