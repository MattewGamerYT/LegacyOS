#![no_std]

//! LegacyOS BSD Compatibility & Sysctl Library (`libbsd_compat.kl`).
//! Provides BSD-style errno constants, sysctl MIB trees, safe fixed-buffer
//! `strlcpy`, and lock-free power-of-two ring buffers for kernel subsystems.

pub const BSD_ABI_VERSION: u32 = 0x0001_0000;

pub mod errno {
    pub const EPERM: i32 = 1;
    pub const ENOENT: i32 = 2;
    pub const ESRCH: i32 = 3;
    pub const EINTR: i32 = 4;
    pub const EIO: i32 = 5;
    pub const ENXIO: i32 = 6;
    pub const ENOMEM: i32 = 12;
    pub const EACCES: i32 = 13;
    pub const EBUSY: i32 = 16;
    pub const EEXIST: i32 = 17;
    pub const ENODEV: i32 = 19;
    pub const EINVAL: i32 = 22;
    pub const ENOSYS: i32 = 78;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum SysctlOid {
    KernOstype = 1,
    KernOsrelease = 2,
    KernArch = 3,
    HwNcpu = 10,
    HwPhysmem = 11,
    HwAcpi = 12,
    VmFreePages = 20,
    GfxVulkanMode = 30,
}

#[derive(Debug, Clone, Copy)]
pub struct ByteRing<const N: usize> {
    buf: [u8; N],
    head: usize,
    tail: usize,
}

impl<const N: usize> ByteRing<N> {
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            head: 0,
            tail: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.tail.wrapping_sub(self.head)
    }

    pub fn is_empty(&self) -> bool {
        self.head == self.tail
    }

    pub fn push(&mut self, byte: u8) -> bool {
        if self.len() >= N {
            return false;
        }
        let idx = self.tail % N;
        self.buf[idx] = byte;
        self.tail = self.tail.wrapping_add(1);
        true
    }

    pub fn pop(&mut self) -> Option<u8> {
        if self.is_empty() {
            return None;
        }
        let idx = self.head % N;
        let v = self.buf[idx];
        self.head = self.head.wrapping_add(1);
        Some(v)
    }
}

/// BSD-compatible `strlcpy`: copies at most `dst.len() - 1` bytes and NUL-terminates.
/// Returns the total length of `src`.
pub fn bsd_strlcpy_safe(dst: &mut [u8], src: &[u8]) -> usize {
    if dst.is_empty() {
        return src.len();
    }
    let copy_len = src.len().min(dst.len() - 1);
    dst[..copy_len].copy_from_slice(&src[..copy_len]);
    dst[copy_len] = 0;
    src.len()
}

#[no_mangle]
pub extern "C" fn bsd_compat_version() -> u32 {
    BSD_ABI_VERSION
}

pub fn bsd_errno_name(code: i32) -> &'static str {
    match code {
        errno::EPERM => "EPERM",
        errno::ENOENT => "ENOENT",
        errno::EIO => "EIO",
        errno::ENOMEM => "ENOMEM",
        errno::EACCES => "EACCES",
        errno::EBUSY => "EBUSY",
        errno::ENODEV => "ENODEV",
        errno::EINVAL => "EINVAL",
        errno::ENOSYS => "ENOSYS",
        _ => "EUNKNOWN",
    }
}

#[no_mangle]
pub extern "C" fn bsd_errno_cstr(code: i32) -> *const u8 {
    match code {
        errno::EPERM => b"EPERM\0".as_ptr(),
        errno::ENOENT => b"ENOENT\0".as_ptr(),
        errno::EIO => b"EIO\0".as_ptr(),
        errno::ENOMEM => b"ENOMEM\0".as_ptr(),
        errno::EACCES => b"EACCES\0".as_ptr(),
        errno::EBUSY => b"EBUSY\0".as_ptr(),
        errno::ENODEV => b"ENODEV\0".as_ptr(),
        errno::EINVAL => b"EINVAL\0".as_ptr(),
        errno::ENOSYS => b"ENOSYS\0".as_ptr(),
        _ => b"EUNKNOWN\0".as_ptr(),
    }
}
