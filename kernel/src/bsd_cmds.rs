use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use legacy_abi::parse_rpkg;
use legacy_drv_ata::{ATA_PRIMARY_IO, ATA_SECONDARY_IO};
use legacy_lib_archive::{crc32_ieee, ustar_header_checksum};
use legacy_lib_auth::{parse_passwd, serialize_passwd, upsert_shadow_entry, SessionContext, UserRecord, UserRole};
use legacy_lib_cfg::{get_kv_value, parse_kv_config, set_kv_value};
use x86_64::instructions::port::Port;

use crate::acpi::system_poweroff;
use crate::arch::{
    drain_input_buffers, is_raw_key_mode, pop_key_event, reboot_8042, set_raw_key_mode, KERNEL_TICKS,
    KEY_DOWN, KEY_ESC, KEY_UP,
};
use crate::fb_console;
use crate::gfx;
use crate::hal::{
    detect_hardware_profile, pci_enable_mmio_busmaster, scan_pci, HardwareProfile,
};
use crate::mem::{alloc_dma_page, free_dma_page, map_mmio_pages, MEMORY_SUMMARY};
use crate::sys_state::{MountEntry, SYS_STATE};
use crate::vfs::VFS;

const ALL_BUILTINS: &[(&str, &str, &str)] = &[
    ("fetchy", "System info fetcher", "fetchy — display LegacyOS system & hardware summary"),
    ("ls", "Files & text", "ls [-l] [prefix] — list files and directories in kernel VFS"),
    ("cp", "Files & text", "cp <src> <dst> — copy file inside kernel VFS"),
    ("mv", "Files & text", "mv <src> <dst> — move or rename file inside VFS"),
    ("rm", "Files & text", "rm <path> — remove file from VFS"),
    ("mkdir", "Files & text", "mkdir [-p] <dir> — create directory in VFS"),
    ("find", "Files & text", "find [path] [-name pat] — search VFS paths"),
    ("grep", "Files & text", "grep <pattern> <path> — match lines containing pattern"),
    ("sed", "Files & text", "sed s/old/new/[g] <path> — stream text substitution"),
    ("awk", "Files & text", "awk '{print $N}' <path> — extract whitespace-delimited columns"),
    ("cat", "Files & text", "cat <path> — print file contents"),
    ("less", "Files & text", "less <path> — interactive paged file viewer"),
    ("vi", "Files & text", "vi [path] — full-screen framebuffer text editor"),
    ("nano", "Files & text", "nano [path] — full-screen framebuffer text editor"),
    ("tar", "Files & text", "tar <cf|tf|xf> <archive.tar> [files...] — POSIX ustar archive tool"),
    ("gzip", "Files & text", "gzip [-d] <path> — RFC-1952 gzip compress/decompress"),
    ("create", "Users & RBAC", "create user [--admin] — interactive LegacyOS user/admin creation"),
    ("user", "Users & RBAC", "user --log-in [--root] \"u\" \"p\" | --log-out — user/root authentication"),
    ("adduser", "Users & RBAC", "adduser [--admin] — BSD-style interactive account creator"),
    ("pw", "Users & RBAC", "pw [usershow|useradd|userdel|groupmod] — manage /etc/passwd & /etc/group"),
    ("passwd", "Users & RBAC", "passwd — update active user password in /etc/shadow"),
    ("id", "Users & RBAC", "id — display uid, username, role, and groups"),
    ("groups", "Users & RBAC", "groups [user] — show group memberships from /etc/group"),
    ("chmod", "Users & RBAC", "chmod <octal> <path> — change file permissions mode"),
    ("chown", "Users & RBAC", "chown <owner[:group]> <path> — change file owner/group"),
    ("chflags", "Users & RBAC", "chflags <flags|0> <path> — set BSD file flags (uchg/schg/nodump)"),
    ("su", "Users & RBAC", "su [username|-] — switch active user or root session"),
    ("ps", "Processes", "ps [aux] — list active kernel & shell processes"),
    ("top", "Processes", "top — display CPU, memory, and process summary"),
    ("kill", "Processes", "kill [-9] <pid> — terminate a running job/daemon PID"),
    ("pgrep", "Processes", "pgrep <pattern> — find process IDs matching pattern"),
    ("pkill", "Processes", "pkill <pattern> — terminate processes matching pattern"),
    ("nice", "Processes", "nice [-n val] <path.ex> — run a real .ex binary and record task"),
    ("nohup", "Processes", "nohup <path.ex> — run a real .ex binary immune to hangups"),
    ("daemon", "Processes", "daemon — inspect process supervisor status"),
    ("df", "Disks & LegacyFS", "df [-h] — report LegacyFS (LGFS) blocks, inodes, and mounts"),
    ("du", "Disks & LegacyFS", "du [-sh] [path] — calculate LegacyFS path byte usage"),
    ("mount", "Disks & LegacyFS", "mount [dev mp fstype] — list or register active mounts"),
    ("umount", "Disks & LegacyFS", "umount <mountpoint> — unmount registered mountpoint"),
    ("fsck", "Disks & LegacyFS", "fsck [dev] — run LegacyFS CRC32 superblock, bitmap, and inode verification"),
    ("newfs", "Disks & LegacyFS", "newfs <dev> — format and verify an in-memory LegacyFS volume"),
    ("growfs", "Disks & LegacyFS", "growfs <mountpoint> — report online volume resize status"),
    ("gpart", "Disks & LegacyFS", "gpart [show|status] — read real GPT LBA-1 via AHCI SATA controller"),
    ("geom", "Disks & LegacyFS", "geom [disk|part] list — enumerate real PCI storage & AHCI ports"),
    ("zpool", "Disks & LegacyFS", "zpool — report ZFS pool implementation status"),
    ("zfs", "Disks & LegacyFS", "zfs — report ZFS dataset implementation status"),
    ("ifconfig", "Networking", "ifconfig [dhcp|<ip>] — configure e1000/RTL8111/PCnet/VirtIO NIC & IPv4"),
    ("route", "Networking", "route — show active IPv4 routes and ARP neighbor cache"),
    ("netstat", "Networking", "netstat [-i] — show live NIC TX/RX counters & hardware link state"),
    ("sockstat", "Networking", "sockstat — report TCP/UDP socket layer status"),
    ("ping", "Networking", "ping [-c n] <host> — send real ICMP Echo requests via IPv4/ARP/DNS"),
    ("traceroute", "Networking", "traceroute — report ICMP/IPv4 traceroute implementation status"),
    ("hostname", "Networking", "hostname [name] — show or update /etc/rc.conf hostname"),
    ("ssh", "Networking", "ssh — report OpenSSH/TLS implementation status"),
    ("fetch", "Networking", "fetch <url|file://> — read local LegacyFS file or offline XML repo"),
    ("service", "Services & boot", "service — report service supervisor implementation status"),
    ("sysrc", "Services & boot", "sysrc [-a|key|key=val] — read or update /etc/rc.conf"),
    ("rcctl", "Services & boot", "rcctl — list real rc.conf configuration entries"),
    ("shutdown", "Services & boot", "shutdown [-p|-r] — power off or reboot via ACPI/8042"),
    ("reboot", "Services & boot", "reboot — reset machine via 8042 controller"),
    ("init", "Services & boot", "init <0|1|6> — change runlevel (0=halt, 1=single, 6=reboot)"),
    ("dmesg", "Services & boot", "dmesg — display kernel boot & subsystem log buffer"),
    ("kenv", "Services & boot", "kenv [key] — display kernel environment variables"),
    ("uname", "Inspection", "uname [-a] — display OS, release, and x86_64 architecture"),
    ("sysctl", "Inspection", "sysctl [-a|prefix] — inspect live kernel tunables"),
    ("vmstat", "Inspection", "vmstat — report memory frames, heap, and PIT interrupts"),
    ("iostat", "Inspection", "iostat — display LegacyFS block I/O & ATA/AHCI status"),
    ("systat", "Inspection", "systat — unified CPU, RAM, PCI, USB, and framebuffer snapshot"),
    ("fstat", "Inspection", "fstat — list live tracked processes and active devices"),
    ("ktrace", "Inspection", "ktrace <cmd...> — trace kernel execution timing"),
    ("truss", "Inspection", "truss <cmd...> — trace ABI & execution steps for .ex or command"),
    ("pkg", "Packages", "pkg [list|info|verify|search|which] — inspect installed .rpkg packages"),
    ("app", "Applications", "app [list|catalog|install|launch|stop|remove|info] — native .ex app manager"),
    ("legacy-update", "Packages", "legacy-update [IDS] — verify .rpkg packages & XML manifest"),
    ("man", "Help", "man <cmd> — display manual entry for a command"),
    ("apropos", "Help", "apropos <kw> — search manual summaries by keyword"),
    ("whatis", "Help", "whatis <cmd> — one-line command description"),
    ("which", "Help", "which <cmd> — locate built-in or /bin/*.ex executable"),
    ("whereis", "Help", "whereis <name> — locate binary, library, or config path"),
    ("type", "Help", "type <cmd> — report whether command is shell builtin or .ex"),
    ("hwprofile", "Hardware", "hwprofile — show VirtualBox/AMD/NVIDIA/Generic auto-detection"),
    ("usb", "Hardware", "usb | lsusb — inspect USB 1.0/1.1/2.0/3.0/3.1 controllers"),
    ("lsusb", "Hardware", "lsusb — inspect USB 1.0/1.1/2.0/3.0/3.1 controllers"),
    ("lspci", "Hardware", "lspci — enumerate PCI/PCIe devices and bound .kl drivers"),
    ("lsblk", "Hardware", "lsblk — probe AHCI/NVMe/ATA block storage devices"),
    ("devinfo", "Hardware", "devinfo — display device tree and PCI driver bindings"),
    ("acpi", "Hardware", "acpi — inspect ACPI RSDP and RSDT/XSDT tables"),
    ("kldstat", "Kernel", "kldstat — list loaded .kl kernel dynamic libraries"),
    ("exec", "Kernel", "exec <path.ex> — natively execute LXEX binary in ring0"),
    ("clear", "Terminal", "clear — clear the vt0 framebuffer console"),
    ("date", "System", "date [utc|sync] — display local/UTC CMOS RTC time or sync via SNTP"),
    ("install", "System", "install — interactive BSD-style installer (keymap, timezone, clock, user, MBR + LegacyFS)"),
    ("uptime", "System", "uptime — display system uptime from PIT 100Hz timer"),
    ("head", "Files & text", "head <path> [n] — display first lines of a text file"),
    ("stat", "Files & text", "stat <path> — display LegacyFS inode, size, CRC32, mode, owner, flags"),
    ("touch", "Files & text", "touch <path> — create empty file in LegacyFS"),
    ("poweroff", "Services & boot", "poweroff — power off machine via ACPI"),
    ("netcheck", "Networking", "netcheck | internet — verify NIC link & gateway ARP/NAT connectivity"),
    ("beep", "Hardware", "beep <time> [hz] — test audio speaker (e.g. 'beep 5s', 'beep 500ms', 'beep 440 2s')"),
    ("startde", "Graphics", "startde [--enable|--disable|--status] — launch or auto-boot Desktop Environment"),
    ("nic", "Networking", "nic [arp <a.b.c.d>] — start the RTL8168/8111 packet driver, optionally send an ARP request and wait for the reply"),
    ("stopde", "Graphics", "stopde — close the running Desktop Environment and return to the CLI (run it from the desktop Terminal)"),
    ("ui", "Graphics", "ui | desktop — launch interactive framebuffer Graphical Customizer"),
    ("sync", "Disks & LegacyFS", "sync — flush modified LegacyFS files to persistent disk"),
    ("py", "Toolchains", "py <script.py> — run Python 3 subset script via in-kernel libpy interpreter"),
    ("cc", "Toolchains", "cc <prog.c> [out.ex] — compile C source to native x86_64 LXEX binary"),
    ("cppc", "Toolchains", "cppc <prog.cpp> [out.ex] — compile C++ source to native x86_64 LXEX binary"),
    ("rustc", "Toolchains", "rustc <prog.rs> [out.ex] — compile Rust source to native x86_64 LXEX binary"),
    ("asm", "Toolchains", "asm <prog.asm> [out.ex] — assemble Intel x86_64 ASM to native LXEX binary"),
    ("lc", "Toolchains", "lc <prog.leg> [out.ex] — compile Leg source to native x86_64 LXEX binary"),
];

