#![no_std]

//! LegacyOS Oracle VirtualBox Guest & VMSVGA Driver (`drv_vbox.kl`).
//! Matches VirtualBox VMMDev (`80EE:CAFE`), Legacy Display (`80EE:BEEF`),
//! and VMSVGA II (`15AD:0405`).

pub const PCI_VENDOR_VBOX: u16 = 0x80EE;
pub const PCI_DEV_VBOX_GUEST: u16 = 0xCAFE;
pub const PCI_DEV_VBOX_GFX: u16 = 0xBEEF;
pub const PCI_VENDOR_VMWARE: u16 = 0x15AD;
pub const PCI_DEV_VMSVGA: u16 = 0x0405;

pub const VMMDEV_PROTOCOL_VERSION: u32 = 0x0001_0003;

#[derive(Debug, Clone, Copy)]
pub struct VboxGuestCapabilities {
    pub has_vmmdev: bool,
    pub has_vmsvga: bool,
}

#[no_mangle]
pub extern "C" fn drv_vbox_match(vendor: u16, device: u16) -> bool {
    (vendor == PCI_VENDOR_VBOX && (device == PCI_DEV_VBOX_GUEST || device == PCI_DEV_VBOX_GFX))
        || (vendor == PCI_VENDOR_VMWARE && device == PCI_DEV_VMSVGA)
}
