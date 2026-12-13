//! NVMe command construction and queue bookkeeping (NVM Express Base Specification 1.4).
//!
//! Pure functions and small state machines: no MMIO happens here, so everything is unit tested on the
//! host. The controller code in `controller.rs` applies these to the real hardware.

use crate::{NvmeCqEntry, NvmeSqEntry};

// Admin opcodes
pub const ADMIN_DELETE_SQ: u8 = 0x00;
pub const ADMIN_CREATE_SQ: u8 = 0x01;
pub const ADMIN_DELETE_CQ: u8 = 0x04;
pub const ADMIN_CREATE_CQ: u8 = 0x05;
pub const ADMIN_IDENTIFY: u8 = 0x06;
pub const ADMIN_SET_FEATURES: u8 = 0x09;
pub const ADMIN_GET_LOG_PAGE: u8 = 0x02;

// NVM opcodes
pub const NVM_FLUSH: u8 = 0x00;
pub const NVM_WRITE: u8 = 0x01;
pub const NVM_READ: u8 = 0x02;

// Identify CNS values
pub const CNS_NAMESPACE: u32 = 0x00;
pub const CNS_CONTROLLER: u32 = 0x01;
pub const CNS_ACTIVE_NS_LIST: u32 = 0x02;

pub const FEAT_NUM_QUEUES: u32 = 0x07;

/// A command identifier allocator that never hands out the same CID twice in a row.
#[derive(Debug, Default)]
pub struct CidAlloc(u16);

impl CidAlloc {
    pub const fn new() -> Self {
        Self(0)
    }
    pub fn next(&mut self) -> u16 {
        self.0 = self.0.wrapping_add(1);
        if self.0 == 0xFFFF {
            self.0 = 1;
        }
        self.0
    }
}

fn base(opcode: u8, cid: u16, nsid: u32) -> NvmeSqEntry {
    NvmeSqEntry { cdw0: opcode as u32 | ((cid as u32) << 16), nsid, ..NvmeSqEntry::default() }
}

pub fn identify(cid: u16, cns: u32, nsid: u32, buf_phys: u64) -> NvmeSqEntry {
    NvmeSqEntry { prp1: buf_phys, cdw10: cns, ..base(ADMIN_IDENTIFY, cid, nsid) }
}

/// Create I/O Completion Queue. `qsize` is the number of entries (the command carries it minus one).
pub fn create_io_cq(cid: u16, qid: u16, qsize: u16, phys: u64, interrupts: bool) -> NvmeSqEntry {
    // CDW11: PC (physically contiguous) = bit 0, IEN = bit 1
    let cdw11 = 1 | if interrupts { 2 } else { 0 };
    NvmeSqEntry { prp1: phys, cdw10: ((qsize as u32 - 1) << 16) | qid as u32, cdw11, ..base(ADMIN_CREATE_CQ, cid, 0) }
}

/// Create I/O Submission Queue bound to completion queue `cqid`.
pub fn create_io_sq(cid: u16, qid: u16, qsize: u16, phys: u64, cqid: u16) -> NvmeSqEntry {
    // CDW11: CQID in 31:16, QPRIO (00 = urgent) in 2:1, PC in bit 0
    NvmeSqEntry { prp1: phys, cdw10: ((qsize as u32 - 1) << 16) | qid as u32, cdw11: ((cqid as u32) << 16) | 1, ..base(ADMIN_CREATE_SQ, cid, 0) }
}

pub fn set_num_queues(cid: u16, sq: u16, cq: u16) -> NvmeSqEntry {
    // Values are zero based.
    NvmeSqEntry { cdw10: FEAT_NUM_QUEUES, cdw11: ((cq as u32 - 1) << 16) | (sq as u32 - 1), ..base(ADMIN_SET_FEATURES, cid, 0) }
}

/// Builds a Read or Write for `blocks` logical blocks starting at `lba`. The caller supplies the
/// PRP entries (PRP2 is a pointer to a PRP list when the transfer spans more than two pages).
pub fn read_write(write: bool, cid: u16, nsid: u32, lba: u64, blocks: u16, prp1: u64, prp2: u64) -> NvmeSqEntry {
    let op = if write { NVM_WRITE } else { NVM_READ };
    NvmeSqEntry { prp1, prp2, cdw10: lba as u32, cdw11: (lba >> 32) as u32, cdw12: (blocks as u32 - 1) & 0xFFFF, ..base(op, cid, nsid) }
}