pub fn current_hostname_str() -> String {
    VFS.lock()
        .read("/etc/rc.conf")
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| get_kv_value(&s, "hostname"))
        .unwrap_or_else(|| String::from("legacyos-amd64"))
}

pub fn fetchy_cmd(tsc_mhz: u32, hw_profile: HardwareProfile, session: &SessionContext) {
    let cpu = crate::hal::cpu_info();
    let mem = *MEMORY_SUMMARY.lock();
    let pci = unsafe { scan_pci() };
    let platform = detect_hardware_profile(cpu, &pci);
    let detail = crate::hal::detect_detailed_components(cpu, &pci);
    let vk = gfx::probe_vulkan_runtime();
    let net_hw = crate::hal::probe_network_hardware();
    let geom = gfx::geometry();
    let ticks = KERNEL_TICKS.load(Ordering::Relaxed);
    let secs = ticks / 100;
    let host = current_hostname_str();
    let root_dev = crate::persist::mounted_root_device();
    let vfs = VFS.lock();
    let pkgs = vfs.packages().len();
    let kls = vfs.loaded_kls().len();
    let files = vfs.list().len();
    drop(vfs);

    let res = match geom {
        Some(g) => format!("{}x{}x{}bpp", g.width, g.height, g.bpp),
        None => String::from("headless"),
    };
    let net_str = if net_hw.has_ethernet && net_hw.ethernet_up {
        format!("Ethernet UP ({} Mbps) [{}]", net_hw.ethernet_speed_mbps, net_hw.ethernet_name)
    } else if net_hw.has_wifi_hw {
        format!("Wi-Fi PCI detected ({}; driver NOT IMPLEMENTED)", net_hw.wifi_name)
    } else {
        String::from("Disconnected")
    };
    let usable_mib = mem.usable_bytes / (1024 * 1024);
    let heap_mib = mem.heap_bytes / (1024 * 1024);

    crate::kprintln!("   /\\____/\\    {}@{}", session.username, host);
    crate::kprintln!("  /  o  o  \\   ----------------------------------------");
    crate::kprintln!(" ( ==  ^  == ) OS:       LegacyOS/amd64 v0.2.0-kernel (MIT)");
    crate::kprintln!("  )  L E G  (  Platform: {} ({:?})", detail.environment, hw_profile);
    crate::kprintln!(" (   A C Y   ) Profile:  {}", platform.profile_name);
    crate::kprintln!("  \\   O S   /  Kernel:   x86_64 Native Rust (Limine v8)");
    crate::kprintln!("   \\_______/   CPU:      {} ({}c @ ~{} MHz)", cpu.brand, cpu.logical_cores, tsc_mhz);
    crate::kprintln!("               GPU/Disp: {} | {} | {}", detail.gpu_name, res, vk.device_name);
    crate::kprintln!("               FS/Disk:  LegacyFS on {} (4K blocks) | {} entries", root_dev, files);
    crate::kprintln!("               Audio:    {} ({}%)", crate::arch::detected_audio_hardware_label(), crate::arch::get_audio_volume());
    crate::kprintln!("               Network:  {}", net_str);
    crate::kprintln!("               Memory:   {} MiB usable | {} MiB heap | {} 4K free", usable_mib, heap_mib, mem.free_frames);
    crate::kprintln!("               USB:      {}", platform.usb_driver);
    crate::kprintln!("               Packages: {} .rpkg | {} .kl libs", pkgs, kls);
    crate::kprintln!("               Shell:    LegacyOS Shell (vt0) | Theme: {} | Up {}m {}s", fb_console::current_theme().name, secs / 60, secs % 60);
}

pub fn ls_cmd(args: &[String]) {
    let long = args.iter().any(|a| a.starts_with('-') && a.contains('l'));
    let prefix = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(|s| s.as_str())
        .unwrap_or("/");
    let vfs = VFS.lock();
    for (path, size) in vfs.list() {
        if path.starts_with(prefix) {
            if long {
                let m = vfs.meta_of(&path);
                let kind = if m.is_dir { 'd' } else { '-' };
                let perm = format_mode(m.mode);
                crate::kprintln!(
                    "{}{} {:6} {:6} flg={:#x} {:8} {}",
                    kind, perm, m.owner, m.group, m.flags, size, path
                );
            } else {
                let m = vfs.meta_of(&path);
                let tag = if m.is_dir { "<DIR>" } else { "     " };
                crate::kprintln!("  {} {:8} B  {}", tag, size, path);
            }
        }
    }
}

fn format_mode(mode: u16) -> String {
    let mut s = String::with_capacity(9);
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 7;
        s.push(if (bits & 4) != 0 { 'r' } else { '-' });
        s.push(if (bits & 2) != 0 { 'w' } else { '-' });
        s.push(if (bits & 1) != 0 { 'x' } else { '-' });
    }
    s
}

pub fn find_cmd(args: &[String]) {
    let mut base = "/";
    let mut pat: Option<&str> = None;
    let mut i = 0usize;
    while i < args.len() {
        if args[i] == "-name" {
            if let Some(p) = args.get(i + 1) {
                pat = Some(p.as_str());
                i += 2;
                continue;
            }
        } else if !args[i].starts_with('-') {
            base = args[i].as_str();
        }
        i += 1;
    }
    let vfs = VFS.lock();
    for (p, _) in vfs.list() {
        if p.starts_with(base) {
            let match_ok = match pat {
                None => true,
                Some(q) => {
                    let clean = q.trim_matches('*');
                    p.contains(clean)
                }
            };
            if match_ok {
                crate::kprintln!("{}", p);
            }
        }
    }
}

