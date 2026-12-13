#![no_std]

//! LegacyOS System Runtime, Task Scheduler & .ex Call ABI (`liblegacy_sys.kl`).
//! Note: LegacyRuntimeApi field offsets +0x00..+0x30 are frozen ABI compatibility
//! for existing .ex binaries; syscall_fn is appended at +0x38.

pub const SYS_ABI_VERSION: u32 = 0x0003_0000;

pub const SYSCALL_GET_ABI: u64 = 0;
pub const SYSCALL_GET_TICKS: u64 = 1;
pub const SYSCALL_GET_USABLE_MIB: u64 = 2;
pub const SYSCALL_VFS_COUNT: u64 = 3;
pub const SYSCALL_PROC_COUNT: u64 = 4;
pub const SYSCALL_LOG_WRITE: u64 = 5;

#[repr(C)]
pub struct LegacyRuntimeApi {
    pub abi_version: u32,
    pub tsc_mhz: u32,
    pub pit_ticks: u64,
    pub usable_mib: u64,
    pub free_frames: usize,
    pub pkg_count: usize,
    pub kl_count: usize,
    pub print_fn: extern "sysv64" fn(*const u8, usize),
    pub syscall_fn: extern "sysv64" fn(u64, u64, u64, u64) -> i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskState {
    Running,
    Ready,
    WaitingIo,
}

#[derive(Debug, Clone, Copy)]
pub struct KernelTask {
    pub tid: u32,
    pub name: &'static str,
    pub state: TaskState,
    pub priority: u8,
    pub cpu_ticks: u64,
}

#[no_mangle]
pub extern "C" fn sys_abi_version() -> u32 {
    SYS_ABI_VERSION
}
