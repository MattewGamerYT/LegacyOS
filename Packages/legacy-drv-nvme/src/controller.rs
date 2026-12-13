//! NVMe controller bring-up and polled I/O (NVM Express 1.4, section 7.6.1 "Initialization").

use crate::queue::*;
use crate::{NvmeCqEntry, NvmeSqEntry, REG_CC, REG_CSTS};

const REG_AQA: usize = 0x24;
const REG_ASQ: usize = 0x28;
const REG_ACQ: usize = 0x30;
const PAGE: usize = 4096;
const ADMIN_ENTRIES: u16 = 16;
const IO_ENTRIES: u16 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NvmeError {
    NotReady,
    Timeout,
    CommandFailed(u8, u8),
    NoNamespace,
    TooLarge,
    BadLba,
    Unsupported,
}

/// A page of DMA memory handed to the driver by the kernel.
#[derive(Clone, Copy)]
pub struct DmaPage {
    pub virt: *mut u8,
    pub phys: u64,
}

struct Queue {
    sq_virt: *mut NvmeSqEntry,
    cq_virt: *mut NvmeCqEntry,
    sq: SqState,
    cq: CqState,
    sq_db: usize,
    cq_db: usize,
}

pub struct NvmeController {
    bar: *mut u8,
    admin: Queue,
    io: Option<Queue>,
    cid: CidAlloc,
    pub cap: Cap,
    pub ident: ControllerIdent,
    pub ns: NamespaceInfo,
    pub nsid: u32,
    scratch: DmaPage,
    max_blocks: u32,
}

unsafe impl Send for NvmeController {}

#[inline]
unsafe fn rd32(b: *mut u8, o: usize) -> u32 {
    core::ptr::read_volatile(b.add(o) as *const u32)
}
#[inline]
unsafe fn wr32(b: *mut u8, o: usize, v: u32) {
    core::ptr::write_volatile(b.add(o) as *mut u32, v)
}
#[inline]
unsafe fn wr64(b: *mut u8, o: usize, v: u64) {
    core::ptr::write_volatile(b.add(o) as *mut u64, v)
}

