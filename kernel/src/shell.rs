use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use legacy_abi::parse_rpkg;
use legacy_drv_ahci::AhciDeviceKind;
use legacy_drv_ata::{parse_ata_identify, ATA_PRIMARY_IO, ATA_SECONDARY_IO};
use legacy_drv_generic::{classify_generic_pci, drv_generic_match, generic_binding_name};
use legacy_drv_hdmi::{
    cta861_has_hdmi_vsdb, drv_hdmi_audio_match, parse_edid_block, SAMPLE_HDMI_EDID_128,
};
use legacy_drv_usb_legacy::{
    classify_usb_legacy, probe_ehci_mmio, probe_ohci_mmio, UsbLegacyKind,
};
use legacy_drv_xhci::{probe_xhci_mmio, probe_xhci_ports, scan_xhci_protocols, xhci_speed_label};
use legacy_lib_auth::{
    authenticate_login, has_any_admin, is_valid_username, next_uid, parse_passwd, sanitize_field,
    serialize_passwd, upsert_shadow_entry, SessionContext, UserRecord, UserRole,
};
use legacy_lib_cfg::{
    append_repo_item_xml, get_kv_value, parse_download_repo_xml, parse_kv_config, set_kv_value,
    update_repo_url_xml,
};
use legacy_lib_elf::{parse_elf64_summary, ELFCLASS64, ELFDATA2LSB, ELF_MAGIC, EM_X86_64, PT_LOAD};
use legacy_lib_fs::{parse_fat32_bpb, parse_gpt_header, GPT_SIGNATURE};
use legacy_lib_net::{build_arp_request, internet_checksum, parse_ethernet};
use legacy_lib_ui::{theme_by_name, BUILTIN_THEMES};
use legacy_lib_vulkan::{validate_spirv_module, VulkanBackendMode, SAMPLE_SPIRV_WORDS};
use x86_64::instructions::port::Port;

use crate::acpi::{parse_acpi, read_cmos_rtc, system_poweroff};
use crate::apps;
use crate::arch::{
    mouse_snapshot, play_pcspkr_beep, pop_key_event, read_msr_summary, reboot_8042, KERNEL_TICKS,
    KEY_CTRL_C, KEY_CTRL_L, KEY_DOWN, KEY_UP,
};
use crate::bsd_cmds;
use crate::editor;
use crate::exec;
use crate::fb_console;
use crate::gfx;
use crate::hal::{
    bind_pci_driver, detect_cpu, detect_hardware_profile, pci_enable_mmio_busmaster,
    pci_vendor_name, scan_pci, HardwareProfile,
};
use legacy_lib_audio::{has_time_unit, parse_duration_ms, parse_hz};
use crate::klog;
use crate::mem::{
    alloc_dma_page, free_dma_page, heap_usage, map_mmio_pages, FRAME_ALLOCATOR, MEMORY_SUMMARY,
};
use crate::vfs::VFS;

const MAX_HISTORY: usize = 32;

fn current_hostname() -> String {
    VFS.lock()
        .read("/etc/rc.conf")
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|s| get_kv_value(&s, "hostname"))
        .unwrap_or_else(|| String::from("legacyos-amd64"))
}

fn print_prompt(session: &SessionContext) {
    let host = current_hostname();
    if session.is_root {
        crate::kprint!("root@{}:~ # ", host);
    } else if session.uid >= 1000 {
        crate::kprint!("{}@{}:~ % ", session.username, host);
    } else {
        crate::kprint!("{}:~ % ", host);
    }
}

#[allow(dead_code)]
pub fn run_kernel_console(rsdp_addr: usize, tsc_mhz: u32, hw_profile: HardwareProfile) -> ! {
    run_kernel_console_with_session(
        rsdp_addr,
        tsc_mhz,
        hw_profile,
        SessionContext::bootstrap_shell(),
    )
}

pub fn run_kernel_console_with_session(
    rsdp_addr: usize,
    tsc_mhz: u32,
    hw_profile: HardwareProfile,
    mut session: SessionContext,
) -> ! {
    let mut line = String::new();
    let mut history: Vec<String> = Vec::new();
    let mut hist_idx: Option<usize> = None;

    print_prompt(&session);

    loop {
        if let Some(ev) = pop_key_event() {
            match ev {
                KEY_UP => {
                    if !history.is_empty() {
                        let next = match hist_idx {
                            None => history.len() - 1,
                            Some(i) => i.saturating_sub(1),
                        };
                        hist_idx = Some(next);
                        replace_input_line(&mut line, &history[next]);
                    }
                }
                KEY_DOWN => {
                    if let Some(i) = hist_idx {
                        if i + 1 < history.len() {
                            hist_idx = Some(i + 1);
                            replace_input_line(&mut line, &history[i + 1]);
                        } else {
                            hist_idx = None;
                            replace_input_line(&mut line, "");
                        }
                    }
                }
                b'\n' => {
                    crate::kprintln!();
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        if history.len() >= MAX_HISTORY {
                            history.remove(0);
                        }
                        history.push(String::from(trimmed));
                    }
                    hist_idx = None;
                    execute_line(trimmed, rsdp_addr, tsc_mhz, hw_profile, &mut session);
                    line.clear();
                    print_prompt(&session);
                }
                b'\x08' => {
                    if !line.is_empty() {
                        line.pop();
                        crate::kprint!("\x08");
                    }
                }
                KEY_CTRL_C => {
                    crate::kprintln!("^C");
                    line.clear();
                    hist_idx = None;
                    print_prompt(&session);
                }
                KEY_CTRL_L => {
                    fb_console::clear_screen();
                    print_prompt(&session);
                    crate::kprint!("{}", line);
                }
                c if (0x20..=0x7E).contains(&c) => {
                    if line.len() < 180 {
                        line.push(c as char);
                        crate::kprint!("{}", c as char);
                    }
                }
                _ => {}
            }
        } else {
            x86_64::instructions::hlt();
        }
    }
}

fn replace_input_line(current: &mut String, replacement: &str) {
    while !current.is_empty() {
        current.pop();
        crate::kprint!("\x08");
    }
    current.push_str(replacement);
    crate::kprint!("{}", replacement);
}

fn read_line_prompt(label: &str, mask_char: Option<char>) -> String {
    crate::kprint!("{}", label);
    let mut buf = String::new();
    loop {
        if let Some(ev) = pop_key_event() {
            match ev {
                b'\n' => {
                    crate::kprintln!();
                    return buf;
                }
                b'\x08' => {
                    if !buf.is_empty() {
                        buf.pop();
                        crate::kprint!("\x08");
                    }
                }
                c if (0x20..=0x7E).contains(&c) => {
                    if buf.len() < 64 {
                        buf.push(c as char);
                        crate::kprint!("{}", mask_char.unwrap_or(c as char));
                    }
                }
                _ => {}
            }
        } else {
            x86_64::instructions::hlt();
        }
    }
}

fn tokenize_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_quotes: Option<char> = None;
    let mut has_token = false;

    for ch in input.chars() {
        match in_quotes {
            Some(q) if ch == q => {
                in_quotes = None;
                has_token = true;
            }
            Some(_) => {
                cur.push(ch);
                has_token = true;
            }
            None => {
                if ch == '"' || ch == '\'' {
                    in_quotes = Some(ch);
                    has_token = true;
                } else if ch.is_whitespace() {
                    if has_token {
                        args.push(core::mem::take(&mut cur));
                        has_token = false;
                    }
                } else {
                    cur.push(ch);
                    has_token = true;
                }
            }
        }
    }
    if has_token {
        args.push(cur);
    }
    args
}

fn has_root_privilege(session: &SessionContext) -> bool {
    if session.is_root {
        return true;
    }
    if session.uid >= 1000 {
        return false;
    }
    // Bootstrap console has root only until an admin account is created
    let passwd_txt = VFS
        .lock()
        .read("/etc/passwd")
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    !has_any_admin(&passwd_txt)
}

fn require_root(session: &SessionContext, action: &str) -> bool {
    if has_root_privilege(session) {
        return true;
    }
    crate::kprintln!(
        "[PERM] Root required to {}. Escalate with: user --log-in --root \"admin_user\" \"password\"",
        action
    );
    false
}

fn is_protected_path(path: &str) -> bool {
    path.starts_with("/etc") || path.starts_with("/lib") || path.starts_with("/pkg") || path.starts_with("/bin")
}

pub fn execute_for_de(
    cmd: &str,
    rsdp_addr: usize,
    tsc_mhz: u32,
    hw_profile: HardwareProfile,
    session: &mut SessionContext,
) {
    execute_line(cmd.trim(), rsdp_addr, tsc_mhz, hw_profile, session);
}