pub fn sed_cmd(args: &[String]) {
    let (Some(expr), Some(path)) = (args.first(), args.get(1)) else {
        crate::kprintln!("Usage: sed s/old/new/[g] <path>");
        return;
    };
    let clean = expr.trim_matches('\'').trim_matches('"');
    let Some(rest) = clean.strip_prefix("s/") else {
        crate::kprintln!("sed: expected s/old/new/[g]");
        return;
    };
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() < 2 {
        crate::kprintln!("sed: expected s/old/new/[g]");
        return;
    }
    let old = parts[0];
    let new = parts[1];
    let global = parts.get(2).map(|f| f.contains('g')).unwrap_or(false);
    let vfs = VFS.lock();
    match vfs.read(path).and_then(|b| String::from_utf8(b).ok()) {
        Some(txt) => {
            for line in txt.lines() {
                if global {
                    crate::kprintln!("{}", line.replace(old, new));
                } else {
                    crate::kprintln!("{}", line.replacen(old, new, 1));
                }
            }
        }
        None => crate::kprintln!("sed: {}: not found or binary", path),
    }
}

pub fn awk_cmd(args: &[String]) {
    let (Some(prog), Some(path)) = (args.first(), args.get(1)) else {
        crate::kprintln!("Usage: awk '{{print $1}}' <path>");
        return;
    };
    let col_idx: usize = prog
        .split('$')
        .nth(1)
        .and_then(|s| s.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok())
        .unwrap_or(1);
    let vfs = VFS.lock();
    match vfs.read(path).and_then(|b| String::from_utf8(b).ok()) {
        Some(txt) => {
            for line in txt.lines() {
                if col_idx == 0 {
                    crate::kprintln!("{}", line);
                } else if let Some(field) = line.split_whitespace().nth(col_idx - 1) {
                    crate::kprintln!("{}", field);
                }
            }
        }
        None => crate::kprintln!("awk: {}: not found or binary", path),
    }
}

pub fn less_cmd(path: Option<&str>) {
    let Some(p) = path else {
        crate::kprintln!("Usage: less <path>");
        return;
    };
    let lines: Vec<String> = {
        let vfs = VFS.lock();
        match vfs.read(p).and_then(|b| String::from_utf8(b).ok()) {
            Some(txt) => txt.lines().map(String::from).collect(),
            None => {
                crate::kprintln!("less: {}: not found or binary", p);
                return;
            }
        }
    };
    let (_, max_rows) = fb_console::screen_dimensions();
    let page = max_rows.saturating_sub(3).max(8);
    if lines.len() <= page {
        for l in &lines {
            crate::kprintln!("{}", l);
        }
        return;
    }

    let was_raw = is_raw_key_mode();
    set_raw_key_mode(false);
    drain_input_buffers();
    fb_console::mark_tui_framebuffer_used();

    let mut offset = 0usize;
    loop {
        fb_console::clear_screen();
        crate::kprintln!("--- {} (lines {}-{}/{}, Space/Down=next, Up=prev, q=quit) ---",
            p, offset + 1, (offset + page).min(lines.len()), lines.len());
        for l in lines.iter().skip(offset).take(page) {
            crate::kprintln!("{}", l);
        }
        let ev = loop {
            if let Some(k) = pop_key_event() {
                break k;
            }
            x86_64::instructions::hlt();
        };
        match ev {
            b'q' | b'Q' | KEY_ESC => {
                crate::kprintln!();
                break;
            }
            b' ' | b'j' | KEY_DOWN => {
                if offset + page < lines.len() {
                    offset += page;
                }
            }
            b'\n' => {
                if offset + 1 < lines.len() {
                    offset += 1;
                }
            }
            b'k' | KEY_UP => {
                offset = offset.saturating_sub(page / 2).max(0);
            }
            _ => {}
        }
    }

    set_raw_key_mode(was_raw);
    drain_input_buffers();
    fb_console::restore_console_view();
}

pub fn tar_cmd(args: &[String], has_root: bool) {
    let Some(flags) = args.first() else {
        crate::kprintln!("Usage: tar <cf|tf|xf> <archive.tar> [files...]");
        return;
    };
    let Some(archive) = args.get(1) else {
        crate::kprintln!("Usage: tar <cf|tf|xf> <archive.tar> [files...]");
        return;
    };
    if flags.contains('c') {
        if (archive.starts_with("/etc") || archive.starts_with("/bin") || archive.starts_with("/lib")) && !has_root {
            crate::kprintln!("[PERM] Root required to write system archive {}", archive);
            return;
        }
        let sources: Vec<String> = args.iter().skip(2).cloned().collect();
        if sources.is_empty() {
            crate::kprintln!("tar: specify one or more source paths");
            return;
        }
        let mut out = Vec::new();
        let vfs = VFS.lock();
        let mut count = 0usize;
        for src in &sources {
            if let Some(data) = vfs.read(src) {
                let mut hdr = [0u8; 512];
                let name_b = src.as_bytes();
                let nlen = name_b.len().min(99);
                hdr[0..nlen].copy_from_slice(&name_b[..nlen]);
                hdr[100..108].copy_from_slice(b"0000644\0");
                let sz_oct = format!("{:011o}\0", data.len());
                hdr[124..136].copy_from_slice(sz_oct.as_bytes());
                hdr[156] = b'0';
                hdr[257..263].copy_from_slice(b"ustar\0");
                hdr[148..156].fill(b' ');
                let csum = ustar_header_checksum(&hdr);
                let c_oct = format!("{:06o}\0 ", csum);
                hdr[148..156].copy_from_slice(c_oct.as_bytes());
                out.extend_from_slice(&hdr);
                out.extend_from_slice(&data);
                let pad = (512 - (data.len() % 512)) % 512;
                out.resize(out.len() + pad, 0);
                count += 1;
            }
        }
        drop(vfs);
        out.resize(out.len() + 1024, 0);
        let total = out.len();
        VFS.lock().write(archive, out);
        crate::kprintln!("[tar] Created {} ({} entries, {} B ustar)", archive, count, total);
    } else if flags.contains('t') || flags.contains('x') {
        let extract = flags.contains('x');
        let raw = match VFS.lock().read(archive) {
            Some(b) => b,
            None => {
                crate::kprintln!("tar: {}: not found", archive);
                return;
            }
        };
        let mut off = 0usize;
        while off + 512 <= raw.len() {
            let hdr = &raw[off..off + 512];
            if hdr.iter().all(|&b| b == 0) {
                break;
            }
            let name_end = hdr[0..100].iter().position(|&b| b == 0).unwrap_or(100);
            let name = core::str::from_utf8(&hdr[0..name_end]).unwrap_or("");
            let sz_end = hdr[124..136].iter().position(|&b| b == 0 || b == b' ').unwrap_or(12);
            let sz_str = core::str::from_utf8(&hdr[124..124 + sz_end]).unwrap_or("0").trim();
            let size = usize::from_str_radix(sz_str, 8).unwrap_or(0);
            off += 512;
            if off + size <= raw.len() {
                if extract && !name.is_empty() {
                    if (name.starts_with("/etc") || name.starts_with("/bin")) && !has_root {
                        crate::kprintln!("[PERM] skipped protected {}", name);
                    } else {
                        VFS.lock().write(name, raw[off..off + size].to_vec());
                        crate::kprintln!("x {} ({} B)", name, size);
                    }
                } else {
                    crate::kprintln!("  {:8} B  {}", size, name);
                }
            }
            let padded = ((size + 511) / 512) * 512;
            off += padded;
        }
    } else {
        crate::kprintln!("Usage: tar <cf|tf|xf> <archive.tar> [files...]");
    }
}

