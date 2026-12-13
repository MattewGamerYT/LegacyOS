#![no_std]
#![no_main]
#![feature(abi_x86_interrupt)]

extern crate alloc;

mod acpi;
mod apps;
mod arch;
mod audio;
mod nvme;
mod rtlnic;
mod bsd_cmds;
mod editor;
mod exec;
mod fb_console;
mod gfx;
mod hal;
mod klog;
mod mem;
mod serial;
mod shell;
mod sys_state;
mod vfs;
mod waylegacy;

use core::panic::PanicInfo;
use limine::request::{
    FramebufferRequest, HhdmRequest, MemoryMapRequest, ModuleRequest, RequestsEndMarker,
    RequestsStartMarker, RsdpRequest,
};
use limine::BaseRevision;

#[used]
#[link_section = ".limine_requests_start"]
static _START_MARKER: RequestsStartMarker = RequestsStartMarker::new();

#[used]
#[link_section = ".limine_requests"]
static BASE_REVISION: BaseRevision = BaseRevision::new();

#[used]
#[link_section = ".limine_requests"]
static FRAMEBUFFER_REQUEST: FramebufferRequest = FramebufferRequest::new();

#[used]
#[link_section = ".limine_requests"]
static MEMORY_MAP_REQUEST: MemoryMapRequest = MemoryMapRequest::new();

#[used]
#[link_section = ".limine_requests"]
static HHDM_REQUEST: HhdmRequest = HhdmRequest::new();

#[used]
#[link_section = ".limine_requests"]
static RSDP_REQUEST: RsdpRequest = RsdpRequest::new();

#[used]
#[link_section = ".limine_requests"]
static MODULE_REQUEST: ModuleRequest = ModuleRequest::new();

#[used]
#[link_section = ".limine_requests_end"]
static _END_MARKER: RequestsEndMarker = RequestsEndMarker::new();

#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => {{
        let s = ::alloc::format!($($arg)*);
        $crate::klog::push_str(&s);
        $crate::serial::_print(format_args!("{}", s));
        $crate::fb_console::_print(format_args!("{}", s));
    }};
}

