#![no_std]

//! LegacyOS VirtIO PCI Driver (`drv_virtio.kl`).
//! Matches Red Hat / OASIS VirtIO PCI vendor (`1AF4`) devices (`1000..107F`)
//! and provides a legacy split-virtqueue VirtIO-Net (`1AF4:1000`) packet engine.

pub const PCI_VENDOR_VIRTIO: u16 = 0x1AF4;

pub const VIRTIO_REG_DEV_FEATURES: u16 = 0x00;
pub const VIRTIO_REG_GUEST_FEATURES: u16 = 0x04;
pub const VIRTIO_REG_QUEUE_PFN: u16 = 0x08;
pub const VIRTIO_REG_QUEUE_SIZE: u16 = 0x0C;
pub const VIRTIO_REG_QUEUE_SEL: u16 = 0x0E;
pub const VIRTIO_REG_QUEUE_NOTIFY: u16 = 0x10;
pub const VIRTIO_REG_STATUS: u16 = 0x12;
pub const VIRTIO_REG_ISR: u16 = 0x13;
pub const VIRTIO_NET_MAC0: u16 = 0x14;
pub const VIRTIO_NET_STATUS: u16 = 0x1A;

pub const VIRTIO_STATUS_ACK: u8 = 1;
pub const VIRTIO_STATUS_DRIVER: u8 = 2;
pub const VIRTIO_STATUS_DRIVER_OK: u8 = 4;

pub const VIRTQ_DESC_F_NEXT: u16 = 1;
pub const VIRTQ_DESC_F_WRITE: u16 = 2;

pub const VIRTIO_NET_F_MAC: u32 = 1 << 5;
pub const VIRTIO_NET_F_STATUS: u32 = 1 << 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtioDeviceKind {
    Network,
    Block,
    Console,
    Entropy,
    Gpu,
    Input,
    Other(u16),
}

#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct VirtqDesc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct VirtqUsedElem {
    pub id: u32,
    pub len: u32,
}

#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub struct VirtioNetHdr {
    pub flags: u8,
    pub gso_type: u8,
    pub hdr_len: u16,
    pub gso_size: u16,
    pub csum_start: u16,
    pub csum_offset: u16,
}

pub const VIRTIO_NET_HDR_LEN: usize = core::mem::size_of::<VirtioNetHdr>(); // 10 bytes (legacy)
pub const VIRTIO_RING_SLOTS: usize = 16;
pub const VIRTIO_BUF_SIZE: usize = 2048;

pub trait VirtioIo {
    unsafe fn in8(&self, port: u16) -> u8;
    unsafe fn in16(&self, port: u16) -> u16;
    unsafe fn in32(&self, port: u16) -> u32;
    unsafe fn out8(&self, port: u16, val: u8);
    unsafe fn out16(&self, port: u16, val: u16);
    unsafe fn out32(&self, port: u16, val: u32);
}

#[derive(Clone, Copy)]
pub struct VirtioBuf {
    pub virt: *mut u8,
    pub phys: u64,
}

pub struct VirtioQueueMem {
    pub base_virt: *mut u8,
    pub base_phys: u64,
    pub queue_size: u16,
    pub used_off: usize,
    pub bufs: [VirtioBuf; VIRTIO_RING_SLOTS],
}

pub struct VirtioNetNic<I: VirtioIo> {
    io: I,
    io_base: u16,
    rx_q: VirtioQueueMem,
    tx_q: VirtioQueueMem,
    pub mac: [u8; 6],
    rx_last_used: u16,
    tx_avail_idx: u16,
    tx_last_used: u16,
    tx_next_slot: usize,
    has_status_feat: bool,
    pub tx_frames: u64,
    pub rx_frames: u64,
}

unsafe impl<I: VirtioIo + Send> Send for VirtioNetNic<I> {}

#[inline]
pub fn virtq_size_bytes(qsz: u16) -> usize {
    let q = qsz as usize;
    let avail_end = 16 * q + 6 + 2 * q;
    let used_off = (avail_end + 4095) & !4095;
    used_off + 6 + 8 * q
}

#[inline]
pub fn virtq_used_offset(qsz: u16) -> usize {
    let q = qsz as usize;
    let avail_end = 16 * q + 6 + 2 * q;
    (avail_end + 4095) & !4095
}

