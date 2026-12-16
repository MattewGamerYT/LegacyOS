use legacy_abi::{
    build_legacy_image, build_rpkg, BinaryCapabilities, BinaryKind, RpkgFileInput, RpkgFlags,
};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let release = args.iter().any(|a| a == "--release");
    let subcmd = args.first().map(|s| s.as_str()).unwrap_or("help");

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf();

    let res = match subcmd {
        "build" => cmd_build(&root, release).map(|_| ()),
        "iso" => cmd_iso(&root, release),
        "vbox" => cmd_vbox(&root),
        "test" => cmd_test(&root),
        _ => {
            println!("LegacyOS Kernel & Driver Package Builder (x86_64 Native)");
            println!("Usage: cargo xtask <build|iso|vbox|test> [--release]");
            Ok(())
        }
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask error: {}", e);
            ExitCode::FAILURE
        }
    }
}

fn run(cmd: &mut Command) -> Result<(), String> {
    let status = cmd.status().map_err(|e| format!("failed to run {:?}: {}", cmd, e))?;
    if !status.success() {
        return Err(format!("command {:?} failed with {}", cmd, status));
    }
    Ok(())
}

fn extract_json_string_array(line: &str, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let needle = format!("\"{}\":[", key);
    let Some(start_idx) = line.find(&needle) else {
        return out;
    };
    let rest = &line[start_idx + needle.len()..];
    let Some(end_idx) = find_array_end(rest) else {
        return out;
    };
    let body = &rest[..end_idx];
    let mut chars = body.char_indices().peekable();
    while let Some((_, ch)) = chars.next() {
        if ch == '"' {
            let mut val = String::new();
            let mut escaped = false;
            for (_, c) in chars.by_ref() {
                if escaped {
                    match c {
                        '\\' => val.push('\\'),
                        '"' => val.push('"'),
                        'n' => val.push('\n'),
                        't' => val.push('\t'),
                        other => val.push(other),
                    }
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    break;
                } else {
                    val.push(c);
                }
            }
            out.push(val);
        }
    }
    out
}

fn find_array_end(s: &str) -> Option<usize> {
    let mut in_str = false;
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
        } else if ch == '"' {
            in_str = true;
        } else if ch == ']' {
            return Some(idx);
        }
    }
    None
}

fn extract_json_string_field(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\":\"", key);
    let start_idx = line.find(&needle)?;
    let rest = &line[start_idx + needle.len()..];
    let mut val = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if escaped {
            match ch {
                '\\' => val.push('\\'),
                '"' => val.push('"'),
                'n' => val.push('\n'),
                'r' => {}
                't' => val.push('\t'),
                other => val.push(other),
            }
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(val);
        } else {
            val.push(ch);
        }
    }
    None
}

struct BuildArtifacts {
    kernel_elf: Option<PathBuf>,
    rlibs: HashMap<String, PathBuf>,
}

fn cargo_build_bare_metal_json(
    root: &Path,
    pkg: &str,
    release: bool,
    extra_rustflags: &str,
    artifacts: &mut BuildArtifacts,
) -> Result<(), String> {
    let mut cmd = Command::new("cargo");
    cmd.current_dir(root)
        .env(
            "RUSTFLAGS",
            format!(
                "-C target-cpu=x86-64-v2 -C relocation-model=static -C code-model=kernel {}",
                extra_rustflags
            ),
        )
        .args([
            "build",
            "-Z",
            "build-std=core,compiler_builtins,alloc",
            "-Z",
            "build-std-features=compiler-builtins-mem",
            "-p",
            pkg,
            "--target",
            "x86_64-unknown-none",
            "--message-format=json",
        ]);
    if release {
        cmd.arg("--release");
    }
    // Optional diagnostics for test builds only, e.g. LEGACYOS_FEATURES=de-trace. Only the kernel has them.
    if pkg == "legacyos-kernel" {
        if let Ok(f) = env::var("LEGACYOS_FEATURES") {
            if !f.is_empty() {
                cmd.args(["--features", &f]);
            }
        }
    }

    let output = cmd
        .output()
        .map_err(|e| format!("failed to run cargo build for {}: {}", pkg, e))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        if line.contains("\"reason\":\"compiler-message\"") {
            if let Some(rendered) = extract_json_string_field(line, "rendered") {
                eprint!("{}", rendered);
            }
        } else if line.contains("\"reason\":\"compiler-artifact\"") {
            if let Some(exe) = extract_json_string_field(line, "executable") {
                if exe.ends_with("legacyos-kernel") {
                    artifacts.kernel_elf = Some(PathBuf::from(exe));
                }
            }
            for fname in extract_json_string_array(line, "filenames") {
                if fname.ends_with(".rlib") {
                    if let Some(stem) = Path::new(&fname).file_name().and_then(|s| s.to_str()) {
                        let clean_stem = stem
                            .trim_end_matches(".rlib")
                            .split('-')
                            .next()
                            .unwrap_or(stem);
                        artifacts
                            .rlibs
                            .insert(String::from(clean_stem), PathBuf::from(&fname));
                    }
                }
            }
        }
    }

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.trim().is_empty() {
            eprintln!("{}", stderr);
        }
        return Err(format!("cargo build -p {} failed with {}", pkg, output.status));
    }
    Ok(())
}

fn resolve_rlib_bytes(
    root: &Path,
    pkg_name: &str,
    lib_stem: &str,
    release: bool,
    artifacts: &mut BuildArtifacts,
) -> Result<Vec<u8>, String> {
    if !artifacts.rlibs.contains_key(lib_stem) {
        cargo_build_bare_metal_json(root, pkg_name, release, "", artifacts)?;
    }
    let path = artifacts.rlibs.get(lib_stem).ok_or_else(|| {
        format!(
            "Cargo did not emit .rlib '{}' when building '{}'",
            lib_stem, pkg_name
        )
    })?;
    fs::read(path).map_err(|e| format!("reading {}: {}", path.display(), e))
}

fn read_etc_or_default(root: &Path, rel: &str, fallback: &[u8]) -> Vec<u8> {
    let p = root.join(rel);
    fs::read(&p).unwrap_or_else(|_| fallback.to_vec())
}

