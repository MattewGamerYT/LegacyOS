//! RTL8168/RTL8111 descriptor rings and the packet path (TX, RX).
//!
//! Register offsets and descriptor bit layout follow the Linux `r8169` driver. Everything here is
//! pure bookkeeping over plain memory, so it is unit tested on the host; the MMIO side lives in
//! `NicPort`. What this module does NOT include, and what a real RTL8111H also needs, is the
//! per-revision hardware start-up sequence and PHY/MAC firmware patches: see `HW_INIT_NOTE`.

pub const REG_IDR0: usize = 0x00;
pub const REG_MAR0: usize = 0x08;
pub const REG_MAR4: usize = 0x0C;
pub const REG_TX_DESC_LO: usize = 0x20;
pub const REG_TX_DESC_HI: usize = 0x24;
pub const REG_CHIP_CMD: usize = 0x37;
pub const REG_TX_POLL: usize = 0x38;
pub const REG_INTR_MASK: usize = 0x3C;
pub const REG_INTR_STATUS: usize = 0x3E;
pub const REG_TX_CONFIG: usize = 0x40;
pub const REG_RX_CONFIG: usize = 0x44;
pub const REG_RX_MISSED: usize = 0x4C;
pub const REG_CFG9346: usize = 0x50;
pub const REG_CONFIG1: usize = 0x52;
pub const REG_CONFIG2: usize = 0x53;
pub const REG_CONFIG3: usize = 0x54;
pub const REG_CONFIG4: usize = 0x55;
pub const REG_CONFIG5: usize = 0x56;
pub const REG_PHYAR: usize = 0x60;
pub const REG_PHY_STATUS: usize = 0x6C;
pub const REG_TX_POLL_8125: usize = 0x90;
pub const REG_GPHY_OCP: usize = 0xB8;
pub const REG_MCU: usize = 0xD3;
pub const REG_RX_MAX_SIZE: usize = 0xDA;
pub const REG_CPLUS_CMD: usize = 0xE0;
pub const REG_RX_DESC_LO: usize = 0xE4;
pub const REG_RX_DESC_HI: usize = 0xE8;
pub const REG_MAX_TX_PACKET: usize = 0xEC;
pub const REG_MISC: usize = 0xF0;

pub const MISC_RXDV_GATED_EN: u32 = 1 << 19;
pub const MISC_PWM_EN: u32 = 1 << 22;

pub const CFG9346_UNLOCK: u8 = 0xC0;
pub const CFG9346_LOCK: u8 = 0x00;
pub const CMD_RESET: u8 = 1 << 4;
pub const CMD_RX_ENABLE: u8 = 1 << 3;
pub const CMD_TX_ENABLE: u8 = 1 << 2;
/// Writing this to `TxPoll` tells the chip to fetch the normal-priority TX queue (NPQ).
pub const TX_POLL_NPQ: u8 = 1 << 6;
pub const TX_POLL_8125_NPQ: u8 = 1 << 0;
pub const NOW_IS_OOB: u8 = 1 << 7;

pub const PHYAR_FLAG: u32 = 1 << 31;
pub const OCPAR_FLAG: u32 = 0x8000_0000;
pub const OCP_STD_PHY_BASE: u32 = 0xA400;
pub const CPLUS_MUL_RW: u16 = 1 << 3;
pub const CPLUS_DAC: u16 = 1 << 4;
pub const CPLUS_RX_CHKSUM: u16 = 1 << 5;
pub const CPLUS_RX_VLAN: u16 = 1 << 6;

pub const DESC_OWN: u32 = 1 << 31;
pub const RING_END: u32 = 1 << 30;
pub const FIRST_FRAG: u32 = 1 << 29;
pub const LAST_FRAG: u32 = 1 << 28;
/// RX error summary bit (`RxRES`).
pub const RX_RES: u32 = 1 << 21;
/// Frame length mask in RX `opts1` (includes the 4-byte FCS).
pub const RX_LEN_MASK: u32 = 0x3FFF;

pub const RX_BUF_SIZE: usize = 2048;
pub const MIN_FRAME: usize = 14;
pub const MAX_FRAME: usize = 1518;
pub const FCS_LEN: usize = 4;

/// Cold RTL8111/8168 silicon brings up the MAC DMA rings, clears CPlus offloads, unlocks Cfg9346,
/// wakes the MII PHY via `PHYAR`, and starts Gigabit/100M auto-negotiation; optional vendor MCU
/// microcode RAM patches are not embedded.
pub const HW_INIT_NOTE: &str = "RTL8111/8168 MAC/PHY MDIO bring-up active (vendor MCU RAM patches omitted)";

/// One 16-byte hardware descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Desc {
    pub opts1: u32,
    pub opts2: u32,
    pub addr: u64,
}

pub const DESC_SIZE: usize = core::mem::size_of::<Desc>();

