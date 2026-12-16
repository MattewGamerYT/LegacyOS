use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use legacy_abi::{
    build_legacy_image, build_rpkg, parse_legacy_image, parse_rpkg, BinaryCapabilities, BinaryKind,
    RpkgFileInput, RpkgFlags,
};
use legacy_lib_auth::{parse_passwd, serialize_passwd, upsert_shadow_entry, SessionContext, UserRecord, UserRole};
use legacy_lib_legacyfs::{
    InodeKind, LegacyFsStats, LegacyFsVolume, LegacyFsckReport, LegacyStat, RamBlockDevice,
};
use spin::Mutex;

use crate::arch::KERNEL_TICKS;

pub const VFS_RAM_BLOCKS: u32 = 8192;
pub const VFS_RAM_INODES: u32 = 2048;
static MOD_EPOCH: AtomicU64 = AtomicU64::new(1);

pub fn mod_epoch() -> u64 {
    MOD_EPOCH.load(Ordering::Relaxed)
}

fn bump_epoch() {
    MOD_EPOCH.fetch_add(1, Ordering::Relaxed);
}

const DEFAULT_DOWNLOAD_REPO_XML: &[u8] = include_bytes!("../../../etc/download-repo.xml");
const DEFAULT_RC_CONF: &[u8] = include_bytes!("../../../etc/rc.conf");
const DEFAULT_SYSCTL_CONF: &[u8] = include_bytes!("../../../etc/sysctl.conf");
const DEFAULT_FSTAB: &[u8] = include_bytes!("../../../etc/fstab");
const DEFAULT_LOADER_CONF: &[u8] = include_bytes!("../../../etc/loader.conf");

#[derive(Debug, Clone)]
pub struct InstalledPackage {
    pub name: String,
    pub manifest: String,
    pub file_count: usize,
    pub total_bytes: usize,
}

#[derive(Debug, Clone)]
pub struct LoadedKl {
    pub path: String,
    pub exports: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct FileMeta {
    pub mode: u16,
    pub owner: String,
    pub group: String,
    pub flags: u32,
    pub is_dir: bool,
}

impl FileMeta {
    pub fn default_for(path: &str, is_dir: bool) -> Self {
        let mode = if is_dir || path.starts_with("/bin/") || path.ends_with(".ex") {
            0o755
        } else if path == "/etc/shadow" {
            0o600
        } else {
            0o644
        };
        Self {
            mode,
            owner: String::from("root"),
            group: String::from("wheel"),
            flags: 0,
            is_dir,
        }
    }
}

pub struct KernelVfs {
    volume: Option<LegacyFsVolume<RamBlockDevice>>,
    packages: Vec<InstalledPackage>,
    loaded_kls: Vec<LoadedKl>,
}

impl KernelVfs {
    pub const fn new() -> Self {
        Self {
            volume: None,
            packages: Vec::new(),
            loaded_kls: Vec::new(),
        }
    }

    fn current_tick() -> u64 {
        KERNEL_TICKS.load(Ordering::Relaxed)
    }

    fn vol(&self) -> Option<&LegacyFsVolume<RamBlockDevice>> {
        self.volume.as_ref()
    }

    fn vol_mut(&mut self) -> &mut LegacyFsVolume<RamBlockDevice> {
        if self.volume.is_none() {
            let dev = RamBlockDevice::new(VFS_RAM_BLOCKS);
            let vol = LegacyFsVolume::mkfs(dev, "LegacyOS-Root", VFS_RAM_INODES)
                .expect("failed to format LegacyFS root block volume");
            self.volume = Some(vol);
        }
        self.volume.as_mut().unwrap()
    }

    pub fn write(&mut self, path: &str, bytes: Vec<u8>) {
        let tick = Self::current_tick();
        let _ = self.vol_mut().write_file(path, &bytes, tick);
        bump_epoch();
    }

