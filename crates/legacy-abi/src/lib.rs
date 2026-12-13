#![no_std]

//! LegacyOS Native Binary, Library, and Package ABI (`legacy-abi`).
//!
//! Defines the three foundational LegacyOS file formats:
//! - `.ex`   (`LXEX`): Native x86_64 executable image
//! - `.kl`   (`LXKL`): Native x86_64 shared / kernel library with symbol exports
//! - `.rpkg` (`RPKG`): Native LegacyOS package archive carrying `.ex`, `.kl`, and system files
//!
//! Also defines the Ring-3 -> Ring-0 `syscall` ABI numbers.

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use bitflags::bitflags;

pub const LXEX_MAGIC: [u8; 4] = *b"LXEX";
pub const LXKL_MAGIC: [u8; 4] = *b"LXKL";
pub const RPKG_MAGIC: [u8; 4] = *b"RPKG";

pub const ABI_VERSION_MAJOR: u16 = 1;
pub const ABI_VERSION_MINOR: u16 = 0;
pub const RPKG_FORMAT_VERSION: u16 = 1;
pub const ARCH_X86_64: u16 = 0x8664;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum BinaryKind {
    ExecutableEx = 1,
    LibraryKl = 2,
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct SegmentFlags: u32 {
        const READ      = 1 << 0;
        const WRITE     = 1 << 1;
        const EXECUTE   = 1 << 2;
        const USER      = 1 << 3;
        const ZERO_INIT = 1 << 4;
    }
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct BinaryCapabilities: u32 {
        const NONE          = 0;
        const CONSOLE_IO    = 1 << 0;
        const FRAMEBUFFER   = 1 << 1;
        const STORAGE_IO    = 1 << 2;
        const NET_IO        = 1 << 3;
        const KERNEL_MODULE = 1 << 4;
        const PKG_ADMIN     = 1 << 5;
    }
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct RpkgFlags: u16 {
        const NONE          = 0;
        const CORE_SYSTEM   = 1 << 0;
        const KERNEL_DRIVER = 1 << 1;
        const HAS_CHECKSUMS = 1 << 2;
    }
}

/// Fixed 64-byte header for `.ex` (`LXEX`) and `.kl` (`LXKL`) binaries.
#[derive(Debug, Clone, Copy)]
#[repr(C, packed)]
pub struct LegacyImageHeader {
    pub magic: [u8; 4],
    pub abi_major: u16,
    pub abi_minor: u16,
    pub arch: u16,
    pub kind: u8,
    pub reserved0: u8,
    pub capabilities: u32,
    pub entry_vaddr: u64,
    pub segment_table_offset: u32,
    pub segment_count: u16,
    pub import_table_offset: u32,
    pub import_count: u16,
    pub export_table_offset: u32,
    pub export_count: u16,
    pub payload_size: u64,
    pub checksum: u32,
    pub reserved1: [u8; 12],
}

/// Segment descriptor for mapping `.ex` / `.kl` memory sections.
#[derive(Debug, Clone, Copy)]
#[repr(C, packed)]
pub struct LegacySegmentDesc {
    pub vaddr: u64,
    pub mem_size: u64,
    pub file_offset: u32,
    pub file_size: u32,
    pub flags: u32,
    pub align: u32,
}

impl PartialEq for LegacySegmentDesc {
    fn eq(&self, other: &Self) -> bool {
        let (v1, m1, fo1, fs1, fl1, al1) = (
            { self.vaddr },
            { self.mem_size },
            { self.file_offset },
            { self.file_size },
            { self.flags },
            { self.align },
        );
        let (v2, m2, fo2, fs2, fl2, al2) = (
            { other.vaddr },
            { other.mem_size },
            { other.file_offset },
            { other.file_size },
            { other.flags },
            { other.align },
        );
        v1 == v2 && m1 == m2 && fo1 == fo2 && fs1 == fs2 && fl1 == fl2 && al1 == al2
    }
}

impl Eq for LegacySegmentDesc {}