pub fn gzip_cmd(args: &[String], force_decomp: bool) {
    let decomp = force_decomp || args.iter().any(|a| a == "-d");
    let Some(path) = args.iter().find(|a| !a.starts_with('-')) else {
        crate::kprintln!("Usage: gzip [-d] <path>");
        return;
    };
    let raw = match VFS.lock().read(path) {
        Some(b) => b,
        None => {
            crate::kprintln!("gzip: {}: not found", path);
            return;
        }
    };
    if decomp {
        if raw.len() < 18 || raw[0] != 0x1F || raw[1] != 0x8B {
            crate::kprintln!("gzip: {} is not a valid .gz stream", path);
            return;
        }
        let mut pos = 10usize;
        let mut out = Vec::new();
        while pos + 5 <= raw.len() - 8 {
            let bfinal = (raw[pos] & 1) != 0;
            let btype = (raw[pos] >> 1) & 3;
            pos += 1;
            if btype != 0 {
                crate::kprintln!("gzip: only stored DEFLATE blocks supported in stage1 kernel");
                return;
            }
            let len = u16::from_le_bytes([raw[pos], raw[pos + 1]]) as usize;
            pos += 4;
            if pos + len > raw.len() - 8 {
                break;
            }
            out.extend_from_slice(&raw[pos..pos + len]);
            pos += len;
            if bfinal {
                break;
            }
        }
        let out_path = path.strip_suffix(".gz").unwrap_or("/tmp/gunzip.out");
        let sz = out.len();
        VFS.lock().write(out_path, out);
        crate::kprintln!("[gunzip] {} -> {} ({} B)", path, out_path, sz);
    } else {
        let mut gz = Vec::with_capacity(raw.len() + 24);
        gz.extend_from_slice(&[0x1F, 0x8B, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0x09]);
        let mut idx = 0usize;
        if raw.is_empty() {
            gz.extend_from_slice(&[0x01, 0, 0, 0xFF, 0xFF]);
        } else {
            while idx < raw.len() {
                let chunk = (raw.len() - idx).min(65535);
                let last = idx + chunk >= raw.len();
                gz.push(if last { 0x01 } else { 0x00 });
                let len_u16 = chunk as u16;
                gz.extend_from_slice(&len_u16.to_le_bytes());
                gz.extend_from_slice(&(!len_u16).to_le_bytes());
                gz.extend_from_slice(&raw[idx..idx + chunk]);
                idx += chunk;
            }
        }
        gz.extend_from_slice(&crc32_ieee(&raw).to_le_bytes());
        gz.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        let out_path = format!("{}.gz", path);
        let out_len = gz.len();
        VFS.lock().write(&out_path, gz);
        crate::kprintln!("[gzip] {} ({} B) -> {} ({} B, CRC32 OK)", path, raw.len(), out_path, out_len);
    }
}

pub fn groups_cmd(target: Option<&str>, session: &SessionContext) {
    let who = target.unwrap_or(&session.username);
    let grp_txt = VFS
        .lock()
        .read("/etc/group")
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    let mut found = Vec::new();
    for line in grp_txt.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() >= 4 {
            let members: Vec<&str> = parts[3].split(',').map(|s| s.trim()).collect();
            if members.contains(&who) || (session.role == UserRole::Admin && parts[0] == "wheel") {
                found.push(parts[0]);
            }
        }
    }
    if found.is_empty() {
        found.push("staff");
    }
    crate::kprintln!("{} : {}", who, found.join(" "));
}

pub fn pw_cmd(args: &[String], has_root: bool) {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("usershow");
    match sub {
        "usershow" => {
            let target = args.get(1).map(|s| s.as_str());
            let txt = VFS
                .lock()
                .read("/etc/passwd")
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();
            for u in parse_passwd(&txt) {
                if target.is_none() || target == Some(u.username.as_str()) {
                    crate::kprintln!("{}:*:{}:{:?}:{}:{}", u.username, u.uid, u.role, u.full_name, u.home);
                }
            }
        }
        "useradd" => {
            if !has_root {
                crate::kprintln!("[PERM] Root required for pw useradd.");
                return;
            }
            let Some(uname) = args.get(1) else {
                crate::kprintln!("Usage: pw useradd <username> [-G wheel]");
                return;
            };
            let is_admin = args.iter().any(|a| a == "wheel");
            let mut vfs = VFS.lock();
            let txt = vfs.read("/etc/passwd").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
            let mut users = parse_passwd(&txt);
            if users.iter().any(|u| &u.username == uname) {
                crate::kprintln!("pw: user '{}' already exists", uname);
                return;
            }
            let uid = legacy_lib_auth::next_uid(&users);
            users.push(UserRecord {
                username: uname.clone(),
                full_name: uname.clone(),
                uid,
                role: if is_admin { UserRole::Admin } else { UserRole::Standard },
                home: format!("/home/{}", uname),
            });
            let sh = vfs.read("/etc/shadow").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
            let new_sh = upsert_shadow_entry(&sh, uname, 0x1234_5678 ^ (uid as u64), uname);
            vfs.write("/etc/passwd", serialize_passwd(&users).into_bytes());
            vfs.write("/etc/shadow", new_sh.into_bytes());
            vfs.ensure_user_home_dirs_locked(uname);
            drop(vfs);
            let _ = crate::persist::sync_vfs();
            crate::kprintln!("[pw] Added user '{}' (uid={}, default password=username)", uname, uid);
        }
        "userdel" => {
            if !has_root {
                crate::kprintln!("[PERM] Root required for pw userdel.");
                return;
            }
            let Some(uname) = args.get(1) else {
                crate::kprintln!("Usage: pw userdel <username>");
                return;
            };
            let mut vfs = VFS.lock();
            let txt = vfs.read("/etc/passwd").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
            let mut users = parse_passwd(&txt);
            let before = users.len();
            users.retain(|u| &u.username != uname);
            if users.len() == before {
                crate::kprintln!("pw: user '{}' not found", uname);
            } else {
                vfs.write("/etc/passwd", serialize_passwd(&users).into_bytes());
                drop(vfs);
                let _ = crate::persist::sync_vfs();
                crate::kprintln!("[pw] Removed user '{}'", uname);
            }
        }
        "groupmod" => {
            if !has_root {
                crate::kprintln!("[PERM] Root required for pw groupmod.");
                return;
            }
            let (Some(grp), Some(member)) = (args.get(1), args.last()) else {
                crate::kprintln!("Usage: pw groupmod <group> -m <user>");
                return;
            };
            let mut vfs = VFS.lock();
            let gtxt = vfs.read("/etc/group").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
            let mut out = String::new();
            for line in gtxt.lines() {
                if let Some(rest) = line.strip_prefix(&format!("{}:", grp)) {
                    if rest.ends_with(':') {
                        out.push_str(&format!("{}:{}{}\n", grp, rest, member));
                    } else {
                        out.push_str(&format!("{}:{},{}\n", grp, rest, member));
                    }
                } else {
                    out.push_str(line);
                    out.push('\n');
                }
            }
            vfs.write("/etc/group", out.into_bytes());
            drop(vfs);
            let _ = crate::persist::sync_vfs();
            crate::kprintln!("[pw] Added '{}' to group '{}'", member, grp);
        }
        _ => crate::kprintln!("Usage: pw [usershow [u]|useradd <u>|userdel <u>|groupmod <g> -m <u>]"),
    }
}

pub fn chmod_cmd(args: &[String], has_root: bool) {
    let (Some(mode_str), Some(path)) = (args.first(), args.get(1)) else {
        crate::kprintln!("Usage: chmod <octal_mode> <path>");
        return;
    };
    if !has_root && (path.starts_with("/etc") || path.starts_with("/bin") || path.starts_with("/lib")) {
        crate::kprintln!("[PERM] Root required.");
        return;
    }
    let Ok(mode) = u16::from_str_radix(mode_str, 8) else {
        crate::kprintln!("chmod: invalid octal mode '{}'", mode_str);
        return;
    };
    let ok = VFS.lock().chmod(path, mode);
    if ok {
        let _ = crate::persist::sync_vfs();
        crate::kprintln!("[OK] chmod {:04o} {}", mode, path);
    } else {
        crate::kprintln!("chmod: {}: not found", path);
    }
}

pub fn chown_cmd(args: &[String], has_root: bool) {
    let (Some(spec), Some(path)) = (args.first(), args.get(1)) else {
        crate::kprintln!("Usage: chown <owner[:group]> <path>");
        return;
    };
    if !has_root {
        crate::kprintln!("[PERM] Root required for chown.");
        return;
    }
    let (owner, group) = match spec.split_once(':') {
        Some((o, g)) => (o, Some(g)),
        None => (spec.as_str(), None),
    };
    let ok = VFS.lock().chown(path, owner, group);
    if ok {
        let _ = crate::persist::sync_vfs();
        crate::kprintln!("[OK] chown {} {}", spec, path);
    } else {
        crate::kprintln!("chown: {}: not found", path);
    }
}

pub fn chflags_cmd(args: &[String], has_root: bool) {
    let (Some(flag_s), Some(path)) = (args.first(), args.get(1)) else {
        crate::kprintln!("Usage: chflags <uchg|schg|nodump|0> <path>");
        return;
    };
    if !has_root {
        crate::kprintln!("[PERM] Root required for chflags.");
        return;
    }
    let flg = match flag_s.as_str() {
        "0" | "none" | "clear" => 0,
        "uchg" => 0x0002,
        "schg" => 0x20000,
        "nodump" => 0x0001,
        _ => 0x0004,
    };
    let ok = VFS.lock().chflags(path, flg);
    if ok {
        let _ = crate::persist::sync_vfs();
        crate::kprintln!("[OK] chflags {} ({:#x}) {}", flag_s, flg, path);
    } else {
        crate::kprintln!("chflags: {}: not found", path);
    }
}