    pub fn mkdir(&mut self, path: &str) {
        let tick = Self::current_tick();
        let _ = self.vol_mut().mkdir(path, tick);
        bump_epoch();
    }

    pub fn rename(&mut self, src: &str, dst: &str) -> bool {
        let tick = Self::current_tick();
        let ok = self.vol_mut().rename(src, dst, tick).is_ok();
        if ok {
            bump_epoch();
        }
        ok
    }

    pub fn remove(&mut self, path: &str) -> bool {
        let ok = self.vol_mut().remove(path).is_ok();
        if ok {
            bump_epoch();
        }
        ok
    }

    pub fn exists(&self, path: &str) -> bool {
        self.vol().and_then(|v| v.stat(path)).is_some()
    }

    pub fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.vol()?.read_file(path).ok()
    }

    pub fn stat(&self, path: &str) -> Option<LegacyStat> {
        self.vol()?.stat(path)
    }

    pub fn list(&self) -> Vec<(String, usize)> {
        let Some(v) = self.vol() else {
            return Vec::new();
        };
        v.list_paths()
            .into_iter()
            .map(|(p, sz, _is_dir)| (p, sz))
            .collect()
    }

    /// Like [`list`](Self::list) but keeps the directory flag, so empty folders are not mistaken
    /// for zero-byte files.
    pub fn list_entries(&self) -> Vec<(String, usize, bool)> {
        self.vol().map(|v| v.list_paths()).unwrap_or_default()
    }

    pub fn meta_of(&self, path: &str) -> FileMeta {
        if let Some(st) = self.stat(path) {
            FileMeta {
                mode: st.mode,
                owner: st.owner,
                group: st.group,
                flags: st.flags,
                is_dir: st.kind == InodeKind::Directory,
            }
        } else {
            FileMeta::default_for(path, false)
        }
    }

    pub fn chmod(&mut self, path: &str, mode: u16) -> bool {
        self.vol_mut().chmod(path, mode).is_ok()
    }

    pub fn chown(&mut self, path: &str, owner: &str, group: Option<&str>) -> bool {
        self.vol_mut().chown(path, owner, group).is_ok()
    }

    pub fn chflags(&mut self, path: &str, flags: u32) -> bool {
        self.vol_mut().chflags(path, flags).is_ok()
    }

    pub fn total_bytes(&self) -> usize {
        self.list().into_iter().map(|(_, sz)| sz).sum()
    }

    pub fn fs_stats(&self) -> Option<LegacyFsStats> {
        self.vol().map(|v| v.stats())
    }

    pub fn fsck(&self) -> Option<LegacyFsckReport> {
        self.vol().map(|v| v.fsck())
    }

