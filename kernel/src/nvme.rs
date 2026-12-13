//! NVMe storage service: finds the first NVMe controller, brings it up and exposes block I/O.

use alloc::string::String;
use legacy_drv_nvme::controller::{DmaPage, NvmeController, NvmeError};
use spin::Mutex;

static NVME: Mutex<Option<NvmeController>> = Mutex::new(None);
static TRIED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

fn page() -> Option<DmaPage> {
    let (phys, virt) = crate::mem::alloc_dma_page()?;
    Some(DmaPage { virt, phys })
}

/// Initialises the first NVMe controller once. Safe to call repeatedly.
pub fn init() {
    if TRIED.swap(true, core::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let devs = unsafe { crate::hal::scan_pci() };
    for d in &devs {
        if !legacy_drv_nvme::drv_nvme_match(d.class_code, d.subclass, d.prog_if) || d.bar0_phys == 0 {
            continue;
        }
        unsafe { crate::hal::pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
        let Some(bar) = (unsafe { crate::mem::map_mmio_pages(d.bar0_phys, 4) }) else {
            *LAST_ERROR.lock() = Some(String::from("could not map BAR0"));
            continue;
        };
        let (Some(a), Some(b), Some(c), Some(e), Some(s)) = (page(), page(), page(), page(), page()) else {
            *LAST_ERROR.lock() = Some(String::from("out of DMA pages"));
            continue;
        };
        match unsafe { NvmeController::init(bar, a, b, c, e, s) } {
            Ok(ctrl) => {
                let mib = ctrl.capacity_bytes() >> 20;
                let size = if mib >= 1024 { alloc::format!("{} GiB", mib >> 10) } else { alloc::format!("{} MiB", mib) };
                crate::kprintln!("[nvme] {} {:04x}:{:04x}: firmware {} ({}, {} B blocks)", ctrl.ident.model_str(), d.vendor_id, d.device_id, ctrl.ident.firmware_str(), size, ctrl.block_size());
                *NVME.lock() = Some(ctrl);
                return;
            }
            Err(e) => {
                crate::kprintln!("[nvme] {:04x}:{:04x} init failed: {:?}", d.vendor_id, d.device_id, e);
                *LAST_ERROR.lock() = Some(alloc::format!("{:?}", e));
            }
        }
    }
}

pub fn available() -> bool {
    NVME.lock().is_some()
}

pub struct Info {
    pub model: String,
    pub serial: String,
    pub firmware: String,
    pub bytes: u64,
    pub block_size: u32,
    pub queue_entries: u16,
    pub version_note: &'static str,
}

pub fn info() -> Option<Info> {
    let g = NVME.lock();
    let c = g.as_ref()?;
    Some(Info {
        model: String::from(c.ident.model_str()),
        serial: String::from(c.ident.serial_str()),
        firmware: String::from(c.ident.firmware_str()),
        bytes: c.capacity_bytes(),
        block_size: c.block_size(),
        queue_entries: c.cap.max_entries(),
        version_note: "NVMe, polled I/O, one queue pair",
    })
}

pub fn read(lba: u64, buf: &mut [u8]) -> Result<(), NvmeError> {
    NVME.lock().as_mut().ok_or(NvmeError::NotReady)?.read(lba, buf)
}

pub fn write(lba: u64, buf: &[u8]) -> Result<(), NvmeError> {
    NVME.lock().as_mut().ok_or(NvmeError::NotReady)?.write(lba, buf)
}

pub fn flush() -> Result<(), NvmeError> {
    NVME.lock().as_mut().ok_or(NvmeError::NotReady)?.flush()
}

pub fn last_error() -> Option<String> {
    LAST_ERROR.lock().clone()
}
