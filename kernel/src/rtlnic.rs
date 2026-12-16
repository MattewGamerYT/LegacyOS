//! RTL8168/RTL8111 packet driver service: brings the NIC up and exposes a small test interface.

use alloc::string::String;
use legacy_drv_rtl8169::nic::{BufPtr, DmaMem, Nic, RING_ENTRIES};
use legacy_drv_rtl8169::{Rtl8169Info, RtlPhyDetails, BMSR_LSTATUS};
use spin::Mutex;

static NIC: Mutex<Option<Nic>> = Mutex::new(None);
static DEVICE_ID: Mutex<u16> = Mutex::new(0);
static MAC: Mutex<[u8; 6]> = Mutex::new([0; 6]);

fn page() -> Option<BufPtr> {
    let (phys, virt) = crate::mem::alloc_dma_page_32()?;
    Some(BufPtr { virt, phys })
}

/// Resolves the MMIO BAR of an RTL8111/8168/8169/8125/8136 controller (BAR2 on PCIe parts, fallback to BAR1/BAR0).
pub unsafe fn resolve_rtl_mmio_bar(d: &crate::hal::PciFunction) -> u64 {
    // Check BAR2 (0x18) first — standard on all PCIe RTL8111/8168/8136/8125 parts (note 0x18 is never BAR0 upper half).
    let bar2 = crate::hal::pci_read_bar64(d.bus, d.dev, d.func, 0x18);
    if bar2 != 0 {
        return bar2;
    }
    let found = crate::hal::pci_find_mmio_bar(d.bus, d.dev, d.func);
    if found != 0 {
        return found;
    }
    d.bar0_phys
}