impl<I: VirtioIo> VirtioNetNic<I> {
    unsafe fn init_queue(&self, queue_idx: u16, q: &VirtioQueueMem, rx_post: bool) {
        self.io.out16(self.io_base + VIRTIO_REG_QUEUE_SEL, queue_idx);
        let hw_qsz = self.io.in16(self.io_base + VIRTIO_REG_QUEUE_SIZE).max(q.queue_size);
        let total = virtq_size_bytes(hw_qsz);
        core::ptr::write_bytes(q.base_virt, 0, total);

        if rx_post {
            let desc = q.base_virt as *mut VirtqDesc;
            let avail = q.base_virt.add(16 * hw_qsz as usize) as *mut u16;
            for i in 0..VIRTIO_RING_SLOTS {
                core::ptr::write_volatile(
                    desc.add(i),
                    VirtqDesc {
                        addr: q.bufs[i].phys,
                        len: VIRTIO_BUF_SIZE as u32,
                        flags: VIRTQ_DESC_F_WRITE,
                        next: 0,
                    },
                );
                core::ptr::write_volatile(avail.add(2 + i), i as u16);
            }
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            core::ptr::write_volatile(avail.add(1), VIRTIO_RING_SLOTS as u16);
        }

        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        self.io
            .out32(self.io_base + VIRTIO_REG_QUEUE_PFN, (q.base_phys >> 12) as u32);
    }

    /// Initializes legacy VirtIO-Net over BAR0 I/O (`1AF4:1000`).
    ///
    /// # Safety
    /// Queue memory pages must be contiguous, zeroed, `< 4 GiB` physical, and cover `virtq_size_bytes(qsz)`.
    pub unsafe fn start(
        io: I,
        io_base: u16,
        mut rx_q: VirtioQueueMem,
        mut tx_q: VirtioQueueMem,
    ) -> Result<Self, &'static str> {
        io.out8(io_base + VIRTIO_REG_STATUS, 0);
        io.out8(io_base + VIRTIO_REG_STATUS, VIRTIO_STATUS_ACK | VIRTIO_STATUS_DRIVER);

        let dev_feat = io.in32(io_base + VIRTIO_REG_DEV_FEATURES);
        let guest_feat = dev_feat & (VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS);
        io.out32(io_base + VIRTIO_REG_GUEST_FEATURES, guest_feat);

        io.out16(io_base + VIRTIO_REG_QUEUE_SEL, 0);
        let rx_sz = io.in16(io_base + VIRTIO_REG_QUEUE_SIZE);
        io.out16(io_base + VIRTIO_REG_QUEUE_SEL, 1);
        let tx_sz = io.in16(io_base + VIRTIO_REG_QUEUE_SIZE);
        if rx_sz == 0 || tx_sz == 0 || (rx_sz as usize) < VIRTIO_RING_SLOTS {
            return Err("VirtIO-Net invalid queue size");
        }
        rx_q.queue_size = rx_sz;
        rx_q.used_off = virtq_used_offset(rx_sz);
        tx_q.queue_size = tx_sz;
        tx_q.used_off = virtq_used_offset(tx_sz);

        let mut mac = [0u8; 6];
        for (i, b) in mac.iter_mut().enumerate() {
            *b = io.in8(io_base + VIRTIO_NET_MAC0 + i as u16);
        }

        let nic = Self {
            io,
            io_base,
            rx_q,
            tx_q,
            mac,
            rx_last_used: 0,
            tx_avail_idx: 0,
            tx_last_used: 0,
            tx_next_slot: 0,
            has_status_feat: (guest_feat & VIRTIO_NET_F_STATUS) != 0,
            tx_frames: 0,
            rx_frames: 0,
        };
        nic.init_queue(0, &nic.rx_q, true);
        nic.init_queue(1, &nic.tx_q, false);