fn execute_line(
    cmd: &str,
    rsdp_addr: usize,
    tsc_mhz: u32,
    hw_profile: HardwareProfile,
    session: &mut SessionContext,
) {
    if cmd.is_empty() {
        return;
    }
    let tokens = tokenize_args(cmd);
    let op = tokens.first().map(|s| s.as_str()).unwrap_or("");
    let arg1 = tokens.get(1).map(|s| s.as_str());
    let arg2 = tokens.get(2).map(|s| s.as_str());
    let after_op = cmd.get(op.len()..).unwrap_or("");
    let rest = if let Some(a1) = arg1 {
        let pos = after_op.find(a1).map(|i| i + a1.len()).unwrap_or(after_op.len());
        after_op[pos.min(after_op.len())..].trim()
    } else {
        ""
    };

    match op {
        "help" => {
            crate::kprintln!("LegacyOS Startup CLI (ttyv0 console):");
            crate::kprintln!("  Desktop:   startde [--enable|--disable|--status] | stopde | ui | desktop | nano/vi <path>");
            crate::kprintln!("  Fetch/UI:  fetchy | theme [name] | hostname [name] | beep <time> [hz]");
            crate::kprintln!("  Users:     create user [--admin] | user --log-in [--root] \"u\" \"p\" | user --log-out");
            crate::kprintln!("             adduser | pw | passwd | id | groups | whoami | users | su | chmod | chown | chflags");
            crate::kprintln!("  Files:     ls [-l] | cp | mv | rm | mkdir | find | grep | sed | awk | cat | less | tar | gzip");
            crate::kprintln!("  Procs:     ps | top | kill | pgrep | pkill | nice | nohup | daemon");
            crate::kprintln!("  Disk/ZFS:  df | du | mount | umount | fsck | newfs | growfs | gpart | geom | zpool | zfs | lsblk");
            crate::kprintln!("  Network:   netcheck | internet | ifconfig | route | netstat | sockstat | ping | traceroute | ssh | fetch");
            crate::kprintln!("  Services:  service | sysrc | rcctl | shutdown | reboot | init | dmesg | kenv");
            crate::kprintln!("  Inspect:   uname | sysctl | vmstat | iostat | systat | fstat | ktrace | truss | kcheck");
            crate::kprintln!("  Apps/Exec: app [list|catalog|install|launch|stop|remove|info] | exec <path.ex>");
            crate::kprintln!("  Pkg/Help:  pkg | legacy-update | man | apropos | whatis | which | whereis | type");
            crate::kprintln!("  Hardware:  hwprofile | usb | lsusb | xhci | amd | nvidia | generic | lspci | devinfo | acpi | hda");
        }
        "app" => apps::app_cli_cmd(&tokens[1..], session.uid, tsc_mhz, has_root_privilege(session)),
        "create" => create_cmd(&tokens[1..], session),
        "adduser" => {
            let mut forwarded = Vec::new();
            forwarded.push(String::from("user"));
            forwarded.extend(tokens.iter().skip(1).cloned());
            create_cmd(&forwarded, session);
        }
        "user" => user_cmd(&tokens[1..], session),
        "su" => su_cmd(arg1, session),
        "whoami" | "who" => {
            crate::kprintln!(
                "{} (uid={}, role={:?}, root={})",
                session.username, session.uid, session.role, session.is_root
            );
        }
        "id" => {
            crate::kprintln!(
                "uid={}({}) name=\"{}\" role={:?} root_session={}",
                session.uid, session.username, session.full_name, session.role, session.is_root
            );
        }
        "groups" => bsd_cmds::groups_cmd(arg1, session),
        "pw" => bsd_cmds::pw_cmd(&tokens[1..], has_root_privilege(session)),
        "chmod" => bsd_cmds::chmod_cmd(&tokens[1..], has_root_privilege(session)),
        "chown" => bsd_cmds::chown_cmd(&tokens[1..], has_root_privilege(session)),
        "chflags" => bsd_cmds::chflags_cmd(&tokens[1..], has_root_privilege(session)),
        "users" => list_users_cmd(),
        "passwd" => passwd_cmd(session),
        "startde" => startde_cmd(arg1, rsdp_addr, tsc_mhz, hw_profile, session),
        "stopde" => {
            if crate::waylegacy::shell::request_stop() {
                crate::kprintln!("[stopde] stopping the desktop...");
            } else {
                crate::kprintln!("[stopde] the desktop is not running. Start it with: startde");
            }
        }
        "ui" | "desktop" => crate::waylegacy::run(rsdp_addr, tsc_mhz, hw_profile, session),
        "nano" | "vi" | "edit-ui" => {
            let path = arg1.unwrap_or("/etc/rc.conf");
            if is_protected_path(path) && !require_root(session, "edit system files") {
                return;
            }
            editor::run_text_editor(path);
        }
        "theme" => theme_cmd(arg1),
        "hostname" => {
            if arg1.is_some() && !require_root(session, "change system hostname") {
                return;
            }
            hostname_cmd(arg1);
        }
        "hwprofile" | "platform" => hwprofile_cmd(hw_profile),
        "fetchy" | "neofetch" | "fastfetch" => bsd_cmds::fetchy_cmd(tsc_mhz, hw_profile, session),
        "beep" => beep_cmd(arg1, arg2),
        "audioinfo" => audioinfo_cmd(arg1, arg2),
        "lc" => lc_cmd(arg1, arg2),
        "nic" => nic_cmd(arg1, arg2, tsc_mhz),
        "nvme" => nvme_cmd(arg1, arg2),
        "banner" => {
            crate::kprintln!("LegacyOS/amd64 v0.2.0-kernel | Native x86_64 Rust Kernel | MIT License");
            crate::kprintln!("Formats: .ex (LXEX) | .kl (LXKL) | .rpkg (RPKG)");
        }
        "uname" => {
            if arg1 == Some("-s") {
                crate::kprintln!("LegacyOS");
            } else if arg1 == Some("-m") {
                crate::kprintln!("x86_64");
            } else if arg1 == Some("-r") {
                crate::kprintln!("0.2.0-kernel");
            } else {
                crate::kprintln!("LegacyOS 0.2.0-kernel x86_64-unknown-none amd64 MIT");
            }
        }
        "license" => {
            crate::kprintln!("LegacyOS is distributed under the MIT License (see /LICENSE on ISO).");
        }
        "clear" => fb_console::clear_screen(),
        "echo" => {
            let msg = cmd.strip_prefix("echo").unwrap_or("").trim_start();
            crate::kprintln!("{}", msg);
        }
        "dmesg" => {
            for line in klog::snapshot_lines() {
                crate::kprintln!("{}", line);
            }
        }
        "kenv" => bsd_cmds::kenv_cmd(arg1),
        "ticks" => {
            crate::kprintln!("PIT 100Hz ticks: {}", KERNEL_TICKS.load(Ordering::Relaxed));
        }
        "uptime" => {
            let secs = KERNEL_TICKS.load(Ordering::Relaxed) / 100;
            crate::kprintln!("up {}s ({}m {}s)", secs, secs / 60, secs % 60);
        }
        "date" => {
            let dt = read_cmos_rtc();
            crate::kprintln!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC (CMOS RTC)",
                dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
            );
        }
        "sysctl" => sysctl_cmd(arg1, rsdp_addr, tsc_mhz, hw_profile),
        "vmstat" => vmstat_cmd(),
        "iostat" | "systat" | "fstat" => bsd_cmds::iostat_systat_fstat_cmd(op),
        "top" => top_cmd(tsc_mhz, session),
        "ps" => bsd_cmds::ps_cmd(),
        "kill" => bsd_cmds::kill_cmd(&tokens[1..]),
        "pgrep" => bsd_cmds::pgrep_cmd(arg1, false),
        "pkill" => bsd_cmds::pgrep_cmd(arg1, true),
        "nice" | "nohup" | "daemon" => bsd_cmds::spawn_job_cmd(op, &tokens[1..], session.uid, tsc_mhz),
        "df" => bsd_cmds::df_cmd(),
        "du" => bsd_cmds::du_cmd(&tokens[1..]),
        "mount" => bsd_cmds::mount_cmd(&tokens[1..], has_root_privilege(session)),
        "umount" => bsd_cmds::umount_cmd(arg1, has_root_privilege(session)),
        "fsck" => bsd_cmds::fsck_cmd(arg1),
        "newfs" => bsd_cmds::newfs_cmd(arg1, has_root_privilege(session)),
        "growfs" => bsd_cmds::growfs_cmd(arg1, has_root_privilege(session)),
        "gpart" => bsd_cmds::gpart_geom_cmd(false),
        "geom" => bsd_cmds::gpart_geom_cmd(true),
        "zpool" => bsd_cmds::zpool_cmd(&tokens[1..]),
        "zfs" => bsd_cmds::zfs_cmd(&tokens[1..], has_root_privilege(session)),
        "service" => bsd_cmds::service_cmd(&tokens[1..], has_root_privilege(session)),
        "sysrc" => bsd_cmds::sysrc_cmd(&tokens[1..], has_root_privilege(session)),
        "rcctl" => bsd_cmds::rcctl_cmd(&tokens[1..], has_root_privilege(session)),
        "shutdown" | "init" => bsd_cmds::shutdown_init_cmd(op, &tokens[1..], has_root_privilege(session)),
        "ktrace" | "truss" => {
            let subcmd = after_op.trim();
            if subcmd.is_empty() {
                crate::kprintln!("Usage: {} <command...>", op);
            } else {
                let t0 = unsafe { core::arch::x86_64::_rdtsc() };
                crate::kprintln!("[{}] trace start -> '{}'", op, subcmd);
                execute_line(subcmd, rsdp_addr, tsc_mhz, hw_profile, session);
                let dt = unsafe { core::arch::x86_64::_rdtsc() }.saturating_sub(t0);
                crate::kprintln!(
                    "[{}] syscall_abi=sysv64 exit=0 elapsed={} cycles (~{} us)",
                    op, dt, dt / (tsc_mhz.max(1) as u64)
                );
            }
        }
        "kcheck" => kcheck_cmd(tsc_mhz),
        "mem-bench" => mem_bench_cmd(tsc_mhz),
        "repo" => {
            if matches!(arg1, Some("add") | Some("set")) && !require_root(session, "modify download-repo.xml") {
                return;
            }
            repo_cmd(arg1, rest);
        }
        "cfg" => cfg_cmd(arg1),
        "edit" | "write" => {
            let Some(path) = arg1 else {
                crate::kprintln!("Usage: {} <path> <text>", op);
                return;
            };
            if is_protected_path(path) && !require_root(session, "write system configuration") {
                return;
            }
            let text_start = after_op
                .find(path)
                .map(|i| op.len() + i + path.len())
                .unwrap_or(cmd.len());
            let body = cmd[text_start.min(cmd.len())..].trim();
            VFS.lock().write(path, body.as_bytes().to_vec());
            crate::kprintln!("[OK] Wrote {} bytes to {}", body.len(), path);
        }
        "touch" => {
            let Some(path) = arg1 else {
                crate::kprintln!("Usage: touch <path>");
                return;
            };
            if is_protected_path(path) && !require_root(session, "create system files") {
                return;
            }
            let mut vfs = VFS.lock();
            if !vfs.exists(path) {
                vfs.write(path, Vec::new());
            }
            crate::kprintln!("[OK] Touched {}", path);
        }
        "cp" => {
            let (Some(src), Some(dst)) = (arg1, arg2) else {
                crate::kprintln!("Usage: cp <src> <dst>");
                return;
            };
            if is_protected_path(dst) && !require_root(session, "copy into system path") {
                return;
            }
            let mut vfs = VFS.lock();
            if let Some(bytes) = vfs.read(src) {
                let len = bytes.len();
                vfs.write(dst, bytes);
                crate::kprintln!("[OK] Copied {} -> {} ({} B)", src, dst, len);
            } else {
                crate::kprintln!("cp: {}: not found", src);
            }
        }
        "mkdir" => {
            let target = tokens.iter().skip(1).find(|a| !a.starts_with('-'));
            match target {
                Some(dir) => {
                    if is_protected_path(dir) && !require_root(session, "create system directory") {
                        return;
                    }
                    VFS.lock().mkdir(dir);
                    crate::kprintln!("[OK] mkdir {}", dir);
                }
                None => crate::kprintln!("Usage: mkdir [-p] <dir>"),
            }
        }
        "mv" => {
            let (Some(src), Some(dst)) = (arg1, arg2) else {
                crate::kprintln!("Usage: mv <src> <dst>");
                return;
            };
            if (is_protected_path(src) || is_protected_path(dst))
                && !require_root(session, "move system files")
            {
                return;
            }
            if VFS.lock().rename(src, dst) {
                crate::kprintln!("[OK] Moved {} -> {}", src, dst);
            } else {
                crate::kprintln!("mv: {}: not found", src);
            }
        }
        "find" => bsd_cmds::find_cmd(&tokens[1..]),
        "sed" => bsd_cmds::sed_cmd(&tokens[1..]),
        "awk" => bsd_cmds::awk_cmd(&tokens[1..]),
        "less" => bsd_cmds::less_cmd(arg1),
        "tar" => bsd_cmds::tar_cmd(&tokens[1..], has_root_privilege(session)),
        "gzip" => bsd_cmds::gzip_cmd(&tokens[1..], false),
        "gunzip" => bsd_cmds::gzip_cmd(&tokens[1..], true),
        "head" => {
            let Some(path) = arg1 else {
                crate::kprintln!("Usage: head <path> [lines]");
                return;
            };
            let n = arg2.and_then(|s| s.parse::<usize>().ok()).unwrap_or(10);
            let vfs = VFS.lock();
            match vfs.read(path).and_then(|b| String::from_utf8(b).ok()) {
                Some(txt) => {
                    for l in txt.lines().take(n) {
                        crate::kprintln!("{}", l);
                    }
                }
                None => crate::kprintln!("head: {}: not readable UTF-8 or not found", path),
            }
        }
        "grep" => {
            let (Some(pat), Some(path)) = (arg1, arg2) else {
                crate::kprintln!("Usage: grep <pattern> <path>");
                return;
            };
            let vfs = VFS.lock();
            match vfs.read(path).and_then(|b| String::from_utf8(b).ok()) {
                Some(txt) => {
                    for (idx, l) in txt.lines().enumerate() {
                        if l.contains(pat) {
                            crate::kprintln!("{}: {}", idx + 1, l);
                        }
                    }
                }
                None => crate::kprintln!("grep: {}: not found or binary", path),
            }
        }
        "mouse" => {
            let (x, y, btns, pkts) = mouse_snapshot();
            crate::kprintln!(
                "[PS2-MOUSE] X={} Y={} | L={} R={} M={} | packets={}",
                x, y, (btns & 1) != 0, (btns & 2) != 0, (btns & 4) != 0, pkts
            );
        }
        "mem" => {
            let m = *MEMORY_SUMMARY.lock();
            crate::kprintln!(
                "Usable={} MiB | Reserved={} MiB | FreeFrames={} | Heap={} MiB | HHDM={:#x}",
                m.usable_bytes / (1024 * 1024),
                m.reserved_bytes / (1024 * 1024),
                m.free_frames,
                m.heap_bytes / (1024 * 1024),
                m.hhdm_offset
            );
        }
        "alloc-test" => {
            let frame = FRAME_ALLOCATOR.lock().alloc_frame_raw();
            match frame {
                Some(f) => {
                    let addr = f.start_address().as_u64();
                    FRAME_ALLOCATOR.lock().free_frame_raw(f);
                    let vec_test = alloc::vec![0x4Cu8, 0x4F, 0x53];
                    crate::kprintln!(
                        "[OK] Alloc/free 4KiB frame at {:#x} | heap vec len={}",
                        addr, vec_test.len()
                    );
                }
                None => crate::kprintln!("[ERR] No free physical frames"),
            }
        }
        "msr" => {
            let (efer, lstar) = read_msr_summary();
            crate::kprintln!("IA32_EFER={:#x} | IA32_LSTAR={:#x}", efer, lstar);
        }
        "cpu" => {
            let c = detect_cpu();
            crate::kprintln!(
                "{} ({}) | Cores={} | ~{} MHz | AVX2={} | x2APIC={} | HV={}",
                c.brand, c.vendor, c.logical_cores, c.tsc_mhz, c.has_avx2, c.has_x2apic, c.hypervisor_sig
            );
        }
        "pci" | "pciconf" | "lspci" => {
            let devs = unsafe { scan_pci() };
            for d in devs {
                crate::kprintln!(
                    "  {:02x}:{:02x}.{} [{}] {:04x}:{:04x} cls={:02x}:{:02x}:{:02x} IRQ={} [{}] {}",
                    d.bus, d.dev, d.func, pci_vendor_name(d.vendor_id), d.vendor_id, d.device_id,
                    d.class_code, d.subclass, d.prog_if, d.irq_line,
                    bind_pci_driver(&d, hw_profile), d.description
                );
            }
        }
        "devinfo" => devinfo_cmd(hw_profile),
        "acpi" => {
            let hhdm = MEMORY_SUMMARY.lock().hhdm_offset;
            match unsafe { parse_acpi(rsdp_addr, hhdm) } {
                Some(a) => {
                    let oem = core::str::from_utf8(&a.oem_id).unwrap_or("OEM");
                    crate::kprintln!(
                        "ACPI rev={} OEM={} RSDP={:#x} RSDT/XSDT={:#x} tables={}",
                        a.revision, oem, a.rsdp_virt, a.rsdt_phys, a.table_count
                    );
                }
                None => crate::kprintln!("ACPI RSDP not available"),
            }
        }
        "smbus" => probe_smbus_cmd(),
        "e1000" | "ifconfig" => probe_e1000_cmd(false),
        "net-tx" => probe_e1000_cmd(true),
        "ahci" => probe_ahci_cmd(arg1 == Some("identify")),
        "disk" | "lsblk" => probe_disk_cmd(),
        "nvme" => probe_nvme_cmd(),
        "hda" => probe_hda_cmd(),
        "hdmi" => probe_hdmi_cmd(),
        "usb" | "lsusb" => probe_usb_all_cmd(),
        "xhci" => probe_xhci_cmd(),
        "vbox" => probe_vbox_cmd(),
        "virtio" => probe_virtio_cmd(),
        "gpu" | "amd" => probe_gpu_cmd(),
        "nvidia" => probe_nvidia_cmd(),
        "generic" => probe_generic_cmd(),
        "net" => net_test_cmd(),
        "netcheck" | "internet" | "net-check" | "online" => bsd_cmds::netcheck_cmd(tsc_mhz),
        "route" | "netstat" | "sockstat" | "ping" | "traceroute" | "ssh" | "fetch" => {
            bsd_cmds::net_cmds(op, &tokens[1..], tsc_mhz);
        }
        "gpt" => gpt_test_cmd(),
        "elf" => elf_test_cmd(),
        "vulkan-info" => vulkan_info_cmd(),
        "gfx-bench" => gfx_bench_cmd(tsc_mhz),
        "ls" => bsd_cmds::ls_cmd(&tokens[1..]),
        "cat" => {
            let Some(path) = arg1 else {
                crate::kprintln!("Usage: cat <path>");
                return;
            };
            if path == "/etc/shadow" && !require_root(session, "read /etc/shadow password hashes") {
                return;
            }
            let vfs = VFS.lock();
            match vfs.read(path) {
                Some(bytes) => {
                    if let Ok(text) = core::str::from_utf8(&bytes) {
                        crate::kprintln!("{}", text);
                    } else {
                        crate::kprintln!("<binary {} bytes, magic={:?}>", bytes.len(), &bytes[..bytes.len().min(4)]);
                    }
                }
                None => crate::kprintln!("cat: {}: not found", path),
            }
        }
        "stat" => {
            let Some(path) = arg1 else {
                crate::kprintln!("Usage: stat <path>");
                return;
            };
            let vfs = VFS.lock();
            match vfs.stat(path) {
                Some(st) => {
                    crate::kprintln!(
                        "Path={} | LGFS Inode={} | Size={} B | Blks={} | Mode={:04o} | Owner={}:{} | Flags={:#x} | CRC32={:#010x}",
                        path, st.inode_id, st.size, st.blocks_used, st.mode, st.owner, st.group, st.flags, st.data_crc32
                    );
                }
                None => crate::kprintln!("stat: {}: not found", path),
            }
        }
        "rm" => {
            let Some(path) = arg1 else {
                crate::kprintln!("Usage: rm <path>");
                return;
            };
            if is_protected_path(path) && !require_root(session, "remove system files") {
                return;
            }
            if VFS.lock().remove(path) {
                crate::kprintln!("[OK] Removed {}", path);
            } else {
                crate::kprintln!("rm: {}: not found", path);
            }
        }
        "legacy-update" => bsd_cmds::legacy_update_cmd(&tokens[1..]),
        "man" | "apropos" | "whatis" | "which" | "whereis" | "type" => {
            bsd_cmds::help_discovery_cmd(op, arg1);
        }
        "rpkg" | "pkg" => {
            let sub = arg1.unwrap_or("list");
            let vfs = VFS.lock();
            match sub {
                "list" => {
                    for p in vfs.packages() {
                        crate::kprintln!("  {} ({} files, {} B)", p.name, p.file_count, p.total_bytes);
                    }
                }
                "info" => {
                    let target = arg2.unwrap_or("core-kernel-base.rpkg");
                    match vfs.packages().iter().find(|p| p.name == target || p.name.starts_with(target)) {
                        Some(p) => crate::kprintln!("--- {} ---\n{}", p.name, p.manifest),
                        None => crate::kprintln!("Package {} not found", target),
                    }
                }
                "search" => {
                    let kw = arg2.unwrap_or("");
                    for p in vfs.packages() {
                        if p.name.contains(kw) || p.manifest.contains(kw) {
                            crate::kprintln!("  {} ({} B)", p.name, p.total_bytes);
                        }
                    }
                }
                "which" => {
                    let tgt = arg2.unwrap_or("");
                    for p in vfs.packages() {
                        if p.manifest.contains(tgt) || p.name.contains(tgt) {
                            crate::kprintln!("{} -> {}", tgt, p.name);
                        }
                    }
                }
                "version" => {
                    crate::kprintln!("LegacyOS rpkg manager 1.0 ({} installed .rpkg)", vfs.packages().len());
                }
                "verify" => {
                    for (path, _) in vfs.list() {
                        if path.ends_with(".rpkg") {
                            if let Some(bytes) = vfs.read(&path) {
                                match parse_rpkg(&bytes) {
                                    Ok(p) => crate::kprintln!("[OK] {} verified ({} entries)", path, p.entries.len()),
                                    Err(e) => crate::kprintln!("[FAIL] {} ({:?})", path, e),
                                }
                            }
                        }
                    }
                }
                _ => crate::kprintln!("Usage: pkg|rpkg [list|info <pkg>|search <kw>|which <f>|verify|version]"),
            }
        }
        "kl" | "kldstat" => {
            let vfs = VFS.lock();
            crate::kprintln!("Id  Path                      Exports");
            for (idx, kl) in vfs.loaded_kls().iter().enumerate() {
                crate::kprintln!("{:2}  {:24}  {:?}", idx + 1, kl.path, kl.exports);
            }
        }
        "exec" | "run" => {
            let path = arg1.unwrap_or("/bin/hello.ex");
            match exec::execute_ex_binary(path, tsc_mhz) {
                Ok(r) => {
                    crate::kprintln!(
                        "[EX] {} -> exit={} | {} cycles | {}B | vaddr={:#x} | .kl={}/{} ({:?})",
                        path, r.exit_code, r.cycles, r.payload_len, r.entry_vaddr,
                        r.resolved_kls, r.total_kls, r.deps
                    );
                }
                Err(e) => {
                    if let Ok((entry, deps)) = VFS.lock().inspect_ex(path) {
                        crate::kprintln!("[EX] {} valid (entry={:#x}, deps={:?}), exec err: {}", path, entry, deps, e);
                    } else {
                        crate::kprintln!("[ERR] {}", e);
                    }
                }
            }
        }
        "reboot" => {
            if require_root(session, "reboot system") {
                reboot_8042();
            }
        }
        "poweroff" => {
            if require_root(session, "power off system") {
                system_poweroff();
            }
        }
        _ => crate::kprintln!("Unknown command '{}'. Type 'help'.", op),
    }
}

