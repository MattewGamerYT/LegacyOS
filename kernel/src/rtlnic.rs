//! RTL8168/RTL8111 packet driver service: brings the NIC up and exposes a small test interface.

use alloc::string::String;
use legacy_drv_rtl8169::nic::{BufPtr, DmaMem, Nic, RING_ENTRIES};
use spin::Mutex;

static NIC: Mutex<Option<Nic>> = Mutex::new(None);
static MAC: Mutex<[u8; 6]> = Mutex::new([0; 6]);

fn page() -> Option<BufPtr> {
    let (phys, virt) = crate::mem::alloc_dma_page()?;
    Some(BufPtr { virt, phys })
}

/// Finds the first RTL8168-family function and starts it. Idempotent.
pub fn init() -> Result<String, String> {
    if NIC.lock().is_some() {
        return Ok(String::from("already running"));
    }
    let devs = unsafe { crate::hal::scan_pci() };
    let d = devs.iter().find(|d| legacy_drv_rtl8169::packet_engine_supports(d.vendor_id, d.device_id)).ok_or_else(|| String::from("no RTL8111/8168 controller found (other Realtek chips are identified but not driven)"))?;
    let bar = unsafe { crate::hal::pci_read_bar64(d.bus, d.dev, d.func, 0x18) };
    let bar = if bar != 0 { bar } else { d.bar0_phys };
    if bar == 0 {
        return Err(String::from("controller has no memory BAR"));
    }
    unsafe { crate::hal::pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
    let mmio = unsafe { crate::mem::map_mmio_pages(bar, 1) }.ok_or_else(|| String::from("cannot map registers"))?;
    let info = unsafe { legacy_drv_rtl8169::probe_rtl8169_mmio(mmio, d.device_id) };
    *MAC.lock() = info.mac;

    let tx_desc = page().ok_or("out of DMA memory")?;
    let rx_desc = page().ok_or("out of DMA memory")?;
    let mut tx_bufs = [BufPtr { virt: core::ptr::null_mut(), phys: 0 }; RING_ENTRIES];
    let mut rx_bufs = tx_bufs;
    for i in 0..RING_ENTRIES {
        tx_bufs[i] = page().ok_or("out of DMA memory")?;
        rx_bufs[i] = page().ok_or("out of DMA memory")?;
    }
    let mem = DmaMem { tx_desc: tx_desc.virt as *mut _, tx_desc_phys: tx_desc.phys, rx_desc: rx_desc.virt as *mut _, rx_desc_phys: rx_desc.phys, tx_bufs, rx_bufs };
    let nic = unsafe { Nic::start(mmio, mem) }.map_err(|e| alloc::format!("start failed: {:?}", e))?;
    *NIC.lock() = Some(nic);
    Ok(alloc::format!("{} (MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x})", info.family, info.mac[0], info.mac[1], info.mac[2], info.mac[3], info.mac[4], info.mac[5]))
}

pub fn mac() -> [u8; 6] {
    *MAC.lock()
}

pub fn send(frame: &[u8]) -> Result<(), String> {
    let mut g = NIC.lock();
    let n = g.as_mut().ok_or("NIC not started (run: nic)")?;
    n.send(frame).map_err(|e| alloc::format!("{:?}", e))
}

pub fn recv(out: &mut [u8]) -> Option<usize> {
    NIC.lock().as_mut()?.recv(out)
}

pub fn stats() -> Option<(u64, u64, u64)> {
    NIC.lock().as_ref().map(|n| (n.tx_frames, n.rx_frames, n.rx_errors))
}
