use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use legacy_abi::{parse_legacy_image, BinaryKind};
use legacy_lib_sys::{
    LegacyRuntimeApi, SYSCALL_GET_ABI, SYSCALL_GET_TICKS, SYSCALL_GET_USABLE_MIB,
    SYSCALL_LOG_WRITE, SYSCALL_PROC_COUNT, SYSCALL_VFS_COUNT, SYS_ABI_VERSION,
};
use spin::Mutex;

use crate::arch::KERNEL_TICKS;
use crate::mem::{alloc_dma_page, map_exec_page, MEMORY_SUMMARY};
use crate::sys_state::SYS_STATE;
use crate::vfs::VFS;

const EXEC_SLOT_VIRT: u64 = 0xFFFF_B000_0000_0000;
const EXEC_PAGES: usize = 8;
pub const MAX_EXEC_BYTES: usize = EXEC_PAGES * 4096;

static EXEC_BACKING: Mutex<Vec<(u64, usize)>> = Mutex::new(Vec::new());

extern "sysv64" fn ex_runtime_print(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 || len > 512 {
        return;
    }
    let slice = unsafe { core::slice::from_raw_parts(ptr, len) };
    if let Ok(s) = core::str::from_utf8(slice) {
        crate::kprint!("{}", s);
    }
}

extern "sysv64" fn ex_runtime_syscall(op: u64, arg0: u64, arg1: u64, _arg2: u64) -> i64 {
    match op {
        SYSCALL_GET_ABI => SYS_ABI_VERSION as i64,
        SYSCALL_GET_TICKS => KERNEL_TICKS.load(Ordering::Relaxed) as i64,
        SYSCALL_GET_USABLE_MIB => (MEMORY_SUMMARY.lock().usable_bytes / (1024 * 1024)) as i64,
        SYSCALL_VFS_COUNT => VFS.lock().list().len() as i64,
        SYSCALL_PROC_COUNT => {
            let mut st = SYS_STATE.lock();
            st.ensure_init();
            st.procs.len() as i64
        }
        SYSCALL_LOG_WRITE => {
            let ptr = arg0 as *const u8;
            let len = arg1 as usize;
            if ptr.is_null() || len == 0 || len > 512 {
                return -1;
            }
            let slice = unsafe { core::slice::from_raw_parts(ptr, len) };
            if let Ok(s) = core::str::from_utf8(slice) {
                crate::kprint!("{}", s);
                len as i64
            } else {
                -1
            }
        }
        _ => -1,
    }
}

pub struct ExecRunReport {
    pub exit_code: u64,
    pub cycles: u64,
    pub entry_vaddr: u64,
    pub payload_len: usize,
    pub resolved_kls: usize,
    pub total_kls: usize,
    pub deps: Vec<String>,
}

/// Validates, resolves `.kl` imports, maps native `x86_64` code payload across up to 32 KiB
/// executable pages at `EXEC_SLOT_VIRT`, and invokes the `.ex` binary with `LegacyRuntimeApi`.
pub fn execute_ex_binary(path: &str, tsc_mhz: u32) -> Result<ExecRunReport, &'static str> {
    let (raw_bytes, resolved_kls, total_kls, deps, entry_vaddr, pkg_count, kl_count) = {
        let vfs = VFS.lock();
        let data = vfs.read(path).ok_or("executable .ex not found")?;
        let parsed = parse_legacy_image(&data).map_err(|_| "invalid LXEX binary")?;
        if parsed.kind != BinaryKind::ExecutableEx {
            return Err("target file is not an LXEX (.ex) executable");
        }
        let seg = parsed.segments.first().ok_or("missing LXEX code segment")?;
        let off = seg.file_offset as usize;
        let len = seg.file_size as usize;
        if len == 0 || len > MAX_EXEC_BYTES || off.saturating_add(len) > data.len() {
            return Err("invalid or oversized .ex segment (max 32 KiB)");
        }
        let (ok, total) = vfs.resolve_kl_deps(&parsed.kl_dependencies);
        (
            data[off..off + len].to_vec(),
            ok,
            total,
            parsed.kl_dependencies,
            parsed.entry_vaddr,
            vfs.packages().len(),
            vfs.loaded_kls().len(),
        )
    };

    let pages_needed = (raw_bytes.len() + 4095) / 4096;
    let backing = {
        let mut slot = EXEC_BACKING.lock();
        while slot.len() < pages_needed {
            let idx = slot.len();
            let (phys, hhdm_ptr) = alloc_dma_page().ok_or("out of physical frames for .ex")?;
            let virt = EXEC_SLOT_VIRT + (idx as u64) * 4096;
            unsafe { map_exec_page(phys, virt)? };
            slot.push((phys, hhdm_ptr as usize));
        }
        slot.clone()
    };

    for (page_idx, &(_, hhdm_virt)) in backing.iter().enumerate() {
        let page_ptr = hhdm_virt as *mut u8;
        unsafe {
            core::ptr::write_bytes(page_ptr, 0xCC, 4096); // int3 guard fill
            let start = page_idx * 4096;
            if start < raw_bytes.len() {
                let chunk = (raw_bytes.len() - start).min(4096);
                core::ptr::copy_nonoverlapping(raw_bytes.as_ptr().add(start), page_ptr, chunk);
            }
        }
    }

    let mem = *MEMORY_SUMMARY.lock();
    let api = LegacyRuntimeApi {
        abi_version: SYS_ABI_VERSION,
        tsc_mhz,
        pit_ticks: KERNEL_TICKS.load(Ordering::Relaxed),
        usable_mib: mem.usable_bytes / (1024 * 1024),
        free_frames: mem.free_frames,
        pkg_count,
        kl_count,
        print_fn: ex_runtime_print,
        syscall_fn: ex_runtime_syscall,
    };

    let fn_ptr: extern "sysv64" fn(*const LegacyRuntimeApi) -> u64 =
        unsafe { core::mem::transmute(EXEC_SLOT_VIRT as usize) };

    let start_tsc = unsafe { core::arch::x86_64::_rdtsc() };
    let exit_code = fn_ptr(&api as *const LegacyRuntimeApi);
    let end_tsc = unsafe { core::arch::x86_64::_rdtsc() };

    Ok(ExecRunReport {
        exit_code,
        cycles: end_tsc.saturating_sub(start_tsc),
        entry_vaddr,
        payload_len: raw_bytes.len(),
        resolved_kls,
        total_kls,
        deps,
    })
}
