#![no_std]

//! LegacyOS AHCI SATA Storage Controller Driver (`drv_ahci.kl`).
//! Probes ABAR (PCI BAR5), detects active SATA/SATAPI ports, and performs DMA ATA/ATAPI IDENTIFY.

extern crate alloc;

use alloc::vec::Vec;

pub const AHCI_CLASS: u8 = 0x01;
pub const AHCI_SUBCLASS: u8 = 0x06;
pub const AHCI_PROGIF: u8 = 0x01;

pub const HBA_REG_CAP: usize = 0x00;
pub const HBA_REG_GHC: usize = 0x04;
pub const HBA_REG_PI: usize = 0x0C;
pub const HBA_REG_VS: usize = 0x10;

const PORT_BASE_OFFSET: usize = 0x100;
const PORT_STRIDE: usize = 0x80;
const PORT_REG_CLB: usize = 0x00;
const PORT_REG_CLBU: usize = 0x04;
const PORT_REG_FB: usize = 0x08;
const PORT_REG_FBU: usize = 0x0C;
const PORT_REG_IS: usize = 0x10;
const PORT_REG_CMD: usize = 0x18;
const PORT_REG_TFD: usize = 0x20;
const PORT_REG_SIG: usize = 0x24;
const PORT_REG_SSTS: usize = 0x28;
const PORT_REG_SERR: usize = 0x30;
const PORT_REG_CI: usize = 0x38;

const PORT_CMD_ST: u32 = 1 << 0;
const PORT_CMD_FRE: u32 = 1 << 4;
const PORT_CMD_FR: u32 = 1 << 14;
const PORT_CMD_CR: u32 = 1 << 15;

