use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use legacy_drv_ahci::{
    ahci_read_sectors, ahci_write_sectors, probe_ahci_abar, probe_ahci_port_identify,
    probe_ahci_ports, AhciDeviceKind,
};
use legacy_drv_ata::{ata_read_sectors, ata_write_sectors, parse_ata_identify, probe_ata_disks};
use legacy_lib_legacyfs::{BlockDevice, LegacyFsError, LegacyFsVolume, BLOCK_SIZE};
use spin::Mutex;

use crate::arch::KERNEL_TICKS;
use crate::hal::{pci_enable_mmio_busmaster, scan_pci};
use crate::mem::{alloc_dma_page, free_dma_page, map_mmio_pages};
use crate::sys_state::SYS_STATE;
use crate::vfs::VFS;

pub const MBR_LEGACYFS_TYPE: u8 = 0x4C;

pub struct AhciPartitionDev {
    abar_virt: *mut u8,
    port: u8,
    part_start_sector: u64,
    total_blocks: u32,
    dma_phys: u64,
    dma_virt: *mut u8,
    reads: AtomicU64,
    writes: AtomicU64,
}

impl AhciPartitionDev {
    pub fn from_mapped(
        abar_virt: *mut u8,
        port: u8,
        part_start_sector: u64,
        total_blocks: u32,
        dma_phys: u64,
        dma_virt: *mut u8,
    ) -> Self {
        Self {
            abar_virt,
            port,
            part_start_sector,
            total_blocks,
            dma_phys,
            dma_virt,
            reads: AtomicU64::new(0),
            writes: AtomicU64::new(0),
        }
    }

    pub fn open(abar_phys: u64, port: u8, part_start_sector: u64, total_blocks: u32) -> Option<Self> {
        let abar_virt = unsafe { map_mmio_pages(abar_phys, 2) }?;
        let (dma_phys, dma_virt) = alloc_dma_page()?;
        Some(Self::from_mapped(
            abar_virt,
            port,
            part_start_sector,
            total_blocks,
            dma_phys,
            dma_virt,
        ))
    }
}

impl Drop for AhciPartitionDev {
    fn drop(&mut self) {
        if self.dma_phys != 0 {
            free_dma_page(self.dma_phys);
            self.dma_phys = 0;
        }
    }
}

impl BlockDevice for AhciPartitionDev {
    fn total_blocks(&self) -> u32 {
        self.total_blocks
    }

