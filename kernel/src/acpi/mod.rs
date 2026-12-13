use legacy_drv_rtc::{
    bcd_to_bin, CMOS_ADDR_PORT, CMOS_DATA_PORT, RTC_REG_DAY, RTC_REG_HOURS, RTC_REG_MINUTES,
    RTC_REG_MONTH, RTC_REG_SECONDS, RTC_REG_STATUS_A, RTC_REG_STATUS_B, RTC_REG_YEAR,
};
use x86_64::instructions::port::Port;

#[derive(Debug, Clone, Copy)]
#[repr(C, packed)]
struct RsdpV1 {
    signature: [u8; 8],
    checksum: u8,
    oem_id: [u8; 6],
    revision: u8,
    rsdt_address: u32,
}

#[derive(Debug, Clone, Copy)]
#[repr(C, packed)]
struct RsdpV2 {
    v1: RsdpV1,
    length: u32,
    xsdt_address: u64,
    extended_checksum: u8,
    reserved: [u8; 3],
}

#[derive(Debug, Clone, Copy)]
#[repr(C, packed)]
pub struct SdtHeader {
    pub signature: [u8; 4],
    pub length: u32,
    pub revision: u8,
    pub checksum: u8,
    pub oem_id: [u8; 6],
    pub oem_table_id: [u8; 8],
    pub oem_revision: u32,
    pub creator_id: u32,
    pub creator_revision: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct AcpiSummary {
    pub rsdp_virt: usize,
    pub revision: u8,
    pub oem_id: [u8; 6],
    pub rsdt_phys: u64,
    pub table_count: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct RtcDateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// Validates ACPI RSDP table mapped by Limine (`rsdp_addr` in HHDM or physical).
pub unsafe fn parse_acpi(rsdp_addr: usize, hhdm_offset: u64) -> Option<AcpiSummary> {
    if rsdp_addr == 0 {
        return None;
    }
    let rsdp_phys = if (rsdp_addr as u64) >= hhdm_offset {
        (rsdp_addr as u64) - hhdm_offset
    } else {
        rsdp_addr as u64
    };
    let virt = crate::mem::ensure_hhdm_mapped(rsdp_phys, 2)?;

    let rsdp1 = core::ptr::read_unaligned(virt as *const RsdpV1);
    if &rsdp1.signature != b"RSD PTR " {
        return None;
    }

    let (rsdt_phys, is_xsdt) = if rsdp1.revision >= 2 {
        let rsdp2 = core::ptr::read_unaligned(virt as *const RsdpV2);
        if rsdp2.xsdt_address != 0 {
            (rsdp2.xsdt_address, true)
        } else {
            (rsdp1.rsdt_address as u64, false)
        }
    } else {
        (rsdp1.rsdt_address as u64, false)
    };

    let sdt_virt = crate::mem::ensure_hhdm_mapped(rsdt_phys, 2)?;
    let hdr = core::ptr::read_unaligned(sdt_virt as *const SdtHeader);
    let payload_len = (hdr.length as usize).saturating_sub(core::mem::size_of::<SdtHeader>());
    let ptr_size = if is_xsdt { 8 } else { 4 };
    let table_count = payload_len / ptr_size;

    Some(AcpiSummary {
        rsdp_virt: virt,
        revision: rsdp1.revision,
        oem_id: rsdp1.oem_id,
        rsdt_phys,
        table_count,
    })
}

/// Reads current hardware UTC clock from x86 CMOS RTC ports `0x70`/`0x71` via `drv_rtc.kl`.
pub fn read_cmos_rtc() -> RtcDateTime {
    unsafe fn read_reg(reg: u8) -> u8 {
        Port::<u8>::new(CMOS_ADDR_PORT).write(reg);
        Port::<u8>::new(CMOS_DATA_PORT).read()
    }

    unsafe {
        while (read_reg(RTC_REG_STATUS_A) & 0x80) != 0 {
            core::hint::spin_loop();
        }
        let mut sec = read_reg(RTC_REG_SECONDS);
        let mut min = read_reg(RTC_REG_MINUTES);
        let mut hour = read_reg(RTC_REG_HOURS);
        let mut day = read_reg(RTC_REG_DAY);
        let mut month = read_reg(RTC_REG_MONTH);
        let mut year = read_reg(RTC_REG_YEAR);
        let status_b = read_reg(RTC_REG_STATUS_B);

        if (status_b & 0x04) == 0 {
            sec = bcd_to_bin(sec);
            min = bcd_to_bin(min);
            hour = bcd_to_bin(hour & 0x7F) | (hour & 0x80);
            day = bcd_to_bin(day);
            month = bcd_to_bin(month);
            year = bcd_to_bin(year);
        }
        if (status_b & 0x02) == 0 && (hour & 0x80) != 0 {
            hour = ((hour & 0x7F) + 12) % 24;
        }

        RtcDateTime {
            year: 2000 + year as u16,
            month,
            day,
            hour,
            minute: min,
            second: sec,
        }
    }
}

/// RSDP and HHDM offset recorded at boot, so power control works from anywhere (desktop, shell).
static ACPI_ROOT: spin::Mutex<Option<(usize, u64)>> = spin::Mutex::new(None);

pub fn remember_root(rsdp_addr: usize, hhdm_offset: u64) {
    *ACPI_ROOT.lock() = Some((rsdp_addr, hhdm_offset));
}

/// Maps a physical ACPI table and returns its bytes (header included), using the length it declares.
unsafe fn table_bytes(phys: u64) -> Option<&'static [u8]> {
    let hdr_virt = crate::mem::ensure_hhdm_mapped(phys, 1)?;
    let len = core::ptr::read_unaligned((hdr_virt + 4) as *const u32) as usize;
    if !(36..=16 * 1024 * 1024).contains(&len) {
        return None;
    }
    let pages = ((phys as usize & 0xFFF) + len + 0xFFF) / 0x1000;
    let virt = crate::mem::ensure_hhdm_mapped(phys, pages as u64)?;
    Some(core::slice::from_raw_parts(virt as *const u8, len))
}

/// Walks the RSDT/XSDT for a table with the given signature and returns its physical address.
unsafe fn find_table(sig: &[u8; 4]) -> Option<u64> {
    let (rsdp_addr, hhdm) = (*ACPI_ROOT.lock())?;
    let summary = parse_acpi(rsdp_addr, hhdm)?;
    let root = table_bytes(summary.rsdt_phys)?;
    let wide = &root[0..4] == b"XSDT";
    let entry = if wide { 8 } else { 4 };
    for chunk in root[36..].chunks_exact(entry) {
        let phys = if wide { u64::from_le_bytes(chunk.try_into().ok()?) } else { u32::from_le_bytes(chunk.try_into().ok()?) as u64 };
        let virt = crate::mem::ensure_hhdm_mapped(phys, 1)?;
        if core::slice::from_raw_parts(virt as *const u8, 4) == sig {
            return Some(phys);
        }
    }
    None
}

/// Powers the machine off through ACPI: FADT for the PM1 control ports, the DSDT's `_S5_` object for
/// the sleep type. Returns a short reason if the firmware tables do not allow it.
pub fn acpi_poweroff() -> Result<core::convert::Infallible, &'static str> {
    use legacy_lib_acpi::{enable_step, find_s5, parse_fadt, plan_poweroff, EnableStep};
    unsafe {
        let fadt_phys = find_table(b"FACP").ok_or("no FADT table")?;
        let fadt = parse_fadt(table_bytes(fadt_phys).ok_or("unreadable FADT")?).ok_or("invalid FADT")?;
        let dsdt = table_bytes(fadt.dsdt_phys).ok_or("unreadable DSDT")?;
        let s5 = find_s5(&dsdt[36..]).ok_or("DSDT has no _S5_ sleep state")?;
        let plan = plan_poweroff(&fadt, s5).ok_or("FADT has no PM1a control port")?;
        // Make sure the chipset is in ACPI mode (SCI_EN set) before using the PM1 registers.
        let cur = Port::<u16>::new(plan.pm1a_port).read();
        if let EnableStep::WriteSmi { port, value } = enable_step(&fadt, cur) {
            Port::<u8>::new(port).write(value);
            for _ in 0..3_000_000u32 {
                if Port::<u16>::new(plan.pm1a_port).read() & legacy_lib_acpi::SCI_EN != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
        }
        if let Some((port, value)) = plan.pm1b {
            Port::<u16>::new(port).write(value);
        }
        Port::<u16>::new(plan.pm1a_port).write(plan.pm1a_value);
    }
    // The write should power the machine off within microseconds; give the hardware a moment.
    for _ in 0..50_000_000u32 {
        core::hint::spin_loop();
    }
    Err("the firmware did not power off after the S5 request")
}

/// Powers the machine off. ACPI is the real path (works on physical machines and modern QEMU/VMs);
/// the legacy emulator ports are only a last resort for firmware without usable tables.
pub fn system_poweroff() -> ! {
    match acpi_poweroff() {
        Ok(never) => match never {},
        Err(why) => crate::kprintln!("[power] ACPI shutdown failed: {}. Trying legacy ports.", why),
    }
    unsafe {
        // VirtualBox ACPI shutdown port (0x4004) & standard Bochs/old QEMU PIIX4 ports.
        Port::<u16>::new(0x4004).write(0x3400);
        Port::<u16>::new(0x0604).write(0x2000);
        Port::<u16>::new(0xB004).write(0x2000);
    }
    crate::kprintln!("[power] It is now safe to turn off the computer.");
    loop {
        x86_64::instructions::hlt();
    }
}
