#![no_std]

//! LegacyOS IDE / ATA PIO & IDENTIFY Sector Driver (`drv_ata.kl`).
//! Probes Primary (0x1F0) and Secondary (0x170) IDE buses and performs real
//! 28-bit and 48-bit LBA PIO sector reads and writes.

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

pub const ATA_CLASS: u8 = 0x01;
pub const ATA_SUBCLASS: u8 = 0x01;

pub const ATA_PRIMARY_IO: u16 = 0x1F0;
pub const ATA_PRIMARY_CTRL: u16 = 0x3F6;
pub const ATA_SECONDARY_IO: u16 = 0x170;
pub const ATA_SECONDARY_CTRL: u16 = 0x376;

pub const ATA_CMD_READ_PIO: u8 = 0x20;
pub const ATA_CMD_READ_PIO_EXT: u8 = 0x24;
pub const ATA_CMD_WRITE_PIO: u8 = 0x30;
pub const ATA_CMD_WRITE_PIO_EXT: u8 = 0x34;
pub const ATA_CMD_CACHE_FLUSH: u8 = 0xE7;
pub const ATA_CMD_CACHE_FLUSH_EXT: u8 = 0xEA;
pub const ATA_CMD_IDENTIFY: u8 = 0xEC;
pub const ATA_CMD_IDENTIFY_PACKET: u8 = 0xA1;

pub const ATA_STATUS_ERR: u8 = 1 << 0;
pub const ATA_STATUS_DRQ: u8 = 1 << 3;
pub const ATA_STATUS_DF: u8 = 1 << 5;
pub const ATA_STATUS_DRDY: u8 = 1 << 6;
pub const ATA_STATUS_BSY: u8 = 1 << 7;

#[derive(Debug, Clone)]
pub struct AtaIdentifyInfo {
    pub model: String,
    pub serial: String,
    pub is_atapi: bool,
    pub lba48_supported: bool,
    pub sectors: u64,
    pub size_mib: u64,
}

#[derive(Debug, Clone)]
pub struct AtaProbeDisk {
    pub io_base: u16,
    pub ctrl_base: u16,
    pub slave: bool,
    pub channel_idx: u8,
    pub info: AtaIdentifyInfo,
}

fn decode_ata_ascii(words: &[u16], start: usize, len_words: usize) -> String {
    let mut s = String::new();
    for &w in words.iter().skip(start).take(len_words) {
        let hi = ((w >> 8) & 0xFF) as u8;
        let lo = (w & 0xFF) as u8;
        for b in [hi, lo] {
            if (0x20..=0x7E).contains(&b) {
                s.push(b as char);
            }
        }
    }
    String::from(s.trim())
}