        nic.io.out8(
            nic.io_base + VIRTIO_REG_STATUS,
            VIRTIO_STATUS_ACK | VIRTIO_STATUS_DRIVER | VIRTIO_STATUS_DRIVER_OK,
        );
        nic.io.out16(nic.io_base + VIRTIO_REG_QUEUE_NOTIFY, 0);
        Ok(nic)
    }

    pub fn link_up(&self) -> bool {
        if !self.has_status_feat {
            return true;
        }
        let st = unsafe { self.io.in16(self.io_base + VIRTIO_NET_STATUS) };
        (st & 1) != 0
    }

    pub fn send(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        if frame.len() < 14 || frame.len() > 1518 {
            return Err("VirtIO frame size out of range");
        }
        let slot = self.tx_next_slot;
        let qsz = self.tx_q.queue_size as usize;
        unsafe {
            let buf = self.tx_q.bufs[slot].virt;
            core::ptr::write_bytes(buf, 0, VIRTIO_NET_HDR_LEN);
            core::ptr::copy_nonoverlapping(frame.as_ptr(), buf.add(VIRTIO_NET_HDR_LEN), frame.len());

            let desc = (self.tx_q.base_virt as *mut VirtqDesc).add(slot);
            core::ptr::write_volatile(
                desc,
                VirtqDesc {
                    addr: self.tx_q.bufs[slot].phys,
                    len: (VIRTIO_NET_HDR_LEN + frame.len()) as u32,
                    flags: 0,
                    next: 0,
                },
            );

            let avail = self.tx_q.base_virt.add(16 * qsz) as *mut u16;
            let ring_pos = (self.tx_avail_idx as usize) % qsz;
            core::ptr::write_volatile(avail.add(2 + ring_pos), slot as u16);
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            self.tx_avail_idx = self.tx_avail_idx.wrapping_add(1);
            core::ptr::write_volatile(avail.add(1), self.tx_avail_idx);
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            self.io.out16(self.io_base + VIRTIO_REG_QUEUE_NOTIFY, 1);

            let used_hdr = self.tx_q.base_virt.add(self.tx_q.used_off) as *const u16;
            for _ in 0..300_000 {
                let u_idx = core::ptr::read_volatile(used_hdr.add(1));
                if u_idx != self.tx_last_used {
                    self.tx_last_used = u_idx;
                    self.tx_next_slot = (slot + 1) % VIRTIO_RING_SLOTS;
                    self.tx_frames += 1;
                    return Ok(());
                }
                core::hint::spin_loop();
            }
        }
        Err("VirtIO TX timeout")
    }

    pub fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        let qsz = self.rx_q.queue_size as usize;
        unsafe {
            let used_base = self.rx_q.base_virt.add(self.rx_q.used_off);
            let used_hdr = used_base as *const u16;
            let used_idx = core::ptr::read_volatile(used_hdr.add(1));
            while self.rx_last_used != used_idx {
                let ring_pos = (self.rx_last_used as usize) % qsz;
                let elem = (used_base.add(4) as *const VirtqUsedElem).add(ring_pos);
                let desc_id = core::ptr::read_volatile(core::ptr::addr_of!((*elem).id)) as usize;
                let total_len = core::ptr::read_volatile(core::ptr::addr_of!((*elem).len)) as usize;
                self.rx_last_used = self.rx_last_used.wrapping_add(1);

                let got = if desc_id < VIRTIO_RING_SLOTS && total_len >= VIRTIO_NET_HDR_LEN + 14 {
                    let payload = total_len - VIRTIO_NET_HDR_LEN;
                    if payload <= out.len() && payload <= VIRTIO_BUF_SIZE - VIRTIO_NET_HDR_LEN {
                        core::ptr::copy_nonoverlapping(
                            self.rx_q.bufs[desc_id].virt.add(VIRTIO_NET_HDR_LEN),
                            out.as_mut_ptr(),
                            payload,
                        );
                        self.rx_frames += 1;
                        Some(payload)
                    } else {
                        None
                    }
                } else {
                    None
                };

                if desc_id < VIRTIO_RING_SLOTS {
                    let avail = self.rx_q.base_virt.add(16 * qsz) as *mut u16;
                    let a_idx = core::ptr::read_volatile(avail.add(1));
                    core::ptr::write_volatile(avail.add(2 + (a_idx as usize % qsz)), desc_id as u16);
                    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
                    core::ptr::write_volatile(avail.add(1), a_idx.wrapping_add(1));
                    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
                    self.io.out16(self.io_base + VIRTIO_REG_QUEUE_NOTIFY, 0);
                }
                if got.is_some() {
                    return got;
                }
            }
        }
        None
    }
}

pub fn classify_virtio_device(device_id: u16) -> VirtioDeviceKind {
    match device_id {
        0x1000 | 0x1041 => VirtioDeviceKind::Network,
        0x1001 | 0x1042 => VirtioDeviceKind::Block,
        0x1003 | 0x1043 => VirtioDeviceKind::Console,
        0x1005 | 0x1044 => VirtioDeviceKind::Entropy,
        0x1050 => VirtioDeviceKind::Gpu,
        0x1052 => VirtioDeviceKind::Input,
        other => VirtioDeviceKind::Other(other),
    }
}

#[no_mangle]
pub extern "C" fn drv_virtio_match(vendor: u16, device: u16) -> bool {
    vendor == PCI_VENDOR_VIRTIO && (0x1000..=0x107F).contains(&device)
}

#[cfg(test)]
extern crate std;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtqueue_offsets_are_page_aligned() {
        let u256 = virtq_used_offset(256);
        assert_eq!(u256 % 4096, 0);
        assert!(virtq_size_bytes(256) <= 3 * 4096);
    }
}