fn cmd_build(root: &Path, release: bool) -> Result<PathBuf, String> {
    let mut artifacts = BuildArtifacts {
        kernel_elf: None,
        rlibs: HashMap::new(),
    };

    // 1. Compile bare-metal x86_64 kernel + linked dependency .kl crates in one pass
    println!("[1/3] Compiling legacyos-kernel (x86_64-unknown-none) and linked Packages/...");
    cargo_build_bare_metal_json(
        root,
        "legacyos-kernel",
        release,
        "-C link-arg=-Tkernel/linker.ld",
        &mut artifacts,
    )?;

    let kernel_elf = artifacts
        .kernel_elf
        .clone()
        .ok_or_else(|| String::from("Cargo did not emit legacyos-kernel ELF path"))?;

    let build_dir = root.join("build");
    fs::create_dir_all(&build_dir)
        .map_err(|e| format!("creating {}: {}", build_dir.display(), e))?;
    let staged_kernel = build_dir.join("legacyos-kernel");
    fs::copy(&kernel_elf, &staged_kernel)
        .map_err(|e| format!("copying {} -> {}: {}", kernel_elf.display(), staged_kernel.display(), e))?;

    // 2. Ensure standalone base crate is compiled (not directly linked by kernel)
    println!("[2/3] Packing .kl / .ex binaries and /etc configs into Packages/dist/*.rpkg...");
    let base_code = resolve_rlib_bytes(
        root,
        "legacy-pkg-base",
        "liblegacy_pkg_base",
        release,
        &mut artifacts,
    )?;

    let pkg_out = root.join("Packages/dist");
    fs::create_dir_all(&pkg_out)
        .map_err(|e| format!("creating {}: {}", pkg_out.display(), e))?;

    let core_kl = build_legacy_image(
        BinaryKind::LibraryKl,
        0x7000_1000,
        BinaryCapabilities::CONSOLE_IO,
        &[],
        &[("legacy_core_abi_version", 0x100), ("legacy_core_ping", 0x140)],
        &base_code,
    );
    let init_ex = build_legacy_image(
        BinaryKind::ExecutableEx,
        0x0040_1000,
        BinaryCapabilities::CONSOLE_IO | BinaryCapabilities::PKG_ADMIN,
        &["liblegacy_core.kl", "libbsd_compat.kl", "liblegacy_cfg.kl"],
        &[],
        &[0x8B, 0x07, 0xC3], // mov eax, [rdi]; ret (returns SYS_ABI_VERSION)
    );
    let ticks_ex = build_legacy_image(
        BinaryKind::ExecutableEx,
        0x0040_2000,
        BinaryCapabilities::CONSOLE_IO,
        &["liblegacy_sys.kl"],
        &[],
        &[0x48, 0x8B, 0x47, 0x08, 0xC3], // mov rax, [rdi + 8]; ret
    );
    let memfree_ex = build_legacy_image(
        BinaryKind::ExecutableEx,
        0x0040_3000,
        BinaryCapabilities::CONSOLE_IO,
        &["liblegacy_sys.kl"],
        &[],
        &[0x48, 0x8B, 0x47, 0x18, 0xC3], // mov rax, [rdi + 24]; ret
    );
    let bench_ex = build_legacy_image(
        BinaryKind::ExecutableEx,
        0x0040_4000,
        BinaryCapabilities::CONSOLE_IO,
        &["liblegacy_sys.kl"],
        &[],
        &[
            0xB9, 0x40, 0x42, 0x0F, 0x00, // mov ecx, 1_000_000
            0x31, 0xC0, // xor eax, eax
            0x48, 0x01, 0xC8, // add rax, rcx
            0xFF, 0xC9, // dec ecx
            0x75, 0xF9, // jnz loop
            0xC3, // ret (500_000_500_000)
        ],
    );
    let mut hello_code = vec![
        0x48, 0x83, 0xEC, 0x08, // sub rsp, 8
        0x48, 0x8B, 0x47, 0x30, // mov rax, [rdi + 0x30] (print_fn)
        0x48, 0x8D, 0x3D, 0x0E, 0x00, 0x00, 0x00, // lea rdi, [rip + 14]
        0xBE, 23, 0x00, 0x00, 0x00, // mov esi, 23
        0xFF, 0xD0, // call rax
        0x48, 0x83, 0xC4, 0x08, // add rsp, 8
        0x31, 0xC0, // xor eax, eax
        0xC3, // ret
    ];
    hello_code.extend_from_slice(b"Hello from native .ex!\n");
    let hello_ex = build_legacy_image(
        BinaryKind::ExecutableEx,
        0x0040_5000,
        BinaryCapabilities::CONSOLE_IO,
        &["liblegacy_core.kl", "liblegacy_sys.kl"],
        &[],
        &hello_code,
    );
    let sysinfo_ex = build_legacy_image(
        BinaryKind::ExecutableEx,
        0x0040_6000,
        BinaryCapabilities::CONSOLE_IO | BinaryCapabilities::PKG_ADMIN,
        &["liblegacy_sys.kl", "libbsd_compat.kl"],
        &[],
        &[0x48, 0x8B, 0x47, 0x10, 0xC3], // mov rax, [rdi + 16]; ret (usable_bytes / page info)
    );
    let uptime_ex = build_legacy_image(
        BinaryKind::ExecutableEx,
        0x0040_7000,
        BinaryCapabilities::CONSOLE_IO,
        &["liblegacy_sys.kl", "drv_rtc.kl"],
        &[],
        &[
            0x48, 0x8B, 0x47, 0x08, // mov rax, [rdi + 8] (pit ticks)
            0x31, 0xD2,             // xor edx, edx
            0xB9, 0x64, 0x00, 0x00, 0x00, // mov ecx, 100
            0x48, 0xF7, 0xF1,       // div rcx (seconds uptime)
            0xC3,                   // ret
        ],
    );
    let calc_ex = build_legacy_image(
        BinaryKind::ExecutableEx,
        0x0040_8000,
        BinaryCapabilities::CONSOLE_IO,
        &["liblegacy_core.kl"],
        &[],
        &[
            0xB8, 0x2A, 0x00, 0x00, 0x00, // mov eax, 42
            0xC3,                         // ret
        ],
    );

    let release_txt = b"NAME=LegacyOS\nSTAGE=1-KERNEL\nARCH=x86_64\nLICENSE=MIT\nEXT=.ex,.kl,.rpkg\n";
    let repo_xml = read_etc_or_default(
        root,
        "etc/download-repo.xml",
        b"<legacyos-repo version=\"1\"/>\n",
    );
    let rc_conf = read_etc_or_default(root, "etc/rc.conf", b"hostname=\"legacyos-amd64\"\n");
    let sysctl_conf = read_etc_or_default(root, "etc/sysctl.conf", b"kern.ostype=LegacyOS\n");
    let fstab_txt = read_etc_or_default(root, "etc/fstab", b"ram0 / legacyfs rw,noatime 0 0\n");
    let loader_conf = read_etc_or_default(root, "etc/loader.conf", b"legacy_core_load=\"YES\"\n");

    let base_rpkg = build_rpkg(
        RpkgFlags::CORE_SYSTEM,
        "name=core-kernel-base\nversion=0.2.0\narch=x86_64\nlicense=MIT\n",
        &[
            RpkgFileInput {
                target_path: "/lib/liblegacy_core.kl",
                kind: 2,
                data: &core_kl,
            },
            RpkgFileInput {
                target_path: "/bin/init.ex",
                kind: 1,
                data: &init_ex,
            },
            RpkgFileInput {
                target_path: "/bin/hello.ex",
                kind: 1,
                data: &hello_ex,
            },
            RpkgFileInput {
                target_path: "/bin/ticks.ex",
                kind: 1,
                data: &ticks_ex,
            },
            RpkgFileInput {
                target_path: "/bin/memfree.ex",
                kind: 1,
                data: &memfree_ex,
            },
            RpkgFileInput {
                target_path: "/bin/bench.ex",
                kind: 1,
                data: &bench_ex,
            },
            RpkgFileInput {
                target_path: "/bin/sysinfo.ex",
                kind: 1,
                data: &sysinfo_ex,
            },
            RpkgFileInput {
                target_path: "/bin/uptime.ex",
                kind: 1,
                data: &uptime_ex,
            },
            RpkgFileInput {
                target_path: "/bin/calc.ex",
                kind: 1,
                data: &calc_ex,
            },
            RpkgFileInput {
                target_path: "/etc/legacyos/release",
                kind: 3,
                data: release_txt,
            },
            RpkgFileInput {
                target_path: "/etc/download-repo.xml",
                kind: 3,
                data: &repo_xml,
            },
            RpkgFileInput {
                target_path: "/etc/rc.conf",
                kind: 3,
                data: &rc_conf,
            },
            RpkgFileInput {
                target_path: "/etc/sysctl.conf",
                kind: 3,
                data: &sysctl_conf,
            },
            RpkgFileInput {
                target_path: "/etc/fstab",
                kind: 3,
                data: &fstab_txt,
            },
            RpkgFileInput {
                target_path: "/etc/loader.conf",
                kind: 3,
                data: &loader_conf,
            },
        ],
    );
    let base_out = pkg_out.join("core-kernel-base.rpkg");
    fs::write(&base_out, &base_rpkg)
        .map_err(|e| format!("writing {}: {}", base_out.display(), e))?;

    struct KlPkgSpec<'a> {
        pkg_name: &'a str,
        cargo_pkg: &'a str,
        rlib_stem: &'a str,
        kl_path: &'a str,
        man_path: &'a str,
        flags: RpkgFlags,
        caps: BinaryCapabilities,
        exports: &'a [(&'a str, u64)],
        man_body: &'a str,
    }

    let specs = [
        KlPkgSpec {
            pkg_name: "lib-legacy-bsd",
            cargo_pkg: "legacy-lib-bsd",
            rlib_stem: "liblegacy_lib_bsd",
            kl_path: "/lib/libbsd_compat.kl",
            man_path: "/etc/lib/bsd_compat.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::CONSOLE_IO,
            exports: &[("bsd_compat_version", 0x100), ("bsd_errno_cstr", 0x160)],
            man_body: "lib=bsd_compat\nprovides=errno,strlcpy,sysctl,ring\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-cfg",
            cargo_pkg: "legacy-lib-cfg",
            rlib_stem: "liblegacy_lib_cfg",
            kl_path: "/lib/liblegacy_cfg.kl",
            man_path: "/etc/lib/legacy_cfg.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::PKG_ADMIN,
            exports: &[("cfg_abi_version", 0x100)],
            man_body: "lib=legacy_cfg\nprovides=download_repo_xml,rc_conf,sysctl_conf\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-sys",
            cargo_pkg: "legacy-lib-sys",
            rlib_stem: "liblegacy_lib_sys",
            kl_path: "/lib/liblegacy_sys.kl",
            man_path: "/etc/lib/legacy_sys.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::CONSOLE_IO | BinaryCapabilities::PKG_ADMIN,
            exports: &[("sys_abi_version", 0x100)],
            man_body: "lib=legacy_sys\nprovides=ex_runtime_api,task_scheduler\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-gfx",
            cargo_pkg: "legacy-lib-gfx",
            rlib_stem: "liblegacy_lib_gfx",
            kl_path: "/lib/liblegacy_gfx.kl",
            man_path: "/etc/lib/legacy_gfx.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::FRAMEBUFFER,
            exports: &[("gfx_abi_version", 0x100), ("gfx_blend_pixel", 0x180)],
            man_body: "lib=legacy_gfx\nprovides=u64_span_blit,alpha_blend,argb8888\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-ui",
            cargo_pkg: "legacy-lib-ui",
            rlib_stem: "liblegacy_lib_ui",
            kl_path: "/lib/liblegacy_ui.kl",
            man_path: "/etc/lib/legacy_ui.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::FRAMEBUFFER,
            exports: &[("ui_abi_version", 0x100)],
            man_body: "lib=legacy_ui\nprovides=compositor_panels,live_themes\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-tui",
            cargo_pkg: "legacy-lib-tui",
            rlib_stem: "liblegacy_lib_tui",
            kl_path: "/lib/liblegacy_tui.kl",
            man_path: "/etc/lib/legacy_tui.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::CONSOLE_IO,
            exports: &[("tui_abi_version", 0x100)],
            man_body: "lib=legacy_tui\nprovides=nano_text_buffer\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-vulkan",
            cargo_pkg: "legacy-lib-vulkan",
            rlib_stem: "liblegacy_lib_vulkan",
            kl_path: "/lib/libvulkan_icd.kl",
            man_path: "/etc/lib/vulkan_icd.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::FRAMEBUFFER,
            exports: &[("vk_icd_negotiate_version", 0x100), ("vk_validate_spirv_ptr", 0x1C0)],
            man_body: "lib=vulkan_icd\napi=1.3\nspirv=0x07230203\nfallback=uefi_gop_sw\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-net",
            cargo_pkg: "legacy-lib-net",
            rlib_stem: "liblegacy_lib_net",
            kl_path: "/lib/liblegacy_net.kl",
            man_path: "/etc/lib/legacy_net.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::NET_IO,
            exports: &[("net_abi_version", 0x100), ("net_ipv4_checksum", 0x180)],
            man_body: "lib=legacy_net\nprovides=eth2,arp,ipv4,icmp,udp,rfc1071\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-fs",
            cargo_pkg: "legacy-lib-fs",
            rlib_stem: "liblegacy_lib_fs",
            kl_path: "/lib/liblegacy_fs.kl",
            man_path: "/etc/lib/legacy_fs.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::STORAGE_IO,
            exports: &[("fs_abi_version", 0x100), ("fs_gpt_validate_ptr", 0x180)],
            man_body: "lib=legacy_fs\nprovides=gpt,fat32_bpb\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-legacyfs",
            cargo_pkg: "legacy-lib-legacyfs",
            rlib_stem: "liblegacy_lib_legacyfs",
            kl_path: "/lib/liblegacy_legacyfs.kl",
            man_path: "/etc/lib/legacy_legacyfs.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::STORAGE_IO,
            exports: &[("legacyfs_abi_version", 0x100)],
            man_body: "lib=legacy_legacyfs\nprovides=lgfs,superblock,inode_bitmap,crc32_fsck\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-elf",
            cargo_pkg: "legacy-lib-elf",
            rlib_stem: "liblegacy_lib_elf",
            kl_path: "/lib/liblegacy_elf.kl",
            man_path: "/etc/lib/legacy_elf.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::PKG_ADMIN,
            exports: &[("elf_abi_version", 0x100), ("elf_validate_x86_64_ptr", 0x180)],
            man_body: "lib=legacy_elf\nprovides=elf64_x86_64,pt_load\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-auth",
            cargo_pkg: "legacy-lib-auth",
            rlib_stem: "liblegacy_lib_auth",
            kl_path: "/lib/liblegacy_auth.kl",
            man_path: "/etc/lib/legacy_auth.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::PKG_ADMIN,
            exports: &[("auth_abi_version", 0x100)],
            man_body: "lib=legacy_auth\nprovides=passwd,shadow,admin_rbac,root_escalation\n",
        },
        KlPkgSpec {
            pkg_name: "driver-e1000-nic",
            cargo_pkg: "legacy-drv-e1000",
            rlib_stem: "liblegacy_drv_e1000",
            kl_path: "/lib/drv_e1000.kl",
            man_path: "/etc/drivers/e1000.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::NET_IO,
            exports: &[("drv_e1000_match", 0x100)],
            man_body: "driver=e1000\npci=8086:100E,8086:100F\nclass=network\n",
        },
        KlPkgSpec {
            pkg_name: "driver-ahci-sata",
            cargo_pkg: "legacy-drv-ahci",
            rlib_stem: "liblegacy_drv_ahci",
            kl_path: "/lib/drv_ahci.kl",
            man_path: "/etc/drivers/ahci.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::STORAGE_IO,
            exports: &[("drv_ahci_match", 0x100)],
            man_body: "driver=ahci\npci_class=01:06:01\nclass=storage\n",
        },
        KlPkgSpec {
            pkg_name: "driver-ata-pio",
            cargo_pkg: "legacy-drv-ata",
            rlib_stem: "liblegacy_drv_ata",
            kl_path: "/lib/drv_ata.kl",
            man_path: "/etc/drivers/ata.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::STORAGE_IO,
            exports: &[("drv_ata_match", 0x100)],
            man_body: "driver=ata\npci_class=01:01\nprovides=identify_decode,pio\n",
        },
        KlPkgSpec {
            pkg_name: "driver-nvme-pcie",
            cargo_pkg: "legacy-drv-nvme",
            rlib_stem: "liblegacy_drv_nvme",
            kl_path: "/lib/drv_nvme.kl",
            man_path: "/etc/drivers/nvme.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::STORAGE_IO,
            exports: &[("drv_nvme_match", 0x100)],
            man_body: "driver=nvme\npci_class=01:08:02\nclass=storage\n",
        },
        KlPkgSpec {
            pkg_name: "driver-hda-audio",
            cargo_pkg: "legacy-drv-hda",
            rlib_stem: "liblegacy_drv_hda",
            kl_path: "/lib/drv_hda.kl",
            man_path: "/etc/drivers/hda.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE,
            exports: &[("drv_hda_match", 0x100)],
            man_body: "driver=hda\npci_class=04:03\nclass=audio\n",
        },
        KlPkgSpec {
            pkg_name: "driver-hdmi-display",
            cargo_pkg: "legacy-drv-hdmi",
            rlib_stem: "liblegacy_drv_hdmi",
            kl_path: "/lib/drv_hdmi.kl",
            man_path: "/etc/drivers/hdmi.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::FRAMEBUFFER,
            exports: &[("drv_hdmi_audio_match", 0x100), ("drv_hdmi_edid_valid_ptr", 0x180)],
            man_body: "driver=hdmi\npci=1002:AB38,1002:1637\nprovides=edid_1_4,cta861,dcn_hdmi\n",
        },
        KlPkgSpec {
            pkg_name: "driver-xhci-usb",
            cargo_pkg: "legacy-drv-xhci",
            rlib_stem: "liblegacy_drv_xhci",
            kl_path: "/lib/drv_xhci.kl",
            man_path: "/etc/drivers/xhci.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE,
            exports: &[("drv_xhci_match", 0x100)],
            man_body: "driver=xhci\npci_class=0C:03:30\nclass=usb3_usb31\n",
        },
        KlPkgSpec {
            pkg_name: "driver-usb-legacy",
            cargo_pkg: "legacy-drv-usb-legacy",
            rlib_stem: "liblegacy_drv_usb_legacy",
            kl_path: "/lib/drv_usb_legacy.kl",
            man_path: "/etc/drivers/usb_legacy.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE,
            exports: &[("drv_usb_legacy_match", 0x100)],
            man_body: "driver=usb_legacy\npci_class=0C:03:00,0C:03:10,0C:03:20\nclass=usb1_usb2\n",
        },
        KlPkgSpec {
            pkg_name: "driver-ps2-hid",
            cargo_pkg: "legacy-drv-ps2",
            rlib_stem: "liblegacy_drv_ps2",
            kl_path: "/lib/drv_ps2.kl",
            man_path: "/etc/drivers/ps2.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE,
            exports: &[("drv_ps2_abi_version", 0x100)],
            man_body: "driver=ps2\nirq=1,12\nclass=hid\n",
        },
        KlPkgSpec {
            pkg_name: "driver-pcspkr-beep",
            cargo_pkg: "legacy-drv-pcspkr",
            rlib_stem: "liblegacy_drv_pcspkr",
            kl_path: "/lib/drv_pcspkr.kl",
            man_path: "/etc/drivers/pcspkr.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE,
            exports: &[("drv_pcspkr_divisor", 0x100)],
            man_body: "driver=pcspkr\nio=0x42,0x43,0x61\nclass=audio_timer\n",
        },
        KlPkgSpec {
            pkg_name: "driver-vbox-guest",
            cargo_pkg: "legacy-drv-vbox",
            rlib_stem: "liblegacy_drv_vbox",
            kl_path: "/lib/drv_vbox.kl",
            man_path: "/etc/drivers/vbox.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::FRAMEBUFFER,
            exports: &[("drv_vbox_match", 0x100)],
            man_body: "driver=vbox\npci=80EE:CAFE,80EE:BEEF,15AD:0405\nclass=virtualization\n",
        },
        KlPkgSpec {
            pkg_name: "driver-amdgpu-probe",
            cargo_pkg: "legacy-drv-amdgpu",
            rlib_stem: "liblegacy_drv_amdgpu",
            kl_path: "/lib/drv_amdgpu.kl",
            man_path: "/etc/drivers/amdgpu.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::FRAMEBUFFER,
            exports: &[("drv_amdgpu_match", 0x100)],
            man_body: "driver=amdgpu\npci=1002:7340,1002:731F,1002:73BF,1002:744C,1002:1636,1002:1638\nclass=display_primary_opt\n",
        },
        KlPkgSpec {
            pkg_name: "driver-nvidia-gpu",
            cargo_pkg: "legacy-drv-nvidia",
            rlib_stem: "liblegacy_drv_nvidia",
            kl_path: "/lib/drv_nvidia.kl",
            man_path: "/etc/drivers/nvidia.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::FRAMEBUFFER,
            exports: &[("drv_nvidia_match", 0x100)],
            man_body: "driver=nvidia\npci=10DE:*\nclass=display_gop_fallback\n",
        },
        KlPkgSpec {
            pkg_name: "driver-generic-pc",
            cargo_pkg: "legacy-drv-generic",
            rlib_stem: "liblegacy_drv_generic",
            kl_path: "/lib/drv_generic.kl",
            man_path: "/etc/drivers/generic.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::FRAMEBUFFER,
            exports: &[("drv_generic_match", 0x100)],
            man_body: "driver=generic\npci_class=01,02,03,04,06,0C\nclass=universal_fallback\n",
        },
        KlPkgSpec {
            pkg_name: "driver-virtio-pci",
            cargo_pkg: "legacy-drv-virtio",
            rlib_stem: "liblegacy_drv_virtio",
            kl_path: "/lib/drv_virtio.kl",
            man_path: "/etc/drivers/virtio.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::NET_IO | BinaryCapabilities::STORAGE_IO,
            exports: &[("drv_virtio_match", 0x100)],
            man_body: "driver=virtio\npci=1AF4:1000..107F\nclass=paravirt\n",
        },
        KlPkgSpec {
            pkg_name: "driver-acpi-ec",
            cargo_pkg: "legacy-drv-acpi-ec",
            rlib_stem: "liblegacy_drv_acpi_ec",
            kl_path: "/lib/drv_acpi_ec.kl",
            man_path: "/etc/drivers/acpi_ec.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE,
            exports: &[("drv_smbus_match", 0x100)],
            man_body: "driver=acpi_ec\npci=8086:7113,1022:790B\nclass=smbus_thermal\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-wm",
            cargo_pkg: "legacy-lib-wm",
            rlib_stem: "liblegacy_lib_wm",
            kl_path: "/lib/liblegacy_wm.kl",
            man_path: "/etc/lib/legacy_wm.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::FRAMEBUFFER,
            exports: &[("wm_abi_version", 0x100)],
            man_body: "lib=legacy_wm\nprovides=dirty_rect,dock_layout,z_order_stack\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-audio",
            cargo_pkg: "legacy-lib-audio",
            rlib_stem: "liblegacy_lib_audio",
            kl_path: "/lib/liblegacy_audio.kl",
            man_path: "/etc/lib/legacy_audio.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::CONSOLE_IO,
            exports: &[("audio_abi_version", 0x100)],
            man_body: "lib=legacy_audio\nprovides=tone_synth,duration_parser,boot_chime\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-archive",
            cargo_pkg: "legacy-lib-archive",
            rlib_stem: "liblegacy_lib_archive",
            kl_path: "/lib/liblegacy_archive.kl",
            man_path: "/etc/lib/legacy_archive.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::STORAGE_IO,
            exports: &[("archive_abi_version", 0x100)],
            man_body: "lib=legacy_archive\nprovides=crc32_ieee,ustar_tar,gzip_codec\n",
        },
        KlPkgSpec {
            pkg_name: "driver-cmos-rtc",
            cargo_pkg: "legacy-drv-rtc",
            rlib_stem: "liblegacy_drv_rtc",
            kl_path: "/lib/drv_rtc.kl",
            man_path: "/etc/drivers/rtc.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE,
            exports: &[("drv_rtc_abi_version", 0x100)],
            man_body: "driver=cmos_rtc\nio=0x70,0x71\nprovides=mc146818_bcd_clock\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-wayland",
            cargo_pkg: "legacy-lib-wayland",
            rlib_stem: "liblegacy_lib_wayland",
            kl_path: "/lib/libwaylegacy.kl",
            man_path: "/etc/lib/waylegacy.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::FRAMEBUFFER,
            exports: &[("wayland_protocol_version", 0x100)],
            man_body: "lib=waylegacy\nprovides=wire_protocol,shm_pools,damage_tracking,seat_events\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-crc",
            cargo_pkg: "legacy-lib-crc",
            rlib_stem: "liblegacy_lib_crc",
            kl_path: "/lib/liblegacy_crc.kl",
            man_path: "/etc/lib/legacy_crc.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::CONSOLE_IO,
            exports: &[("crc_abi_version", 0x100), ("crc_crc32_ptr", 0x140)],
            man_body: "lib=legacy_crc\nprovides=crc32,crc16_ccitt,adler32,fnv1a,internet_checksum\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-text",
            cargo_pkg: "legacy-lib-text",
            rlib_stem: "liblegacy_lib_text",
            kl_path: "/lib/liblegacy_text.kl",
            man_path: "/etc/lib/legacy_text.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::CONSOLE_IO,
            exports: &[("text_abi_version", 0x100)],
            man_body: "lib=legacy_text\nprovides=utf8,display_width,word_wrap,gap_buffer\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-math",
            cargo_pkg: "legacy-lib-math",
            rlib_stem: "liblegacy_lib_math",
            kl_path: "/lib/liblegacy_math.kl",
            man_path: "/etc/lib/legacy_math.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::CONSOLE_IO,
            exports: &[("math_abi_version", 0x100), ("math_isqrt", 0x140)],
            man_body: "lib=legacy_math\nprovides=isqrt,fixed_point_q16,sin_cos,miller_rabin,gcd\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-ipv4",
            cargo_pkg: "legacy-lib-ipv4",
            rlib_stem: "liblegacy_lib_ipv4",
            kl_path: "/lib/liblegacy_ipv4.kl",
            man_path: "/etc/lib/legacy_ipv4.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::NET_IO,
            exports: &[("ipv4_abi_version", 0x100)],
            man_body: "lib=legacy_ipv4\nprovides=ethernet,arp,ipv4,icmp_echo,udp,dhcp_client,dns_a\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-color",
            cargo_pkg: "legacy-lib-color",
            rlib_stem: "liblegacy_lib_color",
            kl_path: "/lib/liblegacy_color.kl",
            man_path: "/etc/lib/legacy_color.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::FRAMEBUFFER,
            exports: &[("color_abi_version", 0x100)],
            man_body: "lib=legacy_color\nprovides=argb,srgb_linear,hsv,wcag_contrast,alpha_over\n",
        },
        KlPkgSpec {
            pkg_name: "driver-rtl8169-nic",
            cargo_pkg: "legacy-drv-rtl8169",
            rlib_stem: "liblegacy_drv_rtl8169",
            kl_path: "/lib/drv_rtl8169.kl",
            man_path: "/etc/drivers/rtl8169.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::NET_IO,
            exports: &[("drv_rtl8169_match", 0x100)],
            man_body: "driver=rtl8169\npci=10EC:8168,10EC:8169,10EC:8125,10EC:8136,10EC:8139\nclass=ethernet\n",
        },
        KlPkgSpec {
            pkg_name: "driver-e1000e-nic",
            cargo_pkg: "legacy-drv-e1000e",
            rlib_stem: "liblegacy_drv_e1000e",
            kl_path: "/lib/drv_e1000e.kl",
            man_path: "/etc/drivers/e1000e.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::NET_IO,
            exports: &[("drv_e1000e_match", 0x100)],
            man_body: "driver=e1000e\npci=8086:10D3,8086:1533,8086:15B8,8086:15D8,8086:0D4F\nclass=ethernet\n",
        },
        KlPkgSpec {
            pkg_name: "driver-pcnet-nic",
            cargo_pkg: "legacy-drv-pcnet",
            rlib_stem: "liblegacy_drv_pcnet",
            kl_path: "/lib/drv_pcnet.kl",
            man_path: "/etc/drivers/pcnet.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::NET_IO,
            exports: &[("drv_pcnet_match", 0x100)],
            man_body: "driver=pcnet\npci=1022:2000,1022:2001\nclass=ethernet\n",
        },
        KlPkgSpec {
            pkg_name: "driver-wifi-identify",
            cargo_pkg: "legacy-drv-wifi",
            rlib_stem: "liblegacy_drv_wifi",
            kl_path: "/lib/drv_wifi.kl",
            man_path: "/etc/drivers/wifi.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::NET_IO,
            exports: &[("drv_wifi_match", 0x100)],
            man_body: "driver=wifi\npci_class=02:80\nstatus=identify_only_firmware_required\n",
        },
        KlPkgSpec {
            pkg_name: "driver-bluetooth-hci",
            cargo_pkg: "legacy-drv-bluetooth",
            rlib_stem: "liblegacy_drv_bluetooth",
            kl_path: "/lib/drv_bluetooth.kl",
            man_path: "/etc/drivers/bluetooth.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE | BinaryCapabilities::NET_IO,
            exports: &[("drv_bluetooth_match", 0x100), ("bt_abi_version", 0x140)],
            man_body: "driver=bluetooth\nusb_class=E0:01:01\nprovides=hci_commands,hci_events,inquiry,le_scan\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-display",
            cargo_pkg: "legacy-lib-display",
            rlib_stem: "liblegacy_lib_display",
            kl_path: "/lib/liblegacy_display.kl",
            man_path: "/etc/lib/legacy_display.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::FRAMEBUFFER,
            exports: &[("display_abi_version", 0x100)],
            man_body: "lib=legacy_display\nprovides=scaler,color_lut,gamma,profiles,frame_pacing\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-a11y",
            cargo_pkg: "legacy-lib-a11y",
            rlib_stem: "liblegacy_lib_a11y",
            kl_path: "/lib/liblegacy_a11y.kl",
            man_path: "/etc/lib/legacy_a11y.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::CONSOLE_IO,
            exports: &[("a11y_abi_version", 0x100)],
            man_body: "lib=legacy_a11y\nprovides=sticky_keys,slow_keys,key_repeat,pointer_accel,button_swap\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-fm",
            cargo_pkg: "legacy-lib-fm",
            rlib_stem: "liblegacy_lib_fm",
            kl_path: "/lib/liblegacy_fm.kl",
            man_path: "/etc/lib/legacy_fm.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::CONSOLE_IO,
            exports: &[("fm_abi_version", 0x100)],
            man_body: "lib=legacy_fm\nprovides=paths,listing,natural_sort,history,clipboard,human_size\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-leg",
            cargo_pkg: "legacy-lib-leg",
            rlib_stem: "liblegacy_lib_leg",
            kl_path: "/lib/libleg.kl",
            man_path: "/etc/lib/leg.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::CONSOLE_IO,
            exports: &[("leg_abi_version", 0x100)],
            man_body: "lib=leg\nprovides=lexer,parser,x86_64_codegen,reference_interpreter\nlanguage=Leg\n",
        },
        KlPkgSpec {
            pkg_name: "driver-amd-chipset",
            cargo_pkg: "legacy-drv-amd-chipset",
            rlib_stem: "liblegacy_drv_amd_chipset",
            kl_path: "/lib/drv_amd_chipset.kl",
            man_path: "/etc/drivers/amd_chipset.manifest",
            flags: RpkgFlags::KERNEL_DRIVER,
            caps: BinaryCapabilities::KERNEL_MODULE,
            exports: &[("drv_amd_chipset_match", 0x100)],
            man_body: "driver=amd_chipset\npci_vendor=1022\nprovides=a520_b550_x570_naming,platform_roles\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-acpi",
            cargo_pkg: "legacy-lib-acpi",
            rlib_stem: "liblegacy_lib_acpi",
            kl_path: "/lib/liblegacy_acpi.kl",
            man_path: "/etc/lib/legacy_acpi.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::KERNEL_MODULE,
            exports: &[("acpi_abi_version", 0x100)],
            man_body: "lib=legacy_acpi\nprovides=fadt_parser,s5_sleep_type,poweroff_plan\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-edid",
            cargo_pkg: "legacy-lib-edid",
            rlib_stem: "liblegacy_lib_edid",
            kl_path: "/lib/liblegacy_edid.kl",
            man_path: "/etc/lib/legacy_edid.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::FRAMEBUFFER,
            exports: &[("edid_abi_version", 0x100)],
            man_body: "lib=legacy_edid\nprovides=edid_parser,detailed_timings,refresh_rate,range_limits\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-py",
            cargo_pkg: "legacy-lib-py",
            rlib_stem: "liblegacy_lib_py",
            kl_path: "/lib/libpy.kl",
            man_path: "/etc/lib/py.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::CONSOLE_IO,
            exports: &[("py_abi_version", 0x100)],
            man_body: "lib=py\nprovides=python3_lexer,parser,tree_vm\nlanguage=Python\n",
        },
        KlPkgSpec {
            pkg_name: "lib-legacy-cc",
            cargo_pkg: "legacy-lib-cc",
            rlib_stem: "liblegacy_lib_cc",
            kl_path: "/lib/libcc.kl",
            man_path: "/etc/lib/cc.manifest",
            flags: RpkgFlags::CORE_SYSTEM,
            caps: BinaryCapabilities::CONSOLE_IO,
            exports: &[("cc_abi_version", 0x100)],
            man_body: "lib=cc\nprovides=c_compiler,cpp_compiler,rust_compiler,x86_64_assembler\n",
        },
    ];

    for spec in specs {
        let raw_rlib =
            resolve_rlib_bytes(root, spec.cargo_pkg, spec.rlib_stem, release, &mut artifacts)?;
        let kl_bytes = build_legacy_image(
            BinaryKind::LibraryKl,
            0x7100_0000,
            spec.caps,
            &["liblegacy_core.kl"],
            spec.exports,
            &raw_rlib,
        );
        let manifest = format!("name={}\nversion=0.2.0\narch=x86_64\nlicense=MIT\n", spec.pkg_name);
        let rpkg = build_rpkg(
            spec.flags,
            &manifest,
            &[
                RpkgFileInput {
                    target_path: spec.kl_path,
                    kind: 2,
                    data: &kl_bytes,
                },
                RpkgFileInput {
                    target_path: spec.man_path,
                    kind: 3,
                    data: spec.man_body.as_bytes(),
                },
            ],
        );
        let out_file = pkg_out.join(format!("{}.rpkg", spec.pkg_name));
        fs::write(&out_file, rpkg)
            .map_err(|e| format!("writing {}: {}", out_file.display(), e))?;
    }

    struct AppPkgSpec<'a> {
        id: &'a str,
        name: &'a str,
        category: &'a str,
        exec_path: &'a str,
        manifest_path: &'a str,
        entry_vaddr: u64,
        exit_code: u32,
        desc: &'a str,
    }
    let app_specs = [
        AppPkgSpec {
            id: "files",
            name: "File Manager",
            category: "System",
            exec_path: "/bin/apps/files.ex",
            manifest_path: "/etc/apps/files.app",
            entry_vaddr: 0x0041_1000,
            exit_code: 101,
            desc: "LegacyFS directory navigation, permissions, CRC32 & file operations",
        },
        AppPkgSpec {
            id: "terminal",
            name: "Terminal",
            category: "System",
            exec_path: "/bin/apps/terminal.ex",
            manifest_path: "/etc/apps/terminal.app",
            entry_vaddr: 0x0041_2000,
            exit_code: 102,
            desc: "Interactive OS command terminal bound to legacy-ksh command engine",
        },
        AppPkgSpec {
            id: "editor",
            name: "Text Editor",
            category: "Productivity",
            exec_path: "/bin/apps/editor.ex",
            manifest_path: "/etc/apps/editor.app",
            entry_vaddr: 0x0041_3000,
            exit_code: 103,
            desc: "Create, open, edit, and save UTF-8 documents directly in LegacyFS",
        },
        AppPkgSpec {
            id: "settings",
            name: "System Settings",
            category: "Configuration",
            exec_path: "/bin/apps/settings.ex",
            manifest_path: "/etc/apps/settings.app",
            entry_vaddr: 0x0041_4000,
            exit_code: 104,
            desc: "Live kernel, hardware display, audio, security, and rc.conf control",
        },
        AppPkgSpec {
            id: "taskmgr",
            name: "Task Manager",
            category: "System",
            exec_path: "/bin/apps/taskmgr.ex",
            manifest_path: "/etc/apps/taskmgr.app",
            entry_vaddr: 0x0041_5000,
            exit_code: 105,
            desc: "Live process table, physical memory/heap telemetry, and task termination",
        },
        AppPkgSpec {
            id: "appmgr",
            name: "Application Manager",
            category: "System",
            exec_path: "/bin/apps/appmgr.ex",
            manifest_path: "/etc/apps/appmgr.app",
            entry_vaddr: 0x0041_6000,
            exit_code: 106,
            desc: "Install, launch, inspect, and uninstall native .ex applications",
        },
        AppPkgSpec {
            id: "calc",
            name: "Calculator",
            category: "Utilities",
            exec_path: "/bin/apps/calc.ex",
            manifest_path: "/etc/apps/calc.app",
            entry_vaddr: 0x0041_7000,
            exit_code: 107,
            desc: "Desktop arithmetic calculator",
        },
    ];

    let mut app_images: Vec<(String, String, Vec<u8>, Vec<u8>)> = Vec::new();
    for s in &app_specs {
        let msg = format!("[ex] {} ({})\n", s.name, s.exec_path);
        let msg_bytes = msg.as_bytes();
        let msg_len = msg_bytes.len().min(200) as u32;
        let mut code = Vec::with_capacity(32 + msg_len as usize);
        code.extend_from_slice(&[0x48, 0x83, 0xEC, 0x08]);
        code.extend_from_slice(&[0x48, 0x8B, 0x47, 0x30]);
        code.extend_from_slice(&[0x48, 0x8D, 0x3D, 0x11, 0x00, 0x00, 0x00]);
        code.push(0xBE);
        code.extend_from_slice(&msg_len.to_le_bytes());
        code.extend_from_slice(&[0xFF, 0xD0]);
        code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x08]);
        code.push(0xB8);
        code.extend_from_slice(&s.exit_code.to_le_bytes());
        code.push(0xC3);
        code.extend_from_slice(&msg_bytes[..msg_len as usize]);

        let ex_img = build_legacy_image(
            BinaryKind::ExecutableEx,
            s.entry_vaddr,
            BinaryCapabilities::CONSOLE_IO | BinaryCapabilities::PKG_ADMIN,
            &["liblegacy_core.kl", "liblegacy_sys.kl"],
            &[],
            &code,
        );
        let app_txt = format!(
            "id={}\nname={}\ncategory={}\nversion=1.0.0\nexec={}\nentry={:#x}\ndesc={}\n",
            s.id, s.name, s.category, s.exec_path, s.entry_vaddr, s.desc
        )
        .into_bytes();
        app_images.push((
            String::from(s.exec_path),
            String::from(s.manifest_path),
            ex_img,
            app_txt,
        ));
    }

    let mut app_entries: Vec<RpkgFileInput> = Vec::with_capacity(app_images.len() * 2 + 1);
    for (ep, mp, ex_b, man_b) in &app_images {
        app_entries.push(RpkgFileInput {
            target_path: ep.as_str(),
            kind: 1,
            data: ex_b.as_slice(),
        });
        app_entries.push(RpkgFileInput {
            target_path: mp.as_str(),
            kind: 3,
            data: man_b.as_slice(),
        });
    }
    let boot_stamp = b"ok\n";
    app_entries.push(RpkgFileInput {
        target_path: "/etc/apps/.bootstrapped",
        kind: 3,
        data: boot_stamp,
    });
    let apps_rpkg = build_rpkg(
        RpkgFlags::CORE_SYSTEM,
        "name=apps-ecosystem\nversion=0.2.0\narch=x86_64\nlicense=MIT\n",
        &app_entries,
    );
    let apps_out = pkg_out.join("apps-ecosystem.rpkg");
    fs::write(&apps_out, &apps_rpkg)
        .map_err(|e| format!("writing {}: {}", apps_out.display(), e))?;

    let pkgs = fs::read_dir(&pkg_out)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("rpkg"))
        .count();
    println!("[3/3] Built {} + {} .rpkg packages in Packages/dist/", staged_kernel.display(), pkgs);
    Ok(staged_kernel)
}