    fn read_block(&self, lba: u32, out: &mut [u8; BLOCK_SIZE]) -> Result<(), LegacyFsError> {
        if lba >= self.total_blocks {
            return Err(LegacyFsError::IoOutOfRange);
        }
        let base_sec = self.part_start_sector + (lba as u64) * 8;
        for chunk in 0..4usize {
            let sec = unsafe {
                ahci_read_sectors(
                    self.abar_virt,
                    self.port,
                    base_sec + (chunk as u64) * 2,
                    2,
                    self.dma_virt,
                    self.dma_phys,
                )
            }
            .map_err(|_| LegacyFsError::IoOutOfRange)?;
            if sec.len() < 1024 {
                return Err(LegacyFsError::IoOutOfRange);
            }
            let off = chunk * 1024;
            out[off..off + 1024].copy_from_slice(&sec[..1024]);
        }
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn write_block(&mut self, lba: u32, data: &[u8; BLOCK_SIZE]) -> Result<(), LegacyFsError> {
        if lba >= self.total_blocks {
            return Err(LegacyFsError::IoOutOfRange);
        }
        let base_sec = self.part_start_sector + (lba as u64) * 8;
        for chunk in 0..4usize {
            let off = chunk * 1024;
            unsafe {
                ahci_write_sectors(
                    self.abar_virt,
                    self.port,
                    base_sec + (chunk as u64) * 2,
                    &data[off..off + 1024],
                    self.dma_virt,
                    self.dma_phys,
                )
            }
            .map_err(|_| LegacyFsError::IoOutOfRange)?;
        }
        self.writes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn read_ops(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }

    fn write_ops(&self) -> u64 {
        self.writes.load(Ordering::Relaxed)
    }
}

pub struct NvmePartitionDev {
    part_start_lba: u64,
    ns_block_size: u32,
    total_blocks: u32,
    reads: AtomicU64,
    writes: AtomicU64,
}

impl NvmePartitionDev {
    pub fn new(part_start_lba: u64, ns_block_size: u32, total_blocks: u32) -> Self {
        Self {
            part_start_lba,
            ns_block_size,
            total_blocks,
            reads: AtomicU64::new(0),
            writes: AtomicU64::new(0),
        }
    }
}

impl BlockDevice for NvmePartitionDev {
    fn total_blocks(&self) -> u32 {
        self.total_blocks
    }

    fn read_block(&self, lba: u32, out: &mut [u8; BLOCK_SIZE]) -> Result<(), LegacyFsError> {
        if lba >= self.total_blocks {
            return Err(LegacyFsError::IoOutOfRange);
        }
        let sectors_per_blk = (BLOCK_SIZE / self.ns_block_size.max(512) as usize).max(1) as u64;
        let phys_lba = self.part_start_lba + (lba as u64) * sectors_per_blk;
        crate::nvme::read(phys_lba, out).map_err(|_| LegacyFsError::IoOutOfRange)?;
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn write_block(&mut self, lba: u32, data: &[u8; BLOCK_SIZE]) -> Result<(), LegacyFsError> {
        if lba >= self.total_blocks {
            return Err(LegacyFsError::IoOutOfRange);
        }
        let sectors_per_blk = (BLOCK_SIZE / self.ns_block_size.max(512) as usize).max(1) as u64;
        let phys_lba = self.part_start_lba + (lba as u64) * sectors_per_blk;
        crate::nvme::write(phys_lba, data).map_err(|_| LegacyFsError::IoOutOfRange)?;
        self.writes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn read_ops(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }

    fn write_ops(&self) -> u64 {
        self.writes.load(Ordering::Relaxed)
    }
}

pub struct AtaPartitionDev {
    io_base: u16,
    slave: bool,
    part_start_sector: u64,
    total_blocks: u32,
    reads: AtomicU64,
    writes: AtomicU64,
}

impl AtaPartitionDev {
    pub fn new(io_base: u16, slave: bool, part_start_sector: u64, total_blocks: u32) -> Self {
        Self {
            io_base,
            slave,
            part_start_sector,
            total_blocks,
            reads: AtomicU64::new(0),
            writes: AtomicU64::new(0),
        }
    }
}

impl BlockDevice for AtaPartitionDev {
    fn total_blocks(&self) -> u32 {
        self.total_blocks
    }

    fn read_block(&self, lba: u32, out: &mut [u8; BLOCK_SIZE]) -> Result<(), LegacyFsError> {
        if lba >= self.total_blocks {
            return Err(LegacyFsError::IoOutOfRange);
        }
        let sec = self.part_start_sector + (lba as u64) * 8;
        unsafe { ata_read_sectors(self.io_base, self.slave, sec, 8, out) }
            .map_err(|_| LegacyFsError::IoOutOfRange)?;
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn write_block(&mut self, lba: u32, data: &[u8; BLOCK_SIZE]) -> Result<(), LegacyFsError> {
        if lba >= self.total_blocks {
            return Err(LegacyFsError::IoOutOfRange);
        }
        let sec = self.part_start_sector + (lba as u64) * 8;
        unsafe { ata_write_sectors(self.io_base, self.slave, sec, data) }
            .map_err(|_| LegacyFsError::IoOutOfRange)?;
        self.writes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn read_ops(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }

    fn write_ops(&self) -> u64 {
        self.writes.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Copy)]
pub enum PersistTarget {
    Ahci {
        abar_phys: u64,
        port: u8,
        part_start_sector: u64,
        total_blocks: u32,
    },
    Nvme {
        part_start_lba: u64,
        ns_block_size: u32,
        total_blocks: u32,
    },
    Ata {
        io_base: u16,
        slave: bool,
        part_start_sector: u64,
        total_blocks: u32,
    },
}

impl PersistTarget {
    pub fn device_node(self) -> &'static str {
        match self {
            Self::Ahci { .. } => "/dev/ada0s1",
            Self::Nvme { .. } => "/dev/nvme0n1p1",
            Self::Ata { .. } => "/dev/ada_ide0s1",
        }
    }
}

#[derive(Default)]
struct SyncCache {
    files: BTreeMap<String, (usize, u64)>,
    dirs: BTreeSet<String>,
}

static PERSIST_TARGET: Mutex<Option<PersistTarget>> = Mutex::new(None);
static SYNC_CACHE: Mutex<SyncCache> = Mutex::new(SyncCache {
    files: BTreeMap::new(),
    dirs: BTreeSet::new(),
});

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01B3);
    }
    h
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct MbrEntry {
    pub bootable: bool,
    pub ptype: u8,
    pub start_lba: u32,
    pub sectors: u32,
}

impl MbrEntry {
    pub fn is_empty(&self) -> bool {
        self.ptype == 0 || self.sectors == 0
    }
    pub fn end_lba(&self) -> u64 {
        self.start_lba as u64 + self.sectors as u64
    }
}

pub fn part_type_name(ptype: u8) -> &'static str {
    match ptype {
        0x00 => "Empty",
        0x07 => "NTFS/exFAT",
        0x0B | 0x0C => "FAT32",
        0x4C => "LegacyFS",
        0x82 => "Linux Swap",
        0x83 => "Linux",
        0xA5 => "FreeBSD",
        0xEE => "GPT Protective",
        0xEF => "EFI System",
        _ => "Other",
    }
}

pub fn parse_mbr_table(sector: &[u8]) -> ([MbrEntry; 4], bool) {
    let mut entries = [MbrEntry::default(); 4];
    if sector.len() < 512 {
        return (entries, false);
    }
    let sig = sector[510] == 0x55 && sector[511] == 0xAA;
    if !sig {
        return (entries, false);
    }
    for (i, e) in entries.iter_mut().enumerate() {
        let off = 446 + i * 16;
        let bootable = sector[off] == 0x80;
        let ptype = sector[off + 4];
        let start_lba = u32::from_le_bytes([sector[off + 8], sector[off + 9], sector[off + 10], sector[off + 11]]);
        let sectors = u32::from_le_bytes([sector[off + 12], sector[off + 13], sector[off + 14], sector[off + 15]]);
        if ptype != 0 && sectors > 0 {
            *e = MbrEntry { bootable, ptype, start_lba, sectors };
        }
    }
    (entries, true)
}

pub fn build_mbr_table(entries: &[MbrEntry; 4], existing_lba0: Option<&[u8]>) -> [u8; 512] {
    let mut mbr = [0u8; 512];
    if let Some(prev) = existing_lba0 {
        if prev.len() >= 446 {
            mbr[..446].copy_from_slice(&prev[..446]);
        }
    }
    for (i, e) in entries.iter().enumerate() {
        let off = 446 + i * 16;
        if e.is_empty() {
            mbr[off..off + 16].fill(0);
            continue;
        }
        mbr[off] = if e.bootable { 0x80 } else { 0x00 };
        mbr[off + 1] = 0xFE;
        mbr[off + 2] = 0xFF;
        mbr[off + 3] = 0xFF;
        mbr[off + 4] = e.ptype;
        mbr[off + 5] = 0xFE;
        mbr[off + 6] = 0xFF;
        mbr[off + 7] = 0xFF;
        mbr[off + 8..off + 12].copy_from_slice(&e.start_lba.to_le_bytes());
        mbr[off + 12..off + 16].copy_from_slice(&e.sectors.to_le_bytes());
    }
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    mbr
}

pub fn parse_mbr_legacyfs_part(sector: &[u8]) -> Option<(u32, u32)> {
    let (entries, ok) = parse_mbr_table(sector);
    if !ok {
        return None;
    }
    for e in entries {
        if e.ptype == MBR_LEGACYFS_TYPE && e.start_lba > 0 && e.sectors >= 1024 {
            return Some((e.start_lba, e.sectors));
        }
    }
    None
}

pub fn mounted_root_device() -> &'static str {
    match *PERSIST_TARGET.lock() {
        Some(t) => t.device_node(),
        None => "ram0",
    }
}

fn set_sys_root_device(dev_node: &str) {
    let mut st = SYS_STATE.lock();
    st.ensure_init();
    if let Some(m) = st.mounts.iter_mut().find(|m| m.mountpoint == "/") {
        m.device = String::from(dev_node);
        m.options = String::from("rw,noatime,lgfs,persistent");
    }
}

pub fn register_mounted_target(target: PersistTarget, entries: &[(String, bool, Vec<u8>)]) {
    *PERSIST_TARGET.lock() = Some(target);
    set_sys_root_device(target.device_node());
    let mut cache = SYNC_CACHE.lock();
    cache.files.clear();
    cache.dirs.clear();
    for (path, is_dir, data) in entries {
        if *is_dir {
            cache.dirs.insert(path.clone());
        } else {
            cache.files.insert(path.clone(), (data.len(), fnv1a_64(data)));
        }
    }
}

fn read_volume_entries<D: BlockDevice>(vol: &LegacyFsVolume<D>) -> Vec<(String, bool, Vec<u8>)> {
    let paths = vol.list_paths();
    let mut out = Vec::with_capacity(paths.len());
    for (path, _sz, is_dir) in paths {
        if is_dir {
            out.push((path, true, Vec::new()));
        } else if let Ok(data) = vol.read_file(&path) {
            out.push((path, false, data));
        }
    }
    out
}

fn hydrate_vfs_from_disk(target: PersistTarget, disk_entries: Vec<(String, bool, Vec<u8>)>) {
    {
        let mut cache = SYNC_CACHE.lock();
        cache.files.clear();
        cache.dirs.clear();
        for (path, is_dir, data) in &disk_entries {
            if *is_dir {
                cache.dirs.insert(path.clone());
            } else {
                cache.files.insert(path.clone(), (data.len(), fnv1a_64(data)));
            }
        }
    }

    {
        let mut vfs = VFS.lock();
        for (path, is_dir, data) in disk_entries {
            if is_dir {
                if !vfs.exists(&path) {
                    vfs.mkdir(&path);
                }
            } else {
                // Keep freshly loaded Limine .rpkg/.kl system bundles intact unless missing
                if (path.starts_with("/pkg/") || path.starts_with("/lib/")) && vfs.exists(&path) {
                    continue;
                }
                vfs.write(&path, data);
            }
        }
    }

    *PERSIST_TARGET.lock() = Some(target);
    set_sys_root_device(target.device_node());
}

/// Probes AHCI SATA and NVMe drives at boot for an MBR `0x4C` LegacyFS root partition.
/// When found and verified, hydrates the VFS from disk and registers incremental sync.
pub fn init_and_mount_persistent_root() -> Option<&'static str> {
    let devs = unsafe { scan_pci() };
    for d in &devs {
        if !legacy_drv_ahci::drv_ahci_match(d.class_code, d.subclass, d.prog_if) || d.bar5_phys == 0 {
            continue;
        }
        unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
        let Some(abar) = (unsafe { map_mmio_pages(d.bar5_phys, 2) }) else {
            continue;
        };
        let info = unsafe { probe_ahci_abar(abar) };
        let ports = unsafe { probe_ahci_ports(abar, info.ports_implemented_mask) };
        for p in ports {
            if p.kind != AhciDeviceKind::SataDisk {
                continue;
            }
            let Some((dma_phys, dma_virt)) = alloc_dma_page() else {
                continue;
            };
            let id_res = unsafe { probe_ahci_port_identify(abar, p.port, false, dma_virt, dma_phys) };
            let mbr_res = if id_res.is_ok() {
                unsafe { ahci_read_sectors(abar, p.port, 0, 1, dma_virt, dma_phys) }
            } else {
                Err("identify failed")
            };
            free_dma_page(dma_phys);

            let Ok(sec0) = mbr_res else { continue };
            let Some((part_start_512, part_secs_512)) = parse_mbr_legacyfs_part(&sec0) else {
                continue;
            };
            let disk_sectors = id_res
                .ok()
                .and_then(|sec| parse_ata_identify(&sec))
                .map(|id| id.size_mib.saturating_mul(2048))
                .unwrap_or(u64::MAX);
            if (part_start_512 as u64) >= disk_sectors {
                continue;
            }
            let avail_secs = (part_secs_512 as u64).min(disk_sectors - part_start_512 as u64);
            let total_blocks = (avail_secs / 8).min(16_384).max(128) as u32;
            let Some(dev) = AhciPartitionDev::open(d.bar5_phys, p.port, part_start_512 as u64, total_blocks) else {
                continue;
            };
            if let Ok(vol) = LegacyFsVolume::mount(dev) {
                let rep = vol.fsck();
                if rep.superblock_crc_ok {
                    let target = PersistTarget::Ahci {
                        abar_phys: d.bar5_phys,
                        port: p.port,
                        part_start_sector: part_start_512 as u64,
                        total_blocks,
                    };
                    let entries = read_volume_entries(&vol);
                    drop(vol);
                    hydrate_vfs_from_disk(target, entries);
                    return Some(target.device_node());
                }
            }
        }
    }

