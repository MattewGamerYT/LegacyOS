use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use legacy_abi::{build_legacy_image, parse_legacy_image, BinaryCapabilities, BinaryKind};
use legacy_lib_cfg::get_kv_value;

use crate::arch::KERNEL_TICKS;
use crate::exec::execute_ex_binary;
use crate::sys_state::SYS_STATE;
use crate::vfs::VFS;

#[derive(Debug, Clone, Copy)]
pub struct AppSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub category: &'static str,
    pub version: &'static str,
    pub exec_path: &'static str,
    pub manifest_path: &'static str,
    pub entry_vaddr: u64,
    pub exit_code: u32,
    pub desc: &'static str,
}

pub const DEFAULT_APPS: &[AppSpec] = &[
    AppSpec {
        id: "files",
        name: "File Manager",
        category: "System",
        version: "1.0.0",
        exec_path: "/bin/apps/files.ex",
        manifest_path: "/etc/apps/files.app",
        entry_vaddr: 0x0041_1000,
        exit_code: 101,
        desc: "LegacyFS directory navigation, permissions, CRC32 & file operations",
    },
    AppSpec {
        id: "terminal",
        name: "Terminal",
        category: "System",
        version: "1.0.0",
        exec_path: "/bin/apps/terminal.ex",
        manifest_path: "/etc/apps/terminal.app",
        entry_vaddr: 0x0041_2000,
        exit_code: 102,
        desc: "Interactive OS command terminal bound to legacy-ksh command engine",
    },
    AppSpec {
        id: "editor",
        name: "Text Editor",
        category: "Productivity",
        version: "1.0.0",
        exec_path: "/bin/apps/editor.ex",
        manifest_path: "/etc/apps/editor.app",
        entry_vaddr: 0x0041_3000,
        exit_code: 103,
        desc: "Create, open, edit, and save UTF-8 documents directly in LegacyFS",
    },
    AppSpec {
        id: "settings",
        name: "System Settings",
        category: "Configuration",
        version: "1.0.0",
        exec_path: "/bin/apps/settings.ex",
        manifest_path: "/etc/apps/settings.app",
        entry_vaddr: 0x0041_4000,
        exit_code: 104,
        desc: "Live kernel, hardware display, audio, security, and rc.conf control",
    },
    AppSpec {
        id: "taskmgr",
        name: "Task Manager",
        category: "System",
        version: "1.0.0",
        exec_path: "/bin/apps/taskmgr.ex",
        manifest_path: "/etc/apps/taskmgr.app",
        entry_vaddr: 0x0041_5000,
        exit_code: 105,
        desc: "Live process table, physical memory/heap telemetry, and task termination",
    },
    AppSpec {
        id: "appmgr",
        name: "Application Manager",
        category: "System",
        version: "1.0.0",
        exec_path: "/bin/apps/appmgr.ex",
        manifest_path: "/etc/apps/appmgr.app",
        entry_vaddr: 0x0041_6000,
        exit_code: 106,
        desc: "Install, launch, inspect, and uninstall native .ex applications",
    },
    AppSpec {
        id: "calc",
        name: "Calculator",
        category: "Utilities",
        version: "1.0.0",
        exec_path: "/bin/apps/calc.ex",
        manifest_path: "/etc/apps/calc.app",
        entry_vaddr: 0x0041_7000,
        exit_code: 107,
        desc: "Desktop arithmetic calculator",
    },
];

#[derive(Debug, Clone)]
pub struct InstalledApp {
    pub id: String,
    pub name: String,
    pub category: String,
    pub version: String,
    pub exec_path: String,
    pub manifest_path: String,
    pub entry_vaddr: u64,
    pub binary_bytes: usize,
    pub running_pid: Option<u32>,
}

