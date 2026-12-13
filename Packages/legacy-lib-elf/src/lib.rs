#![no_std]

//! LegacyOS ELF64 Loader & `.ex`/`.kl` Bridge Library (`liblegacy_elf.kl`).
//! Validates x86_64 ELF64 headers (`\x7FELF`) and enumerates `PT_LOAD` segments
//! so future Stage-2 binaries can be loaded or wrapped as `.ex`/`.kl`.

pub const ELF_MAGIC: [u8; 4] = *b"\x7FELF";
pub const ELFCLASS64: u8 = 2;
pub const ELFDATA2LSB: u8 = 1;
pub const EM_X86_64: u16 = 62;
pub const PT_LOAD: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Elf64Summary {
    pub elf_type: u16,
    pub machine: u16,
    pub entry_vaddr: u64,
    pub phoff: u64,
    pub phnum: u16,
    pub load_segment_count: usize,
}

pub fn parse_elf64_summary(bytes: &[u8]) -> Option<Elf64Summary> {
    if bytes.len() < 64 || bytes[0..4] != ELF_MAGIC {
        return None;
    }
    if bytes[4] != ELFCLASS64 || bytes[5] != ELFDATA2LSB {
        return None;
    }
    let u16_le = |off: usize| u16::from_le_bytes([bytes[off], bytes[off + 1]]);
    let u32_le = |off: usize| u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
    let u64_le = |off: usize| {
        u64::from_le_bytes([
            bytes[off],
            bytes[off + 1],
            bytes[off + 2],
            bytes[off + 3],
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ])
    };

    let elf_type = u16_le(16);
    let machine = u16_le(18);
    if machine != EM_X86_64 {
        return None;
    }
    let entry_vaddr = u64_le(24);
    let phoff = u64_le(32) as usize;
    let phentsize = u16_le(54) as usize;
    let phnum = u16_le(56);

    let mut load_segment_count = 0usize;
    if phentsize >= 56 && phoff > 0 {
        for i in 0..(phnum as usize) {
            let off = phoff.saturating_add(i.saturating_mul(phentsize));
            if off + 4 <= bytes.len() && u32_le(off) == PT_LOAD {
                load_segment_count += 1;
            }
        }
    }

    Some(Elf64Summary {
        elf_type,
        machine,
        entry_vaddr,
        phoff: phoff as u64,
        phnum,
        load_segment_count,
    })
}

#[no_mangle]
pub extern "C" fn elf_abi_version() -> u32 {
    0x0001_0000
}

#[no_mangle]
pub extern "C" fn elf_validate_x86_64_ptr(ptr: *const u8, len: usize) -> bool {
    if ptr.is_null() || len < 64 {
        return false;
    }
    let slice = unsafe { core::slice::from_raw_parts(ptr, len) };
    parse_elf64_summary(slice).is_some()
}