fn create_cmd(args: &[String], session: &SessionContext) {
    if args.first().map(|s| s.as_str()) != Some("user") {
        crate::kprintln!("Usage: create user [--admin]");
        return;
    }
    let is_admin = args.iter().any(|a| a == "--admin");
    if is_admin && !has_root_privilege(session) {
        crate::kprintln!(
            "[PERM] Only root can create another --admin account once an admin exists. Log in with: user --log-in --root \"admin\" \"pass\""
        );
        return;
    }

    crate::kprintln!(
        "=== Create LegacyOS {} Account ===",
        if is_admin { "Administrator (Root-Capable)" } else { "Standard User" }
    );
    let raw_name = read_line_prompt("Full Name: ", None);
    let full_name = sanitize_field(&raw_name);
    if full_name.is_empty() {
        crate::kprintln!("[ERR] Full Name cannot be empty.");
        return;
    }

    let raw_user = read_line_prompt("Username: ", None);
    let username = String::from(raw_user.trim());
    if !is_valid_username(&username) {
        crate::kprintln!("[ERR] Invalid username (1-24 ASCII alphanumeric, '_', '-', '.').");
        return;
    }

    let password = read_line_prompt("Password: ", Some('*'));
    if password.is_empty() {
        crate::kprintln!("[ERR] Password cannot be empty.");
        return;
    }

    let mut vfs = VFS.lock();
    let passwd_txt = vfs
        .read("/etc/passwd")
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    let mut users = parse_passwd(&passwd_txt);
    if users.iter().any(|u| u.username == username) {
        crate::kprintln!("[ERR] User '{}' already exists.", username);
        return;
    }

    let uid = next_uid(&users);
    let role = if is_admin { UserRole::Admin } else { UserRole::Standard };
    let home = format!("/home/{}", username);
    users.push(UserRecord {
        username: username.clone(),
        full_name: full_name.clone(),
        uid,
        role,
        home: home.clone(),
    });

    let shadow_txt = vfs
        .read("/etc/shadow")
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    let salt = unsafe { core::arch::x86_64::_rdtsc() } ^ ((uid as u64) << 32) ^ 0x4C4F_5332;
    let new_shadow = upsert_shadow_entry(&shadow_txt, &username, salt, &password);
    let new_passwd = serialize_passwd(&users);

    vfs.write("/etc/passwd", new_passwd.into_bytes());
    vfs.write("/etc/shadow", new_shadow.into_bytes());
    let profile_txt = format!("# LegacyOS User Profile\nUSER={}\nHOME={}\n", username, home);
    vfs.write(&format!("{}/.profile", home), profile_txt.into_bytes());

    crate::kprintln!(
        "[OK] Created {} '{}' (Name='{}', uid={}, home={})",
        if is_admin { "admin" } else { "user" },
        username,
        full_name,
        uid,
        home
    );
    if is_admin {
        crate::kprintln!("  Standard login: user --log-in \"{}\" \"<password>\"", username);
        crate::kprintln!("  Root login:     user --log-in --root \"{}\" \"<password>\"", username);
    } else {
        crate::kprintln!("  Log in with:    user --log-in \"{}\" \"<password>\"", username);
    }
}

fn user_cmd(args: &[String], session: &mut SessionContext) {
    if args.is_empty() {
        crate::kprintln!("Usage:");
        crate::kprintln!("  user --log-in \"username\" \"password\"");
        crate::kprintln!("  user --log-in --root \"username\" \"password\"");
        crate::kprintln!("  user --log-out");
        return;
    }

    if args.iter().any(|a| a == "--log-out") {
        *session = SessionContext::bootstrap_shell();
        crate::kprintln!("[AUTH] Logged out.");
        return;
    }

    if !args.iter().any(|a| a == "--log-in") {
        crate::kprintln!("Usage: user --log-in [--root] \"username\" \"password\"");
        return;
    }

    let as_root = args.iter().any(|a| a == "--root");
    let positional: Vec<&str> = args
        .iter()
        .filter(|a| *a != "--log-in" && *a != "--root" && *a != "--log-out")
        .map(|s| s.as_str())
        .collect();

    let (username, password) = match (positional.first(), positional.get(1)) {
        (Some(u), Some(p)) => (*u, *p),
        _ => {
            crate::kprintln!("Usage: user --log-in [--root] \"username\" \"password\"");
            return;
        }
    };

    let (passwd_txt, shadow_txt) = {
        let vfs = VFS.lock();
        let p = vfs
            .read("/etc/passwd")
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_default();
        let s = vfs
            .read("/etc/shadow")
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_default();
        (p, s)
    };

    match authenticate_login(&passwd_txt, &shadow_txt, username, password, as_root) {
        Ok(new_ctx) => {
            crate::kprintln!(
                "[AUTH] Welcome, {} ({}) | uid={} | role={:?} | root={}",
                new_ctx.full_name, new_ctx.username, new_ctx.uid, new_ctx.role, new_ctx.is_root
            );
            *session = new_ctx;
        }
        Err(msg) => {
            crate::kprintln!("[AUTH] {}", msg);
        }
    }
}

