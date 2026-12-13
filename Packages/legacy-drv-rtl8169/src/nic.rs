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
    unsafe fn w16(&self, o: usize, v: u16) {
        write_volatile(self.mmio.add(o) as *mut u16, v)
    }
    #[inline]
    unsafe fn w32(&self, o: usize, v: u32) {
        write_volatile(self.mmio.add(o) as *mut u32, v)
    }

    /// Resets the controller and starts the packet path.
    ///
    /// # Safety
    /// `mmio` maps the BAR (at least 0x100 bytes) and `mem` is exclusively owned DMA memory.
    pub unsafe fn start(mmio: *mut u8, mem: DmaMem) -> Result<Self, NicError> {
        let n = Self { mmio, mem, tx: TxQueue::new(RING_ENTRIES), rx: RxQueue::new(RING_ENTRIES), tx_frames: 0, rx_frames: 0, rx_errors: 0 };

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
        n.w16(REG_RX_MAX_SIZE, RX_BUF_SIZE as u16 - 1);
        n.w16(REG_MAX_TX_PACKET, 0x3B); // 8064 / 128 as in the Linux driver (TxPacketMax)
        n.w32(REG_TX_DESC_LO, n.mem.tx_desc_phys as u32);
        n.w32(REG_TX_DESC_HI, (n.mem.tx_desc_phys >> 32) as u32);
        n.w32(REG_RX_DESC_LO, n.mem.rx_desc_phys as u32);
        n.w32(REG_RX_DESC_HI, (n.mem.rx_desc_phys >> 32) as u32);
        n.w8(REG_CHIP_CMD, CMD_RX_ENABLE | CMD_TX_ENABLE);
        // TxConfig: max DMA burst (7 << 8) and the shortest inter-frame gap (3 << 24).
        n.w32(REG_TX_CONFIG, (7 << 8) | (3 << 24));
        // RxConfig: accept broadcast (bit 3), multicast (bit 2), physical match (bit 1); unlimited
        // DMA burst (7 << 8), no FIFO threshold (7 << 13).
        n.w32(REG_RX_CONFIG, 0x0E | (7 << 8) | (7 << 13));
        n.w16(REG_INTR_MASK, 0); // polled: no interrupts
        n.w8(REG_CFG9346, CFG9346_LOCK);
        Ok(n)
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
            self.w8(REG_TX_POLL, TX_POLL_NPQ);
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