    crate::nvme::init();
    if let Some(ni) = crate::nvme::info() {
        if (ni.bytes >> 20) >= 16 && (ni.block_size == 512 || ni.block_size == 4096) {
            let mut lba0 = vec![0u8; ni.block_size as usize];
            if crate::nvme::read(0, &mut lba0).is_ok() {
                if let Some((part_start_512, part_secs_512)) = parse_mbr_legacyfs_part(&lba0) {
                    let bs = ni.block_size as u64;
                    let start_bytes = (part_start_512 as u64) * 512;
                    if start_bytes % bs == 0 && start_bytes < ni.bytes {
                        let part_start_lba = start_bytes / bs;
                        let part_bytes = ((part_secs_512 as u64) * 512).min(ni.bytes - start_bytes);
                        let total_blocks = (part_bytes / BLOCK_SIZE as u64).min(16_384).max(128) as u32;
                        let dev = NvmePartitionDev::new(part_start_lba, ni.block_size, total_blocks);
                        if let Ok(vol) = LegacyFsVolume::mount(dev) {
                            let rep = vol.fsck();
                            if rep.superblock_crc_ok {
                                let target = PersistTarget::Nvme {
                                    part_start_lba,
                                    ns_block_size: ni.block_size,
                                    total_blocks,
                                };
                                let entries = read_volume_entries(&vol);
                                drop(vol);
                                hydrate_vfs_from_disk(target, entries);
                                return Some(target.device_node());
                            }
                        }
                    }
                }
            }
        }
    }