fn ensure_limine_binaries(root: &Path) -> Result<PathBuf, String> {
    let required = [
        "limine",
        "limine-bios.sys",
        "limine-bios-cd.bin",
        "limine-uefi-cd.bin",
        "BOOTX64.EFI",
    ];
    let limine_dir = root.join("boot/limine");
    fs::create_dir_all(&limine_dir).map_err(|e| e.to_string())?;

    let cache_dir = env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache/legacyos/limine"));
    if let Some(ref cache) = cache_dir {
        for f in required {
            if !limine_dir.join(f).exists() && cache.join(f).exists() {
                fs::copy(cache.join(f), limine_dir.join(f)).map_err(|e| e.to_string())?;
            }
        }
    }

    let missing = required.iter().any(|f| !limine_dir.join(f).exists());
    if missing {
        println!("[ISO] Limine v8 binaries not in boot/limine/ — fetching and building v8.x-binary...");
        let tmp_dir = root.join("boot/limine-tmp");
        let _ = fs::remove_dir_all(&tmp_dir);
        run(Command::new("git").args([
            "clone",
            "https://github.com/limine-bootloader/limine.git",
            "--branch=v8.x-binary",
            "--depth=1",
            tmp_dir.to_str().unwrap(),
        ]))?;
        run(Command::new("make").args(["-C", tmp_dir.to_str().unwrap()]))?;

        if let Some(ref cache) = cache_dir {
            let _ = fs::create_dir_all(cache);
        }
        for f in required {
            let src = tmp_dir.join(f);
            if !src.exists() {
                return Err(format!("Built Limine archive missing '{}'", f));
            }
            fs::copy(&src, limine_dir.join(f)).map_err(|e| e.to_string())?;
            if let Some(ref cache) = cache_dir {
                let _ = fs::copy(&src, cache.join(f));
            }
        }
        let _ = fs::remove_dir_all(&tmp_dir);
        println!("[OK] Limine v8 binaries cached and installed to boot/limine/");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let limine_bin = limine_dir.join("limine");
        if let Ok(meta) = fs::metadata(&limine_bin) {
            let mut perms = meta.permissions();
            perms.set_mode(perms.mode() | 0o111);
            let _ = fs::set_permissions(&limine_bin, perms);
        }
    }

    Ok(limine_dir)
}