pub fn ps_cmd() {
    let mut st = SYS_STATE.lock();
    st.ensure_init();
    let now = KERNEL_TICKS.load(Ordering::Relaxed);
    crate::kprintln!("  PID  PPID   UID   NI  STATE   TIME    COMMAND");
    for p in &st.procs {
        let elapsed = now.saturating_sub(p.start_tick);
        let tag = if p.nohup { " [nohup]" } else { "" };
        crate::kprintln!(
            "{:5} {:5} {:5} {:4}  {:6}  {:5}t  {}{}",
            p.pid, p.ppid, p.uid, p.nice, p.state, elapsed, p.name, tag
        );
    }
}

pub fn kill_cmd(args: &[String]) {
    let pid_arg = args.iter().find(|a| !a.starts_with('-'));
    let Some(pid) = pid_arg.and_then(|s| s.parse::<u32>().ok()) else {
        crate::kprintln!("Usage: kill [-9] <pid>");
        return;
    };
    if pid <= 2 {
        crate::kprintln!("[PERM] Cannot kill core PID {} ([kernel] / init.ex / legacy-ksh)", pid);
        return;
    }
    let mut st = SYS_STATE.lock();
    match st.kill_pid(pid) {
        Ok(proc_entry) => crate::kprintln!("[kill] Terminated PID {} ({})", proc_entry.pid, proc_entry.name),
        Err(e) => crate::kprintln!("kill: ({}) - {}", pid, e),
    }
}

pub fn pgrep_cmd(pat: Option<&str>, kill_match: bool) {
    let Some(q) = pat else {
        crate::kprintln!("Usage: {} <pattern>", if kill_match { "pkill" } else { "pgrep" });
        return;
    };
    let mut st = SYS_STATE.lock();
    st.ensure_init();
    if kill_match {
        let mut killed = Vec::new();
        st.procs.retain(|p| {
            if p.pid > 2 && p.name.contains(q) {
                killed.push((p.pid, p.name.clone()));
                false
            } else {
                true
            }
        });
        for (pid, nm) in killed {
            crate::kprintln!("[pkill] Terminated PID {} ({})", pid, nm);
        }
    } else {
        for p in &st.procs {
            if p.name.contains(q) {
                crate::kprintln!("{} {}", p.pid, p.name);
            }
        }
    }
}

pub fn spawn_job_cmd(op: &str, args: &[String], uid: u32, tsc_mhz: u32) {
    if op == "daemon" {
        crate::kprintln!("[daemon] Preemptive background daemon scheduler NOT IMPLEMENTED.");
        return;
    }
    let mut nice_val = if op == "nice" { 10i8 } else { 0i8 };
    let mut skip = 0usize;
    if op == "nice" && args.first().map(|s| s.as_str()) == Some("-n") {
        nice_val = args.get(1).and_then(|s| s.parse::<i8>().ok()).unwrap_or(10);
        skip = 2;
    }
    let Some(target) = args.get(skip) else {
        crate::kprintln!("Usage: {} <path.ex>", op);
        return;
    };
    if !target.ends_with(".ex") {
        crate::kprintln!(
            "[{}] General non-.ex process fork/backgrounding NOT IMPLEMENTED; specify a real .ex binary path.",
            op
        );
        return;
    }
    match crate::exec::execute_ex_binary(target, tsc_mhz) {
        Ok(rep) => {
            let ticks = KERNEL_TICKS.load(Ordering::Relaxed);
            let pid = SYS_STATE.lock().spawn_job(
                uid,
                nice_val,
                "DONE",
                target.clone(),
                target.clone(),
                op == "nohup",
                ticks,
                rep.cycles,
                (rep.payload_len + 4095) / 1024,
            );
            crate::kprintln!(
                "[{}] Executed {} (PID {}, exit={}, cycles={})",
                op, target, pid, rep.exit_code, rep.cycles
            );
        }
        Err(e) => crate::kprintln!("[{}] {}: {}", op, target, e),
    }
}

pub fn df_cmd() {
    let mut st = SYS_STATE.lock();
    st.ensure_init();
    let stats = VFS.lock().fs_stats();
    crate::kprintln!("Filesystem        Type       Size     Used    Avail  Capacity  Inodes    Mounted on");
    for m in &st.mounts {
        if m.mountpoint == "/" {
            if let Some(ref s) = stats {
                let total_k = (s.total_blocks as u64 * s.block_size as u64) / 1024;
                let used_k = (s.used_blocks as u64 * s.block_size as u64) / 1024;
                let avail_k = (s.free_blocks as u64 * s.block_size as u64) / 1024;
                let pct = ((s.used_blocks as u64 * 100) / (s.total_blocks as u64).max(1)).min(100);
                crate::kprintln!(
                    "{:16}  {:9}  {:5}K  {:5}K  {:5}K  {:6}%   {}/{}  {}",
                    m.device, m.fstype, total_k, used_k, avail_k, pct, s.used_inodes, s.max_inodes, m.mountpoint
                );
            } else {
                crate::kprintln!("{:16}  {:9}  (unmounted)", m.device, m.fstype);
            }
        } else {
            crate::kprintln!(
                "{:16}  {:9}      -       -       -        -   -         {}",
                m.device, m.fstype, m.mountpoint
            );
        }
    }
}

pub fn du_cmd(args: &[String]) {
    let prefix = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(|s| s.as_str())
        .unwrap_or("/");
    let sum_only = args.iter().any(|a| a.starts_with('-') && a.contains('s'));
    let vfs = VFS.lock();
    let mut total = 0usize;
    for (p, sz) in vfs.list() {
        if p.starts_with(prefix) {
            total += sz;
            if !sum_only {
                crate::kprintln!("{:8}  {}", ((sz + 1023) / 1024).max(1), p);
            }
        }
    }
    crate::kprintln!("{:8}K total ({} B) in {}", (total + 1023) / 1024, total, prefix);
}

pub fn mount_cmd(args: &[String], has_root: bool) {
    let mut st = SYS_STATE.lock();
    st.ensure_init();
    if args.is_empty() {
        for m in &st.mounts {
            crate::kprintln!("{} on {} ({}, {})", m.device, m.mountpoint, m.fstype, m.options);
        }
        return;
    }
    if !has_root {
        crate::kprintln!("[PERM] Root required to register mountpoints.");
        return;
    }
    if args.len() < 2 {
        crate::kprintln!("Usage: mount <device> <mountpoint> [fstype]");
        return;
    }
    let fstype = args.get(2).cloned().unwrap_or_else(|| String::from("legacyfs"));
    st.mounts.push(MountEntry {
        device: args[0].clone(),
        mountpoint: args[1].clone(),
        fstype: fstype.clone(),
        options: String::from("rw"),
    });
    drop(st);
    VFS.lock().mkdir(&args[1]);
    crate::kprintln!("[mount] Registered {} on {} ({})", args[0], args[1], fstype);
}

pub fn umount_cmd(target: Option<&str>, has_root: bool) {
    let Some(mp) = target else {
        crate::kprintln!("Usage: umount <mountpoint>");
        return;
    };
    if !has_root {
        crate::kprintln!("[PERM] Root required to unmount.");
        return;
    }
    if mp == "/" {
        crate::kprintln!("umount: /: target is busy");
        return;
    }
    let mut st = SYS_STATE.lock();
    st.ensure_init();
    let before = st.mounts.len();
    st.mounts.retain(|m| m.mountpoint != mp);
    if st.mounts.len() < before {
        crate::kprintln!("[umount] Unmounted {}", mp);
    } else {
        crate::kprintln!("umount: {}: not currently mounted", mp);
    }
}

pub fn fsck_cmd(dev: Option<&str>) {
    let target = dev.unwrap_or("/");
    let vfs = VFS.lock();
    let Some(rep) = vfs.fsck() else {
        crate::kprintln!("fsck: LegacyFS root volume not mounted.");
        return;
    };
    crate::kprintln!("** Checking LegacyFS (LGFS) on {} **", target);
    crate::kprintln!("** Superblock CRC32: {}", if rep.superblock_crc_ok { "VALID" } else { "CORRUPT" });
    crate::kprintln!(
        "** Walked {} inodes, {} files, {} blocks (CRC mismatches={})",
        rep.checked_inodes, rep.checked_files, rep.checked_blocks, rep.crc_mismatches
    );
    crate::kprintln!(
        "** Bitmap free blocks: {} (Superblock: {})",
        rep.free_blocks_bitmap, rep.free_blocks_superblock
    );
    if rep.errors.is_empty() {
        crate::kprintln!("** CLEAN: {} verified cleanly with LegacyFS.", target);
    } else {
        for e in &rep.errors {
            crate::kprintln!("  [ERR] {}", e);
        }
    }
}