#[macro_export]
macro_rules! kprintln {
    () => ($crate::kprint!("\n"));
    ($($arg:tt)*) => ($crate::kprint!("{}\n", format_args!($($arg)*)));
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    serial::init();

    // 1. Initialize physical frame allocator & kernel heap FIRST so any String/Vec works immediately.
    let hhdm_offset = HHDM_REQUEST.get_response().map(|r| r.offset()).unwrap_or(0);
    let mem = mem::init(MEMORY_MAP_REQUEST.get_response(), hhdm_offset);

    // 2. Initialize UEFI/Limine GOP framebuffer console + shadow RAM.
    if let Some(fb_resp) = FRAMEBUFFER_REQUEST.get_response() {
        if let Some(fb) = fb_resp.framebuffers().next() {
            fb_console::init(&fb);
            gfx::init(&fb);
            gfx::record_edid(fb.edid());
        }
    }
    let shadow_ok = fb_console::enable_shadow_buffer();

    kprintln!("LegacyOS/amd64 v0.2.0-kernel (x86_64-unknown-none, MIT)");
    gfx::report_monitor();

    assert!(BASE_REVISION.is_supported(), "Limine base revision unsupported");

    arch::init_cpu();
    kprintln!(
        "real memory  = {} MiB ({} free 4K frames, {} MiB heap)",
        mem.usable_bytes / (1024 * 1024),
        mem.free_frames,
        mem.heap_bytes / (1024 * 1024)
    );

    if let Some(geom) = gfx::geometry() {
        let vk = gfx::probe_vulkan_runtime();
        kprintln!(
            "vt0: UEFI GOP {}x{}x{}bpp (shadow={}) | {}",
            geom.width, geom.height, geom.bpp, shadow_ok, vk.device_name
        );
    }

    let rsdp_addr = RSDP_REQUEST
        .get_response()
        .map(|r| r.address() as usize)
        .unwrap_or(0);
    acpi::remember_root(rsdp_addr, hhdm_offset);
    if let Some(a) = unsafe { acpi::parse_acpi(rsdp_addr, hhdm_offset) } {
        kprintln!("acpi0: rev={} RSDT/XSDT={:#x} ({} tables)", a.revision, a.rsdt_phys, a.table_count);
    }

    let cpu = hal::cpu_info().clone();
    kprintln!("CPU: {} ({} cores @ ~{} MHz)", cpu.brand, cpu.logical_cores, cpu.tsc_mhz);

    let pci = unsafe { hal::scan_pci() };
    let platform = hal::detect_hardware_profile(&cpu, &pci);
    kprintln!("Platform profile: {}", platform.profile_name);
    kprintln!("  gpu=[{}] usb=[{}]", platform.gpu_driver, platform.usb_driver);

    let mut installed_pkgs = 0usize;
    if let Some(mod_resp) = MODULE_REQUEST.get_response() {
        for m in mod_resp.modules() {
            let bytes = unsafe { core::slice::from_raw_parts(m.addr() as *const u8, m.size() as usize) };
            if bytes.starts_with(b"RPKG") {
                if vfs::VFS.lock().install_rpkg_auto(bytes).is_ok() {
                    installed_pkgs += 1;
                }
            }
        }
    }

    if installed_pkgs == 0 {
        let _ = vfs::seed_bootstrap_rpkg();
    }
    vfs::ensure_default_etc_files();
    apps::ensure_default_apps_installed();

    let (hostname, theme_name, pkg_count, kl_count, repo_count, item_count) = {
        let vfs_guard = vfs::VFS.lock();
        let rc = vfs_guard
            .read("/etc/rc.conf")
            .and_then(|b| alloc::string::String::from_utf8(b).ok());
        let host = rc
            .as_deref()
            .and_then(|s| legacy_lib_cfg::get_kv_value(s, "hostname"))
            .unwrap_or_else(|| alloc::string::String::from("legacyos-amd64"));
        let theme = rc
            .as_deref()
            .and_then(|s| legacy_lib_cfg::get_kv_value(s, "console_theme"))
            .unwrap_or_else(|| alloc::string::String::from("legacy-vt"));
        let (r_cnt, i_cnt) = vfs_guard
            .read("/etc/download-repo.xml")
            .and_then(|b| alloc::string::String::from_utf8(b).ok())
            .map(|xml| {
                let parsed = legacy_lib_cfg::parse_download_repo_xml(&xml);
                (parsed.repos.len(), parsed.items.len())
            })
            .unwrap_or((0, 0));
        (
            host,
            theme,
            vfs_guard.packages().len(),
            vfs_guard.loaded_kls().len(),
            r_cnt,
            i_cnt,
        )
    };
    fb_console::set_hostname(&hostname);
    if let Some(t) = legacy_lib_ui::theme_by_name(&theme_name) {
        fb_console::apply_theme(t);
    }

    kprintln!("LegacyFS (LGFS) mounted on ram0 (4 KiB blocks, CRC32 verified).");
    kprintln!("Native .ex application registry ready ({} default apps).", apps::DEFAULT_APPS.len());
    kprintln!("Mounted {} .rpkg packages ({} .kl libs, {} repo mirrors / {} index items).", pkg_count, kl_count, repo_count, item_count);

    let dt = acpi::read_cmos_rtc();
    kprintln!(
        "\n{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
    );
    kprintln!("\nLegacyOS/amd64 ({}) (ttyv0)\n", hostname);
    kprintln!("LegacyOS 0.2.0-kernel (GENERIC-x86_64) #0: Native Rust Kernel");
    kprintln!("\nWelcome to LegacyOS!\n");
    kprintln!("System Summary:       fetchy   |   uname -a   |   hwprofile");
    kprintln!("Manual & Discovery:   man <cmd>   |   apropos <kw>   |   help");
    kprintln!("Packages & Modules:   pkg list   |   kldstat   |   legacy-update");
    kprintln!("Accounts:             create user [--admin]   |   user --log-in [--root] \"u\" \"p\"");
    kprintln!("Desktop & Tools:      startde   |   stopde   |   netcheck   |   beep 5s   |   ui   |   vi /etc/rc.conf\n");
    kprintln!("To customize this welcome banner, edit /etc/motd.");

    let mut session = legacy_lib_auth::SessionContext::bootstrap_shell();
    if read_auto_start_de() {
        waylegacy::run(rsdp_addr, cpu.tsc_mhz, platform.profile, &mut session);
    }

    shell::run_kernel_console_with_session(rsdp_addr, cpu.tsc_mhz, platform.profile, session);
}

/// `auto_start_de="YES"` in /etc/rc.conf boots WayLegacy automatically.
pub fn read_auto_start_de() -> bool {
    vfs::VFS
        .lock()
        .read("/etc/rc.conf")
        .and_then(|b| alloc::string::String::from_utf8(b).ok())
        .and_then(|rc| legacy_lib_cfg::get_kv_value(&rc, "auto_start_de"))
        .map(|v| v.trim().eq_ignore_ascii_case("YES"))
        .unwrap_or(false)
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    use core::fmt::Write;
    if let Some(mut guard) = serial::SERIAL1.try_lock() {
        if let Some(ref mut p) = *guard {
            let _ = writeln!(p, "\n[KERNEL PANIC] {}", info);
        }
    }
    if let Some(mut guard) = fb_console::FB_CONSOLE.try_lock() {
        if let Some(ref mut c) = *guard {
            let _ = writeln!(c, "\n[KERNEL PANIC] {}", info);
        }
    }
    loop {
        x86_64::instructions::hlt();
    }
}
