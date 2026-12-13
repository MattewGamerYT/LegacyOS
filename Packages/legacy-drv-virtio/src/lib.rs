#![no_std]

//! LegacyOS VirtIO PCI Driver (`drv_virtio.kl`).
//! Matches Red Hat / OASIS VirtIO PCI vendor (`1AF4`) devices (`1000..107F`)
//! and defines split virtqueue descriptor structures for VirtIO-Net/Blk/GPU.

pub const PCI_VENDOR_VIRTIO: u16 = 0x1AF4;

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

#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub struct VirtqDesc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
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