    let ata_disks = unsafe { probe_ata_disks() };
    for disk in ata_disks {
        if disk.info.size_mib < 16 {
            continue;
        }
        let mut sec0 = [0u8; 512];
        if unsafe { ata_read_sectors(disk.io_base, disk.slave, 0, 1, &mut sec0) }.is_err() {
            continue;
        }
        let Some((part_start_512, part_secs_512)) = parse_mbr_legacyfs_part(&sec0) else {
            continue;
        };
        if (part_start_512 as u64) >= disk.info.sectors {
            continue;
        }
        let avail_secs = (part_secs_512 as u64).min(disk.info.sectors - part_start_512 as u64);
        let total_blocks = (avail_secs / 8).min(16_384).max(128) as u32;
        let dev = AtaPartitionDev::new(disk.io_base, disk.slave, part_start_512 as u64, total_blocks);
        if let Ok(vol) = LegacyFsVolume::mount(dev) {
            let rep = vol.fsck();
            if rep.superblock_crc_ok {
                let target = PersistTarget::Ata {
                    io_base: disk.io_base,
                    slave: disk.slave,
                    part_start_sector: part_start_512 as u64,
                    total_blocks,
                };
                let entries = read_volume_entries(&vol);
                drop(vol);
                hydrate_vfs_from_disk(target, entries);
                return Some(target.device_node());
            }
        }
    }