const SIG_SATA_DISK: u32 = 0x0000_0101;
const SIG_SATAPI_ODD: u32 = 0xEB14_0101;
const SIG_SEMB: u32 = 0xC33C_0101;
const SIG_PORT_MUL: u32 = 0x9669_0101;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct AhciCmdHeader {
    pub flags: u16,
    pub prdtl: u16,
    pub prdbc: u32,
    pub ctba: u32,
    pub ctbau: u32,
    pub reserved: [u32; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct AhciPrdtEntry {
    pub dba: u32,
    pub dbau: u32,
    pub reserved: u32,
    pub dbc: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct AhciFisRegH2D {
    pub fis_type: u8,
    pub pm_port_c: u8,
    pub command: u8,
    pub feature_lo: u8,
    pub lba0: u8,
    pub lba1: u8,
    pub lba2: u8,
    pub device: u8,
    pub lba3: u8,
    pub lba4: u8,
    pub lba5: u8,
    pub feature_hi: u8,
    pub count_lo: u8,
    pub count_hi: u8,
    pub icc: u8,
    pub control: u8,
    pub reserved: [u8; 4],
}

impl Default for AhciFisRegH2D {
    fn default() -> Self {
        Self {
            fis_type: 0x27,
            pm_port_c: 0x80,
            command: 0,
            feature_lo: 0,
            lba0: 0,
            lba1: 0,
            lba2: 0,
            device: 0,
            lba3: 0,
            lba4: 0,
            lba5: 0,
            feature_hi: 0,
            count_lo: 0,
            count_hi: 0,
            icc: 0,
            control: 0,
            reserved: [0; 4],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AhciDeviceKind {
    Empty,
    SataDisk,
    SatapiOptical,
    EnclosureMgmt,
    PortMultiplier,
    Unknown(u32),
}

#[derive(Debug, Clone, Copy)]
pub struct AhciPortStatus {
    pub port: u8,
    pub det: u8,
    pub ipm: u8,
    pub speed_gbps_x10: u8,
    pub signature: u32,
    pub kind: AhciDeviceKind,
}

#[derive(Debug, Clone, Copy)]
pub struct AhciControllerInfo {
    pub version_major: u16,
    pub version_minor: u16,
    pub port_slots: u8,
    pub command_slots: u8,
    pub ports_implemented_mask: u32,
    pub supports_64bit_dma: bool,
    pub ahci_enabled: bool,
}

/// Inspects AHCI ABAR MMIO registers safely.
///
/// # Safety
/// `abar_virt` must point to the mapped virtual address of PCI BAR5.
pub unsafe fn probe_ahci_abar(abar_virt: *const u8) -> AhciControllerInfo {
    let cap = core::ptr::read_volatile(abar_virt.add(HBA_REG_CAP) as *const u32);
    let ghc = core::ptr::read_volatile(abar_virt.add(HBA_REG_GHC) as *const u32);
    let pi = core::ptr::read_volatile(abar_virt.add(HBA_REG_PI) as *const u32);
    let vs = core::ptr::read_volatile(abar_virt.add(HBA_REG_VS) as *const u32);

    AhciControllerInfo {
        version_major: ((vs >> 16) & 0xFFFF) as u16,
        version_minor: (vs & 0xFFFF) as u16,
        port_slots: ((cap & 0x1F) + 1) as u8,
        command_slots: (((cap >> 8) & 0x1F) + 1) as u8,
        ports_implemented_mask: pi,
        supports_64bit_dma: (cap & (1 << 31)) != 0,
        ahci_enabled: (ghc & (1 << 31)) != 0,
    }
}

/// Inspects implemented AHCI ports (`PxSSTS` + `PxSIG`) to detect SATA disks and SATAPI DVDs.
///
/// # Safety
/// `abar_virt` must cover at least `0x100 + 32 * 0x80` bytes (2 mapped 4KiB MMIO pages).
pub unsafe fn probe_ahci_ports(abar_virt: *const u8, pi_mask: u32) -> Vec<AhciPortStatus> {
    let mut ports = Vec::new();
    for port in 0..32u8 {
        if (pi_mask & (1u32 << port)) == 0 {
            continue;
        }
        let pbase = abar_virt.add(PORT_BASE_OFFSET + (port as usize) * PORT_STRIDE);
        let ssts = core::ptr::read_volatile(pbase.add(PORT_REG_SSTS) as *const u32);
        let det = (ssts & 0x0F) as u8;
        let spd = ((ssts >> 4) & 0x0F) as u8;
        let ipm = ((ssts >> 8) & 0x0F) as u8;

        if det != 3 || ipm != 1 {
            continue;
        }

        let sig = core::ptr::read_volatile(pbase.add(PORT_REG_SIG) as *const u32);
        let kind = match sig {
            SIG_SATA_DISK => AhciDeviceKind::SataDisk,
            SIG_SATAPI_ODD => AhciDeviceKind::SatapiOptical,
            SIG_SEMB => AhciDeviceKind::EnclosureMgmt,
            SIG_PORT_MUL => AhciDeviceKind::PortMultiplier,
            0 | 0xFFFF_FFFF => AhciDeviceKind::Empty,
            other => AhciDeviceKind::Unknown(other),
        };
        let speed_gbps_x10 = match spd {
            1 => 15,
            2 => 30,
            3 => 60,
            _ => 0,
        };
        ports.push(AhciPortStatus {
            port,
            det,
            ipm,
            speed_gbps_x10,
            signature: sig,
            kind,
        });
    }
    ports
}

/// Executes a bounded DMA `ATA IDENTIFY (0xEC)` or `ATAPI IDENTIFY PACKET (0xA1)` on an AHCI port
/// using a caller-provided 4 KiB physical+HHDM page (`page_virt`, `page_phys`).
///
/// # Safety
/// `abar_virt` must map BAR5 MMIO, and `page_virt`/`page_phys` must point to a zeroed 4 KiB DMA page.
pub unsafe fn probe_ahci_port_identify(
    abar_virt: *mut u8,
    port: u8,
    is_atapi: bool,
    page_virt: *mut u8,
    page_phys: u64,
) -> Result<[u8; 512], &'static str> {
    core::ptr::write_bytes(page_virt, 0, 4096);
    let pbase = abar_virt.add(PORT_BASE_OFFSET + (port as usize) * PORT_STRIDE);

    // Ensure HBA AHCI Enable bit is set
    let ghc_ptr = abar_virt.add(HBA_REG_GHC) as *mut u32;
    let ghc = core::ptr::read_volatile(ghc_ptr);
    if (ghc & (1 << 31)) == 0 {
        core::ptr::write_volatile(ghc_ptr, ghc | (1 << 31));
    }

    // Stop command engine on port before rebinding CLB/FB
    let cmd_ptr = pbase.add(PORT_REG_CMD) as *mut u32;
    let mut cmd = core::ptr::read_volatile(cmd_ptr);
    cmd &= !(PORT_CMD_ST | PORT_CMD_FRE);
    core::ptr::write_volatile(cmd_ptr, cmd);

    let mut stopped = false;
    for _ in 0..200_000 {
        if (core::ptr::read_volatile(cmd_ptr) & (PORT_CMD_CR | PORT_CMD_FR)) == 0 {
            stopped = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !stopped {
        return Err("AHCI port stop timeout");
    }

    // Layout inside single 4KiB DMA page:
    // +0x000 Command List (1 KiB)
    // +0x400 Received FIS (256 B)
    // +0x800 Command Table (128+ B)
    // +0xC00 Sector Data Buffer (512 B)
    let clb_phys = page_phys;
    let fb_phys = page_phys + 0x400;
    let ctba_phys = page_phys + 0x800;
    let data_phys = page_phys + 0xC00;

    core::ptr::write_volatile(pbase.add(PORT_REG_CLB) as *mut u32, clb_phys as u32);
    core::ptr::write_volatile(pbase.add(PORT_REG_CLBU) as *mut u32, (clb_phys >> 32) as u32);
    core::ptr::write_volatile(pbase.add(PORT_REG_FB) as *mut u32, fb_phys as u32);
    core::ptr::write_volatile(pbase.add(PORT_REG_FBU) as *mut u32, (fb_phys >> 32) as u32);

    core::ptr::write_volatile(pbase.add(PORT_REG_SERR) as *mut u32, 0xFFFF_FFFF);
    core::ptr::write_volatile(pbase.add(PORT_REG_IS) as *mut u32, 0xFFFF_FFFF);

    // Prepare Command Header slot 0: CFL = 5 dwords (20 bytes H2D FIS), PRDTL = 1
    let hdr_ptr = page_virt as *mut AhciCmdHeader;
    core::ptr::write_volatile(
        hdr_ptr,
        AhciCmdHeader {
            flags: 5,
            prdtl: 1,
            prdbc: 0,
            ctba: ctba_phys as u32,
            ctbau: (ctba_phys >> 32) as u32,
            reserved: [0; 4],
        },
    );

    // Command Table CFIS at +0x800
    let fis_ptr = page_virt.add(0x800) as *mut AhciFisRegH2D;
    let mut fis = AhciFisRegH2D::default();
    fis.command = if is_atapi { 0xA1 } else { 0xEC };
    core::ptr::write_volatile(fis_ptr, fis);

    // PRDT entry 0 at Command Table + 0x80 => +0x880
    let prdt_ptr = page_virt.add(0x880) as *mut AhciPrdtEntry;
    core::ptr::write_volatile(
        prdt_ptr,
        AhciPrdtEntry {
            dba: data_phys as u32,
            dbau: (data_phys >> 32) as u32,
            reserved: 0,
            dbc: 511, // 512 bytes (zero-based minus 1)
        },
    );

    // Start FRE then ST
    let c = core::ptr::read_volatile(cmd_ptr) | PORT_CMD_FRE;
    core::ptr::write_volatile(cmd_ptr, c);
    core::ptr::write_volatile(cmd_ptr, c | PORT_CMD_ST);

    // Issue slot 0
    core::ptr::write_volatile(pbase.add(PORT_REG_CI) as *mut u32, 1);

    let mut done = false;
    for _ in 0..500_000 {
        let ci = core::ptr::read_volatile(pbase.add(PORT_REG_CI) as *const u32);
        let tfd = core::ptr::read_volatile(pbase.add(PORT_REG_TFD) as *const u32);
        if (tfd & 0x01) != 0 {
            return Err("AHCI taskfile error bit set");
        }
        if (ci & 1) == 0 {
            done = true;
            break;
        }
        core::hint::spin_loop();
    }

    // Stop ST/FRE cleanly
    let c2 = core::ptr::read_volatile(cmd_ptr) & !(PORT_CMD_ST | PORT_CMD_FRE);
    core::ptr::write_volatile(cmd_ptr, c2);

    if !done {
        return Err("AHCI IDENTIFY command timeout");
    }

    let mut out = [0u8; 512];
    core::ptr::copy_nonoverlapping(page_virt.add(0xC00), out.as_mut_ptr(), 512);
    Ok(out)
}

/// Reads 1..=2 512-byte sectors via AHCI LBA48 `READ DMA EXT (0x25)` using a single 4 KiB DMA page.
///
/// # Safety
/// `abar_virt` must map BAR5 MMIO, and `page_virt`/`page_phys` must point to a valid 4 KiB DMA page.
pub unsafe fn ahci_read_sectors(
    abar_virt: *mut u8,
    port: u8,
    lba: u64,
    sector_count: u8,
    page_virt: *mut u8,
    page_phys: u64,
) -> Result<Vec<u8>, &'static str> {
    if sector_count == 0 || sector_count > 2 {
        return Err("ahci_read_sectors supports 1..=2 sectors per 4KiB DMA bounce page");
    }
    ahci_rw_dma_ext(abar_virt, port, lba, sector_count, false, None, page_virt, page_phys)
}

/// Writes 1..=2 512-byte sectors via AHCI LBA48 `WRITE DMA EXT (0x35)` using a single 4 KiB DMA page.
///
/// # Safety
/// `abar_virt` must map BAR5 MMIO, and `page_virt`/`page_phys` must point to a valid 4 KiB DMA page.
pub unsafe fn ahci_write_sectors(
    abar_virt: *mut u8,
    port: u8,
    lba: u64,
    data: &[u8],
    page_virt: *mut u8,
    page_phys: u64,
) -> Result<(), &'static str> {
    if data.is_empty() || data.len() > 1024 || data.len() % 512 != 0 {
        return Err("ahci_write_sectors requires 512 or 1024 bytes");
    }
    let sectors = (data.len() / 512) as u8;
    ahci_rw_dma_ext(
        abar_virt,
        port,
        lba,
        sectors,
        true,
        Some(data),
        page_virt,
        page_phys,
    )?;
    Ok(())
}

unsafe fn ahci_rw_dma_ext(
    abar_virt: *mut u8,
    port: u8,
    lba: u64,
    sector_count: u8,
    is_write: bool,
    write_data: Option<&[u8]>,
    page_virt: *mut u8,
    page_phys: u64,
) -> Result<Vec<u8>, &'static str> {
    let byte_len = (sector_count as usize) * 512;
    core::ptr::write_bytes(page_virt, 0, 4096);
    if is_write {
        if let Some(src) = write_data {
            core::ptr::copy_nonoverlapping(src.as_ptr(), page_virt.add(0xC00), byte_len);
        }
    }

    let pbase = abar_virt.add(PORT_BASE_OFFSET + (port as usize) * PORT_STRIDE);
    let ghc_ptr = abar_virt.add(HBA_REG_GHC) as *mut u32;
    let ghc = core::ptr::read_volatile(ghc_ptr);
    if (ghc & (1 << 31)) == 0 {
        core::ptr::write_volatile(ghc_ptr, ghc | (1 << 31));
    }

    let cmd_ptr = pbase.add(PORT_REG_CMD) as *mut u32;
    let mut cmd = core::ptr::read_volatile(cmd_ptr);
    cmd &= !(PORT_CMD_ST | PORT_CMD_FRE);
    core::ptr::write_volatile(cmd_ptr, cmd);

    let mut stopped = false;
    for _ in 0..200_000 {
        if (core::ptr::read_volatile(cmd_ptr) & (PORT_CMD_CR | PORT_CMD_FR)) == 0 {
            stopped = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !stopped {
        return Err("AHCI port stop timeout");
    }

    let clb_phys = page_phys;
    let fb_phys = page_phys + 0x400;
    let ctba_phys = page_phys + 0x800;
    let data_phys = page_phys + 0xC00;

    core::ptr::write_volatile(pbase.add(PORT_REG_CLB) as *mut u32, clb_phys as u32);
    core::ptr::write_volatile(pbase.add(PORT_REG_CLBU) as *mut u32, (clb_phys >> 32) as u32);
    core::ptr::write_volatile(pbase.add(PORT_REG_FB) as *mut u32, fb_phys as u32);
    core::ptr::write_volatile(pbase.add(PORT_REG_FBU) as *mut u32, (fb_phys >> 32) as u32);
    core::ptr::write_volatile(pbase.add(PORT_REG_SERR) as *mut u32, 0xFFFF_FFFF);
    core::ptr::write_volatile(pbase.add(PORT_REG_IS) as *mut u32, 0xFFFF_FFFF);

    let hdr_flags = if is_write { 5 | (1 << 6) } else { 5 };
    core::ptr::write_volatile(
        page_virt as *mut AhciCmdHeader,
        AhciCmdHeader {
            flags: hdr_flags,
            prdtl: 1,
            prdbc: 0,
            ctba: ctba_phys as u32,
            ctbau: (ctba_phys >> 32) as u32,
            reserved: [0; 4],
        },
    );

    let mut fis = AhciFisRegH2D::default();
    fis.command = if is_write { 0x35 } else { 0x25 }; // WRITE DMA EXT / READ DMA EXT
    fis.device = 1 << 6; // LBA addressing mode
    fis.lba0 = (lba & 0xFF) as u8;
    fis.lba1 = ((lba >> 8) & 0xFF) as u8;
    fis.lba2 = ((lba >> 16) & 0xFF) as u8;
    fis.lba3 = ((lba >> 24) & 0xFF) as u8;
    fis.lba4 = ((lba >> 32) & 0xFF) as u8;
    fis.lba5 = ((lba >> 40) & 0xFF) as u8;
    fis.count_lo = sector_count;
    fis.count_hi = 0;
    core::ptr::write_volatile(page_virt.add(0x800) as *mut AhciFisRegH2D, fis);

    core::ptr::write_volatile(
        page_virt.add(0x880) as *mut AhciPrdtEntry,
        AhciPrdtEntry {
            dba: data_phys as u32,
            dbau: (data_phys >> 32) as u32,
            reserved: 0,
            dbc: (byte_len - 1) as u32,
        },
    );

    let c = core::ptr::read_volatile(cmd_ptr) | PORT_CMD_FRE;
    core::ptr::write_volatile(cmd_ptr, c);
    core::ptr::write_volatile(cmd_ptr, c | PORT_CMD_ST);
    core::ptr::write_volatile(pbase.add(PORT_REG_CI) as *mut u32, 1);

    let mut done = false;
    for _ in 0..800_000 {
        let ci = core::ptr::read_volatile(pbase.add(PORT_REG_CI) as *const u32);
        let tfd = core::ptr::read_volatile(pbase.add(PORT_REG_TFD) as *const u32);
        if (tfd & 0x01) != 0 {
            let c2 = core::ptr::read_volatile(cmd_ptr) & !(PORT_CMD_ST | PORT_CMD_FRE);
            core::ptr::write_volatile(cmd_ptr, c2);
            return Err("AHCI DMA taskfile error");
        }
        if (ci & 1) == 0 {
            done = true;
            break;
        }
        core::hint::spin_loop();
    }

    let c2 = core::ptr::read_volatile(cmd_ptr) & !(PORT_CMD_ST | PORT_CMD_FRE);
    core::ptr::write_volatile(cmd_ptr, c2);

    if !done {
        return Err("AHCI DMA sector transfer timeout");
    }

    if is_write {
        Ok(Vec::new())
    } else {
        let mut out = alloc::vec![0u8; byte_len];
        core::ptr::copy_nonoverlapping(page_virt.add(0xC00), out.as_mut_ptr(), byte_len);
        Ok(out)
    }
}

#[no_mangle]
pub extern "C" fn drv_ahci_match(class_code: u8, subclass: u8, prog_if: u8) -> bool {
    class_code == AHCI_CLASS && subclass == AHCI_SUBCLASS && prog_if == AHCI_PROGIF
}