/// Builds a real x86_64 SysV64 LXEX `.ex` machine-code image for a native application.
/// Prints `[ex] <name>\n` via `LegacyRuntimeApi::print_fn` (`[rdi + 0x30]`) and returns `exit_code`.
pub fn build_app_ex_image(spec: &AppSpec) -> Vec<u8> {
    let msg = format!("[ex] {} ({})\n", spec.name, spec.exec_path);
    let msg_bytes = msg.as_bytes();
    let msg_len = msg_bytes.len().min(200) as u32;

    // Offsets:
    // +0x00: 48 83 EC 08           sub rsp, 8
    // +0x04: 48 8B 47 30           mov rax, [rdi + 0x30]  (print_fn)
    // +0x08: 48 8D 3D 11 00 00 00  lea rdi, [rip + 0x11]  -> +0x20
    // +0x0F: BE <len_u32>          mov esi, msg_len
    // +0x14: FF D0                 call rax
    // +0x16: 48 83 C4 08           add rsp, 8
    // +0x1A: B8 <exit_u32>         mov eax, spec.exit_code
    // +0x1F: C3                    ret
    // +0x20: <msg_bytes>
    let mut code = Vec::with_capacity(32 + msg_len as usize);
    code.extend_from_slice(&[0x48, 0x83, 0xEC, 0x08]);
    code.extend_from_slice(&[0x48, 0x8B, 0x47, 0x30]);
    code.extend_from_slice(&[0x48, 0x8D, 0x3D, 0x11, 0x00, 0x00, 0x00]);
    code.push(0xBE);
    code.extend_from_slice(&msg_len.to_le_bytes());
    code.extend_from_slice(&[0xFF, 0xD0]);
    code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x08]);
    code.push(0xB8);
    code.extend_from_slice(&spec.exit_code.to_le_bytes());
    code.push(0xC3);
    code.extend_from_slice(&msg_bytes[..msg_len as usize]);

    build_legacy_image(
        BinaryKind::ExecutableEx,
        spec.entry_vaddr,
        BinaryCapabilities::CONSOLE_IO | BinaryCapabilities::PKG_ADMIN,
        &["liblegacy_core.kl", "liblegacy_sys.kl"],
        &[],
        &code,
    )
}

pub fn build_app_manifest(spec: &AppSpec) -> Vec<u8> {
    format!(
        "id={}\nname={}\ncategory={}\nversion={}\nexec={}\nentry={:#x}\ndesc={}\n",
        spec.id,
        spec.name,
        spec.category,
        spec.version,
        spec.exec_path,
        spec.entry_vaddr,
        spec.desc
    )
    .into_bytes()
}

pub fn ensure_default_apps_installed() {
    let mut vfs = VFS.lock();
    if vfs.exists("/etc/apps/.bootstrapped") {
        return;
    }
    vfs.mkdir("/bin/apps");
    vfs.mkdir("/etc/apps");
    for spec in DEFAULT_APPS {
        if !vfs.exists(spec.exec_path) {
            vfs.write(spec.exec_path, build_app_ex_image(spec));
        }
        if !vfs.exists(spec.manifest_path) {
            vfs.write(spec.manifest_path, build_app_manifest(spec));
        }
    }
    vfs.write("/etc/apps/.bootstrapped", b"ok\n".to_vec());
}

pub fn installed_apps() -> Vec<InstalledApp> {
    let entries = VFS.lock().list();
    let procs = {
        let mut st = SYS_STATE.lock();
        st.ensure_init();
        st.procs.clone()
    };

    let mut result = Vec::new();
    let vfs = VFS.lock();
    for (path, _) in entries {
        if !path.starts_with("/etc/apps/") || !path.ends_with(".app") {
            continue;
        }
        let Some(manifest_bytes) = vfs.read(&path) else {
            continue;
        };
        let Ok(txt) = core::str::from_utf8(&manifest_bytes) else {
            continue;
        };
        let id = get_kv_value(txt, "id").unwrap_or_default();
        let exec_path = get_kv_value(txt, "exec").unwrap_or_default();
        if id.is_empty() || exec_path.is_empty() {
            continue;
        }
        let Some(ex_bytes) = vfs.read(&exec_path) else {
            continue;
        };
        let Ok(img) = parse_legacy_image(&ex_bytes) else {
            continue;
        };
        if img.kind != BinaryKind::ExecutableEx {
            continue;
        }
        let running_pid = procs
            .iter()
            .find(|p| p.exec_path == exec_path && p.state == "RUN")
            .map(|p| p.pid);

        result.push(InstalledApp {
            id,
            name: get_kv_value(txt, "name").unwrap_or_else(|| String::from("App")),
            category: get_kv_value(txt, "category").unwrap_or_else(|| String::from("General")),
            version: get_kv_value(txt, "version").unwrap_or_else(|| String::from("1.0.0")),
            exec_path,
            manifest_path: path,
            entry_vaddr: img.entry_vaddr,
            binary_bytes: ex_bytes.len(),
            running_pid,
        });
    }
    result
}