impl Desc {
    pub fn owned_by_nic(&self) -> bool {
        self.opts1 & DESC_OWN != 0
    }
}

/// Builds a TX descriptor word for a single-fragment frame.
pub fn tx_opts1(len: usize, last_in_ring: bool) -> u32 {
    DESC_OWN | FIRST_FRAG | LAST_FRAG | (len as u32 & 0x3FFF) | if last_in_ring { RING_END } else { 0 }
}

/// Builds the RX descriptor word that hands an empty buffer to the NIC.
pub fn rx_opts1(buf_len: usize, last_in_ring: bool) -> u32 {
    DESC_OWN | (buf_len as u32 & 0x3FFF) | if last_in_ring { RING_END } else { 0 }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RxResult {
    /// A good frame of this many bytes (FCS stripped).
    Frame(usize),
    /// The NIC reported an error or the length is impossible; the buffer must be recycled.
    Bad,
}

/// Interprets a completed RX descriptor.
pub fn decode_rx(opts1: u32) -> RxResult {
    if opts1 & RX_RES != 0 {
        return RxResult::Bad;
    }
    let total = (opts1 & RX_LEN_MASK) as usize;
    if total < MIN_FRAME + FCS_LEN || total - FCS_LEN > RX_BUF_SIZE {
        return RxResult::Bad;
    }
    RxResult::Frame(total - FCS_LEN)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxError {
    TooShort,
    TooLong,
    RingFull,
}

/// Pads a frame to the Ethernet minimum (60 bytes before FCS); the NIC appends the FCS itself.
pub fn padded_len(len: usize) -> usize {
    len.max(60)
}

/// A fixed-size descriptor ring with a producer and a consumer index.
pub struct Ring {
    pub size: usize,
    /// Next slot software will fill (TX) or has already given back (RX).
    pub head: usize,
    /// Next slot software expects the NIC to complete.
    pub tail: usize,
}

impl Ring {
    pub fn new(size: usize) -> Self {
        assert!(size >= 2);
        Self { size, head: 0, tail: 0 }
    }
    pub fn next(&self, i: usize) -> usize {
        (i + 1) % self.size
    }
    pub fn is_last(&self, i: usize) -> bool {
        i + 1 == self.size
    }
    /// Number of slots currently owned by the NIC (TX in flight).
    pub fn in_flight(&self) -> usize {
        (self.head + self.size - self.tail) % self.size
    }
    pub fn is_full(&self) -> bool {
        self.next(self.head) == self.tail
    }
}

/// Software view of the TX queue over descriptor and buffer memory it does not own.
pub struct TxQueue {
    pub ring: Ring,
}

impl TxQueue {
    pub fn new(size: usize) -> Self {
        Self { ring: Ring::new(size) }
    }

    /// Queues `len` bytes already copied into this slot's buffer. Returns the slot index used.
    /// The caller writes the descriptor (`addr`, then `opts1` last so the NIC never sees a half-built
    /// descriptor) and rings the doorbell.
    pub fn reserve(&mut self, len: usize) -> Result<(usize, u32), TxError> {
        if len < MIN_FRAME {
            return Err(TxError::TooShort);
        }
        if len > MAX_FRAME - FCS_LEN {
            return Err(TxError::TooLong);
        }
        if self.ring.is_full() {
            return Err(TxError::RingFull);
        }
        let slot = self.ring.head;
        let opts1 = tx_opts1(padded_len(len), self.ring.is_last(slot));
        self.ring.head = self.ring.next(slot);
        Ok((slot, opts1))
    }

    /// Reclaims every slot the NIC has finished with. `owned(i)` says whether slot `i` is still the NIC's.
    pub fn reclaim(&mut self, mut owned: impl FnMut(usize) -> bool) -> usize {
        let mut n = 0;
        while self.ring.tail != self.ring.head && !owned(self.ring.tail) {
            self.ring.tail = self.ring.next(self.ring.tail);
            n += 1;
        }
        n
    }
}

/// Software view of the RX queue.
pub struct RxQueue {
    pub ring: Ring,
}

impl RxQueue {
    pub fn new(size: usize) -> Self {
        Self { ring: Ring::new(size) }
    }

    /// Looks at the next slot to harvest. `opts1(i)` returns the descriptor word of slot `i`.
    /// Returns `(slot, result)` for a completed descriptor, or `None` if the NIC still owns it.
    pub fn poll(&mut self, opts1: impl Fn(usize) -> u32) -> Option<(usize, RxResult)> {
        let slot = self.ring.tail;
        let w = opts1(slot);
        if w & DESC_OWN != 0 {
            return None;
        }
        self.ring.tail = self.ring.next(slot);
        Some((slot, decode_rx(w)))
    }

    /// The descriptor word that returns `slot`'s buffer to the NIC.
    pub fn recycle_word(&self, slot: usize) -> u32 {
        rx_opts1(RX_BUF_SIZE, self.ring.is_last(slot))
    }
}