    pub fn reformat_legacyfs(&mut self, label: &str) -> Result<LegacyFsStats, &'static str> {
        let dev = RamBlockDevice::new(VFS_RAM_BLOCKS);
        let vol = LegacyFsVolume::mkfs(dev, label, VFS_RAM_INODES)
            .map_err(|e| e.as_str())?;
        let stats = vol.stats();
        self.volume = Some(vol);
        self.packages.clear();
        self.loaded_kls.clear();
        bump_epoch();
        Ok(stats)
    }

    pub fn packages(&self) -> &[InstalledPackage] {
        &self.packages
    }

    pub fn loaded_kls(&self) -> &[LoadedKl] {
        &self.loaded_kls
    }

    /// Parses `.rpkg` manifest name automatically and installs verified files into LegacyFS.
    pub fn install_rpkg_auto(&mut self, rpkg_bytes: &[u8]) -> Result<(String, usize), &'static str> {
        let parsed = parse_rpkg(rpkg_bytes).map_err(|_| "invalid or corrupted .rpkg package")?;
        let pkg_name = parsed
            .manifest
            .lines()
            .find_map(|l| l.strip_prefix("name="))
            .map(|s| alloc::format!("{}.rpkg", s.trim()))
            .unwrap_or_else(|| String::from("package.rpkg"));
        let count = self.install_rpkg(&pkg_name, rpkg_bytes)?;
        self.write(&alloc::format!("/pkg/{}", pkg_name), rpkg_bytes.to_vec());
        Ok((pkg_name, count))
    }

    pub fn install_rpkg(&mut self, pkg_name: &str, rpkg_bytes: &[u8]) -> Result<usize, &'static str> {
        let parsed = parse_rpkg(rpkg_bytes).map_err(|_| "invalid or corrupted .rpkg package")?;
        let count = parsed.entries.len();

        for entry in parsed.entries {
            if entry.target_path.ends_with(".kl") {
                let img = parse_legacy_image(entry.data).map_err(|_| "malformed .kl inside .rpkg")?;
                if img.kind != BinaryKind::LibraryKl {
                    return Err("expected LXKL header for .kl file");
                }
                let exports = img.exports.iter().map(|e| e.name.clone()).collect();
                if !self.loaded_kls.iter().any(|k| k.path == entry.target_path) {
                    self.loaded_kls.push(LoadedKl {
                        path: entry.target_path.clone(),
                        exports,
                    });
                }
            } else if entry.target_path.ends_with(".ex") {
                let img = parse_legacy_image(entry.data).map_err(|_| "malformed .ex inside .rpkg")?;
                if img.kind != BinaryKind::ExecutableEx {
                    return Err("expected LXEX header for .ex file");
                }
            }
            self.write(&entry.target_path, entry.data.to_vec());
        }

        if let Some(existing) = self.packages.iter_mut().find(|p| p.name == pkg_name) {
            existing.manifest = parsed.manifest;
            existing.file_count = count;
            existing.total_bytes = rpkg_bytes.len();
        } else {
            self.packages.push(InstalledPackage {
                name: String::from(pkg_name),
                manifest: parsed.manifest,
                file_count: count,
                total_bytes: rpkg_bytes.len(),
            });
        }
        bump_epoch();
        Ok(count)
    }

    pub fn ensure_user_home_dirs_locked(&mut self, username: &str) {
        let clean = username.trim();
        if clean.is_empty() {
            return;
        }
        let home = format!("/home/{}", clean);
        let dirs = [
            home.clone(),
            format!("{}/Desktop", home),
            format!("{}/Documents", home),
            format!("{}/Downloads", home),
            format!("{}/Music", home),
            format!("{}/Pictures", home),
            format!("{}/Public", home),
            format!("{}/Templates", home),
            format!("{}/Videos", home),
            format!("{}/.local", home),
            format!("{}/.local/share", home),
            format!("{}/.config", home),
            format!("{}/.cache", home),
        ];
        for dir in dirs {
            if !self.exists(&dir) {
                self.mkdir(&dir);
            }
        }
        let prof_path = format!("{}/.profile", home);
        if !self.exists(&prof_path) {
            let profile = format!(
                "# LegacyOS User Profile\nUSER={}\nHOME={}\nXDG_DESKTOP_DIR={}/Desktop\nXDG_DOCUMENTS_DIR={}/Documents\nXDG_DOWNLOAD_DIR={}/Downloads\n",
                clean, home, home, home, home
            );
            self.write(&prof_path, profile.into_bytes());
        }
        let welcome_path = format!("{}/Desktop/Welcome.txt", home);
        if !self.exists(&welcome_path) {
            let msg = format!(
                "Welcome to LegacyOS, {}!\n\nYour XDG directories are ready in {}:\n  Desktop, Documents, Downloads, Music, Pictures, Public, Templates, Videos, .local\n\nDouble-click desktop icons or launch Terminal, Files, Text Editor, Settings, and App Manager from the dock.\n",
                clean, home
            );
            self.write(&welcome_path, msg.into_bytes());
        }
    }

    pub fn inspect_ex(&self, path: &str) -> Result<(u64, Vec<String>), &'static str> {
        let data = self.read(path).ok_or("executable .ex not found")?;
        let parsed = parse_legacy_image(&data).map_err(|_| "invalid LXEX binary")?;
        if parsed.kind != BinaryKind::ExecutableEx {
            return Err("file is not a .ex executable");
        }
        Ok((parsed.entry_vaddr, parsed.kl_dependencies))
    }

    pub fn resolve_kl_deps(&self, deps: &[String]) -> (usize, usize) {
        let mut resolved = 0usize;
        for dep in deps {
            let found = self
                .loaded_kls
                .iter()
                .any(|kl| kl.path == *dep || kl.path.ends_with(dep.as_str()));
            if found {
                resolved += 1;
            }
        }
        (resolved, deps.len())
    }
}