pub fn flush(cid: u16, nsid: u32) -> NvmeSqEntry {
    base(NVM_FLUSH, cid, nsid)
}

/// Status field of a completion entry (bit 0 is the phase tag and is stripped).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub code: u8,
    /// Status Code Type: 0 generic, 1 command specific, 2 media/data integrity, 7 vendor.
    pub sct: u8,
    pub more: bool,
    pub do_not_retry: bool,
}

impl Status {
    pub fn from_cq(e: &NvmeCqEntry) -> Self {
        let s = e.status >> 1;
        Self { code: (s & 0xFF) as u8, sct: ((s >> 8) & 0x7) as u8, more: s & (1 << 13) != 0, do_not_retry: s & (1 << 14) != 0 }
    }
    pub fn success(&self) -> bool {
        self.sct == 0 && self.code == 0
    }
    pub fn describe(&self) -> &'static str {
        match (self.sct, self.code) {
            (0, 0x00) => "success",
            (0, 0x01) => "invalid command opcode",
            (0, 0x02) => "invalid field in command",
            (0, 0x04) => "data transfer error",
            (0, 0x06) => "internal error",
            (0, 0x80) => "LBA out of range",
            (0, 0x81) => "capacity exceeded",
            (0, 0x82) => "namespace not ready",
            (1, 0x00) => "completion queue invalid",
            (1, 0x01) => "invalid queue identifier",
            (1, 0x02) => "invalid queue size",
            (2, 0x80) => "write fault",
            (2, 0x81) => "unrecovered read error",
            _ => "unknown status",
        }
    }
}

/// Phase-tag ring for one completion queue.
#[derive(Debug)]
pub struct CqState {
    pub head: u16,
    pub size: u16,
    pub phase: bool,
}

impl CqState {
    pub fn new(size: u16) -> Self {
        Self { head: 0, size, phase: true }
    }
    /// Whether `entry` is a new completion for the current phase.
    pub fn is_new(&self, entry: &NvmeCqEntry) -> bool {
        (entry.status & 1 == 1) == self.phase
    }
    /// Consume one entry; returns the new head to write to the CQ head doorbell.
    pub fn advance(&mut self) -> u16 {
        self.head += 1;
        if self.head == self.size {
            self.head = 0;
            self.phase = !self.phase;
        }
        self.head
    }
}

/// Submission ring tail tracking.
#[derive(Debug)]
pub struct SqState {
    pub tail: u16,
    pub size: u16,
    pub head_seen: u16,
}

impl SqState {
    pub fn new(size: u16) -> Self {
        Self { tail: 0, size, head_seen: 0 }
    }
    pub fn is_full(&self) -> bool {
        (self.tail + 1) % self.size == self.head_seen
    }
    /// Returns the slot to fill and the new tail to write to the doorbell.
    pub fn push(&mut self) -> Option<(u16, u16)> {
        if self.is_full() {
            return None;
        }
        let slot = self.tail;
        self.tail = (self.tail + 1) % self.size;
        Some((slot, self.tail))
    }
}

/// Doorbell byte offsets: SQ y tail at 0x1000 + (2y) * stride, CQ y head at 0x1000 + (2y+1) * stride.
pub fn sq_tail_doorbell(qid: u16, stride: u32) -> usize {
    0x1000 + (2 * qid as usize) * stride as usize
}

pub fn cq_head_doorbell(qid: u16, stride: u32) -> usize {
    0x1000 + (2 * qid as usize + 1) * stride as usize
}

/// Builds the PRP pair for a transfer of `len` bytes at physical address `phys`.
///
/// Returns `(prp1, prp2, needs_list)`. When `needs_list` is true, `prp2` must point at a page holding
/// the remaining page addresses (see [`fill_prp_list`]).
pub fn prp_for(phys: u64, len: usize, page: usize) -> (u64, u64, bool) {
    let first = page - (phys as usize & (page - 1));
    if len <= first {
        return (phys, 0, false);
    }
    let rest = len - first;
    if rest <= page {
        return (phys, phys + first as u64, false);
    }
    (phys, 0, true)
}