fn list_users_cmd() {
    let passwd_txt = VFS
        .lock()
        .read("/etc/passwd")
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    let users = parse_passwd(&passwd_txt);
    if users.is_empty() {
        crate::kprintln!("No user accounts yet. Run 'create user' or 'create user --admin'.");
        return;
    }
    crate::kprintln!("UID   ROLE   USERNAME         FULL NAME               HOME");
    for u in users {
        let r = match u.role {
            UserRole::Admin => "admin",
            UserRole::Standard => "user ",
        };
        crate::kprintln!(
            "{:4}  {}  {:15}  {:22}  {}",
            u.uid, r, u.username, u.full_name, u.home
        );
    }
}

fn passwd_cmd(session: &SessionContext) {
    if session.uid < 1000 && !session.is_root {
        crate::kprintln!("[AUTH] Log in first with 'user --log-in \"username\" \"password\"'.");
        return;
    }
    let old_pw = read_line_prompt("Current password: ", Some('*'));
    let new_pw = read_line_prompt("New password: ", Some('*'));
    if new_pw.is_empty() {
        crate::kprintln!("[ERR] Password cannot be empty.");
        return;
    }
    let mut vfs = VFS.lock();
    let shadow_txt = vfs
        .read("/etc/shadow")
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    if !legacy_lib_auth::verify_shadow_password(&shadow_txt, &session.username, &old_pw) {
        crate::kprintln!("[AUTH] Incorrect current password.");
        return;
    }
    let salt = unsafe { core::arch::x86_64::_rdtsc() } ^ 0xA5A5_5A5A;
    let updated = upsert_shadow_entry(&shadow_txt, &session.username, salt, &new_pw);
    vfs.write("/etc/shadow", updated.into_bytes());
    crate::kprintln!("[OK] Password updated for '{}'.", session.username);
}

fn su_cmd(target: Option<&str>, session: &mut SessionContext) {
    let want_root = target.is_none() || target == Some("-") || target == Some("root");
    let username = if want_root {
        if session.role == UserRole::Admin && !session.username.is_empty() && session.uid >= 1000 {
            session.username.clone()
        } else {
            let u = read_line_prompt("Admin username: ", None);
            String::from(u.trim())
        }
    } else {
        String::from(target.unwrap_or("root"))
    };
    let password = read_line_prompt("Password: ", Some('*'));
    let (passwd_txt, shadow_txt) = {
        let vfs = VFS.lock();
        let p = vfs.read("/etc/passwd").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
        let s = vfs.read("/etc/shadow").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
        (p, s)
    };
    match authenticate_login(&passwd_txt, &shadow_txt, &username, &password, want_root) {
        Ok(ctx) => {
            crate::kprintln!("[su] Switched to '{}' (uid={}, root={})", ctx.username, ctx.uid, ctx.is_root);
            *session = ctx;
        }
        Err(e) => crate::kprintln!("[su] {}", e),
    }
}

fn hwprofile_cmd(hw_profile: HardwareProfile) {
    let cpu = detect_cpu();
    let pci = unsafe { scan_pci() };
    let report = detect_hardware_profile(&cpu, &pci);
    crate::kprintln!("=== LegacyOS Hardware Auto-Detection & Driver Selection ===");
    crate::kprintln!("  Active Profile: {} ({:?})", report.profile_name, hw_profile);
    crate::kprintln!("  Hypervisor Sig: {}", report.hypervisor_sig);
    crate::kprintln!("  GPU Stack:      {}", report.gpu_driver);
    crate::kprintln!("  Network Stack:  {}", report.net_driver);
    crate::kprintln!("  Storage Stack:  {}", report.storage_driver);
    crate::kprintln!("  USB 1-3.1:      {}", report.usb_driver);
}

fn mem_bench_cmd(tsc_mhz: u32) {
    const BUF_WORDS: usize = 262_144; // 2 MiB
    let mut buf = alloc::vec![0x55AA_55AA_55AA_55AAu64; BUF_WORDS];
    let t0 = unsafe { core::arch::x86_64::_rdtsc() };
    let mut acc = 0u64;
    for w in &buf {
        acc = acc.wrapping_add(*w);
    }
    for (i, w) in buf.iter_mut().enumerate() {
        *w = (*w).wrapping_add(i as u64);
    }
    let t1 = unsafe { core::arch::x86_64::_rdtsc() };
    let cycles = t1.saturating_sub(t0).max(1);
    let us = (cycles / (tsc_mhz.max(1) as u64)).max(1);
    let mib_per_sec = (4 * 1_000_000) / us;
    crate::kprintln!(
        "[MEM-BENCH] 2 MiB read+write (4 MiB total): {} cycles (~{} us) | ~{} MiB/s | chk={:#x}",
        cycles, us, mib_per_sec, acc
    );
}

fn theme_cmd(arg: Option<&str>) {
    match arg {
        None | Some("list") => {
            let cur = fb_console::current_theme().name;
            crate::kprint!("Available themes (active={}):", cur);
            for t in BUILTIN_THEMES {
                crate::kprint!(" {}", t.name);
            }
            crate::kprintln!("\nUsage: theme <legacy-vt|nord|midnight|amber|crimson|ocean>");
        }
        Some(name) => match theme_by_name(name) {
            Some(t) => {
                fb_console::apply_theme(t);
                let mut vfs = VFS.lock();
                let rc = vfs
                    .read("/etc/rc.conf")
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_default();
                let updated = set_kv_value(&rc, "console_theme", t.name, true);
                vfs.write("/etc/rc.conf", updated.into_bytes());
                crate::kprintln!("[OK] Applied theme '{}' & updated /etc/rc.conf", t.name);
            }
            None => crate::kprintln!("Unknown theme '{}'. Type 'theme list'.", name),
        },
    }
}

fn hostname_cmd(arg: Option<&str>) {
    match arg {
        None => crate::kprintln!("{}", current_hostname()),
        Some(new_host) => {
            fb_console::set_hostname(new_host);
            let mut vfs = VFS.lock();
            let rc = vfs
                .read("/etc/rc.conf")
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default();
            let updated = set_kv_value(&rc, "hostname", new_host, true);
            vfs.write("/etc/rc.conf", updated.into_bytes());
            crate::kprintln!("[OK] Hostname set to '{}' (/etc/rc.conf updated)", new_host);
        }
    }
}

fn repo_cmd(sub: Option<&str>, rest: &str) {
    let subcmd = sub.unwrap_or("list");
    match subcmd {
        "cat" => {
            let vfs = VFS.lock();
            match vfs.read("/etc/download-repo.xml").and_then(|b| String::from_utf8(b).ok()) {
                Some(xml) => crate::kprintln!("{}", xml),
                None => crate::kprintln!("/etc/download-repo.xml not found"),
            }
        }
        "list" => {
            let vfs = VFS.lock();
            let Some(xml) = vfs.read("/etc/download-repo.xml").and_then(|b| String::from_utf8(b).ok()) else {
                crate::kprintln!("/etc/download-repo.xml not found");
                return;
            };
            let parsed = parse_download_repo_xml(&xml);
            crate::kprintln!("=== /etc/download-repo.xml ({} repos, {} entries) ===", parsed.repos.len(), parsed.items.len());
            for r in &parsed.repos {
                crate::kprintln!("  [repo] {:16} enabled={} url={}", r.id, r.enabled, r.url);
            }
            for item in &parsed.items {
                crate::kprintln!("  [{:5}] {:22} ({}) -> {}", item.kind, item.name, item.repo_id, item.url);
            }
        }
        "add" => {
            let mut it = rest.split_whitespace();
            let (Some(name), Some(url)) = (it.next(), it.next()) else {
                crate::kprintln!("Usage: repo add <name> <url> [.rpkg|.kl]");
                return;
            };
            let ext = it.next().unwrap_or(if url.ends_with(".kl") { ".kl" } else { ".rpkg" });
            let mut vfs = VFS.lock();
            let current = vfs
                .read("/etc/download-repo.xml")
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_else(|| String::from("<legacyos-repo version=\"1\">\n  <packages>\n  </packages>\n</legacyos-repo>\n"));
            let updated = append_repo_item_xml(&current, name, ext, url, "custom");
            vfs.write("/etc/download-repo.xml", updated.into_bytes());
            crate::kprintln!("[OK] Added {} ({}) -> {} to /etc/download-repo.xml", name, ext, url);
        }
        "set" => {
            let mut it = rest.split_whitespace();
            let (Some(repo_id), Some(new_url)) = (it.next(), it.next()) else {
                crate::kprintln!("Usage: repo set <repo_id> <new_url>");
                return;
            };
            let mut vfs = VFS.lock();
            let Some(xml) = vfs
                .read("/etc/download-repo.xml")
                .and_then(|b| String::from_utf8(b).ok())
            else {
                crate::kprintln!("/etc/download-repo.xml not found");
                return;
            };
            let (updated, changed) = update_repo_url_xml(&xml, repo_id, new_url);
            if changed {
                vfs.write("/etc/download-repo.xml", updated.into_bytes());
                crate::kprintln!("[OK] Updated repo '{}' URL -> {}", repo_id, new_url);
            } else {
                crate::kprintln!("[ERR] Repo id '{}' not found in /etc/download-repo.xml", repo_id);
            }
        }
        _ => crate::kprintln!("Usage: repo [list|cat|add <name> <url> [.rpkg|.kl]|set <id> <url>]"),
    }
}

fn cfg_cmd(target: Option<&str>) {
    let path = match target.unwrap_or("rc") {
        "rc" | "rc.conf" => "/etc/rc.conf",
        "sysctl" | "sysctl.conf" => "/etc/sysctl.conf",
        "fstab" => "/etc/fstab",
        "loader" | "loader.conf" => "/etc/loader.conf",
        "repo" | "xml" => "/etc/download-repo.xml",
        "passwd" => "/etc/passwd",
        other => {
            crate::kprintln!("Unknown config '{}'. Use: rc | sysctl | fstab | loader | repo | passwd", other);
            return;
        }
    };
    let vfs = VFS.lock();
    match vfs.read(path).and_then(|b| String::from_utf8(b).ok()) {
        Some(txt) => {
            crate::kprintln!("=== {} ===", path);
            if path.ends_with(".conf") {
                for (k, v) in parse_kv_config(&txt) {
                    crate::kprintln!("  {} = {}", k, v);
                }
            } else {
                crate::kprintln!("{}", txt);
            }
        }
        None => crate::kprintln!("{} not found", path),
    }
}