/// Fixed 64-byte header for `.rpkg` (`RPKG`) package archives.
#[derive(Debug, Clone, Copy)]
#[repr(C, packed)]
pub struct RpkgHeader {
    pub magic: [u8; 4],
    pub format_version: u16,
    pub flags: u16,
    pub arch: u16,
    pub entry_count: u16,
    pub manifest_offset: u32,
    pub manifest_size: u32,
    pub entries_offset: u32,
    pub payload_offset: u32,
    pub total_size: u64,
    pub checksum: u32,
    pub reserved: [u8; 24],
}

/// Fixed 16-byte index record for each file inside a `.rpkg` archive.
#[derive(Debug, Clone, Copy)]
#[repr(C, packed)]
pub struct RpkgEntryRecord {
    pub path_offset: u32,
    pub path_len: u16,
    pub kind: u8, // 1 = .ex, 2 = .kl, 3 = config/data
    pub mode: u8,
    pub data_offset: u32,
    pub data_size: u32,
    pub data_checksum: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolExport {
    pub name: String,
    pub offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedLegacyImage<'a> {
    pub kind: BinaryKind,
    pub entry_vaddr: u64,
    pub capabilities: BinaryCapabilities,
    pub segments: Vec<LegacySegmentDesc>,
    pub kl_dependencies: Vec<String>,
    pub exports: Vec<SymbolExport>,
    pub raw: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpkgFileInput<'a> {
    pub target_path: &'a str,
    pub kind: u8,
    pub data: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRpkgEntry<'a> {
    pub target_path: String,
    pub kind: u8,
    pub data: &'a [u8],
    pub checksum: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRpkg<'a> {
    pub flags: RpkgFlags,
    pub manifest: String,
    pub entries: Vec<ParsedRpkgEntry<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbiError {
    TooSmall,
    InvalidMagic,
    UnsupportedArch,
    UnsupportedVersion,
    MalformedTable,
    ChecksumMismatch,
}

pub fn fnv1a_32(data: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in data {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

pub fn parse_legacy_image(bytes: &[u8]) -> Result<ParsedLegacyImage<'_>, AbiError> {
    let hdr_size = core::mem::size_of::<LegacyImageHeader>();
    if bytes.len() < hdr_size {
        return Err(AbiError::TooSmall);
    }
    let header = unsafe { core::ptr::read_unaligned(bytes.as_ptr() as *const LegacyImageHeader) };
    let kind = if header.magic == LXEX_MAGIC {
        BinaryKind::ExecutableEx
    } else if header.magic == LXKL_MAGIC {
        BinaryKind::LibraryKl
    } else {
        return Err(AbiError::InvalidMagic);
    };

    if header.arch != ARCH_X86_64 {
        return Err(AbiError::UnsupportedArch);
    }
    if header.abi_major != ABI_VERSION_MAJOR {
        return Err(AbiError::UnsupportedVersion);
    }

    let seg_size = core::mem::size_of::<LegacySegmentDesc>();
    let seg_off = header.segment_table_offset as usize;
    let seg_cnt = header.segment_count as usize;
    let seg_end = seg_off
        .checked_add(seg_cnt.saturating_mul(seg_size))
        .ok_or(AbiError::MalformedTable)?;
    if seg_end > bytes.len() {
        return Err(AbiError::MalformedTable);
    }

    let mut segments = Vec::with_capacity(seg_cnt);
    for i in 0..seg_cnt {
        let ptr = unsafe { bytes.as_ptr().add(seg_off + i * seg_size) as *const LegacySegmentDesc };
        segments.push(unsafe { core::ptr::read_unaligned(ptr) });
    }

    let mut kl_dependencies = Vec::new();
    let mut cursor = header.import_table_offset as usize;
    for _ in 0..header.import_count {
        if cursor >= bytes.len() {
            break;
        }
        if let Some(nul) = bytes[cursor..].iter().position(|&b| b == 0) {
            if let Ok(s) = core::str::from_utf8(&bytes[cursor..cursor + nul]) {
                if !s.is_empty() {
                    kl_dependencies.push(String::from(s));
                }
            }
            cursor += nul + 1;
        } else {
            break;
        }
    }

    let mut exports = Vec::new();
    let mut exp_cursor = header.export_table_offset as usize;
    for _ in 0..header.export_count {
        if exp_cursor + 8 >= bytes.len() {
            break;
        }
        let offset = u64::from_le_bytes([
            bytes[exp_cursor],
            bytes[exp_cursor + 1],
            bytes[exp_cursor + 2],
            bytes[exp_cursor + 3],
            bytes[exp_cursor + 4],
            bytes[exp_cursor + 5],
            bytes[exp_cursor + 6],
            bytes[exp_cursor + 7],
        ]);
        exp_cursor += 8;
        if let Some(nul) = bytes[exp_cursor..].iter().position(|&b| b == 0) {
            if let Ok(name) = core::str::from_utf8(&bytes[exp_cursor..exp_cursor + nul]) {
                exports.push(SymbolExport {
                    name: String::from(name),
                    offset,
                });
            }
            exp_cursor += nul + 1;
        } else {
            break;
        }
    }

    Ok(ParsedLegacyImage {
        kind,
        entry_vaddr: header.entry_vaddr,
        capabilities: BinaryCapabilities::from_bits_truncate(header.capabilities),
        segments,
        kl_dependencies,
        exports,
        raw: bytes,
    })
}

pub fn build_legacy_image(
    kind: BinaryKind,
    entry_vaddr: u64,
    capabilities: BinaryCapabilities,
    deps: &[&str],
    exports: &[(&str, u64)],
    code_payload: &[u8],
) -> Vec<u8> {
    let hdr_size = core::mem::size_of::<LegacyImageHeader>();
    let seg_size = core::mem::size_of::<LegacySegmentDesc>();

    let mut dep_blob = Vec::new();
    for d in deps {
        dep_blob.extend_from_slice(d.as_bytes());
        dep_blob.push(0);
    }

    let mut exp_blob = Vec::new();
    for (name, off) in exports {
        exp_blob.extend_from_slice(&off.to_le_bytes());
        exp_blob.extend_from_slice(name.as_bytes());
        exp_blob.push(0);
    }

    let seg_table_offset = hdr_size as u32;
    let imp_table_offset = (hdr_size + seg_size) as u32;
    let exp_table_offset = imp_table_offset + dep_blob.len() as u32;
    let payload_offset = exp_table_offset as usize + exp_blob.len();

    let segment = LegacySegmentDesc {
        vaddr: entry_vaddr,
        mem_size: code_payload.len() as u64,
        file_offset: payload_offset as u32,
        file_size: code_payload.len() as u32,
        flags: (SegmentFlags::READ | SegmentFlags::EXECUTE | SegmentFlags::USER).bits(),
        align: 0x1000,
    };

    let header = LegacyImageHeader {
        magic: match kind {
            BinaryKind::ExecutableEx => LXEX_MAGIC,
            BinaryKind::LibraryKl => LXKL_MAGIC,
        },
        abi_major: ABI_VERSION_MAJOR,
        abi_minor: ABI_VERSION_MINOR,
        arch: ARCH_X86_64,
        kind: kind as u8,
        reserved0: 0,
        capabilities: capabilities.bits(),
        entry_vaddr,
        segment_table_offset: seg_table_offset,
        segment_count: 1,
        import_table_offset: imp_table_offset,
        import_count: deps.len() as u16,
        export_table_offset: exp_table_offset,
        export_count: exports.len() as u16,
        payload_size: code_payload.len() as u64,
        checksum: fnv1a_32(code_payload),
        reserved1: [0; 12],
    };

    let mut out = Vec::with_capacity(payload_offset + code_payload.len());
    let hdr_bytes =
        unsafe { core::slice::from_raw_parts(&header as *const _ as *const u8, hdr_size) };
    let seg_bytes =
        unsafe { core::slice::from_raw_parts(&segment as *const _ as *const u8, seg_size) };
    out.extend_from_slice(hdr_bytes);
    out.extend_from_slice(seg_bytes);
    out.extend_from_slice(&dep_blob);
    out.extend_from_slice(&exp_blob);
    out.extend_from_slice(code_payload);
    out
}

/// Packs a manifest and list of files (`.ex`, `.kl`, configs) into a `.rpkg` (`RPKG`) archive.
pub fn build_rpkg(flags: RpkgFlags, manifest: &str, files: &[RpkgFileInput<'_>]) -> Vec<u8> {
    let hdr_size = core::mem::size_of::<RpkgHeader>();
    let rec_size = core::mem::size_of::<RpkgEntryRecord>();

    let manifest_bytes = manifest.as_bytes();
    let manifest_offset = hdr_size as u32;
    let entries_offset = manifest_offset + manifest_bytes.len() as u32;

    let mut path_pool = Vec::new();
    let mut records = Vec::with_capacity(files.len());
    let path_pool_base = entries_offset as usize + files.len() * rec_size;

    let mut data_cursor = 0usize;
    for f in files {
        data_cursor += f.target_path.len();
    }
    let payload_offset = path_pool_base + data_cursor;

    let mut running_data_off = payload_offset as u32;
    let mut payload_blob = Vec::new();

    for f in files {
        let p_off = (path_pool_base + path_pool.len()) as u32;
        let p_bytes = f.target_path.as_bytes();
        path_pool.extend_from_slice(p_bytes);

        let csum = fnv1a_32(f.data);
        records.push(RpkgEntryRecord {
            path_offset: p_off,
            path_len: p_bytes.len() as u16,
            kind: f.kind,
            mode: if f.kind == 3 { 0x64 } else { 0x75 },
            data_offset: running_data_off,
            data_size: f.data.len() as u32,
            data_checksum: csum,
        });
        payload_blob.extend_from_slice(f.data);
        running_data_off += f.data.len() as u32;
    }

    let total_size = (payload_offset + payload_blob.len()) as u64;
    let header = RpkgHeader {
        magic: RPKG_MAGIC,
        format_version: RPKG_FORMAT_VERSION,
        flags: (flags | RpkgFlags::HAS_CHECKSUMS).bits(),
        arch: ARCH_X86_64,
        entry_count: files.len() as u16,
        manifest_offset,
        manifest_size: manifest_bytes.len() as u32,
        entries_offset,
        payload_offset: payload_offset as u32,
        total_size,
        checksum: fnv1a_32(&payload_blob),
        reserved: [0; 24],
    };

    let mut out = Vec::with_capacity(total_size as usize);
    let hdr_bytes =
        unsafe { core::slice::from_raw_parts(&header as *const _ as *const u8, hdr_size) };
    out.extend_from_slice(hdr_bytes);
    out.extend_from_slice(manifest_bytes);
    for r in &records {
        let r_bytes =
            unsafe { core::slice::from_raw_parts(r as *const _ as *const u8, rec_size) };
        out.extend_from_slice(r_bytes);
    }
    out.extend_from_slice(&path_pool);
    out.extend_from_slice(&payload_blob);
    out
}

/// Parses and checksum-verifies a `.rpkg` (`RPKG`) package inside the kernel or userspace.
pub fn parse_rpkg(bytes: &[u8]) -> Result<ParsedRpkg<'_>, AbiError> {
    let hdr_size = core::mem::size_of::<RpkgHeader>();
    let rec_size = core::mem::size_of::<RpkgEntryRecord>();
    if bytes.len() < hdr_size {
        return Err(AbiError::TooSmall);
    }

    let header = unsafe { core::ptr::read_unaligned(bytes.as_ptr() as *const RpkgHeader) };
    if header.magic != RPKG_MAGIC {
        return Err(AbiError::InvalidMagic);
    }
    if header.format_version != RPKG_FORMAT_VERSION {
        return Err(AbiError::UnsupportedVersion);
    }
    if header.arch != ARCH_X86_64 {
        return Err(AbiError::UnsupportedArch);
    }

    let m_off = header.manifest_offset as usize;
    let m_end = m_off
        .checked_add(header.manifest_size as usize)
        .ok_or(AbiError::MalformedTable)?;
    if m_end > bytes.len() {
        return Err(AbiError::MalformedTable);
    }
    let manifest = core::str::from_utf8(&bytes[m_off..m_end])
        .map(String::from)
        .map_err(|_| AbiError::MalformedTable)?;

    let e_off = header.entries_offset as usize;
    let count = header.entry_count as usize;
    let e_end = e_off
        .checked_add(count.saturating_mul(rec_size))
        .ok_or(AbiError::MalformedTable)?;
    if e_end > bytes.len() {
        return Err(AbiError::MalformedTable);
    }

    let p_off = header.payload_offset as usize;
    if p_off <= bytes.len() && header.checksum != fnv1a_32(&bytes[p_off..]) {
        return Err(AbiError::ChecksumMismatch);
    }

    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let rec_ptr = unsafe { bytes.as_ptr().add(e_off + i * rec_size) as *const RpkgEntryRecord };
        let rec = unsafe { core::ptr::read_unaligned(rec_ptr) };

        let path_start = rec.path_offset as usize;
        let path_end = path_start + rec.path_len as usize;
        let data_start = rec.data_offset as usize;
        let data_end = data_start + rec.data_size as usize;
        if path_end > bytes.len() || data_end > bytes.len() {
            return Err(AbiError::MalformedTable);
        }

        let target_path = core::str::from_utf8(&bytes[path_start..path_end])
            .map(String::from)
            .map_err(|_| AbiError::MalformedTable)?;
        let data = &bytes[data_start..data_end];
        if fnv1a_32(data) != rec.data_checksum {
            return Err(AbiError::ChecksumMismatch);
        }

        entries.push(ParsedRpkgEntry {
            target_path,
            kind: rec.kind,
            data,
            checksum: rec.data_checksum,
        });
    }

    Ok(ParsedRpkg {
        flags: RpkgFlags::from_bits_truncate(header.flags),
        manifest,
        entries,
    })
}

/// LegacyOS x86_64 `syscall` numbers (`rax`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u64)]
pub enum SyscallNumber {
    Exit = 0,
    Yield = 1,
    DebugWrite = 2,
    SpawnEx = 3,
    LoadKl = 4,
    InstallRpkg = 5,
    Open = 6,
    Read = 7,
    Write = 8,
    Close = 9,
    Mmap = 10,
    GetTicks = 11,
    SysInfo = 12,
    Reboot = 13,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_ex_kl_and_rpkg() {
        let kl = build_legacy_image(
            BinaryKind::LibraryKl,
            0x7000_0000,
            BinaryCapabilities::CONSOLE_IO,
            &[],
            &[("legacy_print", 0x120)],
            &[0x90, 0xC3],
        );
        let parsed_kl = parse_legacy_image(&kl).expect("valid .kl");
        assert_eq!(parsed_kl.exports[0].name, "legacy_print");

        let ex = build_legacy_image(
            BinaryKind::ExecutableEx,
            0x0040_0000,
            BinaryCapabilities::CONSOLE_IO,
            &["liblegacy_core.kl"],
            &[],
            &[0xCC],
        );

        let pkg = build_rpkg(
            RpkgFlags::CORE_SYSTEM,
            "name=legacy-base\nversion=0.1.0\nlicense=MIT\n",
            &[
                RpkgFileInput {
                    target_path: "/lib/liblegacy_core.kl",
                    kind: 2,
                    data: &kl,
                },
                RpkgFileInput {
                    target_path: "/bin/init.ex",
                    kind: 1,
                    data: &ex,
                },
            ],
        );

        let parsed_pkg = parse_rpkg(&pkg).expect("valid .rpkg");
        assert_eq!(parsed_pkg.entries.len(), 2);
        assert_eq!(parsed_pkg.entries[0].target_path, "/lib/liblegacy_core.kl");
        assert_eq!(parsed_pkg.entries[1].target_path, "/bin/init.ex");
    }
}
