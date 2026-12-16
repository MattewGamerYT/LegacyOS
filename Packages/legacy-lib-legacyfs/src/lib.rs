#![no_std]

//! LegacyOS Native Block-Backed Filesystem (`liblegacy_legacyfs.kl`).
//! Implements the `LGFS` on-disk / block-device format with 4 KiB blocks,
//! CRC32-verified superblock & file payloads, allocation bitmap, 128-byte inodes,
//! 64-byte directory entries, single-indirect block pointers, and real `fsck`.

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use legacy_lib_archive::crc32_ieee;

pub const LEGACYFS_MAGIC: [u8; 4] = *b"LGFS";
pub const LEGACYFS_VERSION: u32 = 1;
pub const LEGACYFS_ABI_VERSION: u32 = 0x0001_0000;
pub const BLOCK_SIZE: usize = 4096;
pub const DIRECT_BLOCKS: usize = 10;
pub const PTRS_PER_BLOCK: usize = BLOCK_SIZE / 4; // 1024
pub const MAX_FILE_BLOCKS: usize = DIRECT_BLOCKS + PTRS_PER_BLOCK; // 1034 (~4.04 MiB)
pub const INODE_SIZE: usize = 128;
pub const INODES_PER_BLOCK: usize = BLOCK_SIZE / INODE_SIZE; // 32
pub const DIR_ENTRY_SIZE: usize = 64;
pub const DIR_ENTRIES_PER_BLOCK: usize = BLOCK_SIZE / DIR_ENTRY_SIZE; // 64
pub const DEFAULT_TOTAL_BLOCKS: u32 = 4096; // 16 MiB addressable sparse block volume
pub const DEFAULT_MAX_INODES: u32 = 1024;   // 32 inode blocks

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyFsError {
    IoOutOfRange,
    BadMagic,
    BadChecksum,
    NotFound,
    AlreadyExists,
    NotDirectory,
    IsDirectory,
    DirectoryNotEmpty,
    NoSpace,
    NoInodes,
    NameTooLong,
    FileTooLarge,
    InvalidPath,
}

impl LegacyFsError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IoOutOfRange => "block LBA out of range",
            Self::BadMagic => "invalid LegacyFS LGFS magic",
            Self::BadChecksum => "LegacyFS CRC32 checksum mismatch",
            Self::NotFound => "no such file or directory",
            Self::AlreadyExists => "file or directory already exists",
            Self::NotDirectory => "path component is not a directory",
            Self::IsDirectory => "target is a directory",
            Self::DirectoryNotEmpty => "directory is not empty",
            Self::NoSpace => "no free LegacyFS data blocks left",
            Self::NoInodes => "no free LegacyFS inodes left",
            Self::NameTooLong => "filename exceeds 56 bytes",
            Self::FileTooLarge => "file exceeds 4 MiB direct+indirect limit",
            Self::InvalidPath => "invalid filesystem path",
        }
    }
}

pub trait BlockDevice {
    fn block_size(&self) -> usize {
        BLOCK_SIZE
    }
    fn total_blocks(&self) -> u32;
    fn read_block(&self, lba: u32, out: &mut [u8; BLOCK_SIZE]) -> Result<(), LegacyFsError>;
    fn write_block(&mut self, lba: u32, data: &[u8; BLOCK_SIZE]) -> Result<(), LegacyFsError>;
    fn read_ops(&self) -> u64 {
        0
    }
    fn write_ops(&self) -> u64 {
        0
    }
    fn allocated_backing_blocks(&self) -> u32 {
        self.total_blocks()
    }
}

#[inline]
fn alloc_block_buf() -> Box<[u8; BLOCK_SIZE]> {
    let boxed: Box<[u8]> = vec![0u8; BLOCK_SIZE].into_boxed_slice();
    core::convert::TryInto::try_into(boxed).unwrap_or_else(|_| unreachable!())
}

/// Sparse 4 KiB LBA-addressed RAM block device implementing `BlockDevice`.
/// Unwritten LBAs read back as zero blocks without pre-allocating full capacity on the kernel heap.
pub struct RamBlockDevice {
    total_blocks: u32,
    blocks: BTreeMap<u32, Box<[u8; BLOCK_SIZE]>>,
    reads: AtomicU64,
    writes: AtomicU64,
}

impl RamBlockDevice {
    pub fn new(total_blocks: u32) -> Self {
        Self {
            total_blocks,
            blocks: BTreeMap::new(),
            reads: AtomicU64::new(0),
            writes: AtomicU64::new(0),
        }
    }
}

impl BlockDevice for RamBlockDevice {
    fn total_blocks(&self) -> u32 {
        self.total_blocks
    }

    fn read_block(&self, lba: u32, out: &mut [u8; BLOCK_SIZE]) -> Result<(), LegacyFsError> {
        if lba >= self.total_blocks {
            return Err(LegacyFsError::IoOutOfRange);
        }
        self.reads.fetch_add(1, Ordering::Relaxed);
        if let Some(blk) = self.blocks.get(&lba) {
            out.copy_from_slice(&blk[..]);
        } else {
            out.fill(0);
        }
        Ok(())
    }

    fn write_block(&mut self, lba: u32, data: &[u8; BLOCK_SIZE]) -> Result<(), LegacyFsError> {
        if lba >= self.total_blocks {
            return Err(LegacyFsError::IoOutOfRange);
        }
        self.writes.fetch_add(1, Ordering::Relaxed);
        if data.iter().all(|&b| b == 0) {
            self.blocks.remove(&lba);
            return Ok(());
        }
        if let Some(existing) = self.blocks.get_mut(&lba) {
            existing.copy_from_slice(data);
        } else {
            let mut boxed = alloc_block_buf();
            boxed.copy_from_slice(data);
            self.blocks.insert(lba, boxed);
        }
        Ok(())
    }

    fn read_ops(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }

    fn write_ops(&self) -> u64 {
        self.writes.load(Ordering::Relaxed)
    }