pub static VFS: Mutex<KernelVfs> = Mutex::new(KernelVfs::new());

pub fn ensure_default_etc_files() {
    let mut vfs = VFS.lock();
    let defaults: [(&str, &[u8]); 9] = [
        ("/etc/download-repo.xml", DEFAULT_DOWNLOAD_REPO_XML),
        ("/etc/rc.conf", DEFAULT_RC_CONF),
        ("/etc/sysctl.conf", DEFAULT_SYSCTL_CONF),
        ("/etc/fstab", DEFAULT_FSTAB),
        ("/etc/loader.conf", DEFAULT_LOADER_CONF),
        (
            "/etc/group",
            b"wheel:*:0:root\noperator:*:5:root\nstaff:*:20:\nvideo:*:44:\nnetwork:*:68:\n",
        ),
        (
            "/etc/hosts",
            b"127.0.0.1 localhost localhost.localdomain\n::1 localhost\n",
        ),
        (
            "/var/log/messages",
            b"LegacyOS/amd64 LegacyFS (LGFS) mounted on ram0\n",
        ),
        (
            "/etc/motd",
            b"Welcome to LegacyOS/amd64 (Native Rust x86_64 Kernel, LegacyFS, MIT License)\n",
        ),
    ];
    for (path, content) in defaults {
        if !vfs.exists(path) {
            vfs.write(path, content.to_vec());
        }
    }
    for dir in [
        "/tmp",
        "/var",
        "/var/log",
        "/home",
        "/mnt",
        "/usr",
        "/usr/local",
        "/bin/apps",
        "/etc/apps",
    ] {
        if !vfs.exists(dir) {
            vfs.mkdir(dir);
        }
    }
    if !vfs.exists("/etc/passwd") {
        let default_user = UserRecord {
            username: String::from("user"),
            full_name: String::from("LegacyOS User"),
            uid: 1000,
            role: UserRole::Standard,
            home: String::from("/home/user"),
        };
        let passwd_txt = serialize_passwd(&[default_user]);
        let shadow_txt = upsert_shadow_entry("", "user", 0x4C45_4755_0000_03E8, "user");
        vfs.write("/etc/passwd", passwd_txt.into_bytes());
        vfs.write("/etc/shadow", shadow_txt.into_bytes());
    }
    vfs.ensure_user_home_dirs_locked("user");
    let passwd_txt = vfs
        .read("/etc/passwd")
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    for u in parse_passwd(&passwd_txt) {
        vfs.ensure_user_home_dirs_locked(&u.username);
    }
}

pub fn ensure_user_home_dirs(username: &str) {
    VFS.lock().ensure_user_home_dirs_locked(username);
}

pub fn active_home_for_session(session: &SessionContext) -> String {
    if session.uid >= 1000 && !session.username.is_empty() {
        return format!("/home/{}", session.username);
    }
    let passwd_txt = VFS
        .lock()
        .read("/etc/passwd")
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    if let Some(u) = parse_passwd(&passwd_txt).into_iter().find(|u| !u.home.is_empty()) {
        return u.home;
    }
    String::from("/home/user")
}

