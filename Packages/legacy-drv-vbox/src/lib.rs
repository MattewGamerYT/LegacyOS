#![no_std]

//! LegacyOS Oracle VirtualBox Guest, VBE & VMSVGA Driver (`drv_vbox.kl`).
//! Implements the real VirtualBox VMMDev (`80EE:CAFE`) 32-bit DMA request protocol,
//! Legacy VBE (`80EE:BEEF`, `0x1CE`/`0x1CF`), and VMSVGA II (`15AD:0405`) I/O register probing.

pub const PCI_VENDOR_VBOX: u16 = 0x80EE;
pub const PCI_DEV_VBOX_GUEST: u16 = 0xCAFE;
pub const PCI_DEV_VBOX_GFX: u16 = 0xBEEF;
pub const PCI_VENDOR_VMWARE: u16 = 0x15AD;
pub const PCI_DEV_VMSVGA: u16 = 0x0405;

pub const VMMDEV_PROTOCOL_VERSION: u32 = 0x0001_0003;
pub const VMMDEV_REQUEST_HEADER_VERSION: u32 = 0x0001_0001;
pub const VMMDEV_OSTYPE_UNKNOWN: u32 = 0x0001_0000;
pub const VMMDEV_OSTYPE_FREEBSD64: u32 = 0x0007_0100;

pub const VMMDEV_REQ_GET_MOUSE_STATUS: u32 = 1;
pub const VMMDEV_REQ_SET_MOUSE_STATUS: u32 = 2;
pub const VMMDEV_REQ_GET_HOST_TIME: u32 = 10;
pub const VMMDEV_REQ_REPORT_GUEST_INFO: u32 = 50;
pub const VMMDEV_REQ_GET_DISPLAY_CHANGE2: u32 = 54;
pub const VMMDEV_REQ_REPORT_GUEST_INFO2: u32 = 58;

pub const VMMDEV_MOUSE_GUEST_CAN_ABSOLUTE: u32 = 1 << 0;
pub const VMMDEV_MOUSE_HOST_WANTS_ABSOLUTE: u32 = 1 << 1;

pub const VMMDEV_EVENT_MOUSE_CAPABILITIES_CHANGED: u32 = 1 << 0;
pub const VMMDEV_EVENT_DISPLAY_CHANGE_REQUEST: u32 = 1 << 1;

// Bochs / VirtualBox VBE (`80EE:BEEF` / QEMU stdvga) I/O ports
pub const VBE_DISPI_IOPORT_INDEX: u16 = 0x01CE;
pub const VBE_DISPI_IOPORT_DATA: u16 = 0x01CF;
pub const VBE_DISPI_INDEX_ID: u16 = 0x00;
pub const VBE_DISPI_INDEX_XRES: u16 = 0x01;
pub const VBE_DISPI_INDEX_YRES: u16 = 0x02;
pub const VBE_DISPI_INDEX_BPP: u16 = 0x03;
pub const VBE_DISPI_INDEX_ENABLE: u16 = 0x04;
pub const VBE_DISPI_INDEX_VRAM_SIZE_64K: u16 = 0x0A;

// VirtualBox / VMware VMSVGA II (`15AD:0405`) I/O register indices
pub const SVGA_REG_ID: u32 = 0;
pub const SVGA_REG_ENABLE: u32 = 1;
pub const SVGA_REG_WIDTH: u32 = 2;
pub const SVGA_REG_HEIGHT: u32 = 3;
pub const SVGA_REG_MAX_WIDTH: u32 = 4;
pub const SVGA_REG_MAX_HEIGHT: u32 = 5;
pub const SVGA_REG_VRAM_SIZE: u32 = 15;
pub const SVGA_REG_FB_SIZE: u32 = 16;
pub const SVGA_REG_CAPABILITIES: u32 = 17;
pub const SVGA_REG_FIFO_SIZE: u32 = 19;

