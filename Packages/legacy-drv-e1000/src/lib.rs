#![no_std]

//! LegacyOS Intel 82540EM (`e1000`) Gigabit Ethernet Driver (`drv_e1000.kl`).
//! Supports VirtualBox NAT/Bridged 82540EM (`8086:100E`) MMIO registers,
//! EEPROM MAC fallback, hardware TX ring frame transmission, and MIB stats counters.

pub const PCI_VENDOR_INTEL: u16 = 0x8086;
pub const PCI_DEV_82540EM: u16 = 0x100E;
pub const PCI_DEV_82545EM: u16 = 0x100F;

/// e1000 MMIO Register Offsets.
pub const REG_CTRL: usize = 0x0000;
pub const REG_STATUS: usize = 0x0008;
pub const REG_EERD: usize = 0x0014;
pub const REG_RCTL: usize = 0x0100;
pub const REG_TCTL: usize = 0x0400;
pub const REG_TIPG: usize = 0x0410;
pub const REG_RDBAL: usize = 0x2800;
pub const REG_RDBAH: usize = 0x2804;
pub const REG_RDLEN: usize = 0x2808;
pub const REG_RDH: usize = 0x2810;
pub const REG_RDT: usize = 0x2818;
pub const REG_TDBAL: usize = 0x3800;
pub const REG_TDBAH: usize = 0x3804;
pub const REG_TDLEN: usize = 0x3808;
pub const REG_TDH: usize = 0x3810;
pub const REG_TDT: usize = 0x3818;
pub const REG_GPRC: usize = 0x4074;
pub const REG_GPTC: usize = 0x4080;
pub const REG_TPR: usize = 0x40D0;
pub const REG_TPT: usize = 0x40D4;
pub const REG_RAL0: usize = 0x5400;
pub const REG_RAH0: usize = 0x5404;

