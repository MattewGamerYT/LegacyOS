#![no_std]

//! LegacyOS NVMe PCIe Storage Controller Driver (`drv_nvme.kl`).
//! Matches PCI Class 01:08:02 (NVM Express), probes BAR0 CAP/VS/CSTS,
//! and defines Submission/Completion Queue entry structures.

extern crate alloc;

pub mod controller;
pub mod queue;
#[cfg(test)]
mod queue_tests;

pub const NVME_CLASS: u8 = 0x01;
pub const NVME_SUBCLASS: u8 = 0x08;
pub const NVME_PROGIF: u8 = 0x02;

pub const REG_CAP_LO: usize = 0x00;
pub const REG_CAP_HI: usize = 0x04;
pub const REG_VS: usize = 0x08;
pub const REG_CC: usize = 0x14;
pub const REG_CSTS: usize = 0x1C;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NvmeSqEntry {
    pub cdw0: u32,
    pub nsid: u32,
    pub rsvd2: u64,
    pub mptr: u64,
    pub prp1: u64,
    pub prp2: u64,
    pub cdw10: u32,
    pub cdw11: u32,
    pub cdw12: u32,
    pub cdw13: u32,
    pub cdw14: u32,
    pub cdw15: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NvmeCqEntry {
    pub dw0: u32,
    pub dw1: u32,
    pub sq_head: u16,
    pub sq_id: u16,
    pub cid: u16,
    pub status: u16,
}

#[derive(Debug, Clone, Copy)]
pub struct NvmeControllerInfo {
    pub version_major: u16,
    pub version_minor: u8,
    pub max_queue_entries: u16,
    pub doorbell_stride_bytes: u32,
    pub page_size_min_bytes: u32,
    pub supports_nvm_cmd_set: bool,
    pub ready: bool,
}

/// Inspects NVMe BAR0 MMIO capabilities and controller status safely.
///
/// # Safety
/// `bar0_virt` must point to mapped MMIO memory for NVMe BAR0 (at least 4 KiB).
pub unsafe fn probe_nvme_mmio(bar0_virt: *const u8) -> NvmeControllerInfo {
    let cap_lo = core::ptr::read_volatile(bar0_virt.add(REG_CAP_LO) as *const u32);
    let cap_hi = core::ptr::read_volatile(bar0_virt.add(REG_CAP_HI) as *const u32);
    let vs = core::ptr::read_volatile(bar0_virt.add(REG_VS) as *const u32);
    let csts = core::ptr::read_volatile(bar0_virt.add(REG_CSTS) as *const u32);

    let dstrd = cap_hi & 0x0F;
    let css = (cap_hi >> 5) & 0xFF;
    let mpsmin = (cap_hi >> 16) & 0x0F;

    NvmeControllerInfo {
        version_major: ((vs >> 16) & 0xFFFF) as u16,
        version_minor: ((vs >> 8) & 0xFF) as u8,
        max_queue_entries: ((cap_lo & 0xFFFF) as u16).saturating_add(1),
        doorbell_stride_bytes: 4u32 << dstrd,
        page_size_min_bytes: 1u32 << (12 + mpsmin),
        supports_nvm_cmd_set: (css & 1) != 0,
        ready: (csts & 1) != 0,
    }
}

#[no_mangle]
pub extern "C" fn drv_nvme_match(class_code: u8, subclass: u8, prog_if: u8) -> bool {
    class_code == NVME_CLASS && subclass == NVME_SUBCLASS && prog_if == NVME_PROGIF
}