    None
}

fn sync_volume<D: BlockDevice>(
    vol: &mut LegacyFsVolume<D>,
    entries: &[(String, bool, Vec<u8>, u64)],
    prev_files: &BTreeMap<String, (usize, u64)>,
    prev_dirs: &BTreeSet<String>,
) -> Result<(usize, BTreeMap<String, (usize, u64)>, BTreeSet<String>), &'static str> {
    let tick = KERNEL_TICKS.load(Ordering::Relaxed);
    let mut keep_paths = BTreeSet::new();
    for (p, _, _, _) in entries {
        keep_paths.insert(p.clone());
    }

    // Check if any cached entry was removed from VFS or if anything actually changed.
    let mut dirty = false;
    for old_f in prev_files.keys() {
        if !keep_paths.contains(old_f) {
            dirty = true;
            break;
        }
    }
    if !dirty {
        for old_d in prev_dirs {
            if !keep_paths.contains(old_d) {
                dirty = true;
                break;
            }
        }
    }
    if !dirty {
        for (p, is_dir, data, hash) in entries {
            if *is_dir {
                if !prev_dirs.contains(p) {
                    dirty = true;
                    break;
                }
            } else if prev_files.get(p) != Some(&(data.len(), *hash)) {
                dirty = true;
                break;
            }
        }
    }

    if !dirty {
        return Ok((0, prev_files.clone(), prev_dirs.clone()));
    }

    // Remove paths on disk that are no longer in the VFS snapshot (files first, then deepest dirs).
    let disk_paths = vol.list_paths();
    let mut disk_files = Vec::new();
    let mut disk_dirs = Vec::new();
    for (p, _, is_dir) in disk_paths {
        if !keep_paths.contains(&p) {
            if is_dir {
                disk_dirs.push(p);
            } else {
                disk_files.push(p);
            }
        }
    }
    for p in disk_files {
        let _ = vol.remove(&p);
    }
    disk_dirs.sort_by(|a, b| b.len().cmp(&a.len()));
    for p in disk_dirs {
        let _ = vol.remove(&p);
    }

    let mut written = 0usize;
    let mut next_files = BTreeMap::new();
    let mut next_dirs = BTreeSet::new();

    for (p, is_dir, _, _) in entries {
        if *is_dir {
            if !prev_dirs.contains(p) || vol.stat(p).is_none() {
                vol.mkdir(p, tick).map_err(|e| e.as_str())?;
            }
            next_dirs.insert(p.clone());
        }
    }
    for (p, is_dir, data, hash) in entries {
        if !*is_dir {
            let need_write = prev_files.get(p) != Some(&(data.len(), *hash)) || vol.stat(p).is_none();
            if need_write {
                vol.write_file(p, data, tick).map_err(|e| e.as_str())?;
                written += 1;
            }
            next_files.insert(p.clone(), (data.len(), *hash));
        }
    }

    Ok((written, next_files, next_dirs))
}

