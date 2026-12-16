//! Unified LegacyOS L2/L3 network engine:
//! - Hardware packet transport across Intel e1000 (`em0`), Realtek RTL8111/8168/8169 (`re0`),
//!   AMD PCnet-FAST III (`pcn0`), and VirtIO-Net (`vtnet0`).
//! - Real Ethernet II + ARP + IPv4 + ICMP Echo + UDP + DHCP + DNS built on `legacy-lib-ipv4`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU16, Ordering};
use legacy_drv_e1000::{BufPtr as E1000Buf, DmaMem as E1000DmaMem, E1000Nic, RING_ENTRIES as E1000_RING};
use legacy_drv_e1000e::{
    BufPtr as E1000eBuf, DmaMem as E1000eDmaMem, E1000eNic, RING_ENTRIES as E1000E_RING,
};
use legacy_drv_pcnet::{
    drv_pcnet_match, PcnetBuf, PcnetDmaMem, PcnetInitBlock, PcnetIo, PcnetNic, PcnetRxDesc, PcnetTxDesc,
    PCNET_RING_ENTRIES,
};
use legacy_drv_virtio::{
    classify_virtio_device, drv_virtio_match, virtq_size_bytes, virtq_used_offset, VirtioBuf, VirtioDeviceKind,
    VirtioIo, VirtioNetNic, VirtioQueueMem, VIRTIO_REG_QUEUE_SEL, VIRTIO_REG_QUEUE_SIZE, VIRTIO_RING_SLOTS,
};
use legacy_lib_ipv4::{
    parse_arp, parse_dhcp_server, parse_dns_a, parse_eth, parse_icmp_echo, parse_ipv4, parse_tcp, parse_udp,
    write_arp, write_dhcp_client, write_dns_query, write_eth, write_icmp_echo, write_ipv4, write_tcp, write_udp,
    Arp, Ipv4Header, ARP_LEN, ARP_REPLY, ARP_REQUEST, BROADCAST_MAC, DHCP_ACK, DHCP_DISCOVER, DHCP_OFFER,
    DHCP_REQUEST, ETHERTYPE_ARP, ETHERTYPE_IPV4, ETH_HDR, IP_HDR, PROTO_ICMP, PROTO_TCP, PROTO_UDP, TCP_ACK,
    TCP_FIN, TCP_PSH, TCP_RST, TCP_SYN,
};
use spin::Mutex;
use x86_64::instructions::port::Port;

#[derive(Clone, Copy, Default)]
pub struct PortIo;

impl PcnetIo for PortIo {
    unsafe fn in8(&self, port: u16) -> u8 {
        Port::<u8>::new(port).read()
    }
    unsafe fn in16(&self, port: u16) -> u16 {
        Port::<u16>::new(port).read()
    }
    unsafe fn in32(&self, port: u16) -> u32 {
        Port::<u32>::new(port).read()
    }
    unsafe fn out32(&self, port: u16, val: u32) {
        Port::<u32>::new(port).write(val);
    }
}

impl VirtioIo for PortIo {
    unsafe fn in8(&self, port: u16) -> u8 {
        Port::<u8>::new(port).read()
    }
    unsafe fn in16(&self, port: u16) -> u16 {
        Port::<u16>::new(port).read()
    }
    unsafe fn in32(&self, port: u16) -> u32 {
        Port::<u32>::new(port).read()
    }
    unsafe fn out8(&self, port: u16, val: u8) {
        Port::<u8>::new(port).write(val);
    }
    unsafe fn out16(&self, port: u16, val: u16) {
        Port::<u16>::new(port).write(val);
    }
    unsafe fn out32(&self, port: u16, val: u32) {
        Port::<u32>::new(port).write(val);
    }
}

enum ActiveNic {
    E1000 {
        nic: E1000Nic,
        dev_name: &'static str,
    },
    E1000e {
        nic: E1000eNic,
        dev_name: &'static str,
    },
    Rtl8169 {
        dev_id: u16,
    },
    Pcnet {
        nic: PcnetNic<PortIo>,
    },
    Virtio {
        nic: VirtioNetNic<PortIo>,
    },
}

impl ActiveNic {
    fn ifname(&self) -> &'static str {
        match self {
            Self::E1000 { .. } | Self::E1000e { .. } => "em0",
            Self::Rtl8169 { .. } => "re0",
            Self::Pcnet { .. } => "pcn0",
            Self::Virtio { .. } => "vtnet0",
        }
    }

    fn driver_name(&self) -> &'static str {
        match self {
            Self::E1000 { dev_name, .. } | Self::E1000e { dev_name, .. } => dev_name,
            Self::Rtl8169 { dev_id } => crate::rtlnic::device_info()
                .map(|(i, _)| i.family)
                .unwrap_or_else(|| legacy_drv_rtl8169::family_for_device(*dev_id)),
            Self::Pcnet { .. } => "AMD PCnet-FAST III (Am79C973)",
            Self::Virtio { .. } => "VirtIO PCI Network Adapter",
        }
    }

    fn wake_link(&self) -> bool {
        match self {
            Self::E1000 { nic, .. } => nic.wake_link(),
            Self::E1000e { nic, .. } => nic.wake_link(),
            Self::Rtl8169 { .. } => crate::rtlnic::wake_if_down(),
            Self::Pcnet { nic } => nic.link_status().0,
            Self::Virtio { nic } => nic.link_up(),
        }
    }

    fn link_info(&self) -> ([u8; 6], bool, u16, bool, u64, u64) {
        match self {
            Self::E1000 { nic, .. } => {
                let i = nic.probe_info();
                (i.mac, i.link_up, if i.link_up { i.speed_mbps } else { 0 }, i.full_duplex, nic.tx_frames, nic.rx_frames)
            }
            Self::E1000e { nic, .. } => {
                let i = nic.probe_info();
                (i.mac, i.link_up, if i.link_up { i.speed_mbps } else { 0 }, i.full_duplex, nic.tx_frames, nic.rx_frames)
            }
            Self::Rtl8169 { .. } => {
                if let Some((i, _)) = crate::rtlnic::device_info() {
                    let (t, r, _) = crate::rtlnic::stats().unwrap_or((0, 0, 0));
                    (i.mac, i.link_up, if i.link_up { i.speed_mbps } else { 0 }, i.full_duplex, t, r)
                } else {
                    (crate::rtlnic::mac(), false, 0, false, 0, 0)
                }
            }
            Self::Pcnet { nic } => {
                let (up, full, spd) = nic.link_status();
                (nic.mac, up, if up { spd } else { 0 }, full, nic.tx_frames, nic.rx_frames)
            }
            Self::Virtio { nic } => {
                let up = nic.link_up();
                (nic.mac, up, if up { 1000 } else { 0 }, true, nic.tx_frames, nic.rx_frames)
            }
        }
    }

    fn send(&mut self, frame: &[u8]) -> Result<(), String> {
        match self {
            Self::E1000 { nic, .. } => nic.send(frame).map_err(String::from),
            Self::E1000e { nic, .. } => nic.send(frame).map_err(String::from),
            Self::Rtl8169 { .. } => crate::rtlnic::send(frame),
            Self::Pcnet { nic } => nic.send(frame).map_err(String::from),
            Self::Virtio { nic } => nic.send(frame).map_err(String::from),
        }
    }

    fn recv(&mut self, out: &mut [u8]) -> Option<usize> {
        match self {
            Self::E1000 { nic, .. } => nic.recv(out),
            Self::E1000e { nic, .. } => nic.recv(out),
            Self::Rtl8169 { .. } => crate::rtlnic::recv(out),
            Self::Pcnet { nic } => nic.recv(out),
            Self::Virtio { nic } => nic.recv(out),
        }
    }
}

#[derive(Debug, Clone)]
pub struct NetStatusSnapshot {
    pub ifname: &'static str,
    pub driver_name: &'static str,
    pub mac: [u8; 6],
    pub link_up: bool,
    pub speed_mbps: u16,
    pub full_duplex: bool,
    pub ip: [u8; 4],
    pub mask: [u8; 4],
    pub gateway: [u8; 4],
    pub dns: [u8; 4],
    pub dhcp_server: [u8; 4],
    pub dhcp_leased: bool,
    pub static_mode: bool,
    pub tx_frames: u64,
    pub rx_frames: u64,
}

struct NetState {
    nic: Option<ActiveNic>,
    active_pci: Option<(u8, u8, u8)>,
    ip: [u8; 4],
    mask: [u8; 4],
    gateway: [u8; 4],
    dns: [u8; 4],
    dhcp_server: [u8; 4],
    dhcp_leased: bool,
    static_mode: bool,
    arp_cache: Vec<([u8; 4], [u8; 6])>,
}