pub fn seed_bootstrap_rpkg() -> Result<usize, &'static str> {
    let core_kl = build_legacy_image(
        BinaryKind::LibraryKl,
        0x7000_1000,
        BinaryCapabilities::CONSOLE_IO,
        &[],
        &[("legacy_klog", 0x100), ("legacy_alloc", 0x200)],
        &[0x48, 0x31, 0xC0, 0xC3],
    );

    let init_ex = build_legacy_image(
        BinaryKind::ExecutableEx,
        0x0040_1000,
        BinaryCapabilities::CONSOLE_IO | BinaryCapabilities::PKG_ADMIN,
        &["liblegacy_core.kl"],
        &[],
        &[0x8B, 0x07, 0xC3],
    );

    let ticks_ex = build_legacy_image(
        BinaryKind::ExecutableEx,
        0x0040_2000,
        BinaryCapabilities::CONSOLE_IO,
        &["liblegacy_core.kl"],
        &[],
        &[0x48, 0x8B, 0x47, 0x08, 0xC3],
    );

    let memfree_ex = build_legacy_image(
        BinaryKind::ExecutableEx,
        0x0040_3000,
        BinaryCapabilities::CONSOLE_IO,
        &["liblegacy_core.kl"],
        &[],
        &[0x48, 0x8B, 0x47, 0x18, 0xC3],
    );

    let bench_ex = build_legacy_image(
        BinaryKind::ExecutableEx,
        0x0040_4000,
        BinaryCapabilities::CONSOLE_IO,
        &["liblegacy_core.kl"],
        &[],
        &[
            0xB9, 0x40, 0x42, 0x0F, 0x00, 0x31, 0xC0, 0x48, 0x01, 0xC8, 0xFF, 0xC9, 0x75, 0xF9,
            0xC3,
        ],
    );

    let mut hello_code = alloc::vec![
        0x48, 0x83, 0xEC, 0x08, 0x48, 0x8B, 0x47, 0x30, 0x48, 0x8D, 0x3D, 0x0E, 0x00, 0x00, 0x00,
        0xBE, 23, 0x00, 0x00, 0x00, 0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x08, 0x31, 0xC0, 0xC3,
    ];
    hello_code.extend_from_slice(b"Hello from native .ex!\n");
    let hello_ex = build_legacy_image(
        BinaryKind::ExecutableEx,
        0x0040_5000,
        BinaryCapabilities::CONSOLE_IO,
        &["liblegacy_core.kl"],
        &[],
        &hello_code,
    );

    let release_txt =
        b"NAME=LegacyOS\nSTAGE=1-KERNEL\nARCH=x86_64\nFS=LegacyFS(LGFS)\nLICENSE=MIT\nEXT=.ex,.kl,.rpkg\n";

    let pkg = build_rpkg(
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
                target_path: "/bin/hello.ex",
                kind: 1,
                data: &hello_ex,
            },
            RpkgFileInput {
                target_path: "/bin/bench.ex",
                kind: 1,
                data: &bench_ex,
            },
            RpkgFileInput {
                target_path: "/etc/legacyos/release",
                kind: 3,
                data: release_txt,
            },
            RpkgFileInput {
                target_path: "/etc/download-repo.xml",
                kind: 3,
                data: DEFAULT_DOWNLOAD_REPO_XML,
            },
            RpkgFileInput {
                target_path: "/etc/rc.conf",
                kind: 3,
                data: DEFAULT_RC_CONF,
            },
            RpkgFileInput {
                target_path: "/etc/sysctl.conf",
                kind: 3,
                data: DEFAULT_SYSCTL_CONF,
            },
            RpkgFileInput {
                target_path: "/etc/fstab",
                kind: 3,
                data: DEFAULT_FSTAB,
            },
            RpkgFileInput {
                target_path: "/etc/loader.conf",
                kind: 3,
                data: DEFAULT_LOADER_CONF,
            },
        ],
    );

    let mut vfs = VFS.lock();
    vfs.write("/pkg/core-kernel-base.rpkg", pkg.clone());
    vfs.install_rpkg("core-kernel-base.rpkg", &pkg)
}