pub fn is_app_installed(id: &str) -> bool {
    let manifest_path = format!("/etc/apps/{}.app", id);
    let exec_path = format!("/bin/apps/{}.ex", id);
    let vfs = VFS.lock();
    vfs.exists(&manifest_path) && vfs.exists(&exec_path)
}

pub fn install_app(id: &str) -> Result<String, &'static str> {
    let Some(spec) = DEFAULT_APPS.iter().find(|a| a.id == id) else {
        return Err("application ID not found in native catalog");
    };
    {
        let mut vfs = VFS.lock();
        vfs.write(spec.exec_path, build_app_ex_image(spec));
        vfs.write(spec.manifest_path, build_app_manifest(spec));
    }
    let _ = crate::persist::sync_vfs();
    Ok(format!("Installed {} -> {}", spec.name, spec.exec_path))
}

pub fn uninstall_app(id: &str) -> Result<String, &'static str> {
    let exec_path = format!("/bin/apps/{}.ex", id);
    let manifest_path = format!("/etc/apps/{}.app", id);
    SYS_STATE.lock().remove_by_exec_path(&exec_path);
    let (rm_manifest, rm_exec) = {
        let mut vfs = VFS.lock();
        (vfs.remove(&manifest_path), vfs.remove(&exec_path))
    };
    if rm_manifest || rm_exec {
        let _ = crate::persist::sync_vfs();
        Ok(format!("Uninstalled '{}' from LegacyFS", id))
    } else {
        Err("application is not installed")
    }
}

pub fn launch_app(id: &str, uid: u32, tsc_mhz: u32) -> Result<(u32, u64, u64), &'static str> {
    let manifest_path = format!("/etc/apps/{}.app", id);
    let (app_name, exec_path) = {
        let vfs = VFS.lock();
        let mbytes = vfs
            .read(&manifest_path)
            .ok_or("app manifest not installed (run 'app install <id>')")?;
        let txt = core::str::from_utf8(&mbytes).map_err(|_| "corrupt .app manifest")?;
        let nm = get_kv_value(txt, "name").unwrap_or_else(|| String::from(id));
        let ep = get_kv_value(txt, "exec").ok_or("missing exec path in .app manifest")?;
        (nm, ep)
    };

    let rep = execute_ex_binary(&exec_path, tsc_mhz)?;
    let ticks = KERNEL_TICKS.load(Ordering::Relaxed);
    let mem_kib = (rep.payload_len + 1023) / 1024 + 4;

    let mut st = SYS_STATE.lock();
    st.ensure_init();
    if let Some(existing) = st.procs.iter_mut().find(|p| p.exec_path == exec_path) {
        existing.state = "RUN";
        existing.cycles = rep.cycles;
        return Ok((existing.pid, rep.exit_code, rep.cycles));
    }
    let pid = st.spawn_job(
        uid,
        0,
        "RUN",
        app_name,
        exec_path,
        false,
        ticks,
        rep.cycles,
        mem_kib,
    );
    Ok((pid, rep.exit_code, rep.cycles))
}

pub fn stop_app(id: &str) -> usize {
    let exec_path = format!("/bin/apps/{}.ex", id);
    SYS_STATE.lock().remove_by_exec_path(&exec_path)
}