fn cmd_iso(root: &Path, release: bool) -> Result<(), String> {
    let kernel_elf = cmd_build(root, release)?;
    let limine_dir = ensure_limine_binaries(root)?;

    let iso_root = root.join("build/iso_root");
    let _ = fs::remove_dir_all(&iso_root);
    fs::create_dir_all(iso_root.join("boot/limine")).map_err(|e| e.to_string())?;
    fs::create_dir_all(iso_root.join("EFI/BOOT")).map_err(|e| e.to_string())?;
    fs::create_dir_all(iso_root.join("pkg")).map_err(|e| e.to_string())?;

    fs::copy(&kernel_elf, iso_root.join("boot/legacyos-kernel"))
        .map_err(|e| format!("copying {}: {}", kernel_elf.display(), e))?;
    // The module list is generated from Packages/dist so a new .rpkg can never be left out of the image.
    let mut pkg_names: Vec<String> = fs::read_dir(root.join("Packages/dist"))
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("rpkg"))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    pkg_names.sort();
    // The base package must load first; every other package depends on its /etc files.
    pkg_names.sort_by_key(|n| n != "core-kernel-base.rpkg");
    let template = fs::read_to_string(root.join("boot/limine.conf")).map_err(|e| e.to_string())?;
    let mut conf: String = template
        .lines()
        .filter(|l| !l.trim_start().starts_with("module_path:"))
        .collect::<Vec<_>>()
        .join("\n");
    conf.push('\n');
    for n in &pkg_names {
        conf.push_str(&format!("    module_path: boot():/pkg/{}\n", n));
    }
    fs::write(iso_root.join("boot/limine/limine.conf"), conf).map_err(|e| e.to_string())?;
    fs::copy(root.join("LICENSE"), iso_root.join("LICENSE")).map_err(|e| e.to_string())?;

    for entry in fs::read_dir(root.join("Packages/dist")).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.path().extension().and_then(|s| s.to_str()) == Some("rpkg") {
            fs::copy(entry.path(), iso_root.join("pkg").join(entry.file_name()))
                .map_err(|e| e.to_string())?;
        }
    }

    for f in ["limine-bios.sys", "limine-bios-cd.bin", "limine-uefi-cd.bin"] {
        fs::copy(limine_dir.join(f), iso_root.join("boot/limine").join(f))
            .map_err(|e| e.to_string())?;
    }
    fs::copy(
        limine_dir.join("BOOTX64.EFI"),
        iso_root.join("EFI/BOOT/BOOTX64.EFI"),
    )
    .map_err(|e| e.to_string())?;

    let dist_dir = root.join("dist");
    fs::create_dir_all(&dist_dir).map_err(|e| e.to_string())?;
    let iso_path = dist_dir.join("legacyos-x86_64.iso");

    run(Command::new("xorriso").args([
        "-as",
        "mkisofs",
        "-b",
        "boot/limine/limine-bios-cd.bin",
        "-no-emul-boot",
        "-boot-load-size",
        "4",
        "-boot-info-table",
        "--efi-boot",
        "boot/limine/limine-uefi-cd.bin",
        "-efi-boot-part",
        "--efi-boot-image",
        "--protective-msdos-label",
        iso_root.to_str().unwrap(),
        "-o",
        iso_path.to_str().unwrap(),
    ]))?;

    run(Command::new(limine_dir.join("limine")).args(["bios-install", iso_path.to_str().unwrap()]))?;
    println!("[OK] Bootable x86_64 LegacyOS ISO written to {}", iso_path.display());
    Ok(())
}

fn cmd_vbox(root: &Path) -> Result<(), String> {
    let iso_path = root.join("dist/legacyos-x86_64.iso");
    if !iso_path.exists() {
        cmd_iso(root, false)?;
    }
    run(Command::new("bash").current_dir(root).arg("scripts/run-vbox.sh"))
}

fn cmd_test(root: &Path) -> Result<(), String> {
    run(Command::new("cargo")
        .current_dir(root)
        .args(["test", "-p", "legacy-abi", "-p", "legacy-lib-legacyfs"]))
}