/// Finds the first RTL8111/8168/8169/810x/8125-family function and starts it. Idempotent.
pub fn init() -> Result<String, String> {
    if let Some(ref nic) = *NIC.lock() {
        let dev_id = *DEVICE_ID.lock();
        let mut info = nic.probe_info(dev_id);
        if !info.link_up {
            nic.wake_phy_if_down();
            info = nic.probe_info(dev_id);
            let (up, fd, spd) = nic.link_status();
            if up {
                info.link_up = true;
                info.full_duplex = fd;
                info.speed_mbps = spd;
            }
        }
        return Ok(alloc::format!(
            "{} already running (MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x})",
            info.family, info.mac[0], info.mac[1], info.mac[2], info.mac[3], info.mac[4], info.mac[5]
        ));
    }
    let devs = unsafe { crate::hal::scan_pci() };
    let d = devs
        .iter()
        .find(|d| legacy_drv_rtl8169::packet_engine_supports_extended(d.vendor_id, d.device_id))
        .ok_or_else(|| {
            String::from("no Realtek Ethernet controller found")
        })?;
    let bar = unsafe { resolve_rtl_mmio_bar(d) };
    if bar == 0 {
        return Err(String::from("Realtek Ethernet controller has no memory BAR"));
    }
    unsafe {
        crate::hal::pci_ensure_d0(d.bus, d.dev, d.func);
        crate::hal::pci_enable_all_busmaster(d.bus, d.dev, d.func);
    }
    let mmio =
        unsafe { crate::mem::map_mmio_pages(bar, 2) }.ok_or_else(|| String::from("cannot map Realtek MMIO registers"))?;
    let info = unsafe { legacy_drv_rtl8169::probe_rtl8169_mmio(mmio, d.device_id) };
    *DEVICE_ID.lock() = d.device_id;
    *MAC.lock() = info.mac;

    let tx_desc = page().ok_or("out of 32-bit DMA memory")?;
    let rx_desc = page().ok_or("out of 32-bit DMA memory")?;
    let mut tx_bufs = [BufPtr { virt: core::ptr::null_mut(), phys: 0 }; RING_ENTRIES];
    let mut rx_bufs = tx_bufs;
    for i in 0..RING_ENTRIES {
        tx_bufs[i] = page().ok_or("out of 32-bit DMA memory")?;
        rx_bufs[i] = page().ok_or("out of 32-bit DMA memory")?;
    }
    let mem = DmaMem {
        tx_desc: tx_desc.virt as *mut _,
        tx_desc_phys: tx_desc.phys,
        rx_desc: rx_desc.virt as *mut _,
        rx_desc_phys: rx_desc.phys,
        tx_bufs,
        rx_bufs,
    };
    let nic = unsafe { Nic::start_for_device(mmio, mem, d.device_id) }
        .map_err(|e| alloc::format!("start failed: {:?}", e))?;
    let mut live_info = nic.probe_info(d.device_id);
    if live_info.mac != [0; 6] {
        *MAC.lock() = live_info.mac;
    }
    let mut phy = nic.phy_details();
    if !live_info.link_up && (phy.bmcr == 0 || (phy.bmcr & legacy_drv_rtl8169::BMCR_ANENABLE) != 0) {
        // Cold GbE auto-negotiation on bare-metal RTL8111/8168/8125 commonly takes 1.5-2.8s.
        let tsc_mhz = crate::hal::cpu_info().tsc_mhz.max(100) as u64;
        let deadline = unsafe { core::arch::x86_64::_rdtsc() }.saturating_add(tsc_mhz * 1000 * 2400);
        let t0 = crate::arch::KERNEL_TICKS.load(core::sync::atomic::Ordering::Relaxed);
        let mut iter = 0u32;
        while unsafe { core::arch::x86_64::_rdtsc() } < deadline {
            let (up, _, _) = nic.link_status();
            if up {
                break;
            }
            if (iter & 0xFF) == 0 {
                let p = nic.phy_details();
                if p.mdio_ok && (p.bmsr & BMSR_LSTATUS) != 0 {
                    break;
                }
            }
            iter = iter.wrapping_add(1);
            // Only HLT if the PIT/timer interrupt has actually been observed incrementing KERNEL_TICKS.
            if x86_64::instructions::interrupts::are_enabled()
                && crate::arch::KERNEL_TICKS.load(core::sync::atomic::Ordering::Relaxed) != t0
            {
                x86_64::instructions::hlt();
            } else {
                for _ in 0..2000u32 {
                    core::hint::spin_loop();
                }
            }
        }
        live_info = nic.probe_info(d.device_id);
        phy = nic.phy_details();
    }
    if !live_info.link_up && phy.mdio_ok && (phy.bmsr & BMSR_LSTATUS) != 0 {
        let (_, fd, spd) = legacy_drv_rtl8169::decode_mii_link(&phy);
        live_info.link_up = true;
        if live_info.speed_mbps == 0 {
            live_info.speed_mbps = spd;
            live_info.full_duplex = fd;
        }
    }
    *NIC.lock() = Some(nic);
    Ok(alloc::format!(
        "{} (MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, link={}, {} Mbps)",
        live_info.family,
        live_info.mac[0],
        live_info.mac[1],
        live_info.mac[2],
        live_info.mac[3],
        live_info.mac[4],
        live_info.mac[5],
        if live_info.link_up { "UP" } else { "DOWN" },
        live_info.speed_mbps
    ))
}

pub fn wake_if_down() -> bool {
    let guard = NIC.lock();
    if let Some(ref nic) = *guard {
        nic.wake_phy_if_down()
    } else {
        false
    }
}

pub fn is_active() -> bool {
    NIC.lock().is_some()
}

pub fn has_carrier() -> bool {
    device_info().map(|(i, _)| i.link_up).unwrap_or(false)
}

pub fn mac() -> [u8; 6] {
    *MAC.lock()
}

/// Returns live MMIO + MII PHY telemetry when the RTL8111/8168/8169 driver has started.
pub fn device_info() -> Option<(Rtl8169Info, RtlPhyDetails)> {
    let guard = NIC.lock();
    let nic = guard.as_ref()?;
    let dev_id = *DEVICE_ID.lock();
    let mut info = nic.probe_info(dev_id);
    let phy = nic.phy_details();
    if !info.link_up && phy.mdio_ok && (phy.bmsr & BMSR_LSTATUS) != 0 {
        let (_, fd, spd) = legacy_drv_rtl8169::decode_mii_link(&phy);
        info.link_up = true;
        if info.speed_mbps == 0 {
            info.speed_mbps = spd;
            info.full_duplex = fd;
        }
    }
    Some((info, phy))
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