pub fn newfs_cmd(dev: Option<&str>, has_root: bool) {
    let Some(d) = dev else {
        crate::kprintln!("Usage: newfs <ramdisk|testvol>");
        return;
    };
    if !has_root {
        crate::kprintln!("[PERM] Root required for newfs.");
        return;
    }
    // Format and fsck-verify a real LegacyFS RamBlockDevice volume safely without wiping live /
    let blk_dev = legacy_lib_legacyfs::RamBlockDevice::new(512);
    match legacy_lib_legacyfs::LegacyFsVolume::mkfs(blk_dev, d, 128) {
        Ok(mut vol) => {
            let _ = vol.write_file("/.legacyfs-label", d.as_bytes(), KERNEL_TICKS.load(Ordering::Relaxed));
            let s = vol.stats();
            let rep = vol.fsck();
            crate::kprintln!(
                "[newfs] Formatted real LegacyFS (LGFS) volume '{}' ({} blocks x {}B, {} inodes, fsck_valid={})",
                s.label, s.total_blocks, s.block_size, s.max_inodes, rep.valid
            );
        }
        Err(e) => crate::kprintln!("[newfs] Error: {}", e.as_str()),
    }
}

pub fn growfs_cmd(_mp: Option<&str>, _has_root: bool) {
    crate::kprintln!("growfs: NOT IMPLEMENTED — online LegacyFS superblock expansion is not supported yet.");
}

pub fn gpart_geom_cmd(is_geom: bool) {
    let devs = unsafe { scan_pci() };
    let mut ahci_found = false;
    for d in &devs {
        if d.class_code == 0x01 {
            crate::kprintln!(
                "  PCI Storage: {:02x}:{:02x}.{} {:04x}:{:04x} ({})",
                d.bus, d.dev, d.func, d.vendor_id, d.device_id, d.description
            );
        }
        if legacy_drv_ahci::drv_ahci_match(d.class_code, d.subclass, d.prog_if) && d.bar5_phys != 0 {
            ahci_found = true;
            unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
            if let Some(abar) = unsafe { map_mmio_pages(d.bar5_phys, 4) } {
                let info = unsafe { legacy_drv_ahci::probe_ahci_abar(abar) };
                let ports = unsafe { legacy_drv_ahci::probe_ahci_ports(abar, info.ports_implemented_mask) };
                for p in ports {
                    if p.kind == legacy_drv_ahci::AhciDeviceKind::SataDisk {
                        if let Some((dma_phys, dma_virt)) = alloc_dma_page() {
                            let res = unsafe {
                                legacy_drv_ahci::ahci_read_sectors(abar, p.port, 1, 1, dma_virt, dma_phys)
                            };
                            free_dma_page(dma_phys);
                            match res {
                                Ok(sec1) => {
                                    if let Some(gpt) = legacy_lib_fs::parse_gpt_header(&sec1) {
                                        crate::kprintln!(
                                            "  ahci{} port {}: GPT rev={:#x} first_lba={} last_lba={} entries={}",
                                            d.bus, p.port, gpt.revision, gpt.first_usable_lba, gpt.last_usable_lba, gpt.num_partition_entries
                                        );
                                    } else {
                                        crate::kprintln!(
                                            "  ahci{} port {}: LBA-1 read OK (512 B), no 'EFI PART' GPT header present",
                                            d.bus, p.port
                                        );
                                    }
                                }
                                Err(e) => crate::kprintln!("  ahci{} port {}: DMA sector read failed ({})", d.bus, p.port, e),
                            }
                        }
                    } else if is_geom {
                        crate::kprintln!("  ahci{} port {}: {:?} ({}.{} Gbps)", d.bus, p.port, p.kind, p.speed_gbps_x10 / 10, p.speed_gbps_x10 % 10);
                    }
                }
            }
        }
    }
    if !ahci_found {
        crate::kprintln!("No AHCI SATA controller found; only in-RAM LegacyFS (ram0) is mounted.");
    }
}

pub fn zpool_cmd(_args: &[String]) {
    crate::kprintln!("zpool: NOT IMPLEMENTED — Active native filesystem is LegacyFS (LGFS) on ram0. Use 'df', 'fsck', or 'du'.");
}

pub fn zfs_cmd(_args: &[String], _has_root: bool) {
    crate::kprintln!("zfs: NOT IMPLEMENTED — Active native filesystem is LegacyFS (LGFS) on ram0. Use 'df', 'fsck', or 'du'.");
}

pub fn net_cmds(op: &str, args: &[String], tsc_mhz: u32) {
    match op {
        "route" => {
            if let Some(s) = crate::net::snapshot() {
                crate::kprintln!("Routing tables (Internet):");
                crate::kprintln!("Destination        Gateway            Flags   Netif");
                if s.ip != [0; 4] {
                    if s.gateway != [0; 4] {
                        crate::kprintln!(
                            "default            {:<18} UGS     {}",
                            crate::net::format_ipv4(s.gateway),
                            s.ifname
                        );
                    }
                    let net_addr = [
                        s.ip[0] & s.mask[0],
                        s.ip[1] & s.mask[1],
                        s.ip[2] & s.mask[2],
                        s.ip[3] & s.mask[3],
                    ];
                    crate::kprintln!(
                        "{:<18} link#1             U       {}",
                        crate::net::format_ipv4(net_addr),
                        s.ifname
                    );
                }
                crate::kprintln!("127.0.0.1          link#0             UH      lo0");
                let arps = crate::net::arp_entries();
                if !arps.is_empty() {
                    crate::kprintln!("ARP neighbors:");
                    for (ip, mac) in arps {
                        crate::kprintln!(
                            "  {:<16} -> {}",
                            crate::net::format_ipv4(ip),
                            crate::net::format_mac(mac)
                        );
                    }
                }
            } else {
                crate::kprintln!("route: no active interface yet (run 'ifconfig dhcp' or 'netcheck').");
            }
        }
        "netstat" => {
            let devs = unsafe { scan_pci() };
            let mut found = false;
            if let Some(s) = crate::net::snapshot() {
                found = true;
                crate::kprintln!(
                    "{}: {} link={} speed={}Mbps duplex={} mac={} inet={} tx={} rx={}",
                    s.ifname,
                    s.driver_name,
                    if s.link_up { "UP" } else { "DOWN" },
                    s.speed_mbps,
                    if s.full_duplex { "full" } else { "half" },
                    crate::net::format_mac(s.mac),
                    crate::net::format_ipv4(s.ip),
                    s.tx_frames,
                    s.rx_frames
                );
            }
            for d in devs {
                if legacy_drv_e1000::drv_e1000_match(d.vendor_id, d.device_id) && d.bar0_phys != 0 {
                    unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
                    if let Some(mmio) = unsafe { map_mmio_pages(d.bar0_phys, 24) } {
                        let info = unsafe { legacy_drv_e1000::probe_e1000_mmio(mmio) };
                        found = true;
                        crate::kprintln!(
                            "em0 [{}]: link={} speed={}Mbps mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} hw_tx={} hw_rx={}",
                            legacy_drv_e1000::device_name(d.device_id),
                            if info.link_up { "UP" } else { "DOWN" },
                            info.speed_mbps,
                            info.mac[0], info.mac[1], info.mac[2], info.mac[3], info.mac[4], info.mac[5],
                            info.good_tx_packets, info.good_rx_packets
                        );
                    }
                } else if legacy_drv_e1000e::drv_e1000e_match(d.vendor_id, d.device_id) && d.bar0_phys != 0 {
                    unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
                    if let Some(mmio) = unsafe { map_mmio_pages(d.bar0_phys, 32) } {
                        let info = unsafe { legacy_drv_e1000e::probe_e1000e_mmio(mmio) };
                        found = true;
                        crate::kprintln!(
                            "em0 (e1000e): link={} speed={}Mbps mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} hw_tx={} hw_rx={}",
                            if info.link_up { "UP" } else { "DOWN" },
                            info.speed_mbps,
                            info.mac[0], info.mac[1], info.mac[2], info.mac[3], info.mac[4], info.mac[5],
                            info.good_tx_packets, info.good_rx_packets
                        );
                    }
                } else if !crate::rtlnic::is_active() && legacy_drv_rtl8169::drv_rtl8169_match(d.vendor_id, d.device_id) {
                    let bar = unsafe { crate::rtlnic::resolve_rtl_mmio_bar(&d) };
                    if bar != 0 {
                        unsafe {
                            crate::hal::pci_ensure_d0(d.bus, d.dev, d.func);
                            crate::hal::pci_enable_all_busmaster(d.bus, d.dev, d.func);
                        }
                        if let Some(mmio) = unsafe { map_mmio_pages(bar, 1) } {
                            let info = unsafe { legacy_drv_rtl8169::probe_rtl8169_mmio(mmio, d.device_id) };
                            found = true;
                            crate::kprintln!(
                                "re0 ({}): link={} speed={}Mbps mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                                info.family,
                                if info.link_up { "UP" } else { "DOWN" },
                                info.speed_mbps,
                                info.mac[0], info.mac[1], info.mac[2], info.mac[3], info.mac[4], info.mac[5]
                            );
                        }
                    }
                } else if legacy_drv_pcnet::drv_pcnet_match(d.vendor_id, d.device_id) {
                    found = true;
                    crate::kprintln!("pcn0: AMD PCnet-FAST III PCI {:04x}:{:04x}", d.vendor_id, d.device_id);
                } else if legacy_drv_virtio::drv_virtio_match(d.vendor_id, d.device_id)
                    && matches!(
                        legacy_drv_virtio::classify_virtio_device(d.device_id),
                        legacy_drv_virtio::VirtioDeviceKind::Network
                    )
                {
                    found = true;
                    crate::kprintln!("vtnet0: VirtIO PCI Network Adapter {:04x}:{:04x}", d.vendor_id, d.device_id);
                }
            }
            if !found {
                crate::kprintln!("netstat: no supported NIC detected.");
            }
        }
        "sockstat" => {
            crate::kprintln!("sockstat: POSIX TCP/UDP socket table NOT IMPLEMENTED (kernel UDP/ICMP/DHCP/DNS active in net engine).");
        }
        "ping" => {
            let mut count: u16 = 4;
            let mut target: &str = "gateway";
            let mut idx = 0usize;
            while idx < args.len() {
                let a = args[idx].as_str();
                if a == "-c" {
                    if let Some(n) = args.get(idx + 1).and_then(|s| s.parse::<u16>().ok()) {
                        count = n.clamp(1, 16);
                    }
                    idx += 2;
                    continue;
                }
                if !a.starts_with('-') {
                    target = a;
                }
                idx += 1;
            }
            let rep = crate::net::ping_host(target, count, tsc_mhz);
            if let Some(err) = rep.fatal_err {
                crate::kprintln!("ping: {}", err);
                return;
            }
            crate::kprintln!(
                "PING {} ({}) via {}:",
                rep.target_label,
                crate::net::format_ipv4(rep.dst_ip),
                rep.ifname
            );
            for s in &rep.samples {
                if s.ok {
                    crate::kprintln!(
                        "64 bytes from {}: icmp_seq={} ttl={} time={} us",
                        crate::net::format_ipv4(rep.dst_ip),
                        s.seq,
                        s.ttl,
                        s.rtt_us
                    );
                } else {
                    crate::kprintln!(
                        "icmp_seq={} {}",
                        s.seq,
                        s.err.as_deref().unwrap_or("timeout")
                    );
                }
            }
            let loss = if rep.tx == 0 {
                100
            } else {
                ((rep.tx.saturating_sub(rep.rx) as u32) * 100) / (rep.tx as u32)
            };
            crate::kprintln!(
                "--- {} ping statistics ---\n{} packets transmitted, {} packets received, {}% packet loss",
                rep.target_label, rep.tx, rep.rx, loss
            );
        }
        "traceroute" => {
            crate::kprintln!("traceroute: IPv4/ICMP multi-hop probe NOT IMPLEMENTED.");
        }
        "ssh" => {
            crate::kprintln!("ssh: OpenSSH / TCP / TLS stack NOT IMPLEMENTED.");
        }
        "fetch" => {
            let Some(url) = args.first() else {
                crate::kprintln!("Usage: fetch <http://host/path | file:///path> [out_path]");
                return;
            };
            if let Some(local) = url.strip_prefix("file://") {
                let vfs = VFS.lock();
                match vfs.read(local) {
                    Some(b) => crate::kprintln!("[fetch] Local {} ({} B)", local, b.len()),
                    None => crate::kprintln!("[fetch] {}: not in LegacyFS", local),
                }
            } else {
                match crate::net::http_get(url, tsc_mhz) {
                    Ok(resp) => {
                        crate::kprintln!(
                            "[fetch] HTTP {} {} | {} | {} B ({})",
                            resp.status_code, resp.status_text, resp.content_type, resp.body.len(), resp.final_url
                        );
                        if let Some(out_path) = args.get(1) {
                            let len = resp.body.len();
                            VFS.lock().write(out_path, resp.body);
                            let _ = crate::persist::sync_vfs();
                            crate::kprintln!("[fetch] Saved {} bytes to {}", len, out_path);
                        } else if let Ok(txt) = core::str::from_utf8(&resp.body) {
                            for line in txt.lines().take(24) {
                                crate::kprintln!("{}", line);
                            }
                            if txt.lines().count() > 24 {
                                crate::kprintln!("... ({} total bytes; pass an output path to save)", resp.body.len());
                            }
                        }
                    }
                    Err(e) => crate::kprintln!("[fetch] {}", e),
                }
            }
        }
        _ => {}
    }
}