impl NetState {
    const fn new() -> Self {
        Self {
            nic: None,
            active_pci: None,
            ip: [0; 4],
            mask: [0; 4],
            gateway: [0; 4],
            dns: [0; 4],
            dhcp_server: [0; 4],
            dhcp_leased: false,
            static_mode: false,
            arp_cache: Vec::new(),
        }
    }

    fn snapshot(&self) -> Option<NetStatusSnapshot> {
        let nic = self.nic.as_ref()?;
        let (mac, link_up, speed_mbps, full_duplex, tx_frames, rx_frames) = nic.link_info();
        Some(NetStatusSnapshot {
            ifname: nic.ifname(),
            driver_name: nic.driver_name(),
            mac,
            link_up,
            speed_mbps,
            full_duplex,
            ip: self.ip,
            mask: self.mask,
            gateway: self.gateway,
            dns: self.dns,
            dhcp_server: self.dhcp_server,
            dhcp_leased: self.dhcp_leased,
            static_mode: self.static_mode,
            tx_frames,
            rx_frames,
        })
    }

    fn upsert_arp(&mut self, ip: [u8; 4], mac: [u8; 6]) {
        if ip == [0; 4] || mac == [0; 6] || mac == BROADCAST_MAC {
            return;
        }
        if let Some(entry) = self.arp_cache.iter_mut().find(|(eip, _)| *eip == ip) {
            entry.1 = mac;
        } else {
            if self.arp_cache.len() >= 32 {
                self.arp_cache.remove(0);
            }
            self.arp_cache.push((ip, mac));
        }
    }

    fn lookup_arp(&self, ip: [u8; 4]) -> Option<[u8; 6]> {
        self.arp_cache.iter().find(|(eip, _)| *eip == ip).map(|(_, m)| *m)
    }
}

static NET: Mutex<NetState> = Mutex::new(NetState::new());
static IP_IDENT: AtomicU16 = AtomicU16::new(1);

pub fn parse_ipv4_str(s: &str) -> Option<[u8; 4]> {
    let mut parts = [0u8; 4];
    let mut count = 0usize;
    for seg in s.trim().split('.') {
        if count >= 4 {
            return None;
        }
        parts[count] = seg.parse::<u8>().ok()?;
        count += 1;
    }
    if count == 4 { Some(parts) } else { None }
}