/// Parses a 512-byte (`256 x u16`) ATA IDENTIFY / ATAPI IDENTIFY PACKET response.
pub fn parse_ata_identify(sector: &[u8]) -> Option<AtaIdentifyInfo> {
    if sector.len() < 512 {
        return None;
    }
    let mut words = [0u16; 256];
    for (i, w) in words.iter_mut().enumerate() {
        *w = u16::from_le_bytes([sector[i * 2], sector[i * 2 + 1]]);
    }

    let is_atapi = (words[0] & 0x8000) != 0;
    let model = decode_ata_ascii(&words, 27, 20);
    let serial = decode_ata_ascii(&words, 10, 10);
    let lba48_supported = (words[83] & (1 << 10)) != 0;

    let sectors = if lba48_supported {
        (words[100] as u64)
            | ((words[101] as u64) << 16)
            | ((words[102] as u64) << 32)
            | ((words[103] as u64) << 48)
    } else {
        (words[60] as u64) | ((words[61] as u64) << 16)
    };
    let size_mib = (sectors * 512) / (1024 * 1024);

    Some(AtaIdentifyInfo {
        model,
        serial,
        is_atapi,
        lba48_supported,
        sectors,
        size_mib,
    })
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn inb(port: u16) -> u8 {
    let val: u8;
    core::arch::asm!("in al, dx", out("al") val, in("dx") port, options(nomem, nostack, preserves_flags));
    val
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn outb(port: u16, val: u8) {
    core::arch::asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack, preserves_flags));
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn inw(port: u16) -> u16 {
    let val: u16;
    core::arch::asm!("in ax, dx", out("ax") val, in("dx") port, options(nomem, nostack, preserves_flags));
    val
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn outw(port: u16, val: u16) {
    core::arch::asm!("out dx, ax", in("dx") port, in("ax") val, options(nomem, nostack, preserves_flags));
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn io_delay(ctrl_base: u16) {
    for _ in 0..4 {
        let _ = inb(ctrl_base);
    }
}

#[cfg(target_arch = "x86_64")]
unsafe fn wait_not_bsy(io_base: u16) -> Result<u8, &'static str> {
    for _ in 0..400_000 {
        let st = inb(io_base + 7);
        if st == 0xFF {
            return Err("ATA floating bus");
        }
        if (st & ATA_STATUS_BSY) == 0 {
            return Ok(st);
        }
        core::hint::spin_loop();
    }
    Err("ATA BSY timeout")
}

#[cfg(target_arch = "x86_64")]
unsafe fn wait_drq(io_base: u16) -> Result<(), &'static str> {
    for _ in 0..400_000 {
        let st = inb(io_base + 7);
        if st == 0xFF {
            return Err("ATA floating bus");
        }
        if (st & (ATA_STATUS_ERR | ATA_STATUS_DF)) != 0 {
            return Err("ATA device fault/error");
        }
        if (st & ATA_STATUS_BSY) == 0 && (st & ATA_STATUS_DRQ) != 0 {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err("ATA DRQ timeout")
}

/// Probes one IDE channel/drive (`master` or `slave`) with `ATA IDENTIFY`.
///
/// # Safety
/// Accesses legacy x86 ATA I/O ports (`io_base..io_base+7`, `ctrl_base`).
#[cfg(target_arch = "x86_64")]
pub unsafe fn ata_identify(io_base: u16, ctrl_base: u16, slave: bool) -> Option<AtaIdentifyInfo> {
    // Disable interrupts for polling PIO reliability
    outb(ctrl_base, 0x02);
    let bus_check = inb(io_base + 7);
    if bus_check == 0xFF {
        return None;
    }

    outb(io_base + 6, if slave { 0xB0 } else { 0xA0 });
    io_delay(ctrl_base);

    outb(io_base + 2, 0);
    outb(io_base + 3, 0);
    outb(io_base + 4, 0);
    outb(io_base + 5, 0);
    outb(io_base + 7, ATA_CMD_IDENTIFY);
    io_delay(ctrl_base);

    let st = inb(io_base + 7);
    if st == 0 || st == 0xFF {
        return None;
    }

    if wait_not_bsy(io_base).is_err() {
        return None;
    }
    // Check LBA mid/hi: ATAPI devices leave 0x14/0xEB or 0x69/0x96 here
    let lba_mid = inb(io_base + 4);
    let lba_hi = inb(io_base + 5);
    if lba_mid != 0 || lba_hi != 0 {
        return None;
    }

    if wait_drq(io_base).is_err() {
        return None;
    }

    let mut sec = [0u8; 512];
    for i in 0..256 {
        let w = inw(io_base);
        let bytes = w.to_le_bytes();
        sec[i * 2] = bytes[0];
        sec[i * 2 + 1] = bytes[1];
    }

    let info = parse_ata_identify(&sec)?;
    if info.is_atapi || info.sectors == 0 {
        return None;
    }
    Some(info)
}

/// Probes all 4 standard PC IDE ATA positions (Primary Master/Slave, Secondary Master/Slave).
///
/// # Safety
/// Accesses legacy x86 ATA I/O ports (`0x1F0`, `0x3F6`, `0x170`, `0x376`).
#[cfg(target_arch = "x86_64")]
pub unsafe fn probe_ata_disks() -> Vec<AtaProbeDisk> {
    let slots = [
        (ATA_PRIMARY_IO, ATA_PRIMARY_CTRL, false, 0u8),
        (ATA_PRIMARY_IO, ATA_PRIMARY_CTRL, true, 1u8),
        (ATA_SECONDARY_IO, ATA_SECONDARY_CTRL, false, 2u8),
        (ATA_SECONDARY_IO, ATA_SECONDARY_CTRL, true, 3u8),
    ];
    let mut out = Vec::new();
    for (io_base, ctrl_base, slave, channel_idx) in slots {
        if let Some(info) = ata_identify(io_base, ctrl_base, slave) {
            out.push(AtaProbeDisk {
                io_base,
                ctrl_base,
                slave,
                channel_idx,
                info,
            });
        }
    }
    out
}

/// Reads `count` 512-byte sectors starting at `lba` using LBA28 or LBA48 PIO.
///
/// # Safety
/// Accesses legacy x86 ATA I/O ports (`io_base..io_base+7`).
#[cfg(target_arch = "x86_64")]
pub unsafe fn ata_read_sectors(
    io_base: u16,
    slave: bool,
    lba: u64,
    count: u8,
    out: &mut [u8],
) -> Result<(), &'static str> {
    if count == 0 {
        return Ok(());
    }
    let need = (count as usize) * 512;
    if out.len() < need {
        return Err("ATA read buffer too small");
    }

    let ctrl_base = if io_base == ATA_PRIMARY_IO { ATA_PRIMARY_CTRL } else { ATA_SECONDARY_CTRL };
    outb(ctrl_base, 0x02);
    wait_not_bsy(io_base)?;

    let use_lba48 = lba + (count as u64) > 0x0FFF_FFFF;
    if use_lba48 {
        outb(io_base + 6, if slave { 0x50 } else { 0x40 });
        io_delay(ctrl_base);
        outb(io_base + 2, 0);
        outb(io_base + 3, ((lba >> 24) & 0xFF) as u8);
        outb(io_base + 4, ((lba >> 32) & 0xFF) as u8);
        outb(io_base + 5, ((lba >> 40) & 0xFF) as u8);
        outb(io_base + 2, count);
        outb(io_base + 3, (lba & 0xFF) as u8);
        outb(io_base + 4, ((lba >> 8) & 0xFF) as u8);
        outb(io_base + 5, ((lba >> 16) & 0xFF) as u8);
        outb(io_base + 7, ATA_CMD_READ_PIO_EXT);
    } else {
        let head = if slave { 0xF0 } else { 0xE0 } | (((lba >> 24) & 0x0F) as u8);
        outb(io_base + 6, head);
        io_delay(ctrl_base);
        outb(io_base + 2, count);
        outb(io_base + 3, (lba & 0xFF) as u8);
        outb(io_base + 4, ((lba >> 8) & 0xFF) as u8);
        outb(io_base + 5, ((lba >> 16) & 0xFF) as u8);
        outb(io_base + 7, ATA_CMD_READ_PIO);
    }

    for sec_idx in 0..(count as usize) {
        io_delay(ctrl_base);
        wait_drq(io_base)?;
        let base = sec_idx * 512;
        for i in 0..256 {
            let w = inw(io_base);
            let b = w.to_le_bytes();
            out[base + i * 2] = b[0];
            out[base + i * 2 + 1] = b[1];
        }
    }
    Ok(())
}

/// Writes `data.len() / 512` sectors starting at `lba` using LBA28 or LBA48 PIO and flushes cache.
///
/// # Safety
/// Accesses legacy x86 ATA I/O ports (`io_base..io_base+7`).
#[cfg(target_arch = "x86_64")]
pub unsafe fn ata_write_sectors(
    io_base: u16,
    slave: bool,
    lba: u64,
    data: &[u8],
) -> Result<(), &'static str> {
    if data.is_empty() || data.len() % 512 != 0 {
        return Err("ATA write size must be non-empty multiple of 512");
    }
    let count_usize = data.len() / 512;
    if count_usize > 128 {
        return Err("ATA single write max 128 sectors");
    }
    let count = count_usize as u8;

    let ctrl_base = if io_base == ATA_PRIMARY_IO { ATA_PRIMARY_CTRL } else { ATA_SECONDARY_CTRL };
    outb(ctrl_base, 0x02);
    wait_not_bsy(io_base)?;

    let use_lba48 = lba + (count as u64) > 0x0FFF_FFFF;
    if use_lba48 {
        outb(io_base + 6, if slave { 0x50 } else { 0x40 });
        io_delay(ctrl_base);
        outb(io_base + 2, 0);
        outb(io_base + 3, ((lba >> 24) & 0xFF) as u8);
        outb(io_base + 4, ((lba >> 32) & 0xFF) as u8);
        outb(io_base + 5, ((lba >> 40) & 0xFF) as u8);
        outb(io_base + 2, count);
        outb(io_base + 3, (lba & 0xFF) as u8);
        outb(io_base + 4, ((lba >> 8) & 0xFF) as u8);
        outb(io_base + 5, ((lba >> 16) & 0xFF) as u8);
        outb(io_base + 7, ATA_CMD_WRITE_PIO_EXT);
    } else {
        let head = if slave { 0xF0 } else { 0xE0 } | (((lba >> 24) & 0x0F) as u8);
        outb(io_base + 6, head);
        io_delay(ctrl_base);
        outb(io_base + 2, count);
        outb(io_base + 3, (lba & 0xFF) as u8);
        outb(io_base + 4, ((lba >> 8) & 0xFF) as u8);
        outb(io_base + 5, ((lba >> 16) & 0xFF) as u8);
        outb(io_base + 7, ATA_CMD_WRITE_PIO);
    }

    for sec_idx in 0..count_usize {
        io_delay(ctrl_base);
        wait_drq(io_base)?;
        let base = sec_idx * 512;
        for i in 0..256 {
            let w = u16::from_le_bytes([data[base + i * 2], data[base + i * 2 + 1]]);
            outw(io_base, w);
        }
    }

    outb(io_base + 7, if use_lba48 { ATA_CMD_CACHE_FLUSH_EXT } else { ATA_CMD_CACHE_FLUSH });
    let _ = wait_not_bsy(io_base);
    Ok(())
}

#[no_mangle]
pub extern "C" fn drv_ata_match(class_code: u8, subclass: u8) -> bool {
    class_code == ATA_CLASS && subclass == ATA_SUBCLASS
}