pub fn service_cmd(_args: &[String], _has_root: bool) {
    crate::kprintln!("service: multi-daemon init/rc.d supervisor NOT IMPLEMENTED (check '/etc/rc.conf' with 'sysrc -a' or manage apps with 'app list').");
}

pub fn sysrc_cmd(args: &[String], has_root: bool) {
    let mut vfs = VFS.lock();
    let rc = vfs.read("/etc/rc.conf").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
    if args.is_empty() || args.first().map(|s| s.as_str()) == Some("-a") {
        for (k, v) in parse_kv_config(&rc) {
            crate::kprintln!("{}: {}", k, v);
        }
        return;
    }
    let expr = &args[0];
    if let Some((k, v)) = expr.split_once('=') {
        if !has_root {
            crate::kprintln!("[PERM] Root required to modify /etc/rc.conf.");
            return;
        }
        let key = k.trim();
        let val = v.trim().trim_matches('"');
        let updated = set_kv_value(&rc, key, val, true);
        vfs.write("/etc/rc.conf", updated.into_bytes());
        drop(vfs);
        let _ = crate::persist::sync_vfs();
        if key == "keymap" {
            let _ = crate::arch::set_keymap(val);
        } else if key == "hostname" {
            fb_console::set_hostname(val);
        } else if key == "console_theme" {
            if let Some(t) = legacy_lib_ui::theme_by_name(val) {
                fb_console::apply_theme(t);
            }
        }
        crate::kprintln!("{}: -> {}", key, val);
    } else if let Some(val) = get_kv_value(&rc, expr) {
        crate::kprintln!("{}: {}", expr, val);
    } else {
        crate::kprintln!("sysrc: unknown variable '{}'", expr);
    }
}

pub fn rcctl_cmd(_args: &[String], _has_root: bool) {
    let rc = VFS.lock().read("/etc/rc.conf").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
    crate::kprintln!("rcctl: daemon control NOT IMPLEMENTED; current /etc/rc.conf settings:");
    for (k, v) in parse_kv_config(&rc) {
        crate::kprintln!("  {}={}", k, v);
    }
}

pub fn shutdown_init_cmd(op: &str, args: &[String], has_root: bool) {
    if !has_root {
        crate::kprintln!("[PERM] Root required for '{}'.", op);
        return;
    }
    let first = args.first().map(|s| s.as_str()).unwrap_or("");
    if (op == "shutdown" && first == "-r") || (op == "init" && first == "6") {
        let _ = crate::persist::sync_vfs();
        crate::kprintln!("[init] Rebooting LegacyOS...");
        reboot_8042();
    } else if (op == "shutdown" && (first == "-p" || first == "-h" || first.is_empty()))
        || (op == "init" && first == "0")
    {
        let _ = crate::persist::sync_vfs();
        crate::kprintln!("[init] Powering off LegacyOS...");
        system_poweroff();
    } else {
        crate::kprintln!("Usage: shutdown [-p|-r] | init <0|6>");
    }
}

pub fn kenv_cmd(filter: Option<&str>) {
    let cpu = crate::hal::cpu_info();
    let mount_from = format!("{}:legacyfs", crate::persist::mounted_root_device());
    let pairs = [
        ("kern.loader", "Limine v8"),
        ("kern.ostype", "LegacyOS"),
        ("kern.arch", "x86_64"),
        ("hw.hv", cpu.hypervisor_sig.as_str()),
        ("vfs.root.mountfrom", mount_from.as_str()),
        ("console", "vt0,comconsole"),
    ];
    for (k, v) in pairs {
        if filter.is_none() || Some(k) == filter {
            crate::kprintln!("{}=\"{}\"", k, v);
        }
    }
}