pub fn format_ipv4(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

pub fn format_mac(m: [u8; 6]) -> String {
    format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", m[0], m[1], m[2], m[3], m[4], m[5])
}

fn dma32_e1000_page() -> Option<E1000Buf> {
    let (phys, virt) = crate::mem::alloc_dma_page_32()?;
    Some(E1000Buf { virt, phys })
}

fn dma32_e1000e_page() -> Option<E1000eBuf> {
    let (phys, virt) = crate::mem::alloc_dma_page_32()?;
    Some(E1000eBuf { virt, phys })
}

fn try_start_e1000(d: &crate::hal::PciFunction) -> Result<ActiveNic, String> {
    let bar = if d.bar0_phys != 0 {
        d.bar0_phys
    } else {
        unsafe { crate::hal::pci_find_mmio_bar(d.bus, d.dev, d.func) }
    };
    if bar == 0 {
        return Err(String::from("e1000 controller has no MMIO BAR"));
    }
    unsafe {
        crate::hal::pci_ensure_d0(d.bus, d.dev, d.func);
        crate::hal::pci_enable_mmio_busmaster(d.bus, d.dev, d.func);
    }
    let mmio = unsafe { crate::mem::map_mmio_pages(bar, 32) }
        .ok_or_else(|| String::from("cannot map e1000 BAR0 MMIO"))?;
    let tx_desc = dma32_e1000_page().ok_or("out of 32-bit DMA memory")?;
    let rx_desc = dma32_e1000_page().ok_or("out of 32-bit DMA memory")?;
    let mut tx_bufs = [E1000Buf { virt: core::ptr::null_mut(), phys: 0 }; E1000_RING];
    let mut rx_bufs = tx_bufs;
    for i in 0..E1000_RING {
        tx_bufs[i] = dma32_e1000_page().ok_or("out of 32-bit DMA memory")?;
        rx_bufs[i] = dma32_e1000_page().ok_or("out of 32-bit DMA memory")?;
    }
    let mem = E1000DmaMem {
        tx_desc: tx_desc.virt as *mut _,
        tx_desc_phys: tx_desc.phys,
        rx_desc: rx_desc.virt as *mut _,
        rx_desc_phys: rx_desc.phys,
        tx_bufs,
        rx_bufs,
    };
    let nic = unsafe { E1000Nic::start(mmio, mem) }.map_err(String::from)?;
    Ok(ActiveNic::E1000 {
        nic,
        dev_name: legacy_drv_e1000::device_name(d.device_id),
    })
}

fn try_start_e1000e(d: &crate::hal::PciFunction) -> Result<ActiveNic, String> {
    let bar = if d.bar0_phys != 0 {
        d.bar0_phys
    } else {
        unsafe { crate::hal::pci_find_mmio_bar(d.bus, d.dev, d.func) }
    };
    if bar == 0 {
        return Err(String::from("e1000e controller has no MMIO BAR"));
    }
    unsafe {
        crate::hal::pci_ensure_d0(d.bus, d.dev, d.func);
        crate::hal::pci_enable_mmio_busmaster(d.bus, d.dev, d.func);
    }
    let mmio = unsafe { crate::mem::map_mmio_pages(bar, 32) }
        .ok_or_else(|| String::from("cannot map e1000e BAR0 MMIO"))?;
    let tx_desc = dma32_e1000e_page().ok_or("out of 32-bit DMA memory")?;
    let rx_desc = dma32_e1000e_page().ok_or("out of 32-bit DMA memory")?;
    let mut tx_bufs = [E1000eBuf { virt: core::ptr::null_mut(), phys: 0 }; E1000E_RING];
    let mut rx_bufs = tx_bufs;
    for i in 0..E1000E_RING {
        tx_bufs[i] = dma32_e1000e_page().ok_or("out of 32-bit DMA memory")?;
        rx_bufs[i] = dma32_e1000e_page().ok_or("out of 32-bit DMA memory")?;
    }
    let mem = E1000eDmaMem {
        tx_desc: tx_desc.virt as *mut _,
        tx_desc_phys: tx_desc.phys,
        rx_desc: rx_desc.virt as *mut _,
        rx_desc_phys: rx_desc.phys,
        tx_bufs,
        rx_bufs,
    };
    let nic = unsafe { E1000eNic::start(mmio, mem) }.map_err(String::from)?;
    Ok(ActiveNic::E1000e {
        nic,
        dev_name: legacy_drv_e1000e::device_name(d.device_id).unwrap_or("Intel e1000e Gigabit Ethernet"),
    })
}

fn try_start_pcnet(d: &crate::hal::PciFunction) -> Result<ActiveNic, String> {
    let io_base = unsafe { crate::hal::pci_find_io_bar(d.bus, d.dev, d.func) };
    if io_base == 0 {
        return Err(String::from("AMD PCnet controller has no I/O BAR"));
    }
    unsafe {
        crate::hal::pci_ensure_d0(d.bus, d.dev, d.func);
        crate::hal::pci_enable_io_busmaster(d.bus, d.dev, d.func);
    }
    let (init_phys, init_virt) = crate::mem::alloc_dma_page_32().ok_or("out of 32-bit DMA memory")?;
    let (rx_desc_phys, rx_desc_virt) = crate::mem::alloc_dma_page_32().ok_or("out of 32-bit DMA memory")?;
    let (tx_desc_phys, tx_desc_virt) = crate::mem::alloc_dma_page_32().ok_or("out of 32-bit DMA memory")?;
    let mut rx_bufs = [PcnetBuf { virt: core::ptr::null_mut(), phys: 0 }; PCNET_RING_ENTRIES];
    let mut tx_bufs = rx_bufs;
    for i in 0..PCNET_RING_ENTRIES {
        let (rp, rv) = crate::mem::alloc_dma_page_32().ok_or("out of 32-bit DMA memory")?;
        let (tp, tv) = crate::mem::alloc_dma_page_32().ok_or("out of 32-bit DMA memory")?;
        rx_bufs[i] = PcnetBuf { virt: rv, phys: rp as u32 };
        tx_bufs[i] = PcnetBuf { virt: tv, phys: tp as u32 };
    }
    let mem = PcnetDmaMem {
        init_block: init_virt as *mut PcnetInitBlock,
        init_phys: init_phys as u32,
        rx_desc: rx_desc_virt as *mut PcnetRxDesc,
        rx_desc_phys: rx_desc_phys as u32,
        tx_desc: tx_desc_virt as *mut PcnetTxDesc,
        tx_desc_phys: tx_desc_phys as u32,
        rx_bufs,
        tx_bufs,
    };
    let nic = unsafe { PcnetNic::start(PortIo, io_base, mem) }.map_err(String::from)?;
    Ok(ActiveNic::Pcnet { nic })
}

fn try_start_virtio(d: &crate::hal::PciFunction) -> Result<ActiveNic, String> {
    let io_base = unsafe { crate::hal::pci_find_io_bar(d.bus, d.dev, d.func) };
    if io_base == 0 {
        return Err(String::from("VirtIO-Net controller has no legacy I/O BAR"));
    }
    unsafe {
        crate::hal::pci_ensure_d0(d.bus, d.dev, d.func);
        crate::hal::pci_enable_io_busmaster(d.bus, d.dev, d.func);
    }
    let (rx_sz, tx_sz) = unsafe {
        Port::<u16>::new(io_base + VIRTIO_REG_QUEUE_SEL).write(0);
        let r = Port::<u16>::new(io_base + VIRTIO_REG_QUEUE_SIZE).read().max(VIRTIO_RING_SLOTS as u16);
        Port::<u16>::new(io_base + VIRTIO_REG_QUEUE_SEL).write(1);
        let t = Port::<u16>::new(io_base + VIRTIO_REG_QUEUE_SIZE).read().max(VIRTIO_RING_SLOTS as u16);
        (r, t)
    };
    let rx_pages = (virtq_size_bytes(rx_sz) + 4095) / 4096;
    let tx_pages = (virtq_size_bytes(tx_sz) + 4095) / 4096;
    let (rx_phys, rx_virt) =
        crate::mem::alloc_contiguous_dma_pages_32(rx_pages).ok_or("out of contiguous 32-bit DMA memory")?;
    let (tx_phys, tx_virt) =
        crate::mem::alloc_contiguous_dma_pages_32(tx_pages).ok_or("out of contiguous 32-bit DMA memory")?;
    let mut rx_bufs = [VirtioBuf { virt: core::ptr::null_mut(), phys: 0 }; VIRTIO_RING_SLOTS];
    let mut tx_bufs = rx_bufs;
    for i in 0..VIRTIO_RING_SLOTS {
        let (rp, rv) = crate::mem::alloc_dma_page_32().ok_or("out of 32-bit DMA memory")?;
        let (tp, tv) = crate::mem::alloc_dma_page_32().ok_or("out of 32-bit DMA memory")?;
        rx_bufs[i] = VirtioBuf { virt: rv, phys: rp };
        tx_bufs[i] = VirtioBuf { virt: tv, phys: tp };
    }
    let rx_q = VirtioQueueMem {
        base_virt: rx_virt,
        base_phys: rx_phys,
        queue_size: rx_sz,
        used_off: virtq_used_offset(rx_sz),
        bufs: rx_bufs,
    };
    let tx_q = VirtioQueueMem {
        base_virt: tx_virt,
        base_phys: tx_phys,
        queue_size: tx_sz,
        used_off: virtq_used_offset(tx_sz),
        bufs: tx_bufs,
    };
    let nic = unsafe { VirtioNetNic::start(PortIo, io_base, rx_q, tx_q) }.map_err(String::from)?;
    Ok(ActiveNic::Virtio { nic })
}

fn init_active_nic_locked(st: &mut NetState) -> Result<(), String> {
    if let Some(ref existing) = st.nic {
        if existing.link_info().1 {
            return Ok(());
        }
        let _ = existing.wake_link();
        if existing.link_info().1 {
            return Ok(());
        }
        // Existing NIC still reports DOWN: if another PCI NIC is present with link UP, fail over to it.
        let cur_pci = st.active_pci;
        let devs = unsafe { crate::hal::scan_pci() };
        for d in &devs {
            let loc = (d.bus, d.dev, d.func);
            if Some(loc) == cur_pci {
                continue;
            }
            let candidate = if legacy_drv_e1000::drv_e1000_match(d.vendor_id, d.device_id) {
                try_start_e1000(d)
            } else if legacy_drv_e1000e::drv_e1000e_match(d.vendor_id, d.device_id) {
                try_start_e1000e(d)
            } else if legacy_drv_rtl8169::packet_engine_supports_extended(d.vendor_id, d.device_id)
                && !crate::rtlnic::is_active()
            {
                match crate::rtlnic::init() {
                    Ok(_) => Ok(ActiveNic::Rtl8169 { dev_id: d.device_id }),
                    Err(e) => Err(e),
                }
            } else if drv_pcnet_match(d.vendor_id, d.device_id) {
                try_start_pcnet(d)
            } else if drv_virtio_match(d.vendor_id, d.device_id)
                && matches!(classify_virtio_device(d.device_id), VirtioDeviceKind::Network)
            {
                try_start_virtio(d)
            } else {
                continue;
            };
            if let Ok(nic) = candidate {
                if nic.link_info().1 {
                    st.nic = Some(nic);
                    st.active_pci = Some(loc);
                    return Ok(());
                }
            }
        }
        return Ok(());
    }

    let devs = unsafe { crate::hal::scan_pci() };
    let mut fallback: Option<(ActiveNic, (u8, u8, u8))> = None;
    let mut last_err: Option<String> = None;

    for d in &devs {
        let loc = (d.bus, d.dev, d.func);
        let candidate = if legacy_drv_e1000::drv_e1000_match(d.vendor_id, d.device_id) {
            try_start_e1000(d)
        } else if legacy_drv_e1000e::drv_e1000e_match(d.vendor_id, d.device_id) {
            try_start_e1000e(d)
        } else if legacy_drv_rtl8169::packet_engine_supports_extended(d.vendor_id, d.device_id) {
            match crate::rtlnic::init() {
                Ok(_) => Ok(ActiveNic::Rtl8169 { dev_id: d.device_id }),
                Err(e) => Err(e),
            }
        } else if drv_pcnet_match(d.vendor_id, d.device_id) {
            try_start_pcnet(d)
        } else if drv_virtio_match(d.vendor_id, d.device_id)
            && matches!(classify_virtio_device(d.device_id), VirtioDeviceKind::Network)
        {
            try_start_virtio(d)
        } else {
            continue;
        };

        match candidate {
            Ok(nic) => {
                if nic.link_info().1 {
                    st.nic = Some(nic);
                    st.active_pci = Some(loc);
                    return Ok(());
                }
                if fallback.is_none() {
                    fallback = Some((nic, loc));
                }
            }
            Err(e) => {
                last_err = Some(e);
            }
        }
    }

    if st.nic.is_some() {
        return Ok(());
    }
    if let Some((fb, loc)) = fallback {
        st.nic = Some(fb);
        st.active_pci = Some(loc);
        return Ok(());
    }

    Err(last_err.unwrap_or_else(|| {
        String::from(
            "no supported Ethernet controller (e1000, e1000e, RTL8111/8168/8169/8125, PCnet, or VirtIO-Net) found",
        )
    }))
}

pub fn init_active_nic() -> Result<NetStatusSnapshot, String> {
    let mut st = NET.lock();
    init_active_nic_locked(&mut st)?;
    st.snapshot().ok_or_else(|| String::from("NIC snapshot unavailable"))
}

pub fn snapshot() -> Option<NetStatusSnapshot> {
    NET.try_lock().and_then(|st| st.snapshot())
}

pub fn is_active() -> bool {
    NET.try_lock().map(|st| st.nic.is_some()).unwrap_or(false)
}

pub fn arp_entries() -> Vec<([u8; 4], [u8; 6])> {
    NET.lock().arp_cache.clone()
}

pub fn set_static(ip: [u8; 4], mask: [u8; 4], gateway: [u8; 4], dns: [u8; 4]) -> Result<NetStatusSnapshot, String> {
    let mut st = NET.lock();
    init_active_nic_locked(&mut st)?;
    st.ip = ip;
    st.mask = if mask == [0; 4] { [255, 255, 255, 0] } else { mask };
    st.gateway = gateway;
    st.dns = if dns == [0; 4] { gateway } else { dns };
    st.dhcp_server = [0; 4];
    st.dhcp_leased = false;
    st.static_mode = true;
    st.snapshot().ok_or_else(|| String::from("NIC snapshot unavailable"))
}

/// Polls one frame from the active NIC, automatically handles ARP requests/replies, and returns the frame.
fn poll_frame_locked(st: &mut NetState, rx_buf: &mut [u8]) -> Option<usize> {
    let len = {
        let nic = st.nic.as_mut()?;
        nic.recv(rx_buf)?
    };
    if let Ok((eth, payload)) = parse_eth(&rx_buf[..len]) {
        if eth.ethertype == ETHERTYPE_ARP {
            if let Ok(arp) = parse_arp(payload) {
                st.upsert_arp(arp.sender_ip, arp.sender_mac);
                if arp.op == ARP_REQUEST && st.ip != [0; 4] && arp.target_ip == st.ip {
                    if let Some(nic) = st.nic.as_mut() {
                        let (my_mac, _, _, _, _, _) = nic.link_info();
                        let mut reply = [0u8; 64];
                        if write_eth(&mut reply, arp.sender_mac, my_mac, ETHERTYPE_ARP).is_ok()
                            && write_arp(
                                &mut reply[ETH_HDR..],
                                &Arp {
                                    op: ARP_REPLY,
                                    sender_mac: my_mac,
                                    sender_ip: st.ip,
                                    target_mac: arp.sender_mac,
                                    target_ip: arp.sender_ip,
                                },
                            )
                            .is_ok()
                        {
                            let _ = nic.send(&reply[..60]);
                        }
                    }
                }
            }
        }
    }
    Some(len)
}

/// Waits for Ethernet carrier using RDTSC deadline (never clobbering active AN or stalling on masked IRQ0).
fn wait_for_carrier_locked(st: &mut NetState, tsc_mhz: u32, max_ms: u64) -> ([u8; 6], bool) {
    let Some(n) = st.nic.as_ref() else {
        return ([0; 6], false);
    };
    let info0 = n.link_info();
    if info0.1 {
        return (info0.0, true);
    }
    let _ = n.wake_link();
    let info1 = n.link_info();
    if info1.1 {
        return (info1.0, true);
    }
    let cycles_per_ms = (tsc_mhz.max(100) as u64) * 1000;
    let now0 = unsafe { core::arch::x86_64::_rdtsc() };
    let deadline = now0.saturating_add(cycles_per_ms * max_ms);
    let mut woke_mid = false;
    let t0 = crate::arch::KERNEL_TICKS.load(Ordering::Relaxed);
    while unsafe { core::arch::x86_64::_rdtsc() } < deadline {
        let info = n.link_info();
        if info.1 {
            return (info.0, true);
        }
        let now = unsafe { core::arch::x86_64::_rdtsc() };
        if !woke_mid && now.saturating_sub(now0) >= cycles_per_ms * 2500 {
            let _ = n.wake_link();
            woke_mid = true;
        }
        if x86_64::instructions::interrupts::are_enabled()
            && crate::arch::KERNEL_TICKS.load(Ordering::Relaxed) != t0
        {
            x86_64::instructions::hlt();
        } else {
            for _ in 0..2000u32 {
                core::hint::spin_loop();
            }
        }
    }
    let info_end = n.link_info();
    (info_end.0, info_end.1)
}

pub fn run_dhcp(tsc_mhz: u32) -> Result<NetStatusSnapshot, String> {
    let mut st = NET.lock();
    init_active_nic_locked(&mut st)?;
    let cycles_per_ms = (tsc_mhz.max(100) as u64) * 1000;
    let (mac, link_up) = wait_for_carrier_locked(&mut st, tsc_mhz, 4500);
    if !link_up {
        let (ifname, drv_name) = st
            .nic
            .as_ref()
            .map(|n| (n.ifname(), n.driver_name()))
            .unwrap_or(("nic0", "unknown"));
        return Err(format!(
            "link is DOWN on {} ({}, MAC {}) — no Ethernet carrier",
            drv_name,
            ifname,
            format_mac(mac)
        ));
    }

    let base_xid = (unsafe { core::arch::x86_64::_rdtsc() } as u32)
        ^ u32::from_be_bytes([mac[2], mac[3], mac[4], mac[5]])
        ^ 0x4C4F_5331;

    let mut rx_buf = alloc::vec![0u8; 2048];
    let mut pkt = alloc::vec![0u8; 512];

    for attempt in 0..3u32 {
        let xid = base_xid.wrapping_add(attempt);

        // Drain stale queued frames before sending DISCOVER.
        for _ in 0..16 {
            if poll_frame_locked(&mut st, &mut rx_buf).is_none() {
                break;
            }
        }

        // 1. Send DHCP DISCOVER (0.0.0.0:68 -> 255.255.255.255:67, BOOTP padded >= 300B)
        let mut dhcp_scratch = [0u8; 360];
        let d_len = write_dhcp_client(&mut dhcp_scratch, DHCP_DISCOVER, xid, mac, None, None)
            .map_err(|e| format!("DHCP DISCOVER error: {:?}", e))?;
        let d_padded = d_len.max(300);
        if d_padded > d_len {
            dhcp_scratch[d_len..d_padded].fill(0);
        }
        let u_len = write_udp(
            &mut pkt[ETH_HDR + IP_HDR..],
            [0; 4],
            [255; 4],
            68,
            67,
            &dhcp_scratch[..d_padded],
        )
        .map_err(|e| format!("UDP build error: {:?}", e))?;
        let ident = IP_IDENT.fetch_add(1, Ordering::Relaxed);
        write_ipv4(
            &mut pkt[ETH_HDR..],
            &Ipv4Header {
                ttl: 64,
                protocol: PROTO_UDP,
                src: [0; 4],
                dst: [255; 4],
                total_len: (IP_HDR + u_len) as u16,
                ident,
            },
        )
        .map_err(|e| format!("IPv4 build error: {:?}", e))?;
        write_eth(&mut pkt, BROADCAST_MAC, mac, ETHERTYPE_IPV4).map_err(|e| format!("Eth build error: {:?}", e))?;
        let frame_len = (ETH_HDR + IP_HDR + u_len).max(60);

        if let Some(nic) = st.nic.as_mut() {
            nic.send(&pkt[..frame_len])?;
        }

        let mut offer = None;
        let mut offer_src_mac = [0u8; 6];
        let mut offer_ip_src = [0u8; 4];
        let deadline = unsafe { core::arch::x86_64::_rdtsc() }.saturating_add(cycles_per_ms * 1800);
        while unsafe { core::arch::x86_64::_rdtsc() } < deadline {
            if let Some(rlen) = poll_frame_locked(&mut st, &mut rx_buf) {
                if let Ok((eth, eth_pl)) = parse_eth(&rx_buf[..rlen]) {
                    if eth.ethertype == ETHERTYPE_IPV4 {
                        if let Ok((ip, ip_pl)) = parse_ipv4(eth_pl) {
                            if ip.protocol == PROTO_UDP {
                                if let Ok((sport, dport, udp_pl)) = parse_udp(ip.src, ip.dst, ip_pl) {
                                    if sport == 67 && dport == 68 {
                                        if let Ok(lease) = parse_dhcp_server(udp_pl) {
                                            if lease.xid == xid && lease.msg_type == DHCP_OFFER && lease.your_ip != [0; 4] {
                                                offer = Some(lease);
                                                offer_src_mac = eth.src;
                                                offer_ip_src = ip.src;
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            core::hint::spin_loop();
        }

        let Some(off) = offer else { continue };
        let offer_srv = if off.server != [0; 4] {
            Some(off.server)
        } else if off.siaddr != [0; 4] {
            Some(off.siaddr)
        } else if offer_ip_src != [0; 4] {
            Some(offer_ip_src)
        } else {
            None
        };
        let d_len = write_dhcp_client(&mut dhcp_scratch, DHCP_REQUEST, xid, mac, Some(off.your_ip), offer_srv)
            .map_err(|e| format!("DHCP REQUEST error: {:?}", e))?;
        let d_padded = d_len.max(300);
        if d_padded > d_len {
            dhcp_scratch[d_len..d_padded].fill(0);
        }
        let u_len = write_udp(
            &mut pkt[ETH_HDR + IP_HDR..],
            [0; 4],
            [255; 4],
            68,
            67,
            &dhcp_scratch[..d_padded],
        )
        .map_err(|e| format!("UDP build error: {:?}", e))?;
        let ident = IP_IDENT.fetch_add(1, Ordering::Relaxed);
        write_ipv4(
            &mut pkt[ETH_HDR..],
            &Ipv4Header {
                ttl: 64,
                protocol: PROTO_UDP,
                src: [0; 4],
                dst: [255; 4],
                total_len: (IP_HDR + u_len) as u16,
                ident,
            },
        )
        .map_err(|e| format!("IPv4 build error: {:?}", e))?;
        write_eth(&mut pkt, BROADCAST_MAC, mac, ETHERTYPE_IPV4).map_err(|e| format!("Eth build error: {:?}", e))?;
        let frame_len = (ETH_HDR + IP_HDR + u_len).max(60);

        if let Some(nic) = st.nic.as_mut() {
            nic.send(&pkt[..frame_len])?;
        }

        let deadline2 = unsafe { core::arch::x86_64::_rdtsc() }.saturating_add(cycles_per_ms * 1800);
        while unsafe { core::arch::x86_64::_rdtsc() } < deadline2 {
            if let Some(rlen) = poll_frame_locked(&mut st, &mut rx_buf) {
                if let Ok((eth, eth_pl)) = parse_eth(&rx_buf[..rlen]) {
                    if eth.ethertype == ETHERTYPE_IPV4 {
                        if let Ok((ip, ip_pl)) = parse_ipv4(eth_pl) {
                            if ip.protocol == PROTO_UDP {
                                if let Ok((sport, dport, udp_pl)) = parse_udp(ip.src, ip.dst, ip_pl) {
                                    if sport == 67 && dport == 68 {
                                        if let Ok(ack) = parse_dhcp_server(udp_pl) {
                                            if ack.xid == xid && ack.msg_type == DHCP_ACK && ack.your_ip != [0; 4] {
                                                let mask = if ack.mask != [0; 4] {
                                                    ack.mask
                                                } else if off.mask != [0; 4] {
                                                    off.mask
                                                } else {
                                                    [255, 255, 255, 0]
                                                };
                                                let server = if ack.server != [0; 4] {
                                                    ack.server
                                                } else if ack.siaddr != [0; 4] {
                                                    ack.siaddr
                                                } else if ip.src != [0; 4] {
                                                    ip.src
                                                } else {
                                                    offer_srv.unwrap_or([0; 4])
                                                };
                                                let gateway = if ack.router != [0; 4] {
                                                    ack.router
                                                } else if off.router != [0; 4] {
                                                    off.router
                                                } else {
                                                    server
                                                };
                                                let dns = if ack.dns != [0; 4] {
                                                    ack.dns
                                                } else if off.dns != [0; 4] {
                                                    off.dns
                                                } else if gateway != [0; 4] {
                                                    gateway
                                                } else {
                                                    [1, 1, 1, 1]
                                                };
                                                st.ip = ack.your_ip;
                                                st.mask = mask;
                                                st.gateway = gateway;
                                                st.dns = dns;
                                                st.dhcp_server = server;
                                                st.dhcp_leased = true;
                                                st.static_mode = false;
                                                if gateway != [0; 4] && gateway == server {
                                                    st.upsert_arp(gateway, offer_src_mac);
                                                }
                                                return st.snapshot().ok_or_else(|| String::from("NIC snapshot unavailable"));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            core::hint::spin_loop();
        }
    }

    let (ifname, drv_name, tx_f, rx_f) = st
        .nic
        .as_ref()
        .map(|n| {
            let (_, _, _, _, tx, rx) = n.link_info();
            (n.ifname(), n.driver_name(), tx, rx)
        })
        .unwrap_or(("nic0", "unknown", 0, 0));
    Err(format!(
        "DHCP timeout on {} ({}, MAC {}, tx={}, rx={}): no DHCPOFFER/DHCPACK received",
        drv_name,
        ifname,
        format_mac(mac),
        tx_f,
        rx_f
    ))
}

pub fn ensure_online(tsc_mhz: u32) -> Result<NetStatusSnapshot, String> {
    let need_dhcp = {
        let mut st = NET.lock();
        init_active_nic_locked(&mut st)?;
        let (_, mut link_up, _, _, _, _) = st.nic.as_ref().map(|n| n.link_info()).ok_or("no active NIC")?;
        if !link_up {
            link_up = wait_for_carrier_locked(&mut st, tsc_mhz, 2200).1;
        }
        link_up && st.ip == [0; 4] && !st.static_mode
    };
    if need_dhcp {
        let _ = run_dhcp(tsc_mhz);
    }
    snapshot().ok_or_else(|| String::from("no active NIC"))
}

/// Initializes the detected Ethernet hardware at boot and obtains a DHCP lease if carrier is UP.
pub fn auto_boot_network(tsc_mhz: u32) -> Option<NetStatusSnapshot> {
    ensure_online(tsc_mhz).ok()
}

fn resolve_arp_locked(st: &mut NetState, src_ip: [u8; 4], target: [u8; 4], tsc_mhz: u32) -> Option<([u8; 6], u64)> {
    if let Some(mac) = st.lookup_arp(target) {
        return Some((mac, 0));
    }
    let mac = st.nic.as_ref()?.link_info().0;
    let cycles_per_ms = (tsc_mhz.max(100) as u64) * 1000;
    let mut pkt = [0u8; 64];
    let mut rx_buf = alloc::vec![0u8; 2048];
    if write_eth(&mut pkt, BROADCAST_MAC, mac, ETHERTYPE_ARP).is_err() {
        return None;
    }
    if write_arp(
        &mut pkt[ETH_HDR..],
        &Arp {
            op: ARP_REQUEST,
            sender_mac: mac,
            sender_ip: src_ip,
            target_mac: [0; 6],
            target_ip: target,
        },
    )
    .is_err()
    {
        return None;
    }

    for _attempt in 0..2 {
        let t0 = unsafe { core::arch::x86_64::_rdtsc() };
        if let Some(nic) = st.nic.as_mut() {
            if nic.send(&pkt[..(ETH_HDR + ARP_LEN).max(60)]).is_err() {
                return None;
            }
        }
        let deadline = t0.saturating_add(cycles_per_ms * 400);
        while unsafe { core::arch::x86_64::_rdtsc() } < deadline {
            if let Some(rlen) = poll_frame_locked(st, &mut rx_buf) {
                if let Ok((_, payload)) = parse_eth(&rx_buf[..rlen]) {
                    if let Ok(arp) = parse_arp(payload) {
                        if arp.sender_ip == target {
                            let rtt_us = unsafe { core::arch::x86_64::_rdtsc() }.saturating_sub(t0)
                                / (tsc_mhz.max(1) as u64);
                            return Some((arp.sender_mac, rtt_us));
                        }
                    }
                }
            }
            core::hint::spin_loop();
        }
    }
    None
}

fn next_hop_for(ip: [u8; 4], mask: [u8; 4], gateway: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    if mask != [0; 4] {
        let same_subnet = (0..4).all(|i| (ip[i] & mask[i]) == (dst[i] & mask[i]));
        if same_subnet || gateway == [0; 4] {
            dst
        } else {
            gateway
        }
    } else if gateway != [0; 4] {
        gateway
    } else {
        dst
    }
}

pub fn resolve_arp(target: [u8; 4], tsc_mhz: u32) -> Option<([u8; 6], u64)> {
    let mut st = NET.lock();
    if init_active_nic_locked(&mut st).is_err() {
        return None;
    }
    let src_ip = st.ip;
    resolve_arp_locked(&mut st, src_ip, target, tsc_mhz)
}

pub fn resolve_dns_a(host: &str, tsc_mhz: u32) -> Result<[u8; 4], String> {
    if let Some(ip) = parse_ipv4_str(host) {
        return Ok(ip);
    }
    let _ = ensure_online(tsc_mhz)?;
    let mut st = NET.lock();
    let dns_ip = st.dns;
    let src_ip = st.ip;
    if src_ip == [0; 4] || dns_ip == [0; 4] {
        return Err(String::from("no IPv4/DNS configuration (run 'ifconfig dhcp')"));
    }
    let hop = next_hop_for(src_ip, st.mask, st.gateway, dns_ip);
    let (hop_mac, _) = resolve_arp_locked(&mut st, src_ip, hop, tsc_mhz)
        .ok_or_else(|| format!("ARP timeout resolving next-hop {}", format_ipv4(hop)))?;
    let my_mac = st.nic.as_ref().ok_or("no NIC")?.link_info().0;

    let dns_id = IP_IDENT.fetch_add(1, Ordering::Relaxed) ^ 0x4C53;
    let mut q = [0u8; 256];
    let q_len = write_dns_query(&mut q, dns_id, host).map_err(|e| format!("DNS query error: {:?}", e))?;
    let mut pkt = [0u8; 512];
    let sport = 53530u16.wrapping_add(dns_id & 0x03FF);
    let u_len = write_udp(&mut pkt[ETH_HDR + IP_HDR..], src_ip, dns_ip, sport, 53, &q[..q_len])
        .map_err(|e| format!("UDP build error: {:?}", e))?;
    let ident = IP_IDENT.fetch_add(1, Ordering::Relaxed);
    write_ipv4(
        &mut pkt[ETH_HDR..],
        &Ipv4Header {
            ttl: 64,
            protocol: PROTO_UDP,
            src: src_ip,
            dst: dns_ip,
            total_len: (IP_HDR + u_len) as u16,
            ident,
        },
    )
    .map_err(|e| format!("IPv4 build error: {:?}", e))?;
    write_eth(&mut pkt, hop_mac, my_mac, ETHERTYPE_IPV4).map_err(|e| format!("Eth build error: {:?}", e))?;
    if let Some(nic) = st.nic.as_mut() {
        nic.send(&pkt[..(ETH_HDR + IP_HDR + u_len).max(60)])?;
    }

    let cycles_per_ms = (tsc_mhz.max(100) as u64) * 1000;
    let deadline = unsafe { core::arch::x86_64::_rdtsc() }.saturating_add(cycles_per_ms * 1500);
    let mut rx_buf = alloc::vec![0u8; 2048];
    while unsafe { core::arch::x86_64::_rdtsc() } < deadline {
        if let Some(rlen) = poll_frame_locked(&mut st, &mut rx_buf) {
            if let Ok((_, eth_pl)) = parse_eth(&rx_buf[..rlen]) {
                if let Ok((ip, ip_pl)) = parse_ipv4(eth_pl) {
                    if ip.protocol == PROTO_UDP && ip.src == dns_ip && ip.dst == src_ip {
                        if let Ok((sp, dp, udp_pl)) = parse_udp(ip.src, ip.dst, ip_pl) {
                            if sp == 53 && dp == sport {
                                if let Ok(addr) = parse_dns_a(udp_pl, dns_id) {
                                    return Ok(addr);
                                }
                            }
                        }
                    }
                }
            }
        }
        core::hint::spin_loop();
    }
    Err(format!("DNS lookup timeout for '{}'", host))
}

/// Queries an NTP/SNTP (RFC 4330, UDP port 123) server and returns `(unix_utc_secs, server_ip)`.
pub fn sntp_sync_utc(host: &str, tsc_mhz: u32) -> Result<(u64, [u8; 4]), String> {
    let _ = ensure_online(tsc_mhz)?;
    let srv_ip = resolve_dns_a(host, tsc_mhz)?;

    let mut st = NET.lock();
    let src_ip = st.ip;
    if src_ip == [0; 4] {
        return Err(String::from("no IPv4 address assigned (run DHCP first)"));
    }
    let hop = next_hop_for(src_ip, st.mask, st.gateway, srv_ip);
    let (hop_mac, _) = resolve_arp_locked(&mut st, src_ip, hop, tsc_mhz)
        .ok_or_else(|| format!("ARP resolution failed for next-hop {}", format_ipv4(hop)))?;
    let my_mac = st.nic.as_ref().ok_or("no NIC")?.link_info().0;

    // 48-byte NTP v4 client request: LI=0, VN=4, Mode=3 -> 0x23
    let mut ntp_req = [0u8; 48];
    ntp_req[0] = 0x23;

    let mut pkt = [0u8; 256];
    let sport = 49200u16.wrapping_add(IP_IDENT.fetch_add(1, Ordering::Relaxed) & 0x0FFF);
    let u_len = write_udp(&mut pkt[ETH_HDR + IP_HDR..], src_ip, srv_ip, sport, 123, &ntp_req)
        .map_err(|e| format!("UDP build error: {:?}", e))?;
    let ident = IP_IDENT.fetch_add(1, Ordering::Relaxed);
    write_ipv4(
        &mut pkt[ETH_HDR..],
        &Ipv4Header {
            ttl: 64,
            protocol: PROTO_UDP,
            src: src_ip,
            dst: srv_ip,
            total_len: (IP_HDR + u_len) as u16,
            ident,
        },
    )
    .map_err(|e| format!("IPv4 build error: {:?}", e))?;
    write_eth(&mut pkt, hop_mac, my_mac, ETHERTYPE_IPV4)
        .map_err(|e| format!("Eth build error: {:?}", e))?;

    if let Some(nic) = st.nic.as_mut() {
        nic.send(&pkt[..(ETH_HDR + IP_HDR + u_len).max(60)])?;
    }

    let cycles_per_ms = (tsc_mhz.max(100) as u64) * 1000;
    let deadline = unsafe { core::arch::x86_64::_rdtsc() }.saturating_add(cycles_per_ms * 2000);
    let mut rx_buf = alloc::vec![0u8; 2048];
    while unsafe { core::arch::x86_64::_rdtsc() } < deadline {
        if let Some(rlen) = poll_frame_locked(&mut st, &mut rx_buf) {
            if let Ok((_, eth_pl)) = parse_eth(&rx_buf[..rlen]) {
                if let Ok((ip, ip_pl)) = parse_ipv4(eth_pl) {
                    if ip.protocol == PROTO_UDP && ip.src == srv_ip && ip.dst == src_ip {
                        if let Ok((sp, dp, udp_pl)) = parse_udp(ip.src, ip.dst, ip_pl) {
                            if sp == 123 && dp == sport && udp_pl.len() >= 48 {
                                let stratum = udp_pl[1];
                                let mode = udp_pl[0] & 0x07;
                                if stratum == 0 || (mode != 4 && mode != 5) {
                                    return Err(String::from("SNTP server returned Kiss-o'-Death or invalid mode"));
                                }
                                let ntp_secs = u32::from_be_bytes([
                                    udp_pl[40], udp_pl[41], udp_pl[42], udp_pl[43],
                                ]) as u64;
                                const NTP_EPOCH_OFFSET: u64 = 2_208_988_800;
                                if ntp_secs < NTP_EPOCH_OFFSET {
                                    return Err(String::from("SNTP returned pre-1970 timestamp"));
                                }
                                return Ok((ntp_secs - NTP_EPOCH_OFFSET, srv_ip));
                            }
                        }
                    }
                }
            }
        }
        core::hint::spin_loop();
    }
    Err(format!("SNTP timeout querying {}:123", format_ipv4(srv_ip)))
}

#[derive(Debug, Clone)]
pub struct PingSample {
    pub seq: u16,
    pub ok: bool,
    pub ttl: u8,
    pub rtt_us: u64,
    pub err: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PingReport {
    pub ifname: &'static str,
    pub target_label: String,
    pub dst_ip: [u8; 4],
    pub gateway_mac: Option<[u8; 6]>,
    pub samples: Vec<PingSample>,
    pub tx: u16,
    pub rx: u16,
    pub fatal_err: Option<String>,
}

pub fn ping_host(target: &str, count: u16, tsc_mhz: u32) -> PingReport {
    let count = count.clamp(1, 16);
    let snap = match ensure_online(tsc_mhz) {
        Ok(s) => s,
        Err(e) => {
            return PingReport {
                ifname: "none",
                target_label: String::from(target),
                dst_ip: [0; 4],
                gateway_mac: None,
                samples: Vec::new(),
                tx: 0,
                rx: 0,
                fatal_err: Some(e),
            };
        }
    };

    if !snap.link_up {
        return PingReport {
            ifname: snap.ifname,
            target_label: String::from(target),
            dst_ip: [0; 4],
            gateway_mac: None,
            samples: Vec::new(),
            tx: 0,
            rx: 0,
            fatal_err: Some(String::from("Ethernet carrier is DOWN")),
        };
    }

    let resolved_ip = if target.is_empty() || target.eq_ignore_ascii_case("gateway") {
        if snap.gateway != [0; 4] {
            Ok(snap.gateway)
        } else {
            Err(String::from("no gateway configured yet (run 'ifconfig dhcp')"))
        }
    } else {
        resolve_dns_a(target, tsc_mhz)
    };

    let dst_ip = match resolved_ip {
        Ok(ip) => ip,
        Err(e) => {
            return PingReport {
                ifname: snap.ifname,
                target_label: String::from(target),
                dst_ip: [0; 4],
                gateway_mac: None,
                samples: Vec::new(),
                tx: 0,
                rx: 0,
                fatal_err: Some(e),
            };
        }
    };

    let mut st = NET.lock();
    let src_ip = st.ip;
    if src_ip == [0; 4] {
        return PingReport {
            ifname: snap.ifname,
            target_label: String::from(target),
            dst_ip,
            gateway_mac: None,
            samples: Vec::new(),
            tx: 0,
            rx: 0,
            fatal_err: Some(String::from("DHCP lease unavailable and no static IP set (try 'ifconfig <ip> netmask <mask> gw <gw>')")),
        };
    }

    let hop = next_hop_for(src_ip, st.mask, st.gateway, dst_ip);
    let Some((hop_mac, _)) = resolve_arp_locked(&mut st, src_ip, hop, tsc_mhz) else {
        return PingReport {
            ifname: snap.ifname,
            target_label: String::from(target),
            dst_ip,
            gateway_mac: None,
            samples: Vec::new(),
            tx: 0,
            rx: 0,
            fatal_err: Some(format!("ARP resolution failed for next-hop {}", format_ipv4(hop))),
        };
    };

    let my_mac = snap.mac;
    let cycles_per_ms = (tsc_mhz.max(100) as u64) * 1000;
    let icmp_id = IP_IDENT.fetch_add(1, Ordering::Relaxed) ^ 0x4C4F;
    let payload = b"LegacyOS-ICMP-Echo-Data-Payload!";
    let mut pkt = [0u8; 160];
    let mut rx_buf = alloc::vec![0u8; 2048];
    let mut samples = Vec::new();
    let mut rx_ok = 0u16;

    for seq in 1..=count {
        let icmp_len = match write_icmp_echo(&mut pkt[ETH_HDR + IP_HDR..], false, icmp_id, seq, payload) {
            Ok(n) => n,
            Err(e) => {
                samples.push(PingSample { seq, ok: false, ttl: 0, rtt_us: 0, err: Some(format!("{:?}", e)) });
                continue;
            }
        };
        let ip_ident = IP_IDENT.fetch_add(1, Ordering::Relaxed);
        if let Err(e) = write_ipv4(
            &mut pkt[ETH_HDR..],
            &Ipv4Header {
                ttl: 64,
                protocol: PROTO_ICMP,
                src: src_ip,
                dst: dst_ip,
                total_len: (IP_HDR + icmp_len) as u16,
                ident: ip_ident,
            },
        ) {
            samples.push(PingSample { seq, ok: false, ttl: 0, rtt_us: 0, err: Some(format!("{:?}", e)) });
            continue;
        }
        if let Err(e) = write_eth(&mut pkt, hop_mac, my_mac, ETHERTYPE_IPV4) {
            samples.push(PingSample { seq, ok: false, ttl: 0, rtt_us: 0, err: Some(format!("{:?}", e)) });
            continue;
        }

        let t0 = unsafe { core::arch::x86_64::_rdtsc() };
        if let Some(nic) = st.nic.as_mut() {
            if let Err(e) = nic.send(&pkt[..(ETH_HDR + IP_HDR + icmp_len).max(60)]) {
                samples.push(PingSample { seq, ok: false, ttl: 0, rtt_us: 0, err: Some(e) });
                continue;
            }
        }

        let deadline = t0.saturating_add(cycles_per_ms * 1000);
        let mut matched = None;
        while unsafe { core::arch::x86_64::_rdtsc() } < deadline {
            if let Some(rlen) = poll_frame_locked(&mut st, &mut rx_buf) {
                if let Ok((_, eth_pl)) = parse_eth(&rx_buf[..rlen]) {
                    if let Ok((ip, ip_pl)) = parse_ipv4(eth_pl) {
                        if ip.protocol == PROTO_ICMP && ip.src == dst_ip && ip.dst == src_ip {
                            if let Ok((is_reply, r_id, r_seq, _)) = parse_icmp_echo(ip_pl) {
                                if is_reply && r_id == icmp_id && r_seq == seq {
                                    let rtt_us = unsafe { core::arch::x86_64::_rdtsc() }
                                        .saturating_sub(t0)
                                        / (tsc_mhz.max(1) as u64);
                                    matched = Some((ip.ttl, rtt_us));
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            core::hint::spin_loop();
        }
        match matched {
            Some((ttl, rtt_us)) => {
                rx_ok += 1;
                samples.push(PingSample { seq, ok: true, ttl, rtt_us, err: None });
            }
            None => {
                samples.push(PingSample {
                    seq,
                    ok: false,
                    ttl: 0,
                    rtt_us: 0,
                    err: Some(String::from("Request timed out (1000ms)")),
                });
            }
        }
    }

    PingReport {
        ifname: snap.ifname,
        target_label: String::from(target),
        dst_ip,
        gateway_mac: Some(hop_mac),
        samples,
        tx: count,
        rx: rx_ok,
        fatal_err: None,
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status_code: u16,
    pub status_text: String,
    pub content_type: String,
    pub location: Option<String>,
    pub final_url: String,
    pub body: Vec<u8>,
}

fn send_tcp_segment_locked(
    st: &mut NetState,
    hop_mac: [u8; 6],
    my_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &[u8],
) -> Result<(), String> {
    let mut pkt = [0u8; 1518];
    let t_len = write_tcp(&mut pkt[ETH_HDR + IP_HDR..], src_ip, dst_ip, sport, dport, seq, ack, flags, 32768, payload)
        .map_err(|e| format!("TCP build error: {:?}", e))?;
    let ident = IP_IDENT.fetch_add(1, Ordering::Relaxed);
    write_ipv4(
        &mut pkt[ETH_HDR..],
        &Ipv4Header {
            ttl: 64,
            protocol: PROTO_TCP,
            src: src_ip,
            dst: dst_ip,
            total_len: (IP_HDR + t_len) as u16,
            ident,
        },
    )
    .map_err(|e| format!("IPv4 build error: {:?}", e))?;
    write_eth(&mut pkt, hop_mac, my_mac, ETHERTYPE_IPV4).map_err(|e| format!("Eth build error: {:?}", e))?;
    if let Some(nic) = st.nic.as_mut() {
        nic.send(&pkt[..(ETH_HDR + IP_HDR + t_len).max(60)])?;
    }
    Ok(())
}

fn parse_http_url(raw: &str) -> Result<(String, u16, String), String> {
    let s = raw.trim();
    if s.starts_with("https://") {
        return Err(String::from("TLS 1.2/1.3 (https://) is NOT IMPLEMENTED yet — use http:// or file:///"));
    }
    let rest = s
        .strip_prefix("http://")
        .ok_or_else(|| String::from("URL must start with http:// or file:///"))?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = if let Some((h, p)) = host_port.split_once(':') {
        let port_num = p.parse::<u16>().map_err(|_| String::from("invalid TCP port"))?;
        (String::from(h), port_num)
    } else {
        (String::from(host_port), 80)
    };
    if host.is_empty() {
        return Err(String::from("empty hostname in URL"));
    }
    Ok((host, port, String::from(path)))
}

fn decode_chunked_body(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        let line_end = raw[i..].windows(2).position(|w| w == b"\r\n")?;
        let size_line = core::str::from_utf8(&raw[i..i + line_end]).ok()?.split(';').next()?.trim();
        let chunk_sz = usize::from_str_radix(size_line, 16).ok()?;
        i += line_end + 2;
        if chunk_sz == 0 {
            return Some(out);
        }
        if i + chunk_sz > raw.len() {
            out.extend_from_slice(&raw[i..]);
            return Some(out);
        }
        out.extend_from_slice(&raw[i..i + chunk_sz]);
        i += chunk_sz;
        if raw.get(i..i + 2) == Some(b"\r\n") {
            i += 2;
        }
    }
    Some(out)
}

fn parse_http_response(raw: &[u8], final_url: String) -> Result<HttpResponse, String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| (p, 4usize))
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n").map(|p| (p, 2usize)));
    let (hdr_end, sep_len) = split.ok_or_else(|| String::from("incomplete HTTP response (no header terminator)"))?;
    let hdr_txt = core::str::from_utf8(&raw[..hdr_end]).map_err(|_| String::from("non-UTF8 HTTP headers"))?;
    let mut lines = hdr_txt.lines();
    let status_line = lines.next().unwrap_or("");
    let mut sp = status_line.splitn(3, ' ');
    let _proto = sp.next();
    let status_code = sp.next().and_then(|c| c.trim().parse::<u16>().ok()).unwrap_or(0);
    let status_text = String::from(sp.next().unwrap_or("").trim());
    let mut content_type = String::from("text/plain");
    let mut location = None;
    let mut chunked = false;
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            let kl = k.trim();
            let val = v.trim();
            if kl.eq_ignore_ascii_case("content-type") {
                content_type = String::from(val);
            } else if kl.eq_ignore_ascii_case("location") {
                location = Some(String::from(val));
            } else if kl.eq_ignore_ascii_case("transfer-encoding") && val.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }
    let body_raw = &raw[hdr_end + sep_len..];
    let body = if chunked {
        decode_chunked_body(body_raw).unwrap_or_else(|| body_raw.to_vec())
    } else {
        body_raw.to_vec()
    };
    Ok(HttpResponse {
        status_code,
        status_text,
        content_type,
        location,
        final_url,
        body,
    })
}

fn http_get_once(url: &str, tsc_mhz: u32) -> Result<HttpResponse, String> {
    let (host, port, path) = parse_http_url(url)?;
    let snap = ensure_online(tsc_mhz)?;
    if !snap.link_up {
        return Err(String::from("Ethernet carrier is DOWN"));
    }
    if snap.ip == [0; 4] {
        return Err(String::from("no IPv4 address (run 'ifconfig dhcp')"));
    }
    let dst_ip = resolve_dns_a(&host, tsc_mhz)?;

    let mut st = NET.lock();
    let src_ip = st.ip;
    let hop = next_hop_for(src_ip, st.mask, st.gateway, dst_ip);
    let (hop_mac, _) = resolve_arp_locked(&mut st, src_ip, hop, tsc_mhz)
        .ok_or_else(|| format!("ARP failed for {}", format_ipv4(hop)))?;
    let my_mac = snap.mac;

    let cycles_per_ms = (tsc_mhz.max(100) as u64) * 1000;
    let sport = 49300u16.wrapping_add(IP_IDENT.fetch_add(1, Ordering::Relaxed) & 0x0FFF);
    let isn = (unsafe { core::arch::x86_64::_rdtsc() } as u32) ^ 0x4C4F_1234;
    let mut seq = isn;
    let mut ack: u32 = 0;
    let mut established = false;
    let mut rx_buf = alloc::vec![0u8; 2048];

    // TCP 3-way handshake (SYN -> SYN|ACK -> ACK)
    for _attempt in 0..2 {
        send_tcp_segment_locked(&mut st, hop_mac, my_mac, src_ip, dst_ip, sport, port, isn, 0, TCP_SYN, &[])?;
        let deadline = unsafe { core::arch::x86_64::_rdtsc() }.saturating_add(cycles_per_ms * 1500);
        while unsafe { core::arch::x86_64::_rdtsc() } < deadline {
            if let Some(rlen) = poll_frame_locked(&mut st, &mut rx_buf) {
                if let Ok((_, eth_pl)) = parse_eth(&rx_buf[..rlen]) {
                    if let Ok((ip, ip_pl)) = parse_ipv4(eth_pl) {
                        if ip.protocol == PROTO_TCP && ip.src == dst_ip && ip.dst == src_ip {
                            if let Ok((th, _)) = parse_tcp(ip.src, ip.dst, ip_pl) {
                                if th.sport == port && th.dport == sport {
                                    if (th.flags & TCP_RST) != 0 {
                                        return Err(format!("TCP connection refused (RST) by {}:{}", host, port));
                                    }
                                    if (th.flags & (TCP_SYN | TCP_ACK)) == (TCP_SYN | TCP_ACK) && th.ack == isn.wrapping_add(1) {
                                        seq = isn.wrapping_add(1);
                                        ack = th.seq.wrapping_add(1);
                                        established = true;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            core::hint::spin_loop();
        }
        if established {
            break;
        }
    }
    if !established {
        return Err(format!("TCP handshake timeout connecting to {}:{}", host, port));
    }

    let req = format!(
        "GET {} HTTP/1.0\r\nHost: {}\r\nUser-Agent: LegacyOS-Browsy/0.2\r\nAccept: text/html,text/plain,*/*\r\nConnection: close\r\n\r\n",
        path, host
    );
    let req_bytes = req.as_bytes();
    send_tcp_segment_locked(
        &mut st,
        hop_mac,
        my_mac,
        src_ip,
        dst_ip,
        sport,
        port,
        seq,
        ack,
        TCP_ACK | TCP_PSH,
        req_bytes,
    )?;
    seq = seq.wrapping_add(req_bytes.len() as u32);

    let mut raw_stream = Vec::new();
    let max_bytes = 512 * 1024usize;
    let mut last_rx = unsafe { core::arch::x86_64::_rdtsc() };
    let total_deadline = last_rx.saturating_add(cycles_per_ms * 8000);
    while unsafe { core::arch::x86_64::_rdtsc() } < total_deadline {
        let now = unsafe { core::arch::x86_64::_rdtsc() };
        if !raw_stream.is_empty() && now.saturating_sub(last_rx) > cycles_per_ms * 2200 {
            break;
        }
        if let Some(rlen) = poll_frame_locked(&mut st, &mut rx_buf) {
            if let Ok((_, eth_pl)) = parse_eth(&rx_buf[..rlen]) {
                if let Ok((ip, ip_pl)) = parse_ipv4(eth_pl) {
                    if ip.protocol == PROTO_TCP && ip.src == dst_ip && ip.dst == src_ip {
                        if let Ok((th, pl)) = parse_tcp(ip.src, ip.dst, ip_pl) {
                            if th.sport == port && th.dport == sport {
                                if !pl.is_empty() {
                                    let diff = th.seq.wrapping_sub(ack) as i32;
                                    if diff == 0 {
                                        let take = pl.len().min(max_bytes.saturating_sub(raw_stream.len()));
                                        raw_stream.extend_from_slice(&pl[..take]);
                                        ack = ack.wrapping_add(pl.len() as u32);
                                        last_rx = unsafe { core::arch::x86_64::_rdtsc() };
                                    } else if diff < 0 {
                                        let skip = (-diff) as usize;
                                        if skip < pl.len() {
                                            let slice = &pl[skip..];
                                            let take = slice.len().min(max_bytes.saturating_sub(raw_stream.len()));
                                            raw_stream.extend_from_slice(&slice[..take]);
                                            ack = ack.wrapping_add(slice.len() as u32);
                                            last_rx = unsafe { core::arch::x86_64::_rdtsc() };
                                        }
                                    }
                                    let _ = send_tcp_segment_locked(&mut st, hop_mac, my_mac, src_ip, dst_ip, sport, port, seq, ack, TCP_ACK, &[]);
                                }
                                if (th.flags & TCP_FIN) != 0 {
                                    if th.seq.wrapping_add(pl.len() as u32) == ack {
                                        ack = ack.wrapping_add(1);
                                    }
                                    let _ = send_tcp_segment_locked(
                                        &mut st,
                                        hop_mac,
                                        my_mac,
                                        src_ip,
                                        dst_ip,
                                        sport,
                                        port,
                                        seq,
                                        ack,
                                        TCP_FIN | TCP_ACK,
                                        &[],
                                    );
                                    break;
                                }
                                if (th.flags & TCP_RST) != 0 {
                                    break;
                                }
                                if raw_stream.len() >= max_bytes {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        core::hint::spin_loop();
    }

    if raw_stream.is_empty() {
        return Err(format!("HTTP server {}:{} sent no response data", host, port));
    }
    parse_http_response(&raw_stream, String::from(url))
}

/// Real HTTP GET over kernel TCP/IPv4 (follows up to 3 `http://` redirects; rejects `https://` honestly).
pub fn http_get(url: &str, tsc_mhz: u32) -> Result<HttpResponse, String> {
    let mut cur = String::from(url.trim());
    for _ in 0..4 {
        let resp = http_get_once(&cur, tsc_mhz)?;
        if matches!(resp.status_code, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = resp.location.as_deref() {
                if loc.starts_with("https://") {
                    return Err(format!(
                        "Server redirected to '{}' — TLS 1.2/1.3 (https://) is NOT IMPLEMENTED yet",
                        loc
                    ));
                }
                if loc.starts_with("http://") {
                    cur = String::from(loc);
                    continue;
                } else if loc.starts_with('/') {
                    if let Ok((h, p, _)) = parse_http_url(&cur) {
                        cur = if p == 80 {
                            format!("http://{}{}", h, loc)
                        } else {
                            format!("http://{}:{}{}", h, p, loc)
                        };
                        continue;
                    }
                }
            }
        }
        return Ok(resp);
    }
    Err(String::from("too many HTTP redirects"))
}