/// Fills `list` with the page addresses following the first page. Returns the number of entries.
pub fn fill_prp_list(list: &mut [u64], phys: u64, len: usize, page: usize) -> usize {
    let first = page - (phys as usize & (page - 1));
    let mut addr = phys + first as u64;
    let mut remaining = len.saturating_sub(first);
    let mut n = 0;
    while remaining > 0 && n < list.len() {
        list[n] = addr;
        addr += page as u64;
        remaining = remaining.saturating_sub(page);
        n += 1;
    }
    n
}

/// Decoded fields of an Identify Namespace structure that the OS needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamespaceInfo {
    pub blocks: u64,
    pub block_size: u32,
}

impl NamespaceInfo {
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 192 {
            return None;
        }
        let nsze = u64::from_le_bytes(data[0..8].try_into().ok()?);
        let flbas = data[26] & 0x0F; // index of the active LBA format (low 4 bits)
        let off = 128 + flbas as usize * 4;
        let lbaf = u32::from_le_bytes(data.get(off..off + 4)?.try_into().ok()?);
        let lbads = (lbaf >> 16) & 0xFF; // log2 of the data size
        if !(9..=16).contains(&lbads) || nsze == 0 {
            return None;
        }
        Some(Self { blocks: nsze, block_size: 1 << lbads })
    }

    pub fn bytes(&self) -> u64 {
        self.blocks * self.block_size as u64
    }
}

/// Decoded fields of Identify Controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerIdent {
    pub vendor_id: u16,
    pub serial: [u8; 20],
    pub model: [u8; 40],
    pub firmware: [u8; 8],
    /// log2(max data transfer in units of the minimum page size), 0 = unlimited
    pub mdts: u8,
    pub namespaces: u32,
}

fn trim(b: &[u8]) -> &str {
    let s = core::str::from_utf8(b).unwrap_or("");
    s.trim_matches(|c: char| c == ' ' || c == '\0')
}

impl ControllerIdent {
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 520 {
            return None;
        }
        let mut serial = [0u8; 20];
        let mut model = [0u8; 40];
        let mut firmware = [0u8; 8];
        serial.copy_from_slice(&data[4..24]);
        model.copy_from_slice(&data[24..64]);
        firmware.copy_from_slice(&data[64..72]);
        Some(Self { vendor_id: u16::from_le_bytes([data[0], data[1]]), serial, model, firmware, mdts: data[77], namespaces: u32::from_le_bytes(data[516..520].try_into().ok()?) })
    }
    pub fn model_str(&self) -> &str {
        trim(&self.model)
    }
    pub fn serial_str(&self) -> &str {
        trim(&self.serial)
    }
    pub fn firmware_str(&self) -> &str {
        trim(&self.firmware)
    }
    /// Maximum bytes per command given the controller's minimum page size.
    pub fn max_transfer(&self, min_page: u32) -> u64 {
        if self.mdts == 0 { u64::MAX } else { (min_page as u64) << self.mdts }
    }
}

/// Decoded CAP register (64-bit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cap {
    pub mqes: u16,
    pub timeout_500ms: u8,
    pub dstrd: u8,
    pub nvm_command_set: bool,
    pub mpsmin: u8,
    pub mpsmax: u8,
}

impl Cap {
    pub fn decode(raw: u64) -> Self {
        Self {
            mqes: (raw & 0xFFFF) as u16,
            timeout_500ms: ((raw >> 24) & 0xFF) as u8,
            dstrd: ((raw >> 32) & 0xF) as u8,
            nvm_command_set: (raw >> 37) & 1 != 0,
            mpsmin: ((raw >> 48) & 0xF) as u8,
            mpsmax: ((raw >> 52) & 0xF) as u8,
        }
    }
    pub fn doorbell_stride(&self) -> u32 {
        4 << self.dstrd
    }
    pub fn timeout_ms(&self) -> u32 {
        (self.timeout_500ms as u32 + 1) * 500
    }
    /// Maximum usable queue size: MQES is zero based.
    pub fn max_entries(&self) -> u16 {
        self.mqes.saturating_add(1)
    }
}

/// CC value that enables the controller with 64-byte SQEs, 16-byte CQEs, NVM command set and 4 KiB pages.
pub const CC_ENABLE_4K: u32 = 1 | (6 << 16) | (4 << 20);