fn kcheck_cmd(tsc_mhz: u32) {
    crate::kprintln!("=== LegacyOS Kernel Stability Self-Test (kcheck) ===");
    let frame_ok = match FRAME_ALLOCATOR.lock().alloc_frame_raw() {
        Some(f) => {
            FRAME_ALLOCATOR.lock().free_frame_raw(f);
            true
        }
        None => false,
    };
    let v_sum: u32 = alloc::vec![10u32, 20, 30].into_iter().sum();
    crate::kprintln!("  [1/7] Mem Alloc/Heap:     frame_ok={} heap_sum={}", frame_ok, v_sum);

    let (pkg_total, pkg_ok, xml_repos, xml_items, fs_ok) = {
        let vfs = VFS.lock();
        let mut total = 0usize;
        let mut ok = 0usize;
        for (p, _) in vfs.list() {
            if p.ends_with(".rpkg") {
                total += 1;
                if let Some(bytes) = vfs.read(&p) {
                    if parse_rpkg(&bytes).is_ok() {
                        ok += 1;
                    }
                }
            }
        }
        let (r, i) = vfs
            .read("/etc/download-repo.xml")
            .and_then(|b| String::from_utf8(b).ok())
            .map(|xml| {
                let parsed = parse_download_repo_xml(&xml);
                (parsed.repos.len(), parsed.items.len())
            })
            .unwrap_or((0, 0));
        let fs_ok = vfs.fsck().map(|f| f.valid).unwrap_or(false);
        (total, ok, r, i, fs_ok)
    };
    crate::kprintln!(
        "  [2/7] LegacyFS/RPKG/XML:  lgfs_clean={} rpkg={}/{} | repos={} entries={}",
        fs_ok, pkg_ok, pkg_total, xml_repos, xml_items
    );

    let spirv_ok = validate_spirv_module(&SAMPLE_SPIRV_WORDS).is_ok();
    let vk = gfx::probe_vulkan_runtime();
    crate::kprintln!(
        "  [3/7] Vulkan/SPIR-V:      spirv_hdr={} | icd_impl={} | {}",
        spirv_ok, vk.icd_implemented, vk.device_name
    );

    let edid_ok = parse_edid_block(&SAMPLE_HDMI_EDID_128)
        .map(|e| e.checksum_valid)
        .unwrap_or(false);
    crate::kprintln!("  [4/7] HDMI EDID 1.4:      valid={}", edid_ok);

    let mut pkt = [0u8; 64];
    let nlen = build_arp_request(&mut pkt, [0x08, 0x00, 0x27, 1, 2, 3], [10, 0, 2, 15], [10, 0, 2, 2]).unwrap_or(0);
    let eth_ok = parse_ethernet(&pkt[..nlen]).is_some();
    crate::kprintln!("  [5/7] Net Eth2/ARP:       valid={} len={}B", eth_ok, nlen);

    let mut elf = [0u8; 128];
    elf[0..4].copy_from_slice(&ELF_MAGIC);
    elf[4] = ELFCLASS64;
    elf[5] = ELFDATA2LSB;
    elf[6] = 1;
    elf[16..18].copy_from_slice(&2u16.to_le_bytes());
    elf[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
    elf[24..32].copy_from_slice(&0x0040_1000u64.to_le_bytes());
    elf[32..40].copy_from_slice(&64u64.to_le_bytes());
    elf[54..56].copy_from_slice(&56u16.to_le_bytes());
    elf[56..58].copy_from_slice(&1u16.to_le_bytes());
    elf[64..68].copy_from_slice(&PT_LOAD.to_le_bytes());
    let elf_ok = parse_elf64_summary(&elf).is_some();
    crate::kprintln!("  [6/7] ELF64 x86_64 ABI:   valid={}", elf_ok);

    match exec::execute_ex_binary("/bin/bench.ex", tsc_mhz) {
        Ok(r) => crate::kprintln!("  [7/7] Native .ex Exec:    /bin/bench.ex -> {} ({} cyc)", r.exit_code, r.cycles),
        Err(e) => crate::kprintln!("  [7/7] Native .ex Exec:    ERR ({})", e),
    }
}

fn sysctl_cmd(filter: Option<&str>, rsdp_addr: usize, tsc_mhz: u32, hw_profile: HardwareProfile) {
    let cpu = detect_cpu();
    let mem = *MEMORY_SUMMARY.lock();
    let vk = gfx::probe_vulkan_runtime();
    let geom = gfx::geometry();
    let acpi_ok = unsafe { parse_acpi(rsdp_addr, mem.hhdm_offset) }.is_some();
    let bsd_ver = legacy_lib_bsd::bsd_compat_version();
    let auth_ver = legacy_lib_auth::auth_abi_version();
    let hostname = current_hostname();
    let theme_name = String::from(fb_console::current_theme().name);
    let vk_mode = match vk.backend_mode {
        VulkanBackendMode::SoftwareGopRasterizer => "software-gop-rasterizer",
        VulkanBackendMode::VirtualBoxVmsvga => "virtualbox-vmsvga-gop-fallback",
        VulkanBackendMode::AmdRdnaHardwareIcd => "amd-rdna-hardware-icd",
    };

    let entries: [(&str, String); 18] = [
        ("kern.ostype", String::from("LegacyOS")),
        ("kern.hostname", hostname),
        ("kern.osrelease", String::from("0.2.0-kernel")),
        ("kern.arch", String::from("x86_64")),
        ("kern.bsd_compat_abi", format!("{:#x}", bsd_ver)),
        ("kern.auth_abi", format!("{:#x}", auth_ver)),
        ("hw.profile", format!("{:?}", hw_profile)),
        ("hw.model", cpu.brand),
        ("hw.ncpu", format!("{}", cpu.logical_cores)),
        ("hw.tsc_mhz", format!("{}", tsc_mhz)),
        ("hw.physmem_mib", format!("{}", mem.usable_bytes / (1024 * 1024))),
        ("hw.acpi", format!("{}", acpi_ok)),
        ("vm.free_4k_frames", format!("{}", mem.free_frames)),
        (
            "gfx.resolution",
            match geom {
                Some(g) => format!("{}x{}x{}bpp", g.width, g.height, g.bpp),
                None => String::from("headless-serial"),
            },
        ),
        ("gfx.theme", theme_name),
        ("gfx.shadow_ram", format!("{}", fb_console::shadow_enabled())),
        ("gfx.vulkan.backend", String::from(vk_mode)),
        ("usb.stack", String::from("uhci-ohci-ehci-xhci (1.0/1.1/2.0/3.0/3.1)")),
    ];

    let prefix = match filter {
        None | Some("-a") => "",
        Some(p) => p,
    };

    for (k, v) in entries {
        if k.starts_with(prefix) {
            crate::kprintln!("{}: {}", k, v);
        }
    }
}

fn vmstat_cmd() {
    let mem = *MEMORY_SUMMARY.lock();
    let (h_used, h_free) = heap_usage();
    let ticks = KERNEL_TICKS.load(Ordering::Relaxed);
    let pkgs = VFS.lock().packages().len();
    let kls = VFS.lock().loaded_kls().len();
    crate::kprintln!(" procs   memory (MiB)         heap (KiB)      interrupts      modules");
    crate::kprintln!(
        "  r:1   usable:{:5} free_4k:{:6}  used:{:5} free:{:5}   pit100hz:{:6}   rpkg:{} kl:{}",
        mem.usable_bytes / (1024 * 1024),
        mem.free_frames,
        h_used / 1024,
        h_free / 1024,
        ticks,
        pkgs,
        kls
    );
}

fn top_cmd(tsc_mhz: u32, session: &SessionContext) {
    let mem = *MEMORY_SUMMARY.lock();
    let (h_used, h_free) = heap_usage();
    let alloc_frames = FRAME_ALLOCATOR.lock().allocated_frame_count();
    let ticks = KERNEL_TICKS.load(Ordering::Relaxed);
    let secs = ticks / 100;
    let (vfs_files, vfs_pkgs, vfs_kls) = {
        let vfs = VFS.lock();
        (vfs.list().len(), vfs.packages().len(), vfs.loaded_kls().len())
    };
    let mut st = crate::sys_state::SYS_STATE.lock();
    st.ensure_init();
    crate::kprintln!(
        "last pid: {};  up {:02}:{:02}:{:02} | TSC={} MHz | User={} (root={}) | Theme={}",
        st.next_pid.saturating_sub(1),
        secs / 3600,
        (secs / 60) % 60,
        secs % 60,
        tsc_mhz,
        session.username,
        session.is_root,
        fb_console::current_theme().name,
    );
    crate::kprintln!(
        "Mem: {} MiB Usable, {} alloc / {} free 4K frames | Heap: {} KiB used / {} KiB free",
        mem.usable_bytes / (1024 * 1024),
        alloc_frames,
        mem.free_frames,
        h_used / 1024,
        h_free / 1024
    );
    crate::kprintln!(
        "VFS: {} files | {} .rpkg packages | {} .kl modules",
        vfs_files,
        vfs_pkgs,
        vfs_kls
    );
    crate::kprintln!("  PID  UID   PRI  STATE   TIME    COMMAND");
    for p in &st.procs {
        let elapsed = ticks.saturating_sub(p.start_tick);
        crate::kprintln!(
            "{:5} {:4}  {:4}  {:6}  {:5}t  {}",
            p.pid, p.uid, p.nice, p.state, elapsed, p.name
        );
    }
}

fn devinfo_cmd(hw_profile: HardwareProfile) {
    let devs = unsafe { scan_pci() };
    crate::kprintln!("nexus0 -> acpi0 -> pcib0 (profile={:?}):", hw_profile);
    for d in devs {
        let driver = bind_pci_driver(&d, hw_profile);
        crate::kprintln!(
            "  pci{:02x}:{:02x}.{} [{} | IRQ={}] <- {}",
            d.bus, d.dev, d.func, d.description, d.irq_line, driver
        );
    }
}

fn probe_smbus_cmd() {
    let devs = unsafe { scan_pci() };
    let mut found = 0usize;
    for d in devs {
        if legacy_drv_acpi_ec::drv_smbus_match(d.vendor_id, d.device_id) {
            crate::kprintln!(
                "[smbus] {:02x}:{:02x}.{} {:04x}:{:04x} IRQ={} ({})",
                d.bus, d.dev, d.func, d.vendor_id, d.device_id, d.irq_line, d.description
            );
            found += 1;
        }
    }
    if found == 0 {
        crate::kprintln!("[smbus] No PIIX4/AMD FCH SMBus controller detected.");
    }
    let raw_ec = unsafe { Port::<u8>::new(legacy_drv_acpi_ec::EC_PORT_CMD_STS).read() };
    let ec = legacy_drv_acpi_ec::decode_ec_status(raw_ec);
    crate::kprintln!(
        "[acpi-ec] port=0x66 raw={:#04x} present={} OBF={} IBF={} SCI={}",
        ec.raw_status, ec.ec_present, ec.output_buffer_full, ec.input_buffer_full, ec.sci_pending
    );
}

fn probe_hdmi_cmd() {
    let caps = gfx::probe_display_hardware();
    crate::kprintln!("=== LegacyOS Display Hardware & EDID Parser Probe (drv_hdmi.kl) ===");
    if let Some(g) = gfx::geometry() {
        crate::kprintln!(
            "  Active Scanout:  UEFI GOP {}x{}x{}bpp (pitch={} B)",
            g.width, g.height, g.bpp, g.pitch_bytes
        );
    }
    crate::kprintln!(
        "  PCI Display:     {:04x}:{:04x} ({}) | BochsVBE={:?}",
        caps.pci_vendor_id, caps.pci_device_id, caps.pci_display_name, caps.bochs_vbe_id
    );
    crate::kprintln!("  Scanout Timing:  {}", caps.active_scanout_mode);
    crate::kprintln!("  DDC/I2C EDID:    NOT IMPLEMENTED (hardware_edid_present={})", caps.hardware_edid_present);
    let devs = unsafe { scan_pci() };
    let mut hdmi_audio_found = 0usize;
    for d in devs {
        if drv_hdmi_audio_match(d.vendor_id, d.device_id) {
            hdmi_audio_found += 1;
            crate::kprintln!(
                "  HDMI Audio HDA:  {:02x}:{:02x}.{} {:04x}:{:04x} BAR0={:#x} ({})",
                d.bus, d.dev, d.func, d.vendor_id, d.device_id, d.bar0_phys, d.description
            );
        }
    }
    if hdmi_audio_found == 0 {
        crate::kprintln!("  HDMI Audio HDA:  None detected on PCI");
    }
    if let Some(edid) = parse_edid_block(&SAMPLE_HDMI_EDID_128) {
        let mut cta_block = [0u8; 128];
        cta_block[0] = 0x02;
        cta_block[1] = 0x03;
        cta_block[2] = 0x09;
        cta_block[4] = (3 << 5) | 4;
        cta_block[5] = 0x03;
        cta_block[6] = 0x0C;
        cta_block[7] = 0x00;
        let has_hdmi = cta861_has_hdmi_vsdb(&cta_block);
        crate::kprintln!(
            "  [Self-Test] Bundled EDID-1.{}.{} / CTA-861 parser check: csum={} DTD={}x{}@{}Hz HDMI={}",
            edid.edid_version,
            edid.edid_revision,
            edid.checksum_valid,
            edid.width_px,
            edid.height_px,
            edid.refresh_hz,
            has_hdmi
        );
    }
}

fn net_test_cmd() {
    let mut pkt = [0u8; 64];
    let src_mac = [0x08, 0x00, 0x27, 0x4C, 0x4F, 0x53];
    let len = build_arp_request(&mut pkt, src_mac, [10, 0, 2, 15], [10, 0, 2, 2]).unwrap_or(0);
    if let Some((eth, _)) = parse_ethernet(&pkt[..len]) {
        let csum = internet_checksum(&pkt[..len]);
        crate::kprintln!(
            "[NET] liblegacy_net.kl ABI={:#x} | ARP frame={}B | ethertype={:#06x} | src={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} | csum={:#06x}",
            legacy_lib_net::net_abi_version(),
            len,
            eth.ethertype,
            eth.src_mac[0], eth.src_mac[1], eth.src_mac[2], eth.src_mac[3], eth.src_mac[4], eth.src_mac[5],
            csum
        );
    }
}

fn gpt_test_cmd() {
    let mut gpt_buf = [0u8; 512];
    gpt_buf[0..8].copy_from_slice(&GPT_SIGNATURE);
    gpt_buf[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
    gpt_buf[24..32].copy_from_slice(&1u64.to_le_bytes());
    gpt_buf[40..48].copy_from_slice(&34u64.to_le_bytes());
    gpt_buf[48..56].copy_from_slice(&131038u64.to_le_bytes());
    gpt_buf[72..80].copy_from_slice(&2u64.to_le_bytes());
    gpt_buf[80..84].copy_from_slice(&128u32.to_le_bytes());
    gpt_buf[84..88].copy_from_slice(&128u32.to_le_bytes());

    let mut bpb = [0u8; 512];
    bpb[11..13].copy_from_slice(&512u16.to_le_bytes());
    bpb[13] = 8;
    bpb[14..16].copy_from_slice(&32u16.to_le_bytes());
    bpb[16] = 2;
    bpb[36..40].copy_from_slice(&1024u32.to_le_bytes());
    bpb[44..48].copy_from_slice(&2u32.to_le_bytes());
    bpb[510] = 0x55;
    bpb[511] = 0xAA;

    let g = parse_gpt_header(&gpt_buf);
    let f = parse_fat32_bpb(&bpb);
    crate::kprintln!(
        "[FS] liblegacy_fs.kl ABI={:#x} | GPT={} (entries={}) | FAT32 data_lba={}",
        legacy_lib_fs::fs_abi_version(),
        g.is_some(),
        g.map(|x| x.num_partition_entries).unwrap_or(0),
        f.map(|x| x.first_data_sector).unwrap_or(0)
    );
}

fn elf_test_cmd() {
    let mut elf = [0u8; 128];
    elf[0..4].copy_from_slice(&ELF_MAGIC);
    elf[4] = ELFCLASS64;
    elf[5] = ELFDATA2LSB;
    elf[6] = 1;
    elf[16..18].copy_from_slice(&2u16.to_le_bytes());
    elf[18..20].copy_from_slice(&EM_X86_64.to_le_bytes());
    elf[24..32].copy_from_slice(&0x0040_1000u64.to_le_bytes());
    elf[32..40].copy_from_slice(&64u64.to_le_bytes());
    elf[54..56].copy_from_slice(&56u16.to_le_bytes());
    elf[56..58].copy_from_slice(&1u16.to_le_bytes());
    elf[64..68].copy_from_slice(&PT_LOAD.to_le_bytes());

    match parse_elf64_summary(&elf) {
        Some(e) => crate::kprintln!(
            "[ELF] liblegacy_elf.kl ABI={:#x} | x86_64 ELF64 entry={:#x} | PT_LOAD={}",
            legacy_lib_elf::elf_abi_version(),
            e.entry_vaddr,
            e.load_segment_count
        ),
        None => crate::kprintln!("[ELF] Validation failed"),
    }
}

fn vulkan_info_cmd() {
    let vk = gfx::probe_vulkan_runtime();
    let spirv = validate_spirv_module(&SAMPLE_SPIRV_WORDS);
    crate::kprintln!("=== LegacyOS Vulkan Status (libvulkan_icd.kl) ===");
    crate::kprintln!("  Device:      {}", vk.device_name);
    crate::kprintln!("  Vendor/Dev:  {:04x}:{:04x}", vk.vendor_id, vk.device_id);
    crate::kprintln!("  ICD Active:  {} (Vulkan hardware command submission NOT IMPLEMENTED)", vk.icd_implemented);
    match spirv {
        Ok(h) => crate::kprintln!(
            "  SPIR-V Hdr:  valid magic={:#010x} v{}.{} ({} words)",
            h.magic, h.version_major, h.version_minor, h.word_count
        ),
        Err(e) => crate::kprintln!("  SPIR-V Hdr:  [ERR] {:?}", e),
    }
    crate::kprintln!("  Active Path: UEFI GOP CPU 2D blitter (compositor/gfx-bench).");
}

fn gfx_bench_cmd(tsc_mhz: u32) {
    match gfx::run_gfx_vulkan_benchmark() {
        Some(b) => {
            let us = b.rdtsc_cycles / (tsc_mhz.max(1) as u64);
            crate::kprintln!(
                "[GFX-BENCH] {}x{} | drawn={} px | cycles={} (~{} us) | ticks={} | SPIR-V v{}.{}={}",
                b.width, b.height, b.pixels_drawn, b.rdtsc_cycles, us,
                b.pit_ticks, b.spirv_version_major, b.spirv_version_minor, b.spirv_valid
            );
        }
        None => crate::kprintln!("[GFX-BENCH] Framebuffer unavailable or <32bpp."),
    }
}

fn probe_e1000_cmd(send_arp: bool) {
    let devs = unsafe { scan_pci() };
    for d in devs {
        if legacy_drv_e1000::drv_e1000_match(d.vendor_id, d.device_id) && d.bar0_phys != 0 {
            unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
            if let Some(mmio) = unsafe { map_mmio_pages(d.bar0_phys, 24) } {
                let info_before = unsafe { legacy_drv_e1000::probe_e1000_mmio(mmio) };
                crate::kprintln!(
                    "[e1000] IRQ={} BAR0={:#x} | MAC={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} | Link={} | Duplex={} | {} Mbps",
                    d.irq_line, d.bar0_phys,
                    info_before.mac[0], info_before.mac[1], info_before.mac[2],
                    info_before.mac[3], info_before.mac[4], info_before.mac[5],
                    info_before.link_up, info_before.full_duplex, info_before.speed_mbps
                );
                if send_arp {
                    if let Some((dma_phys, dma_virt)) = alloc_dma_page() {
                        let mut frame = [0u8; 64];
                        let flen = build_arp_request(
                            &mut frame,
                            info_before.mac,
                            [10, 0, 2, 15],
                            [10, 0, 2, 2],
                        )
                        .unwrap_or(42);
                        let res = unsafe {
                            legacy_drv_e1000::transmit_e1000_frame(
                                mmio,
                                dma_virt,
                                dma_phys,
                                &frame[..flen.max(60)],
                            )
                        };
                        free_dma_page(dma_phys);
                        let info_after = unsafe { legacy_drv_e1000::probe_e1000_mmio(mmio) };
                        crate::kprintln!(
                            "[e1000-tx] ARP {}B tx={:?} | TPR={} GPTC={} TPT={}",
                            flen.max(60), res, info_after.total_rx_packets,
                            info_after.good_tx_packets, info_after.total_tx_packets
                        );
                    }
                } else {
                    crate::kprintln!(
                        "        MIB Counters: GPRC={} TPR={} GPTC={} TPT={}",
                        info_before.good_rx_packets, info_before.total_rx_packets,
                        info_before.good_tx_packets, info_before.total_tx_packets
                    );
                }
                return;
            }
        }
    }
    crate::kprintln!("[e1000] No Intel 82540EM/82545EM controller detected.");
}

fn probe_ahci_cmd(run_identify: bool) {
    let devs = unsafe { scan_pci() };
    for d in devs {
        if legacy_drv_ahci::drv_ahci_match(d.class_code, d.subclass, d.prog_if) && d.bar5_phys != 0 {
            unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
            if let Some(mmio) = unsafe { map_mmio_pages(d.bar5_phys, 2) } {
                let info = unsafe { legacy_drv_ahci::probe_ahci_abar(mmio) };
                crate::kprintln!(
                    "[ahci] IRQ={} ABAR={:#x} | AHCI v{}.{} | AE={} | Ports={} | CmdSlots={} | 64bitDMA={}",
                    d.irq_line, d.bar5_phys, info.version_major, info.version_minor,
                    info.ahci_enabled, info.port_slots, info.command_slots, info.supports_64bit_dma
                );
                let active_ports =
                    unsafe { legacy_drv_ahci::probe_ahci_ports(mmio, info.ports_implemented_mask) };
                for p in active_ports {
                    let label = match p.kind {
                        AhciDeviceKind::SataDisk => "SATA Disk",
                        AhciDeviceKind::SatapiOptical => "SATAPI DVD/CD",
                        AhciDeviceKind::EnclosureMgmt => "SEMB",
                        AhciDeviceKind::PortMultiplier => "Port Multiplier",
                        AhciDeviceKind::Empty => "Empty",
                        AhciDeviceKind::Unknown(_) => "Unknown",
                    };
                    crate::kprintln!(
                        "  port{}: {} ({}.{} Gbps, sig={:#010x})",
                        p.port, label, p.speed_gbps_x10 / 10, p.speed_gbps_x10 % 10, p.signature
                    );
                    if run_identify
                        && matches!(p.kind, AhciDeviceKind::SataDisk | AhciDeviceKind::SatapiOptical)
                    {
                        if let Some((dma_phys, dma_virt)) = alloc_dma_page() {
                            let is_atapi = p.kind == AhciDeviceKind::SatapiOptical;
                            match unsafe {
                                legacy_drv_ahci::probe_ahci_port_identify(
                                    mmio, p.port, is_atapi, dma_virt, dma_phys,
                                )
                            } {
                                Ok(sec) => {
                                    if let Some(id) = parse_ata_identify(&sec) {
                                        crate::kprintln!(
                                            "    IDENTIFY: model='{}' sn='{}' atapi={} lba48={} size={} MiB",
                                            id.model, id.serial, id.is_atapi, id.lba48_supported, id.size_mib
                                        );
                                    }
                                }
                                Err(e) => crate::kprintln!("    IDENTIFY err: {}", e),
                            }
                            free_dma_page(dma_phys);
                        }
                    }
                }
                return;
            }
        }
    }
    crate::kprintln!("[ahci] No AHCI SATA controller detected.");
}

fn probe_disk_cmd() {
    crate::kprintln!("=== LegacyOS Storage & Block Probe (drv_ahci.kl + drv_ata.kl) ===");
    probe_ahci_cmd(true);
    let pri_sts = unsafe { Port::<u8>::new(ATA_PRIMARY_IO + 7).read() };
    let sec_sts = unsafe { Port::<u8>::new(ATA_SECONDARY_IO + 7).read() };
    crate::kprintln!(
        "[ata-pio] Primary 0x1F7={:#04x} | Secondary 0x177={:#04x}",
        pri_sts, sec_sts
    );
}

fn probe_nvme_cmd() {
    let devs = unsafe { scan_pci() };
    for d in devs {
        if legacy_drv_nvme::drv_nvme_match(d.class_code, d.subclass, d.prog_if) && d.bar0_phys != 0 {
            unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
            if let Some(mmio) = unsafe { map_mmio_pages(d.bar0_phys, 2) } {
                let info = unsafe { legacy_drv_nvme::probe_nvme_mmio(mmio) };
                crate::kprintln!(
                    "[nvme] IRQ={} BAR0={:#x} | NVMe v{}.{} | MaxQ={} | Stride={}B | MPSMIN={}B | NVM={} | Ready={}",
                    d.irq_line, d.bar0_phys, info.version_major, info.version_minor,
                    info.max_queue_entries, info.doorbell_stride_bytes,
                    info.page_size_min_bytes, info.supports_nvm_cmd_set, info.ready
                );
                return;
            }
        }
    }
    crate::kprintln!("[nvme] No NVMe PCIe controller detected.");
}

fn probe_hda_cmd() {
    let devs = unsafe { scan_pci() };
    let mut found = false;
    for d in &devs {
        if legacy_drv_hda::drv_hda_match(d.class_code, d.subclass) && d.bar0_phys != 0 {
            found = true;
            unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
            if let Some(mmio) = unsafe { map_mmio_pages(d.bar0_phys, 4) } {
                let info = unsafe { legacy_drv_hda::probe_hda_mmio(mmio) };
                crate::kprintln!(
                    "[hda] {:04x}:{:04x} IRQ={} HDA v{}.{} | Out={} In={} | 64bit={} | Codecs={:#x}",
                    d.vendor_id, d.device_id, d.irq_line, info.version_major, info.version_minor,
                    info.output_streams, info.input_streams, info.supports_64bit, info.codec_state_mask
                );
            }
        } else if legacy_drv_hda::drv_ac97_match(d.class_code, d.subclass) {
            found = true;
            crate::kprintln!(
                "[ac97] {:04x}:{:04x} IRQ={} ICH AC97 PCM Audio Controller (DMA Ready)",
                d.vendor_id, d.device_id, d.irq_line
            );
        }
    }
    crate::kprintln!(
        "[audio] Active Stack: {} | Volume={}% | Muted={}",
        crate::arch::detected_audio_hardware_label(),
        crate::arch::get_audio_volume(),
        crate::arch::is_audio_muted()
    );
    if !found {
        crate::kprintln!("[audio] Using PIT Ch2 PC Speaker fallback (0x61/0x42).");
    }
}

fn probe_usb_all_cmd() {
    crate::kprintln!("=== LegacyOS Unified USB Stack (1.0 / 1.1 / 2.0 / 3.0 / 3.1) ===");
    let devs = unsafe { scan_pci() };
    let mut found = 0usize;
    for d in devs {
        if d.class_code != 0x0C || d.subclass != 0x03 {
            continue;
        }
        found += 1;
        if legacy_drv_xhci::drv_xhci_match(d.class_code, d.subclass, d.prog_if) && d.bar0_phys != 0 {
            unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
            if let Some(mmio) = unsafe { map_mmio_pages(d.bar0_phys, 4) } {
                let info = unsafe { probe_xhci_mmio(mmio) };
                let protos = unsafe { scan_xhci_protocols(mmio) };
                crate::kprintln!(
                    "  [xHCI] {:02x}:{:02x}.{} v{:#x} | Ports={} | USB2={} USB3.0={} USB3.1={} | caps={}",
                    d.bus, d.dev, d.func, info.hci_version, info.max_ports,
                    info.has_usb2_ports, info.has_usb30_ports, info.has_usb31_ports, protos.len()
                );
                for up in unsafe { probe_xhci_ports(mmio, info.cap_length, info.max_ports) } {
                    crate::kprintln!(
                        "    port{}: {} (enabled={}, pls={})",
                        up.port, xhci_speed_label(up.speed_id), up.enabled, up.link_state
                    );
                }
            }
        } else if let Some(kind) = classify_usb_legacy(d.class_code, d.subclass, d.prog_if) {
            match kind {
                UsbLegacyKind::EhciUsb2 => {
                    unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
                    if d.bar0_phys != 0 {
                        if let Some(mmio) = unsafe { map_mmio_pages(d.bar0_phys, 2) } {
                            let (info, ports) = unsafe { probe_ehci_mmio(mmio) };
                            crate::kprintln!(
                                "  [EHCI USB 2.0] {:02x}:{:02x}.{} v{:#x} | Ports={} | Companions={}",
                                d.bus, d.dev, d.func, info.hci_version, info.num_ports, info.num_companions
                            );
                            for p in ports {
                                crate::kprintln!(
                                    "    port{}: connected={} enabled={} hs_usb2={}",
                                    p.port, p.connected, p.enabled, p.high_speed_usb2
                                );
                            }
                        }
                    }
                }
                UsbLegacyKind::OhciUsb1 => {
                    unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
                    if d.bar0_phys != 0 {
                        if let Some(mmio) = unsafe { map_mmio_pages(d.bar0_phys, 2) } {
                            let (info, ports) = unsafe { probe_ohci_mmio(mmio) };
                            crate::kprintln!(
                                "  [OHCI USB 1.0/1.1] {:02x}:{:02x}.{} rev={:#x} | Ports={}",
                                d.bus, d.dev, d.func, info.revision, info.num_ports
                            );
                            for p in ports {
                                crate::kprintln!(
                                    "    port{}: connected={} low_speed={}",
                                    p.port, p.connected, p.low_or_companion
                                );
                            }
                        }
                    }
                }
                UsbLegacyKind::UhciUsb1 => {
                    crate::kprintln!(
                        "  [UHCI USB 1.0/1.1] {:02x}:{:02x}.{} {:04x}:{:04x} IRQ={} (Low/Full-Speed)",
                        d.bus, d.dev, d.func, d.vendor_id, d.device_id, d.irq_line
                    );
                }
            }
        }
    }
    if found == 0 {
        crate::kprintln!("[usb] No PCI USB controllers detected (enable USB OHCI/EHCI/xHCI in VirtualBox or real HW).");
    }
}

fn probe_xhci_cmd() {
    let devs = unsafe { scan_pci() };
    for d in devs {
        if legacy_drv_xhci::drv_xhci_match(d.class_code, d.subclass, d.prog_if) && d.bar0_phys != 0 {
            unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
            if let Some(mmio) = unsafe { map_mmio_pages(d.bar0_phys, 4) } {
                let info = unsafe { probe_xhci_mmio(mmio) };
                crate::kprintln!(
                    "[xhci] IRQ={} BAR0={:#x} | xHCI v{:#x} | Ports={} | USB2={} USB3.0={} USB3.1={} | AC64={}",
                    d.irq_line, d.bar0_phys, info.hci_version, info.max_ports,
                    info.has_usb2_ports, info.has_usb30_ports, info.has_usb31_ports, info.ac64
                );
                for up in unsafe { probe_xhci_ports(mmio, info.cap_length, info.max_ports) } {
                    crate::kprintln!(
                        "  usb-port{}: {} (enabled={}, pls={})",
                        up.port, xhci_speed_label(up.speed_id), up.enabled, up.link_state
                    );
                }
                return;
            }
        }
    }
    crate::kprintln!("[xhci] No USB 3.0/3.1 xHCI host controller detected.");
}

fn probe_vbox_cmd() {
    let devs = unsafe { scan_pci() };
    let mut found = 0usize;
    for d in devs {
        if legacy_drv_vbox::drv_vbox_match(d.vendor_id, d.device_id) {
            crate::kprintln!(
                "[vbox] {:02x}:{:02x}.{} {:04x}:{:04x} IRQ={} BAR0={:#x} ({})",
                d.bus, d.dev, d.func, d.vendor_id, d.device_id, d.irq_line, d.bar0_phys, d.description
            );
            found += 1;
        }
    }
    if found == 0 {
        crate::kprintln!("[vbox] Not running on Oracle VirtualBox PCI devices.");
    }
}

fn probe_virtio_cmd() {
    let devs = unsafe { scan_pci() };
    let mut found = 0usize;
    for d in devs {
        if legacy_drv_virtio::drv_virtio_match(d.vendor_id, d.device_id) {
            crate::kprintln!(
                "[virtio] {:02x}:{:02x}.{} {:04x}:{:04x} IRQ={} BAR0={:#x} ({})",
                d.bus, d.dev, d.func, d.vendor_id, d.device_id, d.irq_line, d.bar0_phys, d.description
            );
            found += 1;
        }
    }
    if found == 0 {
        crate::kprintln!("[virtio] No VirtIO PCI devices detected.");
    }
}

fn probe_nvidia_cmd() {
    let devs = unsafe { scan_pci() };
    let mut found = 0usize;
    for d in devs {
        if legacy_drv_nvidia::drv_nvidia_match(d.vendor_id, d.class_code) {
            found += 1;
            let mmio = if d.bar0_phys != 0 {
                unsafe {
                    pci_enable_mmio_busmaster(d.bus, d.dev, d.func);
                    map_mmio_pages(d.bar0_phys, 1)
                }
            } else {
                None
            };
            let info = unsafe {
                legacy_drv_nvidia::probe_nvidia_mmio(
                    d.device_id,
                    mmio.map(|p| p as *const u8).unwrap_or(core::ptr::null()),
                )
            };
            crate::kprintln!(
                "[nvidia] {:02x}:{:02x}.{} {:04x}:{:04x} | Arch={:?} | Chip={:#x} | BOOT0={:#010x} | GOP={}",
                d.bus, d.dev, d.func, d.vendor_id, d.device_id,
                info.arch, info.chipset_id, info.pmc_boot_0, info.gop_scanout_active
            );
        }
    }
    if found == 0 {
        crate::kprintln!("[nvidia] No NVIDIA GPU (0x10DE) detected on PCI.");
    }
}

fn probe_generic_cmd() {
    let devs = unsafe { scan_pci() };
    crate::kprintln!("=== Generic Fallback Driver Bindings (drv_generic.kl) ===");
    for d in devs {
        if drv_generic_match(d.class_code) {
            let b = classify_generic_pci(d.class_code, d.subclass);
            crate::kprintln!(
                "  {:02x}:{:02x}.{} {:04x}:{:04x} -> {} ({})",
                d.bus, d.dev, d.func, d.vendor_id, d.device_id,
                generic_binding_name(b), d.description
            );
        }
    }
}

fn probe_gpu_cmd() {
    let devs = unsafe { scan_pci() };
    for d in devs {
        if d.class_code == 0x03 || legacy_drv_amdgpu::drv_amdgpu_match(d.vendor_id, d.device_id) {
            if legacy_drv_amdgpu::drv_amdgpu_match(d.vendor_id, d.device_id) {
                // Map the register BAR (BAR5) so the memory size is read from the hardware, not assumed.
                let mmio = if d.bar5_phys != 0 { unsafe { crate::mem::map_mmio_pages(d.bar5_phys, 64) } } else { None };
                let info = unsafe { legacy_drv_amdgpu::probe_amdgpu_info(d.device_id, d.revision, mmio.map_or(core::ptr::null(), |p| p as *const u8)) };
                let cus = info.compute_units.map_or(alloc::string::String::from("unknown"), |c| alloc::format!("{}", c));
                let mem = match (info.vram_mib, info.integrated) {
                    (Some(m), _) => alloc::format!("{} MiB (read from CONFIG_MEMSIZE)", m),
                    (None, true) => alloc::string::String::from("shared system memory (size set in firmware setup)"),
                    (None, false) => alloc::string::String::from("not readable"),
                };
                crate::kprintln!("[amdgpu] {:02x}:{:02x}.{} {:04x}:{:04x} rev {:02x}: {}", d.bus, d.dev, d.func, d.vendor_id, d.device_id, d.revision, info.name);
                crate::kprintln!("         compute units: {}   memory: {}", cus, mem);
                crate::kprintln!("         {}", legacy_drv_amdgpu::status_text(&info));
            } else if legacy_drv_nvidia::drv_nvidia_match(d.vendor_id, d.class_code) {
                let info = unsafe { legacy_drv_nvidia::probe_nvidia_mmio(d.device_id, core::ptr::null()) };
                crate::kprintln!(
                    "[nvidia] {:02x}:{:02x}.{} {:04x}:{:04x} Arch={:?} (UEFI GOP Fallback)",
                    d.bus, d.dev, d.func, d.vendor_id, d.device_id, info.arch
                );
            } else {
                crate::kprintln!(
                    "[gpu] {:02x}:{:02x}.{} {:04x}:{:04x} IRQ={} BAR0={:#x} {}",
                    d.bus, d.dev, d.func, d.vendor_id, d.device_id, d.irq_line, d.bar0_phys, d.description
                );
            }
        }
    }
}

/// `nvme` shows the drive; `nvme read <lba>` hex-dumps a sector; `nvme test <lba>` writes a pattern to
/// a sector, reads it back and restores the original contents.
fn nvme_cmd(arg1: Option<&str>, arg2: Option<&str>) {
    crate::nvme::init();
    let Some(i) = crate::nvme::info() else {
        match crate::nvme::last_error() {
            Some(e) => crate::kprintln!("[nvme] controller found but failed to start: {}", e),
            None => crate::kprintln!("[nvme] no NVMe controller found."),
        }
        return;
    };
    let lba = arg2.and_then(|a| a.parse::<u64>().ok()).unwrap_or(0);
    let bs = i.block_size as usize;
    match arg1 {
        Some("read") => {
            let mut buf = alloc::vec![0u8; bs];
            match crate::nvme::read(lba, &mut buf) {
                Ok(()) => {
                    for (n, row) in buf.chunks(16).take(8).enumerate() {
                        let hex: alloc::string::String = row.iter().map(|b| alloc::format!("{:02x} ", b)).collect();
                        let txt: alloc::string::String = row.iter().map(|&b| if (32..127).contains(&b) { b as char } else { '.' }).collect();
                        crate::kprintln!("  {:04x}: {} {}", n * 16, hex, txt);
                    }
                    crate::kprintln!("  ... ({} bytes read from LBA {})", bs, lba);
                }
                Err(e) => crate::kprintln!("[nvme] read failed: {:?}", e),
            }
        }
        Some("write") => {
            // Writes a short text line to the given sector (the rest of the sector is zeroed).
            let text = "written by LegacyOS nvme driver";
            let mut sector = alloc::vec![0u8; bs];
            sector[..text.len()].copy_from_slice(text.as_bytes());
            match crate::nvme::write(lba, &sector).and_then(|_| crate::nvme::flush()) {
                Ok(()) => crate::kprintln!("[nvme] wrote {} bytes to LBA {} and flushed.", bs, lba),
                Err(e) => crate::kprintln!("[nvme] write failed: {:?}", e),
            }
        }
        Some("test") => {
            let mut orig = alloc::vec![0u8; bs];
            if let Err(e) = crate::nvme::read(lba, &mut orig) {
                crate::kprintln!("[nvme] read failed: {:?}", e);
                return;
            }
            let pattern: alloc::vec::Vec<u8> = (0..bs).map(|n| (n as u8).wrapping_mul(31).wrapping_add(lba as u8) ^ 0xA5).collect();
            let r = (|| {
                crate::nvme::write(lba, &pattern)?;
                crate::nvme::flush()?;
                let mut back = alloc::vec![0u8; bs];
                crate::nvme::read(lba, &mut back)?;
                Ok::<bool, legacy_drv_nvme::controller::NvmeError>(back == pattern)
            })();
            // Always put the original data back, whatever happened above.
            let restored = crate::nvme::write(lba, &orig).is_ok() && crate::nvme::flush().is_ok();
            match r {
                Ok(true) => crate::kprintln!("[nvme] write/read-back at LBA {}: PASS (original sector {}).", lba, if restored { "restored" } else { "NOT restored" }),
                Ok(false) => crate::kprintln!("[nvme] write/read-back at LBA {}: DATA MISMATCH", lba),
                Err(e) => crate::kprintln!("[nvme] test failed: {:?}", e),
            }
        }
        _ => {
            crate::kprintln!("[nvme] {} (serial {}, firmware {})", i.model, i.serial, i.firmware);
            crate::kprintln!("  capacity {} MiB ({} blocks of {} bytes), max queue {} entries", i.bytes >> 20, i.bytes / i.block_size as u64, i.block_size, i.queue_entries);
            crate::kprintln!("  {}", i.version_note);
        }
    }
}

/// `nic` starts the RTL8168/8111 driver; `nic arp <a.b.c.d>` sends an ARP request and waits for a reply.
fn nic_cmd(sub: Option<&str>, target: Option<&str>, tsc_mhz: u32) {
    match crate::rtlnic::init() {
        Ok(s) => crate::kprintln!("[nic] {}", s),
        Err(e) => {
            crate::kprintln!("[nic] {}", e);
            return;
        }
    }
    crate::kprintln!("[nic] note: {}", legacy_drv_rtl8169::ring::HW_INIT_NOTE);
    if sub != Some("arp") {
        if let Some((t, r, e)) = crate::rtlnic::stats() {
            crate::kprintln!("[nic] frames sent {}, received {}, receive errors {}", t, r, e);
        }
        return;
    }
    let target = target.unwrap_or("");
    let ip: alloc::vec::Vec<u8> = target.split('.').filter_map(|p| p.parse().ok()).collect();
    if ip.len() != 4 {
        crate::kprintln!("usage: nic arp <a.b.c.d>");
        return;
    }
    let mut frame = [0u8; 64];
    let mac = crate::rtlnic::mac();
    let n = legacy_lib_net::build_arp_request(&mut frame, mac, [10, 0, 2, 15], [ip[0], ip[1], ip[2], ip[3]]).unwrap_or(0);
    if let Err(e) = crate::rtlnic::send(&frame[..n]) {
        crate::kprintln!("[nic] send failed: {}", e);
        return;
    }
    crate::kprintln!("[nic] ARP who-has {} sent, waiting...", target);
    let start = unsafe { core::arch::x86_64::_rdtsc() };
    let limit = tsc_mhz as u64 * 1_000_000 * 2;
    let mut buf = [0u8; 2048];
    while unsafe { core::arch::x86_64::_rdtsc() } - start < limit {
        if let Some(len) = crate::rtlnic::recv(&mut buf) {
            if len >= 42 && buf[12] == 0x08 && buf[13] == 0x06 && buf[21] == 2 && buf[28..32] == [ip[0], ip[1], ip[2], ip[3]] {
                let m = &buf[22..28];
                crate::kprintln!("[nic] reply: {} is at {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", target, m[0], m[1], m[2], m[3], m[4], m[5]);
                return;
            }
        }
    }
    crate::kprintln!("[nic] no ARP reply within 2 s");
}

/// `lc prog.leg [out.ex]` compiles a Leg source file to a native `.ex`; `run out.ex` executes it.
fn lc_cmd(src_path: Option<&str>, out_path: Option<&str>) {
    let Some(src_path) = src_path else {
        crate::kprintln!("usage: lc <source.leg> [output.ex]    (then: run <output.ex>)");
        return;
    };
    let Some(bytes) = VFS.lock().read(src_path) else {
        crate::kprintln!("[lc] cannot read {}", src_path);
        return;
    };
    let Ok(text) = core::str::from_utf8(&bytes) else {
        crate::kprintln!("[lc] {} is not valid UTF-8 text", src_path);
        return;
    };
    let payload = match legacy_lib_leg::compile_to_payload(text) {
        Ok(p) => p,
        Err(d) => {
            crate::kprintln!("[lc] {}:{}", src_path, d.render());
            return;
        }
    };
    let default_out = {
        let stem = src_path.rsplit('/').next().unwrap_or(src_path);
        let stem = stem.strip_suffix(".leg").unwrap_or(stem);
        alloc::format!("/tmp/{}.ex", stem)
    };
    let out = out_path.map(alloc::string::String::from).unwrap_or(default_out);
    // Each program gets its own entry address slot so images are distinguishable in `inspect`.
    let image = legacy_abi::build_legacy_image(
        legacy_abi::BinaryKind::ExecutableEx,
        0x0041_0000,
        legacy_abi::BinaryCapabilities::CONSOLE_IO,
        &["liblegacy_sys.kl"],
        &[],
        &payload,
    );
    let size = image.len();
    VFS.lock().write(&out, image);
    crate::kprintln!("[lc] {} -> {} ({} bytes of machine code, {} bytes on disk). Run it with: run {}", src_path, out, payload.len(), size, out);
}

/// `audioinfo` lists codecs and ports; `audioinfo tone [hz]` plays through the selected output;
/// `audioinfo out|in <n>` selects a port by its index in the list.
fn audioinfo_cmd(arg1: Option<&str>, arg2: Option<&str>) {
    crate::audio::init();
    if !crate::audio::available() {
        crate::kprintln!("[audio] no usable HD Audio controller/codec found.");
        return;
    }
    match arg1 {
        Some("tone") => {
            let hz = arg2.and_then(|a| a.parse::<u32>().ok()).unwrap_or(440).clamp(60, 4000);
            if crate::audio::start_tone(hz) {
                crate::kprintln!("[audio] {} Hz playing through the selected output (run `audioinfo stop`).", hz);
            } else {
                crate::kprintln!("[audio] could not start the output stream.");
            }
            return;
        }
        Some("stop") => {
            crate::audio::stop_tone();
            crate::audio::stop_capture();
            crate::kprintln!("[audio] stopped.");
            return;
        }
        Some("mic") => {
            if crate::audio::start_capture() {
                crate::kprintln!("[audio] capture running; `audioinfo level` shows the live input level.");
            } else {
                crate::kprintln!("[audio] could not start capture (no input path).");
            }
            return;
        }
        Some("pos") => {
            let a = crate::audio::stream_positions();
            for _ in 0..4_000_000 {
                core::hint::spin_loop();
            }
            let b = crate::audio::stream_positions();
            crate::kprintln!("[audio] out LPIB {:?} -> {:?}   in LPIB {:?} -> {:?}", a.0, b.0, a.1, b.1);
            return;
        }
        Some("level") => {
            match crate::audio::input_level() {
                Some((peak, rms)) => crate::kprintln!("[audio] input level peak {}% rms {}%", peak, rms),
                None => crate::kprintln!("[audio] capture is not running (`audioinfo mic`)."),
            }
            return;
        }
        Some(which @ ("out" | "in")) => {
            let list = crate::audio::ports();
            let want_out = which == "out";
            let idx = arg2.and_then(|a| a.parse::<usize>().ok());
            let pick = list.iter().filter(|p| p.is_output == want_out).nth(idx.unwrap_or(usize::MAX));
            match pick {
                Some(p) if crate::audio::select_port(p.codec, p.nid, want_out) => crate::kprintln!("[audio] selected {}.", p.label),
                Some(p) => crate::kprintln!("[audio] {} has no usable path.", p.label),
                None => crate::kprintln!("[audio] no such port index."),
            }
            return;
        }
        _ => {}
    }
    crate::kprintln!("[audio] {}", crate::audio::label());
    for line in crate::audio::codec_summary() {
        crate::kprintln!("  {}", line);
    }
    for (i, p) in crate::audio::ports().iter().filter(|p| p.is_output).enumerate() {
        let st = match p.plugged { Some(true) => "plugged", Some(false) => "empty", None => "n/a" };
        crate::kprintln!("  out[{}] {:<26} {:<7} {}{}", i, p.label, st, p.color, if p.selected { "  <- selected" } else { "" });
    }
    for (i, p) in crate::audio::ports().iter().filter(|p| !p.is_output).enumerate() {
        let st = match p.plugged { Some(true) => "plugged", Some(false) => "empty", None => "n/a" };
        crate::kprintln!("  in [{}] {:<26} {:<7} {}{}", i, p.label, st, p.color, if p.selected { "  <- selected" } else { "" });
    }
}

fn beep_cmd(arg1: Option<&str>, arg2: Option<&str>) {
    let (freq, ms) = match (arg1, arg2) {
        (Some(a1), Some(a2)) => {
            if has_time_unit(a1) && !has_time_unit(a2) {
                (parse_hz(a2).unwrap_or(880), parse_duration_ms(a1).unwrap_or(1000))
            } else {
                (parse_hz(a1).unwrap_or(880), parse_duration_ms(a2).unwrap_or(1000))
            }
        }
        (Some(a1), None) => {
            if a1.ends_with("hz") || a1.ends_with("Hz") {
                (parse_hz(a1).unwrap_or(880), 1000)
            } else {
                (880, parse_duration_ms(a1).unwrap_or(1000))
            }
        }
        (None, _) => (880, 1000),
    };
    crate::kprintln!(
        "[audio] Playing {} Hz tone for {} ms (PIT Ch2 speaker — Esc or Ctrl+C stops early)...",
        freq, ms
    );
    play_pcspkr_beep(freq, ms);
    crate::kprintln!("[audio] Audio test done.");
}

fn startde_cmd(
    arg1: Option<&str>,
    rsdp_addr: usize,
    tsc_mhz: u32,
    hw_profile: HardwareProfile,
    session: &mut SessionContext,
) {
    match arg1 {
        Some("--enable") | Some("enable") | Some("on") => {
            if !require_root(session, "enable auto-start DE in /etc/rc.conf") {
                return;
            }
            let mut vfs = VFS.lock();
            let rc = vfs.read("/etc/rc.conf").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
            let updated = set_kv_value(&rc, "auto_start_de", "YES", true);
            vfs.write("/etc/rc.conf", updated.into_bytes());
            crate::kprintln!("[OK] Enabled auto_start_de=\"YES\" in /etc/rc.conf (next boot opens DE automatically).");
        }
        Some("--disable") | Some("disable") | Some("off") => {
            if !require_root(session, "disable auto-start DE in /etc/rc.conf") {
                return;
            }
            let mut vfs = VFS.lock();
            let rc = vfs.read("/etc/rc.conf").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
            let updated = set_kv_value(&rc, "auto_start_de", "NO", true);
            vfs.write("/etc/rc.conf", updated.into_bytes());
            crate::kprintln!("[OK] Disabled auto_start_de=\"NO\" in /etc/rc.conf (next boot starts CLI).");
        }
        Some("--status") | Some("status") => {
            let on = crate::read_auto_start_de();
            crate::kprintln!("auto_start_de=\"{}\" (/etc/rc.conf)", if on { "YES" } else { "NO" });
        }
        _ => {
            crate::waylegacy::run(rsdp_addr, tsc_mhz, hw_profile, session);
        }
    }
}