pub fn app_cli_cmd(args: &[String], uid: u32, tsc_mhz: u32, has_root: bool) {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
    match sub {
        "list" => {
            let list = installed_apps();
            if list.is_empty() {
                crate::kprintln!("No applications currently installed. Run 'app catalog' or 'app install <id>'.");
                return;
            }
            crate::kprintln!("ID         NAME                 VER    ENTRY       SIZE   PID    PATH");
            for a in list {
                let pid_s = a
                    .running_pid
                    .map(|p| format!("{}", p))
                    .unwrap_or_else(|| String::from("-"));
                crate::kprintln!(
                    "{:<9}  {:<19}  {:<5}  {:#010x}  {:4}B  {:<5}  {}",
                    a.id, a.name, a.version, a.entry_vaddr, a.binary_bytes, pid_s, a.exec_path
                );
            }
        }
        "catalog" => {
            crate::kprintln!("ID         INSTALLED  CATEGORY       NAME");
            for spec in DEFAULT_APPS {
                crate::kprintln!(
                    "{:<9}  {:<9}  {:<13}  {} ({})",
                    spec.id,
                    if is_app_installed(spec.id) { "yes" } else { "no" },
                    spec.category,
                    spec.name,
                    spec.desc
                );
            }
        }
        "install" => {
            if !has_root {
                crate::kprintln!("[PERM] Root required to install system applications.");
                return;
            }
            let Some(id) = args.get(1) else {
                crate::kprintln!("Usage: app install <id>");
                return;
            };
            match install_app(id) {
                Ok(msg) => crate::kprintln!("[app] {}", msg),
                Err(e) => crate::kprintln!("[app] Install failed: {}", e),
            }
        }
        "remove" | "uninstall" => {
            if !has_root {
                crate::kprintln!("[PERM] Root required to uninstall applications.");
                return;
            }
            let Some(id) = args.get(1) else {
                crate::kprintln!("Usage: app remove <id>");
                return;
            };
            match uninstall_app(id) {
                Ok(msg) => crate::kprintln!("[app] {}", msg),
                Err(e) => crate::kprintln!("[app] Remove failed: {}", e),
            }
        }
        "launch" | "run" => {
            let Some(id) = args.get(1) else {
                crate::kprintln!("Usage: app launch <id>");
                return;
            };
            match launch_app(id, uid, tsc_mhz) {
                Ok((pid, exit_code, cycles)) => crate::kprintln!(
                    "[app] Launched '{}' -> PID={} exit={} ({} cycles)",
                    id, pid, exit_code, cycles
                ),
                Err(e) => crate::kprintln!("[app] Launch '{}' failed: {}", id, e),
            }
        }
        "stop" | "kill" => {
            let Some(tgt) = args.get(1) else {
                crate::kprintln!("Usage: app stop <id|pid>");
                return;
            };
            if let Ok(pid) = tgt.parse::<u32>() {
                match SYS_STATE.lock().kill_pid(pid) {
                    Ok(p) => crate::kprintln!("[app] Stopped PID {} ({})", p.pid, p.name),
                    Err(e) => crate::kprintln!("[app] {}", e),
                }
            } else {
                let n = stop_app(tgt);
                crate::kprintln!("[app] Stopped {} process(es) for '{}'", n, tgt);
            }
        }
        "info" => {
            let Some(id) = args.get(1) else {
                crate::kprintln!("Usage: app info <id>");
                return;
            };
            let manifest_path = format!("/etc/apps/{}.app", id);
            match VFS.lock().read(&manifest_path).and_then(|b| String::from_utf8(b).ok()) {
                Some(txt) => crate::kprintln!("=== {} ===\n{}", manifest_path, txt),
                None => crate::kprintln!("[app] '{}' is not installed.", id),
            }
        }
        _ => crate::kprintln!("Usage: app [list|catalog|install <id>|launch <id>|stop <id|pid>|remove <id>|info <id>]"),
    }
}