    fn allocated_backing_blocks(&self) -> u32 {
        self.blocks.len() as u32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum InodeKind {
    Free = 0,
    File = 1,
    Directory = 2,
    Symlink = 3,
}

impl InodeKind {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::File,
            2 => Self::Directory,
            3 => Self::Symlink,
            _ => Self::Free,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LegacySuperblock {
    pub magic: [u8; 4],
    pub version: u32,
    pub block_size: u32,
    pub total_blocks: u32,
    pub bitmap_start: u32,
    pub bitmap_blocks: u32,
    pub inode_table_start: u32,
    pub inode_table_blocks: u32,
    pub max_inodes: u32,
    pub data_start: u32,
    pub free_blocks: u32,
    pub free_inodes: u32,
    pub root_inode: u32,
    pub mount_count: u32,
    pub label: [u8; 32],
    pub checksum: u32,
}

impl LegacySuperblock {
    fn encode(&self, out: &mut [u8; BLOCK_SIZE]) {
        out.fill(0);
        out[0..4].copy_from_slice(&self.magic);
        out[4..8].copy_from_slice(&self.version.to_le_bytes());
        out[8..12].copy_from_slice(&self.block_size.to_le_bytes());
        out[12..16].copy_from_slice(&self.total_blocks.to_le_bytes());
        out[16..20].copy_from_slice(&self.bitmap_start.to_le_bytes());
        out[20..24].copy_from_slice(&self.bitmap_blocks.to_le_bytes());
        out[24..28].copy_from_slice(&self.inode_table_start.to_le_bytes());
        out[28..32].copy_from_slice(&self.inode_table_blocks.to_le_bytes());
        out[32..36].copy_from_slice(&self.max_inodes.to_le_bytes());
        out[36..40].copy_from_slice(&self.data_start.to_le_bytes());
        out[40..44].copy_from_slice(&self.free_blocks.to_le_bytes());
        out[44..48].copy_from_slice(&self.free_inodes.to_le_bytes());
        out[48..52].copy_from_slice(&self.root_inode.to_le_bytes());
        out[52..56].copy_from_slice(&self.mount_count.to_le_bytes());
        out[56..88].copy_from_slice(&self.label);
        let crc = crc32_ieee(&out[0..88]);
        out[88..92].copy_from_slice(&crc.to_le_bytes());
    }

    fn decode(blk: &[u8; BLOCK_SIZE]) -> Result<Self, LegacyFsError> {
        if blk[0..4] != LEGACYFS_MAGIC {
            return Err(LegacyFsError::BadMagic);
        }
        let u32_at = |off: usize| -> u32 {
            u32::from_le_bytes([blk[off], blk[off + 1], blk[off + 2], blk[off + 3]])
        };
        let expected_crc = crc32_ieee(&blk[0..88]);
        let stored_crc = u32_at(88);
        if expected_crc != stored_crc {
            return Err(LegacyFsError::BadChecksum);
        }
        let mut label = [0u8; 32];
        label.copy_from_slice(&blk[56..88]);
        Ok(Self {
            magic: LEGACYFS_MAGIC,
            version: u32_at(4),
            block_size: u32_at(8),
            total_blocks: u32_at(12),
            bitmap_start: u32_at(16),
            bitmap_blocks: u32_at(20),
            inode_table_start: u32_at(24),
            inode_table_blocks: u32_at(28),
            max_inodes: u32_at(32),
            data_start: u32_at(36),
            free_blocks: u32_at(40),
            free_inodes: u32_at(44),
            root_inode: u32_at(48),
            mount_count: u32_at(52),
            label,
            checksum: stored_crc,
        })
    }

    pub fn label_str(&self) -> &str {
        let len = self.label.iter().position(|&b| b == 0).unwrap_or(self.label.len());
        core::str::from_utf8(&self.label[..len]).unwrap_or("LegacyFS")
    }
}

#[derive(Debug, Clone)]
pub struct LegacyInode {
    pub id: u32,
    pub kind: InodeKind,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub flags: u32,
    pub size: u32,
    pub created_tick: u64,
    pub modified_tick: u64,
    pub owner: [u8; 16],
    pub group: [u8; 16],
    pub direct: [u32; DIRECT_BLOCKS],
    pub indirect: u32,
    pub data_crc32: u32,
    pub link_count: u32,
}

impl Default for LegacyInode {
    fn default() -> Self {
        Self {
            id: 0,
            kind: InodeKind::Free,
            mode: 0o644,
            uid: 0,
            gid: 0,
            flags: 0,
            size: 0,
            created_tick: 0,
            modified_tick: 0,
            owner: *b"root\0\0\0\0\0\0\0\0\0\0\0\0",
            group: *b"wheel\0\0\0\0\0\0\0\0\0\0\0",
            direct: [0; DIRECT_BLOCKS],
            indirect: 0,
            data_crc32: 0,
            link_count: 1,
        }
    }
}

impl LegacyInode {
    fn encode(&self, out: &mut [u8]) {
        out[..INODE_SIZE].fill(0);
        out[0..4].copy_from_slice(&self.id.to_le_bytes());
        out[4] = self.kind as u8;
        out[5] = 0;
        out[6..8].copy_from_slice(&self.mode.to_le_bytes());
        out[8..12].copy_from_slice(&self.uid.to_le_bytes());
        out[12..16].copy_from_slice(&self.gid.to_le_bytes());
        out[16..20].copy_from_slice(&self.flags.to_le_bytes());
        out[20..24].copy_from_slice(&self.size.to_le_bytes());
        out[24..32].copy_from_slice(&self.created_tick.to_le_bytes());
        out[32..40].copy_from_slice(&self.modified_tick.to_le_bytes());
        out[40..56].copy_from_slice(&self.owner);
        out[56..72].copy_from_slice(&self.group);
        for i in 0..DIRECT_BLOCKS {
            let off = 72 + i * 4;
            out[off..off + 4].copy_from_slice(&self.direct[i].to_le_bytes());
        }
        out[112..116].copy_from_slice(&self.indirect.to_le_bytes());
        out[116..120].copy_from_slice(&self.data_crc32.to_le_bytes());
        out[120..124].copy_from_slice(&self.link_count.to_le_bytes());
    }

    fn decode(src: &[u8]) -> Self {
        let u32_at = |off: usize| -> u32 {
            u32::from_le_bytes([src[off], src[off + 1], src[off + 2], src[off + 3]])
        };
        let u64_at = |off: usize| -> u64 {
            u64::from_le_bytes([
                src[off],
                src[off + 1],
                src[off + 2],
                src[off + 3],
                src[off + 4],
                src[off + 5],
                src[off + 6],
                src[off + 7],
            ])
        };
        let mut owner = [0u8; 16];
        let mut group = [0u8; 16];
        owner.copy_from_slice(&src[40..56]);
        group.copy_from_slice(&src[56..72]);
        let mut direct = [0u32; DIRECT_BLOCKS];
        for (i, slot) in direct.iter_mut().enumerate() {
            *slot = u32_at(72 + i * 4);
        }
        Self {
            id: u32_at(0),
            kind: InodeKind::from_u8(src[4]),
            mode: u16::from_le_bytes([src[6], src[7]]),
            uid: u32_at(8),
            gid: u32_at(12),
            flags: u32_at(16),
            size: u32_at(20),
            created_tick: u64_at(24),
            modified_tick: u64_at(32),
            owner,
            group,
            direct,
            indirect: u32_at(112),
            data_crc32: u32_at(116),
            link_count: u32_at(120),
        }
    }

    pub fn owner_str(&self) -> String {
        let len = self.owner.iter().position(|&b| b == 0).unwrap_or(self.owner.len());
        String::from(core::str::from_utf8(&self.owner[..len]).unwrap_or("root"))
    }

    pub fn group_str(&self) -> String {
        let len = self.group.iter().position(|&b| b == 0).unwrap_or(self.group.len());
        String::from(core::str::from_utf8(&self.group[..len]).unwrap_or("wheel"))
    }

    fn set_owner(&mut self, s: &str) {
        self.owner.fill(0);
        let b = s.as_bytes();
        let n = b.len().min(self.owner.len() - 1);
        self.owner[..n].copy_from_slice(&b[..n]);
    }

    fn set_group(&mut self, s: &str) {
        self.group.fill(0);
        let b = s.as_bytes();
        let n = b.len().min(self.group.len() - 1);
        self.group[..n].copy_from_slice(&b[..n]);
    }
}

#[derive(Debug, Clone)]
pub struct LegacyDirEntry {
    pub inode_id: u32,
    pub kind: InodeKind,
    pub name_len: u8,
    pub name: [u8; 56],
}

impl LegacyDirEntry {
    fn encode(&self, out: &mut [u8]) {
        out[..DIR_ENTRY_SIZE].fill(0);
        out[0..4].copy_from_slice(&self.inode_id.to_le_bytes());
        out[4] = self.kind as u8;
        out[5] = self.name_len;
        out[8..64].copy_from_slice(&self.name);
    }

    fn decode(src: &[u8]) -> Self {
        let mut name = [0u8; 56];
        name.copy_from_slice(&src[8..64]);
        Self {
            inode_id: u32::from_le_bytes([src[0], src[1], src[2], src[3]]),
            kind: InodeKind::from_u8(src[4]),
            name_len: src[5],
            name,
        }
    }

    fn name_str(&self) -> &str {
        let n = (self.name_len as usize).min(self.name.len());
        core::str::from_utf8(&self.name[..n]).unwrap_or("")
    }
}

#[derive(Debug, Clone)]
pub struct LegacyStat {
    pub inode_id: u32,
    pub kind: InodeKind,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub owner: String,
    pub group: String,
    pub flags: u32,
    pub size: u32,
    pub blocks_used: u32,
    pub data_crc32: u32,
    pub created_tick: u64,
    pub modified_tick: u64,
}

#[derive(Debug, Clone)]
pub struct LegacyFsStats {
    pub label: String,
    pub block_size: u32,
    pub total_blocks: u32,
    pub used_blocks: u32,
    pub free_blocks: u32,
    pub data_start: u32,
    pub max_inodes: u32,
    pub used_inodes: u32,
    pub free_inodes: u32,
    pub mount_count: u32,
    pub read_ops: u64,
    pub write_ops: u64,
    pub backing_blocks_allocated: u32,
}

#[derive(Debug, Clone)]
pub struct LegacyFsckReport {
    pub valid: bool,
    pub superblock_crc_ok: bool,
    pub checked_inodes: u32,
    pub checked_files: u32,
    pub checked_blocks: u32,
    pub free_blocks_bitmap: u32,
    pub free_blocks_superblock: u32,
    pub crc_mismatches: u32,
    pub errors: Vec<String>,
}

pub struct LegacyFsVolume<D: BlockDevice> {
    dev: D,
    sb: LegacySuperblock,
}

impl<D: BlockDevice> LegacyFsVolume<D> {
    pub fn mkfs(mut dev: D, label: &str, max_inodes: u32) -> Result<Self, LegacyFsError> {
        let total_blocks = dev.total_blocks();
        let bitmap_blocks = ((total_blocks as usize + (BLOCK_SIZE * 8 - 1)) / (BLOCK_SIZE * 8)) as u32;
        let inode_blocks = ((max_inodes as usize + INODES_PER_BLOCK - 1) / INODES_PER_BLOCK) as u32;
        let bitmap_start = 1;
        let inode_table_start = bitmap_start + bitmap_blocks;
        let data_start = inode_table_start + inode_blocks;
        if total_blocks <= data_start + 8 {
            return Err(LegacyFsError::NoSpace);
        }

        let mut lbl = [0u8; 32];
        let lb = label.as_bytes();
        let ln = lb.len().min(31);
        lbl[..ln].copy_from_slice(&lb[..ln]);

        let sb = LegacySuperblock {
            magic: LEGACYFS_MAGIC,
            version: LEGACYFS_VERSION,
            block_size: BLOCK_SIZE as u32,
            total_blocks,
            bitmap_start,
            bitmap_blocks,
            inode_table_start,
            inode_table_blocks: inode_blocks,
            max_inodes,
            data_start,
            free_blocks: total_blocks - data_start,
            free_inodes: max_inodes - 1, // inode 1 = root "/"
            root_inode: 1,
            mount_count: 1,
            label: lbl,
            checksum: 0,
        };

        let mut blk = alloc_block_buf();
        // Zero bitmap + inode blocks
        for lba in bitmap_start..data_start {
            dev.write_block(lba, &blk)?;
        }

        // Mark metadata blocks 0..data_start in bitmap
        for lba in 0..data_start {
            let bit_idx = (lba as usize) % (BLOCK_SIZE * 8);
            blk[bit_idx / 8] |= 1 << (bit_idx % 8);
            if lba + 1 == data_start || ((lba as usize + 1) % (BLOCK_SIZE * 8) == 0) {
                let bmp_lba = bitmap_start + (lba / (BLOCK_SIZE * 8) as u32);
                dev.write_block(bmp_lba, &blk)?;
                blk.fill(0);
            }
        }

        sb.encode(&mut blk);
        dev.write_block(0, &blk)?;

        let mut vol = Self { dev, sb };
        let mut root = LegacyInode::default();
        root.id = 1;
        root.kind = InodeKind::Directory;
        root.mode = 0o755;
        vol.write_inode(&root)?;
        Ok(vol)
    }

    pub fn mount(mut dev: D) -> Result<Self, LegacyFsError> {
        let mut blk = alloc_block_buf();
        dev.read_block(0, &mut blk)?;
        let mut sb = LegacySuperblock::decode(&blk)?;
        sb.mount_count = sb.mount_count.saturating_add(1);
        sb.encode(&mut blk);
        dev.write_block(0, &blk)?;
        Ok(Self { dev, sb })
    }

    pub fn device(&self) -> &D {
        &self.dev
    }

    fn flush_superblock(&mut self) -> Result<(), LegacyFsError> {
        let mut blk = alloc_block_buf();
        self.sb.encode(&mut blk);
        self.dev.write_block(0, &blk)
    }

    fn read_inode(&self, id: u32) -> Result<LegacyInode, LegacyFsError> {
        if id == 0 || id >= self.sb.max_inodes {
            return Err(LegacyFsError::NotFound);
        }
        let blk_idx = self.sb.inode_table_start + id / (INODES_PER_BLOCK as u32);
        let slot = (id as usize) % INODES_PER_BLOCK;
        let mut blk = alloc_block_buf();
        self.dev.read_block(blk_idx, &mut blk)?;
        let off = slot * INODE_SIZE;
        Ok(LegacyInode::decode(&blk[off..off + INODE_SIZE]))
    }

    fn write_inode(&mut self, inode: &LegacyInode) -> Result<(), LegacyFsError> {
        if inode.id == 0 || inode.id >= self.sb.max_inodes {
            return Err(LegacyFsError::NoInodes);
        }
        let blk_idx = self.sb.inode_table_start + inode.id / (INODES_PER_BLOCK as u32);
        let slot = (inode.id as usize) % INODES_PER_BLOCK;
        let mut blk = alloc_block_buf();
        self.dev.read_block(blk_idx, &mut blk)?;
        let off = slot * INODE_SIZE;
        inode.encode(&mut blk[off..off + INODE_SIZE]);
        self.dev.write_block(blk_idx, &blk)
    }

    fn alloc_inode(&mut self) -> Result<u32, LegacyFsError> {
        let mut blk = alloc_block_buf();
        for blk_rel in 0..self.sb.inode_table_blocks {
            let lba = self.sb.inode_table_start + blk_rel;
            self.dev.read_block(lba, &mut blk)?;
            for slot in 0..INODES_PER_BLOCK {
                let id = blk_rel * (INODES_PER_BLOCK as u32) + (slot as u32);
                if id <= 1 || id >= self.sb.max_inodes {
                    continue;
                }
                let off = slot * INODE_SIZE;
                if blk[off + 4] == InodeKind::Free as u8 {
                    self.sb.free_inodes = self.sb.free_inodes.saturating_sub(1);
                    self.flush_superblock()?;
                    return Ok(id);
                }
            }
        }
        Err(LegacyFsError::NoInodes)
    }

    fn free_inode(&mut self, id: u32) -> Result<(), LegacyFsError> {
        if id <= 1 || id >= self.sb.max_inodes {
            return Ok(());
        }
        let mut empty = LegacyInode::default();
        empty.id = id;
        empty.kind = InodeKind::Free;
        self.write_inode(&empty)?;
        self.sb.free_inodes = self.sb.free_inodes.saturating_add(1);
        self.flush_superblock()
    }

    fn alloc_block(&mut self) -> Result<u32, LegacyFsError> {
        let mut blk = alloc_block_buf();
        let zero = alloc_block_buf();
        for b_idx in 0..self.sb.bitmap_blocks {
            let bmp_lba = self.sb.bitmap_start + b_idx;
            self.dev.read_block(bmp_lba, &mut blk)?;
            for byte_i in 0..BLOCK_SIZE {
                if blk[byte_i] == 0xFF {
                    continue;
                }
                for bit in 0..8u8 {
                    if (blk[byte_i] & (1 << bit)) == 0 {
                        let lba = b_idx * (BLOCK_SIZE as u32 * 8)
                            + (byte_i as u32) * 8
                            + (bit as u32);
                        if lba < self.sb.data_start || lba >= self.sb.total_blocks {
                            continue;
                        }
                        blk[byte_i] |= 1 << bit;
                        self.dev.write_block(bmp_lba, &blk)?;
                        self.dev.write_block(lba, &zero)?;
                        self.sb.free_blocks = self.sb.free_blocks.saturating_sub(1);
                        self.flush_superblock()?;
                        return Ok(lba);
                    }
                }
            }
        }
        Err(LegacyFsError::NoSpace)
    }

    fn free_block(&mut self, lba: u32) -> Result<(), LegacyFsError> {
        if lba < self.sb.data_start || lba >= self.sb.total_blocks {
            return Ok(());
        }
        let bmp_rel = lba / (BLOCK_SIZE as u32 * 8);
        let bit_in_blk = (lba as usize) % (BLOCK_SIZE * 8);
        let bmp_lba = self.sb.bitmap_start + bmp_rel;
        let mut blk = alloc_block_buf();
        self.dev.read_block(bmp_lba, &mut blk)?;
        let mask = 1u8 << (bit_in_blk % 8);
        if (blk[bit_in_blk / 8] & mask) != 0 {
            blk[bit_in_blk / 8] &= !mask;
            self.dev.write_block(bmp_lba, &blk)?;
            let zero = alloc_block_buf();
            self.dev.write_block(lba, &zero)?;
            self.sb.free_blocks = self.sb.free_blocks.saturating_add(1);
            self.flush_superblock()?;
        }
        Ok(())
    }

    fn inode_data_blocks(&self, inode: &LegacyInode) -> Result<Vec<u32>, LegacyFsError> {
        let mut list = Vec::new();
        for &b in &inode.direct {
            if b != 0 {
                list.push(b);
            }
        }
        if inode.indirect != 0 {
            let mut ind = alloc_block_buf();
            self.dev.read_block(inode.indirect, &mut ind)?;
            for i in 0..PTRS_PER_BLOCK {
                let off = i * 4;
                let b = u32::from_le_bytes([ind[off], ind[off + 1], ind[off + 2], ind[off + 3]]);
                if b != 0 {
                    list.push(b);
                }
            }
        }
        Ok(list)
    }

    fn release_inode_blocks(&mut self, inode: &mut LegacyInode) -> Result<(), LegacyFsError> {
        for slot in inode.direct.iter_mut() {
            if *slot != 0 {
                let b = *slot;
                *slot = 0;
                self.free_block(b)?;
            }
        }
        if inode.indirect != 0 {
            let ind_lba = inode.indirect;
            let mut ind = alloc_block_buf();
            self.dev.read_block(ind_lba, &mut ind)?;
            for i in 0..PTRS_PER_BLOCK {
                let off = i * 4;
                let b = u32::from_le_bytes([ind[off], ind[off + 1], ind[off + 2], ind[off + 3]]);
                if b != 0 {
                    self.free_block(b)?;
                }
            }
            inode.indirect = 0;
            self.free_block(ind_lba)?;
        }
        Ok(())
    }

    fn split_path(path: &str) -> Vec<&str> {
        let mut parts = Vec::new();
        for seg in path.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        parts
    }

    fn read_dir_entries(&self, dir_inode: &LegacyInode) -> Result<Vec<LegacyDirEntry>, LegacyFsError> {
        if dir_inode.kind != InodeKind::Directory {
            return Err(LegacyFsError::NotDirectory);
        }
        let blocks = self.inode_data_blocks(dir_inode)?;
        let mut entries = Vec::new();
        let mut blk = alloc_block_buf();
        for lba in blocks {
            self.dev.read_block(lba, &mut blk)?;
            for slot in 0..DIR_ENTRIES_PER_BLOCK {
                let off = slot * DIR_ENTRY_SIZE;
                let de = LegacyDirEntry::decode(&blk[off..off + DIR_ENTRY_SIZE]);
                if de.inode_id != 0 {
                    entries.push(de);
                }
            }
        }
        Ok(entries)
    }

    fn add_dir_entry(
        &mut self,
        dir_id: u32,
        name: &str,
        target_id: u32,
        kind: InodeKind,
    ) -> Result<(), LegacyFsError> {
        if name.is_empty() || name.len() > 56 {
            return Err(LegacyFsError::NameTooLong);
        }
        let mut dir_inode = self.read_inode(dir_id)?;
        if dir_inode.kind != InodeKind::Directory {
            return Err(LegacyFsError::NotDirectory);
        }

        let mut new_de = LegacyDirEntry {
            inode_id: target_id,
            kind,
            name_len: name.len() as u8,
            name: [0u8; 56],
        };
        new_de.name[..name.len()].copy_from_slice(name.as_bytes());

        let existing_blocks = self.inode_data_blocks(&dir_inode)?;
        let mut blk = alloc_block_buf();
        for lba in existing_blocks {
            self.dev.read_block(lba, &mut blk)?;
            for slot in 0..DIR_ENTRIES_PER_BLOCK {
                let off = slot * DIR_ENTRY_SIZE;
                let cur_id =
                    u32::from_le_bytes([blk[off], blk[off + 1], blk[off + 2], blk[off + 3]]);
                if cur_id == 0 {
                    new_de.encode(&mut blk[off..off + DIR_ENTRY_SIZE]);
                    self.dev.write_block(lba, &blk)?;
                    dir_inode.size = dir_inode.size.saturating_add(DIR_ENTRY_SIZE as u32);
                    return self.write_inode(&dir_inode);
                }
            }
        }

        // Allocate a new block for this directory
        let new_lba = self.alloc_block()?;
        blk.fill(0);
        new_de.encode(&mut blk[0..DIR_ENTRY_SIZE]);
        self.dev.write_block(new_lba, &blk)?;

        let mut attached = false;
        for slot in dir_inode.direct.iter_mut() {
            if *slot == 0 {
                *slot = new_lba;
                attached = true;
                break;
            }
        }
        if !attached {
            if dir_inode.indirect == 0 {
                dir_inode.indirect = self.alloc_block()?;
            }
            let mut ind = alloc_block_buf();
            self.dev.read_block(dir_inode.indirect, &mut ind)?;
            for i in 0..PTRS_PER_BLOCK {
                let off = i * 4;
                let ptr = u32::from_le_bytes([ind[off], ind[off + 1], ind[off + 2], ind[off + 3]]);
                if ptr == 0 {
                    ind[off..off + 4].copy_from_slice(&new_lba.to_le_bytes());
                    self.dev.write_block(dir_inode.indirect, &ind)?;
                    attached = true;
                    break;
                }
            }
        }
        if !attached {
            let _ = self.free_block(new_lba);
            return Err(LegacyFsError::NoSpace);
        }
        dir_inode.size = dir_inode.size.saturating_add(DIR_ENTRY_SIZE as u32);
        self.write_inode(&dir_inode)
    }

    fn remove_dir_entry(&mut self, dir_id: u32, name: &str) -> Result<bool, LegacyFsError> {
        let mut dir_inode = self.read_inode(dir_id)?;
        if dir_inode.kind != InodeKind::Directory {
            return Err(LegacyFsError::NotDirectory);
        }
        let blocks = self.inode_data_blocks(&dir_inode)?;
        let mut blk = alloc_block_buf();
        for lba in blocks {
            self.dev.read_block(lba, &mut blk)?;
            for slot in 0..DIR_ENTRIES_PER_BLOCK {
                let off = slot * DIR_ENTRY_SIZE;
                let de = LegacyDirEntry::decode(&blk[off..off + DIR_ENTRY_SIZE]);
                if de.inode_id != 0 && de.name_str() == name {
                    blk[off..off + DIR_ENTRY_SIZE].fill(0);
                    self.dev.write_block(lba, &blk)?;
                    dir_inode.size = dir_inode.size.saturating_sub(DIR_ENTRY_SIZE as u32);
                    self.write_inode(&dir_inode)?;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn resolve_path(&self, path: &str) -> Result<u32, LegacyFsError> {
        let parts = Self::split_path(path);
        let mut cur_id = self.sb.root_inode;
        for part in parts {
            let cur_inode = self.read_inode(cur_id)?;
            if cur_inode.kind != InodeKind::Directory {
                return Err(LegacyFsError::NotDirectory);
            }
            let entries = self.read_dir_entries(&cur_inode)?;
            let found = entries.into_iter().find(|e| e.name_str() == part);
            match found {
                Some(de) => cur_id = de.inode_id,
                None => return Err(LegacyFsError::NotFound),
            }
        }
        Ok(cur_id)
    }

    fn ensure_parent_dir(&mut self, parts: &[&str], tick: u64) -> Result<u32, LegacyFsError> {
        let mut cur_id = self.sb.root_inode;
        for &part in parts {
            let cur_inode = self.read_inode(cur_id)?;
            if cur_inode.kind != InodeKind::Directory {
                return Err(LegacyFsError::NotDirectory);
            }
            let entries = self.read_dir_entries(&cur_inode)?;
            if let Some(de) = entries.into_iter().find(|e| e.name_str() == part) {
                cur_id = de.inode_id;
            } else {
                let child_id = self.alloc_inode()?;
                let mut child = LegacyInode::default();
                child.id = child_id;
                child.kind = InodeKind::Directory;
                child.mode = 0o755;
                child.created_tick = tick;
                child.modified_tick = tick;
                self.write_inode(&child)?;
                self.add_dir_entry(cur_id, part, child_id, InodeKind::Directory)?;
                cur_id = child_id;
            }
        }
        Ok(cur_id)
    }

    pub fn mkdir(&mut self, path: &str, tick: u64) -> Result<u32, LegacyFsError> {
        let parts = Self::split_path(path);
        if parts.is_empty() {
            return Ok(self.sb.root_inode);
        }
        self.ensure_parent_dir(&parts, tick)
    }

    pub fn write_file(&mut self, path: &str, data: &[u8], tick: u64) -> Result<u32, LegacyFsError> {
        let parts = Self::split_path(path);
        if parts.is_empty() {
            return Err(LegacyFsError::InvalidPath);
        }
        let needed_blocks = (data.len() + BLOCK_SIZE - 1) / BLOCK_SIZE;
        if needed_blocks > MAX_FILE_BLOCKS {
            return Err(LegacyFsError::FileTooLarge);
        }

        let parent_id = self.ensure_parent_dir(&parts[..parts.len() - 1], tick)?;
        let name = parts[parts.len() - 1];
        if name.len() > 56 {
            return Err(LegacyFsError::NameTooLong);
        }

        let existing = {
            let parent_inode = self.read_inode(parent_id)?;
            self.read_dir_entries(&parent_inode)?
                .into_iter()
                .find(|e| e.name_str() == name)
        };

        let mut inode = if let Some(de) = existing {
            let mut cur = self.read_inode(de.inode_id)?;
            if cur.kind == InodeKind::Directory {
                return Err(LegacyFsError::IsDirectory);
            }
            self.release_inode_blocks(&mut cur)?;
            cur
        } else {
            let id = self.alloc_inode()?;
            let mut fresh = LegacyInode::default();
            fresh.id = id;
            fresh.kind = InodeKind::File;
            fresh.mode = if path.starts_with("/bin/") || path.ends_with(".ex") {
                0o755
            } else if path == "/etc/shadow" {
                0o600
            } else {
                0o644
            };
            fresh.created_tick = tick;
            self.write_inode(&fresh)?;
            self.add_dir_entry(parent_id, name, id, InodeKind::File)?;
            fresh
        };

        let mut allocated = Vec::with_capacity(needed_blocks);
        let mut blk = alloc_block_buf();
        for chunk_idx in 0..needed_blocks {
            let start = chunk_idx * BLOCK_SIZE;
            let end = (start + BLOCK_SIZE).min(data.len());
            let lba = self.alloc_block()?;
            blk.fill(0);
            blk[..end - start].copy_from_slice(&data[start..end]);
            self.dev.write_block(lba, &blk)?;
            allocated.push(lba);
        }

        inode.direct = [0; DIRECT_BLOCKS];
        inode.indirect = 0;
        for (i, &lba) in allocated.iter().take(DIRECT_BLOCKS).enumerate() {
            inode.direct[i] = lba;
        }
        if allocated.len() > DIRECT_BLOCKS {
            let ind_lba = self.alloc_block()?;
            let mut ind = alloc_block_buf();
            for (idx, &lba) in allocated[DIRECT_BLOCKS..].iter().enumerate() {
                let off = idx * 4;
                ind[off..off + 4].copy_from_slice(&lba.to_le_bytes());
            }
            self.dev.write_block(ind_lba, &ind)?;
            inode.indirect = ind_lba;
        }

        inode.size = data.len() as u32;
        inode.modified_tick = tick;
        inode.data_crc32 = crc32_ieee(data);
        self.write_inode(&inode)?;
        Ok(inode.id)
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>, LegacyFsError> {
        let id = self.resolve_path(path)?;
        let inode = self.read_inode(id)?;
        if inode.kind == InodeKind::Directory {
            return Err(LegacyFsError::IsDirectory);
        }
        let blocks = self.inode_data_blocks(&inode)?;
        let total = inode.size as usize;
        let mut out = Vec::with_capacity(total);
        let mut blk = alloc_block_buf();
        let mut remaining = total;
        for lba in blocks {
            if remaining == 0 {
                break;
            }
            self.dev.read_block(lba, &mut blk)?;
            let take = remaining.min(BLOCK_SIZE);
            out.extend_from_slice(&blk[..take]);
            remaining -= take;
        }
        Ok(out)
    }

    pub fn stat(&self, path: &str) -> Option<LegacyStat> {
        let id = self.resolve_path(path).ok()?;
        let inode = self.read_inode(id).ok()?;
        let blocks_used = self
            .inode_data_blocks(&inode)
            .map(|v| v.len() as u32 + if inode.indirect != 0 { 1 } else { 0 })
            .unwrap_or(0);
        Some(LegacyStat {
            inode_id: inode.id,
            kind: inode.kind,
            mode: inode.mode,
            uid: inode.uid,
            gid: inode.gid,
            owner: inode.owner_str(),
            group: inode.group_str(),
            flags: inode.flags,
            size: inode.size,
            blocks_used,
            data_crc32: inode.data_crc32,
            created_tick: inode.created_tick,
            modified_tick: inode.modified_tick,
        })
    }

    pub fn remove(&mut self, path: &str) -> Result<(), LegacyFsError> {
        let parts = Self::split_path(path);
        if parts.is_empty() {
            return Err(LegacyFsError::IsDirectory);
        }
        let id = self.resolve_path(path)?;
        let mut inode = self.read_inode(id)?;
        if inode.kind == InodeKind::Directory {
            let children = self.read_dir_entries(&inode)?;
            if !children.is_empty() {
                return Err(LegacyFsError::DirectoryNotEmpty);
            }
        }
        let parent_path = if parts.len() == 1 {
            String::from("/")
        } else {
            format!("/{}", parts[..parts.len() - 1].join("/"))
        };
        let parent_id = self.resolve_path(&parent_path)?;
        self.remove_dir_entry(parent_id, parts[parts.len() - 1])?;
        self.release_inode_blocks(&mut inode)?;
        self.free_inode(id)
    }

    pub fn rename(&mut self, src: &str, dst: &str, tick: u64) -> Result<(), LegacyFsError> {
        let src_parts = Self::split_path(src);
        let dst_parts = Self::split_path(dst);
        if src_parts.is_empty() || dst_parts.is_empty() {
            return Err(LegacyFsError::InvalidPath);
        }
        let src_id = self.resolve_path(src)?;
        let src_inode = self.read_inode(src_id)?;

        // If destination already exists as a file, remove it first.
        if let Ok(dst_id) = self.resolve_path(dst) {
            if dst_id == src_id {
                return Ok(());
            }
            self.remove(dst)?;
        }

        let src_parent = if src_parts.len() == 1 {
            String::from("/")
        } else {
            format!("/{}", src_parts[..src_parts.len() - 1].join("/"))
        };
        let src_parent_id = self.resolve_path(&src_parent)?;
        let dst_parent_id = self.ensure_parent_dir(&dst_parts[..dst_parts.len() - 1], tick)?;

        self.remove_dir_entry(src_parent_id, src_parts[src_parts.len() - 1])?;
        self.add_dir_entry(
            dst_parent_id,
            dst_parts[dst_parts.len() - 1],
            src_id,
            src_inode.kind,
        )?;
        Ok(())
    }

    pub fn chmod(&mut self, path: &str, mode: u16) -> Result<(), LegacyFsError> {
        let id = self.resolve_path(path)?;
        let mut inode = self.read_inode(id)?;
        inode.mode = mode & 0o7777;
        self.write_inode(&inode)
    }

    pub fn chown(
        &mut self,
        path: &str,
        owner: &str,
        group: Option<&str>,
    ) -> Result<(), LegacyFsError> {
        let id = self.resolve_path(path)?;
        let mut inode = self.read_inode(id)?;
        inode.set_owner(owner);
        if let Some(g) = group {
            inode.set_group(g);
        }
        self.write_inode(&inode)
    }

    pub fn chflags(&mut self, path: &str, flags: u32) -> Result<(), LegacyFsError> {
        let id = self.resolve_path(path)?;
        let mut inode = self.read_inode(id)?;
        inode.flags = flags;
        self.write_inode(&inode)
    }

    pub fn list_paths(&self) -> Vec<(String, usize, bool)> {
        let mut out = Vec::new();
        let Ok(root) = self.read_inode(self.sb.root_inode) else {
            return out;
        };
        self.walk_dir("", &root, &mut out);
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn walk_dir(&self, prefix: &str, dir: &LegacyInode, out: &mut Vec<(String, usize, bool)>) {
        let Ok(entries) = self.read_dir_entries(dir) else {
            return;
        };
        for de in entries {
            let name = de.name_str();
            if name.is_empty() {
                continue;
            }
            let full = format!("{}/{}", prefix, name);
            if let Ok(child) = self.read_inode(de.inode_id) {
                let is_dir = child.kind == InodeKind::Directory;
                let sz = if is_dir { 0 } else { child.size as usize };
                out.push((full.clone(), sz, is_dir));
                if is_dir {
                    self.walk_dir(&full, &child, out);
                }
            }
        }
    }

    pub fn stats(&self) -> LegacyFsStats {
        let used_blocks = self.sb.total_blocks.saturating_sub(self.sb.free_blocks);
        let used_inodes = self.sb.max_inodes.saturating_sub(self.sb.free_inodes);
        LegacyFsStats {
            label: String::from(self.sb.label_str()),
            block_size: self.sb.block_size,
            total_blocks: self.sb.total_blocks,
            used_blocks,
            free_blocks: self.sb.free_blocks,
            data_start: self.sb.data_start,
            max_inodes: self.sb.max_inodes,
            used_inodes,
            free_inodes: self.sb.free_inodes,
            mount_count: self.sb.mount_count,
            read_ops: self.dev.read_ops(),
            write_ops: self.dev.write_ops(),
            backing_blocks_allocated: self.dev.allocated_backing_blocks(),
        }
    }

    pub fn fsck(&self) -> LegacyFsckReport {
        let mut errors = Vec::new();
        let mut sb_blk = alloc_block_buf();
        let superblock_crc_ok = match self.dev.read_block(0, &mut sb_blk) {
            Ok(()) => match LegacySuperblock::decode(&sb_blk) {
                Ok(_) => true,
                Err(e) => {
                    errors.push(format!("superblock error: {}", e.as_str()));
                    false
                }
            },
            Err(e) => {
                errors.push(format!("cannot read LBA 0: {}", e.as_str()));
                false
            }
        };

        let mut seen_blocks = BTreeSet::new();
        for m in 0..self.sb.data_start {
            seen_blocks.insert(m);
        }

        let mut checked_inodes = 0u32;
        let mut checked_files = 0u32;
        let mut crc_mismatches = 0u32;

        let mut stack = vec![(String::from("/"), self.sb.root_inode)];
        let mut visited_inodes = BTreeSet::new();

        while let Some((path, id)) = stack.pop() {
            if !visited_inodes.insert(id) {
                continue;
            }
            checked_inodes += 1;
            let inode = match self.read_inode(id) {
                Ok(i) => i,
                Err(e) => {
                    errors.push(format!("{}: inode {} unreadable ({})", path, id, e.as_str()));
                    continue;
                }
            };
            if inode.indirect != 0 && !seen_blocks.insert(inode.indirect) {
                errors.push(format!("{}: cross-linked indirect block {}", path, inode.indirect));
            }
            if let Ok(blocks) = self.inode_data_blocks(&inode) {
                for b in blocks {
                    if !seen_blocks.insert(b) {
                        errors.push(format!("{}: cross-linked data block {}", path, b));
                    }
                }
            }
            if inode.kind == InodeKind::Directory {
                if let Ok(entries) = self.read_dir_entries(&inode) {
                    for de in entries {
                        let child_path = if path == "/" {
                            format!("/{}", de.name_str())
                        } else {
                            format!("{}/{}", path, de.name_str())
                        };
                        stack.push((child_path, de.inode_id));
                    }
                }
            } else if inode.kind == InodeKind::File {
                checked_files += 1;
                match self.read_file(&path) {
                    Ok(bytes) => {
                        if crc32_ieee(&bytes) != inode.data_crc32 {
                            crc_mismatches += 1;
                            errors.push(format!("{}: payload CRC32 mismatch", path));
                        }
                    }
                    Err(e) => {
                        errors.push(format!("{}: read error ({})", path, e.as_str()));
                    }
                }
            }
        }

        let mut free_bitmap = 0u32;
        let mut bmp_blk = alloc_block_buf();
        for b_idx in 0..self.sb.bitmap_blocks {
            if self.dev.read_block(self.sb.bitmap_start + b_idx, &mut bmp_blk).is_ok() {
                for byte_i in 0..BLOCK_SIZE {
                    for bit in 0..8u8 {
                        let lba = b_idx * (BLOCK_SIZE as u32 * 8)
                            + (byte_i as u32) * 8
                            + (bit as u32);
                        if lba >= self.sb.total_blocks {
                            continue;
                        }
                        if (bmp_blk[byte_i] & (1 << bit)) == 0 {
                            free_bitmap += 1;
                        }
                    }
                }
            }
        }

        if free_bitmap != self.sb.free_blocks {
            errors.push(format!(
                "bitmap free blocks ({}) != superblock free blocks ({})",
                free_bitmap, self.sb.free_blocks
            ));
        }

        LegacyFsckReport {
            valid: superblock_crc_ok && errors.is_empty(),
            superblock_crc_ok,
            checked_inodes,
            checked_files,
            checked_blocks: seen_blocks.len() as u32,
            free_blocks_bitmap: free_bitmap,
            free_blocks_superblock: self.sb.free_blocks,
            crc_mismatches,
            errors,
        }
    }
}

#[no_mangle]
pub extern "C" fn legacyfs_abi_version() -> u32 {
    LEGACYFS_ABI_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_file_dir_rename_fsck() {
        let dev = RamBlockDevice::new(512);
        let mut fs = LegacyFsVolume::mkfs(dev, "testfs", 128).unwrap();
        fs.mkdir("/etc", 1).unwrap();
        fs.write_file("/etc/rc.conf", b"hostname=\"legacyos\"\n", 2).unwrap();
        let data = fs.read_file("/etc/rc.conf").unwrap();
        assert_eq!(data, b"hostname=\"legacyos\"\n");
        let big = vec![0xA5u8; 64 * 1024];
        fs.write_file("/bin/big.ex", &big, 3).unwrap();
        assert_eq!(fs.read_file("/bin/big.ex").unwrap(), big);
        fs.rename("/etc/rc.conf", "/etc/rc.bak", 4).unwrap();
        assert!(fs.read_file("/etc/rc.conf").is_err());
        assert_eq!(fs.read_file("/etc/rc.bak").unwrap(), b"hostname=\"legacyos\"\n");
        let report = fs.fsck();
        assert!(report.valid, "fsck errors: {:?}", report.errors);
    }
}