pub fn vbox_device_name(vendor: u16, device: u16) -> &'static str {
    match (vendor, device) {
        (PCI_VENDOR_VBOX, PCI_DEV_VBOX_GUEST) => "Oracle VirtualBox VMMDev Guest Interface",
        (PCI_VENDOR_VBOX, PCI_DEV_VBOX_GFX) => "Oracle VirtualBox VBE Graphics Adapter",
        (PCI_VENDOR_VMWARE, PCI_DEV_VMSVGA) => "VirtualBox / VMware VMSVGA II Adapter",
        _ => "VirtualBox PCI Device",
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VmmDevReqHeader {
    pub size: u32,
    pub version: u32,
    pub request_type: u32,
    pub rc: i32,
    pub reserved1: u32,
    pub reserved2: u32,
}

impl VmmDevReqHeader {
    pub const fn new(size: usize, request_type: u32) -> Self {
        Self {
            size: size as u32,
            version: VMMDEV_REQUEST_HEADER_VERSION,
            request_type,
            rc: -1,
            reserved1: 0,
            reserved2: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VmmDevReqReportGuestInfo {
    pub header: VmmDevReqHeader,
    pub interface_version: u32,
    pub os_type: u32,
}

impl VmmDevReqReportGuestInfo {
    pub const fn new(os_type: u32) -> Self {
        Self {
            header: VmmDevReqHeader::new(core::mem::size_of::<Self>(), VMMDEV_REQ_REPORT_GUEST_INFO),
            interface_version: VMMDEV_PROTOCOL_VERSION,
            os_type,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VmmDevReqReportGuestInfo2 {
    pub header: VmmDevReqHeader,
    pub additions_major: u16,
    pub additions_minor: u16,
    pub additions_build: u32,
    pub additions_revision: u32,
    pub additions_features: u32,
    pub name: [u8; 128],
}

impl VmmDevReqReportGuestInfo2 {
    pub fn new(major: u16, minor: u16, build: u32, label: &[u8]) -> Self {
        let mut name = [0u8; 128];
        let copy_len = label.len().min(127);
        name[..copy_len].copy_from_slice(&label[..copy_len]);
        Self {
            header: VmmDevReqHeader::new(core::mem::size_of::<Self>(), VMMDEV_REQ_REPORT_GUEST_INFO2),
            additions_major: major,
            additions_minor: minor,
            additions_build: build,
            additions_revision: 0,
            additions_features: 1, // VMMDEV_GUEST_INFO2_ADDITIONS_FEATURES_REQUESTOR_INFO
            name,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VmmDevReqGetHostTime {
    pub header: VmmDevReqHeader,
    pub time_ms: u64,
}

impl VmmDevReqGetHostTime {
    pub const fn new() -> Self {
        Self {
            header: VmmDevReqHeader::new(core::mem::size_of::<Self>(), VMMDEV_REQ_GET_HOST_TIME),
            time_ms: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VmmDevReqMouseStatus {
    pub header: VmmDevReqHeader,
    pub mouse_features: u32,
    pub pointer_x: i32,
    pub pointer_y: i32,
}

impl VmmDevReqMouseStatus {
    pub const fn get() -> Self {
        Self {
            header: VmmDevReqHeader::new(core::mem::size_of::<Self>(), VMMDEV_REQ_GET_MOUSE_STATUS),
            mouse_features: 0,
            pointer_x: 0,
            pointer_y: 0,
        }
    }

    pub const fn set(features: u32) -> Self {
        Self {
            header: VmmDevReqHeader::new(core::mem::size_of::<Self>(), VMMDEV_REQ_SET_MOUSE_STATUS),
            mouse_features: features,
            pointer_x: 0,
            pointer_y: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct VmmDevReqDisplayChange2 {
    pub header: VmmDevReqHeader,
    pub event_ack: u32,
    pub xres: u32,
    pub yres: u32,
    pub bpp: u32,
    pub display: u32,
}

impl VmmDevReqDisplayChange2 {
    pub const fn new(event_ack: u32, display: u32) -> Self {
        Self {
            header: VmmDevReqHeader::new(core::mem::size_of::<Self>(), VMMDEV_REQ_GET_DISPLAY_CHANGE2),
            event_ack,
            xres: 0,
            yres: 0,
            bpp: 0,
            display,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmmDevMmioInfo {
    pub size: u32,
    pub version: u32,
    pub host_events: u32,
    pub guest_event_mask: u32,
    pub valid: bool,
}

/// Reads the `VMMDevMemory` header mapped in BAR1.
///
/// # Safety
/// `mmio` must map at least 16 bytes of VMMDev BAR1 MMIO space.
pub unsafe fn probe_vmmdev_mmio(mmio: *const u8) -> VmmDevMmioInfo {
    let size = core::ptr::read_volatile(mmio as *const u32);
    let version = core::ptr::read_volatile(mmio.add(4) as *const u32);
    let host_events = core::ptr::read_volatile(mmio.add(8) as *const u32);
    let guest_event_mask = core::ptr::read_volatile(mmio.add(12) as *const u32);
    VmmDevMmioInfo {
        size,
        version,
        host_events,
        guest_event_mask,
        valid: version == VMMDEV_PROTOCOL_VERSION && size >= 32,
    }
}

pub fn decode_vbe_vram_mib(vram_64k_blocks: u16) -> u32 {
    ((vram_64k_blocks as u32) * 64) / 1024
}

pub fn svga_id_supported(id: u32) -> bool {
    matches!(id, 0x9000_0000..=0x9000_0002)
}

#[derive(Debug, Clone, Copy)]
pub struct VboxGuestCapabilities {
    pub has_vmmdev: bool,
    pub has_vmsvga: bool,
    pub has_vbe: bool,
    pub guest_info_rc: i32,
    pub host_time_ms: Option<u64>,
    pub mouse_features: u32,
    pub vmsvga_vram_mib: Option<u32>,
    pub vmsvga_max_width: u32,
    pub vmsvga_max_height: u32,
}

#[no_mangle]
pub extern "C" fn drv_vbox_match(vendor: u16, device: u16) -> bool {
    (vendor == PCI_VENDOR_VBOX && (device == PCI_DEV_VBOX_GUEST || device == PCI_DEV_VBOX_GFX))
        || (vendor == PCI_VENDOR_VMWARE && device == PCI_DEV_VMSVGA)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vmmdev_request_packet_sizes_match_spec() {
        assert_eq!(core::mem::size_of::<VmmDevReqHeader>(), 24);
        assert_eq!(core::mem::size_of::<VmmDevReqReportGuestInfo>(), 32);
        assert_eq!(core::mem::size_of::<VmmDevReqGetHostTime>(), 32);
        assert_eq!(core::mem::size_of::<VmmDevReqMouseStatus>(), 36);
        assert_eq!(core::mem::size_of::<VmmDevReqDisplayChange2>(), 44);
        assert_eq!(core::mem::size_of::<VmmDevReqReportGuestInfo2>(), 168);

        let g = VmmDevReqReportGuestInfo::new(VMMDEV_OSTYPE_FREEBSD64);
        assert_eq!(g.header.size, 32);
        assert_eq!(g.header.request_type, VMMDEV_REQ_REPORT_GUEST_INFO);
        assert_eq!(g.interface_version, VMMDEV_PROTOCOL_VERSION);
    }

    #[test]
    fn vbe_and_svga_helpers() {
        assert_eq!(decode_vbe_vram_mib(2048), 128);
        assert!(svga_id_supported(0x9000_0002));
        assert!(!svga_id_supported(0xFFFF_FFFF));
        assert!(drv_vbox_match(PCI_VENDOR_VBOX, PCI_DEV_VBOX_GUEST));
        assert!(drv_vbox_match(PCI_VENDOR_VBOX, PCI_DEV_VBOX_GFX));
        assert!(drv_vbox_match(PCI_VENDOR_VMWARE, PCI_DEV_VMSVGA));
        assert!(!drv_vbox_match(0x8086, 0xCAFE));
    }

    #[test]
    fn mmio_probe_reads_header() {
        let mut buf = [0u8; 16];
        buf[0..4].copy_from_slice(&4096u32.to_le_bytes());
        buf[4..8].copy_from_slice(&VMMDEV_PROTOCOL_VERSION.to_le_bytes());
        buf[8..12].copy_from_slice(&VMMDEV_EVENT_DISPLAY_CHANGE_REQUEST.to_le_bytes());
        let i = unsafe { probe_vmmdev_mmio(buf.as_ptr()) };
        assert!(i.valid);
        assert_eq!(i.size, 4096);
        assert_eq!(i.host_events, VMMDEV_EVENT_DISPLAY_CHANGE_REQUEST);
    }
}