fn wait(mut f: impl FnMut() -> bool, iters: u32) -> bool {
    for _ in 0..iters {
        if f() {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

impl NvmeController {
    /// Brings the controller up and identifies the first active namespace.
    ///
    /// Pages: `admin_sq`, `admin_cq`, `io_sq`, `io_cq` (one 4 KiB page each) and `scratch`, which
    /// holds Identify data and doubles as the single-page bounce buffer for data transfers.
    ///
    /// # Safety
    /// `bar` must map the controller's BAR0 (at least 0x2000 bytes). All pages must be zeroed-able
    /// DMA memory owned exclusively by this driver.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn init(bar: *mut u8, admin_sq: DmaPage, admin_cq: DmaPage, io_sq: DmaPage, io_cq: DmaPage, scratch: DmaPage) -> Result<Self, NvmeError> {
        let cap_raw = core::ptr::read_volatile(bar as *const u64);
        let cap = Cap::decode(cap_raw);
        if !cap.nvm_command_set || cap.mpsmin != 0 {
            return Err(NvmeError::Unsupported); // we program 4 KiB pages, so MPSMIN must allow them
        }
        let timeout = cap.timeout_ms();
        let spins = timeout.saturating_mul(20_000);

        // 1. Disable and wait for CSTS.RDY = 0.
        wr32(bar, REG_CC, rd32(bar, REG_CC) & !1);
        if !wait(|| rd32(bar, REG_CSTS) & 1 == 0, spins) {
            return Err(NvmeError::Timeout);
        }
        // 2. Admin queue attributes and base addresses.
        core::ptr::write_bytes(admin_sq.virt, 0, PAGE);
        core::ptr::write_bytes(admin_cq.virt, 0, PAGE);
        wr32(bar, REG_AQA, ((ADMIN_ENTRIES as u32 - 1) << 16) | (ADMIN_ENTRIES as u32 - 1));
        wr64(bar, REG_ASQ, admin_sq.phys);
        wr64(bar, REG_ACQ, admin_cq.phys);
        // 3. Enable with the fixed entry sizes and 4 KiB pages, wait for RDY.
        wr32(bar, REG_CC, CC_ENABLE_4K);
        if !wait(|| rd32(bar, REG_CSTS) & 1 == 1, spins) {
            return Err(NvmeError::NotReady);
        }
        let stride = cap.doorbell_stride();
        let admin = Queue {
            sq_virt: admin_sq.virt as *mut NvmeSqEntry,
            cq_virt: admin_cq.virt as *mut NvmeCqEntry,
            sq: SqState::new(ADMIN_ENTRIES),
            cq: CqState::new(ADMIN_ENTRIES),
            sq_db: sq_tail_doorbell(0, stride),
            cq_db: cq_head_doorbell(0, stride),
        };
        let mut c = Self {
            bar,
            admin,
            io: None,
            cid: CidAlloc::new(),
            cap,
            ident: ControllerIdent { vendor_id: 0, serial: [0; 20], model: [0; 40], firmware: [0; 8], mdts: 0, namespaces: 0 },
            ns: NamespaceInfo { blocks: 0, block_size: 512 },
            nsid: 1,
            scratch,
            max_blocks: 8,
        };

        // 4. Identify controller.
        core::ptr::write_bytes(scratch.virt, 0, PAGE);
        let cid = c.cid.next();
        c.admin_cmd(identify(cid, CNS_CONTROLLER, 0, scratch.phys))?;
        c.ident = ControllerIdent::parse(core::slice::from_raw_parts(scratch.virt, PAGE)).ok_or(NvmeError::Unsupported)?;

        // 5. Find the first active namespace, then identify it.
        core::ptr::write_bytes(scratch.virt, 0, PAGE);
        let cid = c.cid.next();
        c.admin_cmd(identify(cid, CNS_ACTIVE_NS_LIST, 0, scratch.phys))?;
        let first = u32::from_le_bytes(core::slice::from_raw_parts(scratch.virt, 4).try_into().unwrap());
        if first == 0 {
            return Err(NvmeError::NoNamespace);
        }
        c.nsid = first;
        core::ptr::write_bytes(scratch.virt, 0, PAGE);
        let cid = c.cid.next();
        c.admin_cmd(identify(cid, CNS_NAMESPACE, c.nsid, scratch.phys))?;
        c.ns = NamespaceInfo::parse(core::slice::from_raw_parts(scratch.virt, PAGE)).ok_or(NvmeError::NoNamespace)?;

        // 6. One I/O queue pair (polled, no interrupts).
        let cid = c.cid.next();
        c.admin_cmd(set_num_queues(cid, 1, 1))?;
        core::ptr::write_bytes(io_sq.virt, 0, PAGE);
        core::ptr::write_bytes(io_cq.virt, 0, PAGE);
        let qsz = IO_ENTRIES.min(cap.max_entries());
        let cid = c.cid.next();
        c.admin_cmd(create_io_cq(cid, 1, qsz, io_cq.phys, false))?;
        let cid = c.cid.next();
        c.admin_cmd(create_io_sq(cid, 1, qsz, io_sq.phys, 1))?;
        c.io = Some(Queue {
            sq_virt: io_sq.virt as *mut NvmeSqEntry,
            cq_virt: io_cq.virt as *mut NvmeCqEntry,
            sq: SqState::new(qsz),
            cq: CqState::new(qsz),
            sq_db: sq_tail_doorbell(1, stride),
            cq_db: cq_head_doorbell(1, stride),
        });
        let per_cmd = c.ident.max_transfer(4096).min(PAGE as u64);
        c.max_blocks = ((per_cmd / c.ns.block_size as u64).max(1)) as u32;
        Ok(c)
    }

    unsafe fn submit(bar: *mut u8, q: &mut Queue, cmd: NvmeSqEntry) -> Result<(), NvmeError> {
        let (slot, new_tail) = q.sq.push().ok_or(NvmeError::Timeout)?;
        core::ptr::write_volatile(q.sq_virt.add(slot as usize), cmd);
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        wr32(bar, q.sq_db, new_tail as u32);
        Ok(())
    }

    unsafe fn complete(bar: *mut u8, q: &mut Queue, cid: u16, spins: u32) -> Result<Status, NvmeError> {
        let mut left = spins;
        loop {
            let e = core::ptr::read_volatile(q.cq_virt.add(q.cq.head as usize));
            if q.cq.is_new(&e) {
                let head = q.cq.advance();
                q.sq.head_seen = e.sq_head;
                wr32(bar, q.cq_db, head as u32);
                if e.cid == cid {
                    return Ok(Status::from_cq(&e));
                }
                continue; // a stale completion for another command; keep waiting for ours
            }
            if left == 0 {
                return Err(NvmeError::Timeout);
            }
            left -= 1;
            core::hint::spin_loop();
        }
    }

    unsafe fn admin_cmd(&mut self, cmd: NvmeSqEntry) -> Result<(), NvmeError> {
        let cid = (cmd.cdw0 >> 16) as u16;
        Self::submit(self.bar, &mut self.admin, cmd)?;
        let st = Self::complete(self.bar, &mut self.admin, cid, self.cap.timeout_ms().saturating_mul(20_000))?;
        if st.success() { Ok(()) } else { Err(NvmeError::CommandFailed(st.sct, st.code)) }
    }

    pub fn capacity_bytes(&self) -> u64 {
        self.ns.bytes()
    }

    pub fn block_size(&self) -> u32 {
        self.ns.block_size
    }

    /// Reads `buf.len()` bytes starting at `lba`. `buf.len()` must be a multiple of the block size.
    pub fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), NvmeError> {
        self.transfer(false, lba, buf.as_mut_ptr(), buf.len())
    }

    pub fn write(&mut self, lba: u64, buf: &[u8]) -> Result<(), NvmeError> {
        self.transfer(true, lba, buf.as_ptr() as *mut u8, buf.len())
    }

    pub fn flush(&mut self) -> Result<(), NvmeError> {
        let cid = self.cid.next();
        let cmd = crate::queue::flush(cid, self.nsid);
        self.io_cmd(cmd)
    }

    fn io_cmd(&mut self, cmd: NvmeSqEntry) -> Result<(), NvmeError> {
        let cid = (cmd.cdw0 >> 16) as u16;
        let spins = self.cap.timeout_ms().saturating_mul(20_000);
        let bar = self.bar;
        let q = self.io.as_mut().ok_or(NvmeError::NotReady)?;
        unsafe {
            Self::submit(bar, q, cmd)?;
            let st = Self::complete(bar, q, cid, spins)?;
            if st.success() { Ok(()) } else { Err(NvmeError::CommandFailed(st.sct, st.code)) }
        }
    }

    fn transfer(&mut self, write: bool, mut lba: u64, mut ptr: *mut u8, mut len: usize) -> Result<(), NvmeError> {
        let bs = self.ns.block_size as usize;
        if len % bs != 0 {
            return Err(NvmeError::TooLarge);
        }
        let end = lba.checked_add((len / bs) as u64).ok_or(NvmeError::BadLba)?;
        if end > self.ns.blocks {
            return Err(NvmeError::BadLba);
        }
        // Data moves through the single scratch page, so each command carries at most one page.
        let per = (PAGE / bs).max(1).min(self.max_blocks as usize);
        while len > 0 {
            let blocks = (len / bs).min(per);
            let bytes = blocks * bs;
            unsafe {
                if write {
                    core::ptr::copy_nonoverlapping(ptr, self.scratch.virt, bytes);
                }
            }
            let cid = self.cid.next();
            let cmd = read_write(write, cid, self.nsid, lba, blocks as u16, self.scratch.phys, 0);
            self.io_cmd(cmd)?;
            unsafe {
                if !write {
                    core::ptr::copy_nonoverlapping(self.scratch.virt, ptr, bytes);
                }
                ptr = ptr.add(bytes);
            }
            lba += blocks as u64;
            len -= bytes;
        }
        Ok(())
    }
}