pub fn iostat_systat_fstat_cmd(op: &str) {
    let mem = *MEMORY_SUMMARY.lock();
    let ticks = KERNEL_TICKS.load(Ordering::Relaxed);
    match op {
        "iostat" => {
            let pri = unsafe { Port::<u8>::new(ATA_PRIMARY_IO + 7).read() };
            let sec = unsafe { Port::<u8>::new(ATA_SECONDARY_IO + 7).read() };
            let fs = VFS.lock().fs_stats();
            if let Some(s) = fs {
                crate::kprintln!(
                    "LegacyFS ({}): block_size={}B used={}/{} blocks ({} allocated) read_ops={} write_ops={}",
                    crate::persist::mounted_root_device(), s.block_size, s.used_blocks, s.total_blocks, s.backing_blocks_allocated, s.read_ops, s.write_ops
                );
            }
            crate::kprintln!("ATA PIO status ports: primary={:#04x} secondary={:#04x}", pri, sec);
        }
        "systat" => {
            crate::kprintln!("=== LegacyOS systat Snapshot (ticks={}) ===", ticks);
            crate::kprintln!("  RAM Usable: {} MiB | Free 4K frames: {} | Heap: {} MiB",
                mem.usable_bytes / (1024 * 1024), mem.free_frames, mem.heap_bytes / (1024 * 1024));
            crate::kprintln!("  PCI Functions: {} | Theme: {}", unsafe { scan_pci() }.len(), fb_console::current_theme().name);
        }
        "fstat" => {
            let mut st = SYS_STATE.lock();
            st.ensure_init();
            crate::kprintln!("PID    STATE   UID  COMMAND              PATH");
            for p in &st.procs {
                crate::kprintln!("{:<5}  {:<6}  {:3}  {:<19}  {}", p.pid, p.state, p.uid, p.name, p.exec_path);
            }
            crate::kprintln!("Note: per-process POSIX file-descriptor table is NOT IMPLEMENTED.");
        }
        _ => {}
    }
}

pub fn legacy_update_cmd(args: &[String]) {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("IDS");
    let vfs = VFS.lock();
    let mut verified = 0usize;
    let mut total = 0usize;
    for (p, _) in vfs.list() {
        if p.ends_with(".rpkg") {
            total += 1;
            if let Some(b) = vfs.read(&p) {
                if parse_rpkg(&b).is_ok() {
                    verified += 1;
                }
            }
        }
    }
    crate::kprintln!(
        "[legacyos-update ({})] Verified {}/{} local .rpkg archives (FNV-1a OK). Network update fetch NOT IMPLEMENTED.",
        sub, verified, total
    );
}

pub fn help_discovery_cmd(op: &str, arg: Option<&str>) {
    let Some(name) = arg else {
        crate::kprintln!("Usage: {} <command|keyword>", op);
        return;
    };
    match op {
        "man" => {
            if let Some((cmd, cat, desc)) = ALL_BUILTINS.iter().find(|(c, _, _)| *c == name) {
                crate::kprintln!("LEGACYOS(1)                User Commands                LEGACYOS(1)\n");
                crate::kprintln!("NAME\n    {} -- [{}]\n", cmd, cat);
                crate::kprintln!("SYNOPSIS & DESCRIPTION\n    {}", desc);
            } else {
                crate::kprintln!("No manual entry for '{}'. Try 'apropos {}'.", name, name);
            }
        }
        "whatis" => {
            if let Some((cmd, cat, desc)) = ALL_BUILTINS.iter().find(|(c, _, _)| *c == name) {
                crate::kprintln!("{}(1) [{}] - {}", cmd, cat, desc);
            } else {
                crate::kprintln!("{}: nothing appropriate", name);
            }
        }
        "apropos" => {
            let mut hits = 0usize;
            for (cmd, cat, desc) in ALL_BUILTINS {
                if cmd.contains(name) || desc.contains(name) || cat.contains(name) {
                    crate::kprintln!("{:14} ({}) - {}", cmd, cat, desc);
                    hits += 1;
                }
            }
            if hits == 0 {
                crate::kprintln!("apropos: nothing appropriate for '{}'", name);
            }
        }
        "which" | "whereis" | "type" => {
            let ex_path = format!("/bin/{}.ex", name);
            let app_ex_path = format!("/bin/apps/{}.ex", name);
            let vfs = VFS.lock();
            let has_ex = vfs.exists(&ex_path);
            let has_app = vfs.exists(&app_ex_path);
            drop(vfs);
            if ALL_BUILTINS.iter().any(|(c, _, _)| *c == name) {
                if op == "type" {
                    crate::kprintln!("{} is a legacy-ksh kernel shell builtin", name);
                } else if op == "whereis" {
                    crate::kprintln!(
                        "{}: builtin:/{} {} {}",
                        name,
                        name,
                        if has_ex { ex_path.as_str() } else { "" },
                        if has_app { app_ex_path.as_str() } else { "" }
                    );
                } else {
                    crate::kprintln!("/sbin/{} (legacy-ksh builtin)", name);
                }
            } else if has_ex {
                crate::kprintln!("{} -> {}", name, ex_path);
            } else if has_app {
                crate::kprintln!("{} -> {}", name, app_ex_path);
            } else {
                crate::kprintln!("{}: Command not found.", name);
            }
        }
        _ => {}
    }
}

pub fn netcheck_cmd(tsc_mhz: u32) {
    crate::kprintln!("=== LegacyOS Internet & Network Connectivity Check ===");
    match crate::net::ensure_online(tsc_mhz) {
        Ok(s) => {
            crate::kprintln!("  NIC:     {} ({})", s.driver_name, s.ifname);
            crate::kprintln!("  MAC:     {}", crate::net::format_mac(s.mac));
            crate::kprintln!(
                "  Link:    {} ({} Mbps, full_duplex={})",
                if s.link_up { "UP" } else { "DOWN" },
                s.speed_mbps,
                s.full_duplex
            );
            if !s.link_up {
                crate::kprintln!("  Result:  OFFLINE (No Ethernet link carrier detected — check cable or VirtualBox Cable Connected).");
                return;
            }
            if s.ip == [0; 4] {
                crate::kprintln!("  IPv4:    Not assigned (DHCP server did not respond).");
                crate::kprintln!("  Result:  LINK UP (no DHCP lease; try 'ifconfig dhcp' or 'ifconfig <ip> gw <gw>').");
                return;
            }
            crate::kprintln!(
                "  IPv4:    {}  netmask {}  gateway {}  dns {} ({})",
                crate::net::format_ipv4(s.ip),
                crate::net::format_ipv4(s.mask),
                crate::net::format_ipv4(s.gateway),
                crate::net::format_ipv4(s.dns),
                if s.dhcp_leased { "DHCP" } else { "Static" }
            );
            let gw_ping = crate::net::ping_host("gateway", 1, tsc_mhz);
            if let Some(first) = gw_ping.samples.first().filter(|x| x.ok) {
                crate::kprintln!(
                    "  Gateway: {} REACHABLE (ICMP echo rtt={} us, ttl={})",
                    crate::net::format_ipv4(gw_ping.dst_ip),
                    first.rtt_us,
                    first.ttl
                );
            } else {
                crate::kprintln!(
                    "  Gateway: {} no ICMP echo reply ({})",
                    crate::net::format_ipv4(s.gateway),
                    gw_ping.fatal_err.as_deref().unwrap_or("timed out")
                );
            }
            let inet_ping = crate::net::ping_host("1.1.1.1", 1, tsc_mhz);
            let dns_ok = crate::net::resolve_dns_a("example.com", tsc_mhz);
            match (inet_ping.samples.first().filter(|x| x.ok), dns_ok) {
                (Some(p), Ok(addr)) => {
                    crate::kprintln!(
                        "  Internet: ONLINE (1.1.1.1 ICMP rtt={} us; DNS example.com -> {})",
                        p.rtt_us,
                        crate::net::format_ipv4(addr)
                    );
                }
                (Some(p), Err(de)) => {
                    crate::kprintln!(
                        "  Internet: ONLINE via IPv4 (1.1.1.1 rtt={} us; DNS: {})",
                        p.rtt_us, de
                    );
                }
                (None, Ok(addr)) => {
                    crate::kprintln!(
                        "  Internet: ONLINE (DNS example.com -> {}; ICMP blocked/filtered)",
                        crate::net::format_ipv4(addr)
                    );
                }
                (None, Err(_)) => {
                    crate::kprintln!("  Internet: LOCAL LAN/NAT ONLY (DHCP+NIC active; external ping/DNS timed out).");
                }
            }
        }
        Err(err) => {
            crate::kprintln!("  Driver:  {}", err);
            let devs = unsafe { scan_pci() };
            let snap = crate::hal::probe_network_hardware();
            let mut listed = false;
            for d in &devs {
                if d.class_code == 0x02 {
                    listed = true;
                    if d.subclass == 0x80 {
                        crate::kprintln!(
                            "  Wi-Fi:   {} (PCI {:04x}:{:04x}) - {}",
                            snap.wifi_name, d.vendor_id, d.device_id, snap.wifi_status
                        );
                    } else {
                        crate::kprintln!(
                            "  PCI NIC: {:04x}:{:04x} ({})",
                            d.vendor_id, d.device_id, d.description
                        );
                    }
                }
            }
            if !listed {
                crate::kprintln!("  Result:  NO NIC DETECTED (enable Intel PRO/1000, AMD PCnet, VirtIO-Net, or Realtek RTL8111/8168).");
            }
        }
    }
}