/// Incrementally flushes modified/deleted VFS entries to the mounted persistent disk partition.
/// Safe when running live on `ram0` (returns `Ok(0)` immediately). Must NOT be called while holding `VFS`.
pub fn sync_vfs() -> Result<usize, &'static str> {
    let Some(target) = *PERSIST_TARGET.lock() else {
        return Ok(0);
    };

    let entries: Vec<(String, bool, Vec<u8>, u64)> = {
        let vfs = VFS.lock();
        let list = vfs.list_entries();
        let mut snap = Vec::with_capacity(list.len());
        for (path, _, is_dir) in list {
            if is_dir {
                snap.push((path, true, Vec::new(), 0));
            } else {
                let data = vfs.read(&path).unwrap_or_default();
                let h = fnv1a_64(&data);
                snap.push((path, false, data, h));
            }
        }
        snap
    };

    let (prev_files, prev_dirs) = {
        let c = SYNC_CACHE.lock();
        (c.files.clone(), c.dirs.clone())
    };

    let res = match target {
        PersistTarget::Ahci {
            abar_phys,
            port,
            part_start_sector,
            total_blocks,
        } => {
            let dev = AhciPartitionDev::open(abar_phys, port, part_start_sector, total_blocks)
                .ok_or("cannot open AHCI partition device")?;
            let mut vol = LegacyFsVolume::mount(dev).map_err(|e| e.as_str())?;
            sync_volume(&mut vol, &entries, &prev_files, &prev_dirs)?
        }
        PersistTarget::Nvme {
            part_start_lba,
            ns_block_size,
            total_blocks,
        } => {
            let dev = NvmePartitionDev::new(part_start_lba, ns_block_size, total_blocks);
            let mut vol = LegacyFsVolume::mount(dev).map_err(|e| e.as_str())?;
            let out = sync_volume(&mut vol, &entries, &prev_files, &prev_dirs)?;
            if out.0 > 0 {
                let _ = crate::nvme::flush();
            }
            out
        }
        PersistTarget::Ata {
            io_base,
            slave,
            part_start_sector,
            total_blocks,
        } => {
            let dev = AtaPartitionDev::new(io_base, slave, part_start_sector, total_blocks);
            let mut vol = LegacyFsVolume::mount(dev).map_err(|e| e.as_str())?;
            sync_volume(&mut vol, &entries, &prev_files, &prev_dirs)?
        }
    };

    let (written, next_files, next_dirs) = res;
    if written > 0 || next_files != prev_files || next_dirs != prev_dirs {
        let mut c = SYNC_CACHE.lock();
        c.files = next_files;
        c.dirs = next_dirs;
    }
    Ok(written)
}