pub const STATUS_FULL_DUPLEX: u32 = 1 << 0;
pub const STATUS_LINK_UP: u32 = 1 << 1;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct E1000RxDesc {
    pub buffer_addr: u64,
    pub length: u16,
    pub checksum: u16,
    pub status: u8,
    pub errors: u8,
    pub special: u16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct E1000TxDesc {
    pub buffer_addr: u64,
    pub length: u16,
    pub cso: u8,
    pub cmd: u8,
    pub status: u8,
    pub css: u8,
    pub special: u16,
}

#[derive(Debug, Clone, Copy)]
pub struct E1000Info {
    pub mac: [u8; 6],
    pub link_up: bool,
    pub full_duplex: bool,
    pub speed_mbps: u16,
    pub good_rx_packets: u32,
    pub good_tx_packets: u32,
    pub total_rx_packets: u32,
    pub total_tx_packets: u32,
}

/// Reads one 16-bit word from the e1000 EEPROM via `REG_EERD`.
///
/// # Safety
/// `mmio_base` must point to the mapped virtual address of PCI BAR0.
pub unsafe fn read_eeprom_u16(mmio_base: *mut u8, word_addr: u8) -> Option<u16> {
    let eerd = mmio_base.add(REG_EERD) as *mut u32;
    core::ptr::write_volatile(eerd, 1u32 | ((word_addr as u32) << 8));
    for _ in 0..10_000 {
        let val = core::ptr::read_volatile(eerd);
        if (val & (1 << 4)) != 0 {
            return Some((val >> 16) as u16);
        }
        core::hint::spin_loop();
    }
    None
}

/// Reads MAC address, link status, and hardware TX/RX MIB counters from e1000 MMIO BAR0.
///
/// # Safety
/// `mmio_base` must point to the mapped virtual address of PCI BAR0.
pub unsafe fn probe_e1000_mmio(mmio_base: *mut u8) -> E1000Info {
    let status = core::ptr::read_volatile(mmio_base.add(REG_STATUS) as *const u32);
    let ral = core::ptr::read_volatile(mmio_base.add(REG_RAL0) as *const u32);
    let rah = core::ptr::read_volatile(mmio_base.add(REG_RAH0) as *const u32);

    let mut mac = [
        (ral & 0xFF) as u8,
        ((ral >> 8) & 0xFF) as u8,
        ((ral >> 16) & 0xFF) as u8,
        ((ral >> 24) & 0xFF) as u8,
        (rah & 0xFF) as u8,
        ((rah >> 8) & 0xFF) as u8,
    ];

    if mac == [0; 6] {
        if let (Some(w0), Some(w1), Some(w2)) = (
            read_eeprom_u16(mmio_base, 0),
            read_eeprom_u16(mmio_base, 1),
            read_eeprom_u16(mmio_base, 2),
        ) {
            mac = [
                (w0 & 0xFF) as u8,
                (w0 >> 8) as u8,
                (w1 & 0xFF) as u8,
                (w1 >> 8) as u8,
                (w2 & 0xFF) as u8,
                (w2 >> 8) as u8,
            ];
        }
    }

    let link_up = (status & STATUS_LINK_UP) != 0;
    let full_duplex = (status & STATUS_FULL_DUPLEX) != 0;
    let speed_mbps = match (status >> 6) & 0x3 {
        0 => 10,
        1 => 100,
        _ => 1000,
    };

    E1000Info {
        mac,
        link_up,
        full_duplex,
        speed_mbps,
        good_rx_packets: core::ptr::read_volatile(mmio_base.add(REG_GPRC) as *const u32),
        good_tx_packets: core::ptr::read_volatile(mmio_base.add(REG_GPTC) as *const u32),
        total_rx_packets: core::ptr::read_volatile(mmio_base.add(REG_TPR) as *const u32),
        total_tx_packets: core::ptr::read_volatile(mmio_base.add(REG_TPT) as *const u32),
    }
}

/// Programs a 16-descriptor TX ring in a caller-provided 4 KiB DMA page (`page_virt`/`page_phys`)
/// and transmits one live Ethernet frame over hardware/VirtualBox e1000.
///
/// # Safety
/// `mmio_base` must map e1000 BAR0 and `page_virt`/`page_phys` must be a valid 4 KiB page.
pub unsafe fn transmit_e1000_frame(
    mmio_base: *mut u8,
    page_virt: *mut u8,
    page_phys: u64,
    frame: &[u8],
) -> Result<(), &'static str> {
    if frame.is_empty() || frame.len() > 1518 {
        return Err("frame length out of range");
    }
    core::ptr::write_bytes(page_virt, 0, 4096);

    // +0x000 TX ring (8 descriptors * 16B = 128B, 16-byte aligned)
    // +0x400 Packet data buffer
    let ring_phys = page_phys;
    let pkt_phys = page_phys + 0x400;
    core::ptr::copy_nonoverlapping(frame.as_ptr(), page_virt.add(0x400), frame.len());

    let tx_desc = page_virt as *mut E1000TxDesc;
    core::ptr::write_volatile(
        tx_desc,
        E1000TxDesc {
            buffer_addr: pkt_phys,
            length: frame.len() as u16,
            cso: 0,
            cmd: 0x0B, // EOP (1) | IFCS (2) | RS (8)
            status: 0,
            css: 0,
            special: 0,
        },
    );

    // Ensure SLU (Set Link Up) in CTRL
    let ctrl_ptr = mmio_base.add(REG_CTRL) as *mut u32;
    let ctrl = core::ptr::read_volatile(ctrl_ptr);
    core::ptr::write_volatile(ctrl_ptr, ctrl | (1 << 6));

    // Configure TX ring registers
    core::ptr::write_volatile(mmio_base.add(REG_TDBAL) as *mut u32, ring_phys as u32);
    core::ptr::write_volatile(mmio_base.add(REG_TDBAH) as *mut u32, (ring_phys >> 32) as u32);
    core::ptr::write_volatile(mmio_base.add(REG_TDLEN) as *mut u32, 128);
    core::ptr::write_volatile(mmio_base.add(REG_TDH) as *mut u32, 0);
    core::ptr::write_volatile(mmio_base.add(REG_TDT) as *mut u32, 0);

    // Enable TCTL: EN (1<<1) | PSP (1<<3) | CT=0x10<<4 | COLD=0x40<<12
    core::ptr::write_volatile(
        mmio_base.add(REG_TCTL) as *mut u32,
        (1 << 1) | (1 << 3) | (0x10 << 4) | (0x40 << 12),
    );
    core::ptr::write_volatile(
        mmio_base.add(REG_TIPG) as *mut u32,
        10 | (8 << 10) | (6 << 20),
    );

    // Ring doorbell
    core::ptr::write_volatile(mmio_base.add(REG_TDT) as *mut u32, 1);

    for _ in 0..200_000 {
        let sts = core::ptr::read_volatile(core::ptr::addr_of!((*tx_desc).status));
        if (sts & 0x01) != 0 {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err("e1000 TX descriptor DD timeout")
}

/// Configures temporary TX + RX rings in a 4 KiB DMA page, transmits an ARP/probe frame,
/// and waits briefly for a hardware RX reply frame from the gateway / VirtualBox NAT.
///
/// # Safety
/// `mmio_base` must map e1000 BAR0 and `page_virt`/`page_phys` must be a valid 4 KiB page.
pub unsafe fn probe_e1000_gateway_arp(
    mmio_base: *mut u8,
    page_virt: *mut u8,
    page_phys: u64,
    frame: &[u8],
) -> Result<(bool, [u8; 64], u16), &'static str> {
    if frame.is_empty() || frame.len() > 512 {
        return Err("probe frame length out of range");
    }
    core::ptr::write_bytes(page_virt, 0, 4096);

    // +0x000..+0x080: TX ring (8 descriptors * 16B)
    // +0x100..+0x180: RX ring (8 descriptors * 16B)
    // +0x400..+0x600: TX frame buffer
    // +0x800..+0xFFF: RX packet buffer (2048B)
    let tx_ring_phys = page_phys;
    let rx_ring_phys = page_phys + 0x100;
    let tx_pkt_phys = page_phys + 0x400;
    let rx_buf_phys = page_phys + 0x800;

    core::ptr::copy_nonoverlapping(frame.as_ptr(), page_virt.add(0x400), frame.len());

    let rx_desc_base = page_virt.add(0x100) as *mut E1000RxDesc;
    for i in 0..8usize {
        core::ptr::write_volatile(
            rx_desc_base.add(i),
            E1000RxDesc {
                buffer_addr: rx_buf_phys,
                length: 0,
                checksum: 0,
                status: 0,
                errors: 0,
                special: 0,
            },
        );
    }

    let tx_desc = page_virt as *mut E1000TxDesc;
    core::ptr::write_volatile(
        tx_desc,
        E1000TxDesc {
            buffer_addr: tx_pkt_phys,
            length: frame.len() as u16,
            cso: 0,
            cmd: 0x0B,
            status: 0,
            css: 0,
            special: 0,
        },
    );

    let ctrl_ptr = mmio_base.add(REG_CTRL) as *mut u32;
    let ctrl = core::ptr::read_volatile(ctrl_ptr);
    core::ptr::write_volatile(ctrl_ptr, ctrl | (1 << 6));

    // Setup RX ring + enable RX before transmitting so ARP reply is captured
    core::ptr::write_volatile(mmio_base.add(REG_RDBAL) as *mut u32, rx_ring_phys as u32);
    core::ptr::write_volatile(mmio_base.add(REG_RDBAH) as *mut u32, (rx_ring_phys >> 32) as u32);
    core::ptr::write_volatile(mmio_base.add(REG_RDLEN) as *mut u32, 128);
    core::ptr::write_volatile(mmio_base.add(REG_RDH) as *mut u32, 0);
    core::ptr::write_volatile(mmio_base.add(REG_RDT) as *mut u32, 7);
    core::ptr::write_volatile(
        mmio_base.add(REG_RCTL) as *mut u32,
        (1 << 1) | (1 << 3) | (1 << 4) | (1 << 15) | (1 << 26),
    );

    core::ptr::write_volatile(mmio_base.add(REG_TDBAL) as *mut u32, tx_ring_phys as u32);
    core::ptr::write_volatile(mmio_base.add(REG_TDBAH) as *mut u32, (tx_ring_phys >> 32) as u32);
    core::ptr::write_volatile(mmio_base.add(REG_TDLEN) as *mut u32, 128);
    core::ptr::write_volatile(mmio_base.add(REG_TDH) as *mut u32, 0);
    core::ptr::write_volatile(mmio_base.add(REG_TDT) as *mut u32, 0);
    core::ptr::write_volatile(
        mmio_base.add(REG_TCTL) as *mut u32,
        (1 << 1) | (1 << 3) | (0x10 << 4) | (0x40 << 12),
    );
    core::ptr::write_volatile(
        mmio_base.add(REG_TIPG) as *mut u32,
        10 | (8 << 10) | (6 << 20),
    );
    core::ptr::write_volatile(mmio_base.add(REG_TDT) as *mut u32, 1);

    let mut tx_done = false;
    for _ in 0..200_000 {
        if (core::ptr::read_volatile(core::ptr::addr_of!((*tx_desc).status)) & 0x01) != 0 {
            tx_done = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !tx_done {
        return Err("e1000 TX descriptor DD timeout");
    }

    let mut rx_preview = [0u8; 64];
    for _ in 0..1_200_000 {
        let rsts = core::ptr::read_volatile(core::ptr::addr_of!((*rx_desc_base).status));
        if (rsts & 0x01) != 0 {
            let rlen = core::ptr::read_volatile(core::ptr::addr_of!((*rx_desc_base).length));
            let copy_len = (rlen as usize).min(64);
            core::ptr::copy_nonoverlapping(page_virt.add(0x800), rx_preview.as_mut_ptr(), copy_len);
            return Ok((true, rx_preview, rlen));
        }
        core::hint::spin_loop();
    }

    Ok((false, rx_preview, 0))
}

/// Ensures Intel e1000 link auto-speed detection & Set-Link-Up (SLU) are enabled.
///
/// # Safety
/// `mmio_base` must point to mapped e1000 BAR0 MMIO.
pub unsafe fn enable_e1000_link(mmio_base: *mut u8) {
    let ctrl_ptr = mmio_base.add(REG_CTRL) as *mut u32;
    let ctrl = core::ptr::read_volatile(ctrl_ptr);
    let desired = (ctrl | (1 << 5) | (1 << 6)) & !(1 << 3); // ASDE | SLU, clear LRST
    if desired != ctrl {
        core::ptr::write_volatile(ctrl_ptr, desired);
    }
}

#[no_mangle]
pub extern "C" fn drv_e1000_match(vendor: u16, device: u16) -> bool {
    vendor == PCI_VENDOR_INTEL && (device == PCI_DEV_82540EM || device == PCI_DEV_82545EM)
}
