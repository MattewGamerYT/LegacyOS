use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use legacy_drv_ahci::{
    ahci_read_sectors, ahci_write_sectors, probe_ahci_abar, probe_ahci_port_identify,
    probe_ahci_ports, AhciDeviceKind,
};
use legacy_drv_ata::{ata_read_sectors, ata_write_sectors, parse_ata_identify, probe_ata_disks};
use legacy_lib_auth::{
    is_valid_username, next_uid, parse_passwd, sanitize_field, serialize_passwd,
    upsert_shadow_entry, SessionContext, UserRecord, UserRole,
};
use legacy_lib_cfg::{get_kv_value, set_kv_value};
use legacy_lib_gfx::{fill_rect_fast, SurfaceDesc};
use legacy_lib_legacyfs::{BlockDevice, LegacyFsVolume, BLOCK_SIZE};
use legacy_lib_ui::{draw_rect_border, UiRect};

use crate::acpi::{
    apply_tz_offset, find_timezone, read_cmos_rtc, unix_secs_to_rtc, write_cmos_rtc, RtcDateTime,
    TIMEZONES,
};
use crate::arch::{
    clamp_mouse_bounds, current_keymap, drain_input_buffers, is_raw_key_mode, mouse_snapshot,
    pop_key_event, reboot_8042, set_keymap, set_raw_key_mode, take_mouse_edges, take_mouse_scroll,
    KERNEL_TICKS, KEYMAPS, KEY_CTRL_C, KEY_DOWN, KEY_ESC, KEY_LEFT, KEY_RIGHT, KEY_TAB, KEY_UP,
};
use crate::fb_console::{self, draw_text_on_surface, CELL_H, CELL_W};
use crate::gfx;
use crate::hal::{detect_cpu, pci_enable_mmio_busmaster, scan_pci};
use crate::mem::{alloc_dma_page, free_dma_page, map_mmio_pages, MEMORY_SUMMARY};
use crate::persist::{
    build_mbr_table, parse_mbr_table, part_type_name, AhciPartitionDev, AtaPartitionDev,
    MbrEntry, NvmePartitionDev, PersistTarget, MBR_LEGACYFS_TYPE,
};
use crate::vfs::{VFS, VFS_RAM_INODES};

const C_DESKTOP: u32 = 0x00_102850;
const C_SHADOW: u32 = 0x00_081428;
const C_PANEL: u32 = 0x00_D8DEE9;
const C_INNER: u32 = 0x00_EDF2F7;
const C_TITLE_BG: u32 = 0x00_1B4D9C;
const C_TITLE_FG: u32 = 0x00_FFFFFF;
const C_SEL_BG: u32 = 0x00_1D5BB8;
const C_SEL_FG: u32 = 0x00_FFFFFF;
const C_TEXT: u32 = 0x00_0F172A;
const C_MUTED: u32 = 0x00_475569;
const C_BORDER: u32 = 0x00_64748B;
const C_OK: u32 = 0x00_15803D;
const C_WARN: u32 = 0x00_B91C1C;
const C_TERM_BG: u32 = 0x00_0B1220;
const C_TERM_FG: u32 = 0x00_E2E8F0;

#[derive(Clone)]
enum InstallTarget {
    AhciDisk {
        bus: u8,
        dev: u8,
        func: u8,
        abar_phys: u64,
        port: u8,
        model: String,
        serial: String,
        size_mib: u64,
    },
    NvmeDisk {
        model: String,
        serial: String,
        bytes: u64,
        block_size: u32,
    },
    AtaDisk {
        io_base: u16,
        ctrl_base: u16,
        slave: bool,
        channel_idx: u8,
        model: String,
        serial: String,
        sectors: u64,
        size_mib: u64,
    },
    RamOnly,
}

impl InstallTarget {
    fn title(&self) -> String {
        match self {
            Self::AhciDisk { port, model, size_mib, .. } => {
                format!("ada{} (AHCI SATA) - {} ({} MiB)", port, model, size_mib)
            }
            Self::NvmeDisk { model, bytes, .. } => {
                format!("nvme0n1 (NVMe PCIe) - {} ({} MiB)", model, bytes >> 20)
            }
            Self::AtaDisk { channel_idx, model, size_mib, .. } => {
                format!("ada_ide{} (ATA IDE) - {} ({} MiB)", channel_idx, model, size_mib)
            }
            Self::RamOnly => String::from("ram0 (Live RAM VFS Config Only - Safe, No Disk Erase)"),
        }
    }

    fn device_node(&self) -> &'static str {
        match self {
            Self::AhciDisk { .. } => "/dev/ada0s1",
            Self::NvmeDisk { .. } => "/dev/nvme0n1p1",
            Self::AtaDisk { .. } => "/dev/ada_ide0s1",
            Self::RamOnly => "ram0",
        }
    }

    fn total_sectors_512(&self) -> u64 {
        match self {
            Self::AhciDisk { size_mib, .. } => size_mib.saturating_mul(2048),
            Self::NvmeDisk { bytes, .. } => bytes / 512,
            Self::AtaDisk { sectors, .. } => *sectors,
            Self::RamOnly => 0,
        }
    }

    fn is_physical_disk(&self) -> bool {
        !matches!(self, Self::RamOnly)
    }
}

fn probe_targets() -> Vec<InstallTarget> {
    let mut list = Vec::new();
    let devs = unsafe { scan_pci() };
    for d in &devs {
        if legacy_drv_ahci::drv_ahci_match(d.class_code, d.subclass, d.prog_if) && d.bar5_phys != 0 {
            unsafe { pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
            if let Some(abar) = unsafe { map_mmio_pages(d.bar5_phys, 2) } {
                let info = unsafe { probe_ahci_abar(abar) };
                let ports = unsafe { probe_ahci_ports(abar, info.ports_implemented_mask) };
                for p in ports {
                    if p.kind != AhciDeviceKind::SataDisk {
                        continue;
                    }
                    if let Some((dma_phys, dma_virt)) = alloc_dma_page() {
                        let res = unsafe { probe_ahci_port_identify(abar, p.port, false, dma_virt, dma_phys) };
                        free_dma_page(dma_phys);
                        if let Ok(sec) = res {
                            if let Some(id) = parse_ata_identify(&sec) {
                                if !id.is_atapi && id.size_mib >= 16 {
                                    list.push(InstallTarget::AhciDisk {
                                        bus: d.bus,
                                        dev: d.dev,
                                        func: d.func,
                                        abar_phys: d.bar5_phys,
                                        port: p.port,
                                        model: id.model,
                                        serial: id.serial,
                                        size_mib: id.size_mib,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    crate::nvme::init();
    if let Some(ni) = crate::nvme::info() {
        if (ni.bytes >> 20) >= 16 && (ni.block_size == 512 || ni.block_size == 4096) {
            list.push(InstallTarget::NvmeDisk {
                model: ni.model,
                serial: ni.serial,
                bytes: ni.bytes,
                block_size: ni.block_size,
            });
        }
    }

    for disk in unsafe { probe_ata_disks() } {
        if disk.info.size_mib >= 16 {
            list.push(InstallTarget::AtaDisk {
                io_base: disk.io_base,
                ctrl_base: disk.ctrl_base,
                slave: disk.slave,
                channel_idx: disk.channel_idx,
                model: disk.info.model,
                serial: disk.info.serial,
                sectors: disk.info.sectors,
                size_mib: disk.info.size_mib,
            });
        }
    }

    list.push(InstallTarget::RamOnly);
    list
}

fn read_target_lba0(target: &InstallTarget) -> Option<[u8; 512]> {
    match target {
        InstallTarget::AhciDisk { bus, dev, func, abar_phys, port, .. } => {
            unsafe { pci_enable_mmio_busmaster(*bus, *dev, *func) };
            let abar = unsafe { map_mmio_pages(*abar_phys, 2) }?;
            let (dma_phys, dma_virt) = alloc_dma_page()?;
            let res = unsafe { ahci_read_sectors(abar, *port, 0, 1, dma_virt, dma_phys) };
            free_dma_page(dma_phys);
            let sec = res.ok()?;
            if sec.len() < 512 {
                return None;
            }
            let mut out = [0u8; 512];
            out.copy_from_slice(&sec[..512]);
            Some(out)
        }
        InstallTarget::NvmeDisk { block_size, .. } => {
            let mut buf = vec![0u8; (*block_size as usize).max(512)];
            crate::nvme::read(0, &mut buf).ok()?;
            let mut out = [0u8; 512];
            out.copy_from_slice(&buf[..512]);
            Some(out)
        }
        InstallTarget::AtaDisk { io_base, slave, .. } => {
            let mut out = [0u8; 512];
            unsafe { ata_read_sectors(*io_base, *slave, 0, 1, &mut out) }.ok()?;
            Some(out)
        }
        InstallTarget::RamOnly => None,
    }
}

fn build_mbr_sector(part_start_lba32: u32, part_sectors_lba32: u32) -> [u8; 512] {
    let entries = [
        MbrEntry {
            bootable: true,
            ptype: MBR_LEGACYFS_TYPE,
            start_lba: part_start_lba32,
            sectors: part_sectors_lba32,
        },
        MbrEntry::default(),
        MbrEntry::default(),
        MbrEntry::default(),
    ];
    build_mbr_table(&entries, None)
}

fn parse_utc_datetime(s: &str) -> Result<RtcDateTime, &'static str> {
    let parts: Vec<&str> = s.trim().split_whitespace().collect();
    if parts.len() != 2 {
        return Err("Format must be YYYY-MM-DD HH:MM:SS");
    }
    let d: Vec<&str> = parts[0].split('-').collect();
    let t: Vec<&str> = parts[1].split(':').collect();
    if d.len() != 3 || t.len() != 3 {
        return Err("Format must be YYYY-MM-DD HH:MM:SS");
    }
    let year = d[0].parse::<u16>().map_err(|_| "Invalid year")?;
    let month = d[1].parse::<u8>().map_err(|_| "Invalid month")?;
    let day = d[2].parse::<u8>().map_err(|_| "Invalid day")?;
    let hour = t[0].parse::<u8>().map_err(|_| "Invalid hour")?;
    let minute = t[1].parse::<u8>().map_err(|_| "Invalid minute")?;
    let second = t[2].parse::<u8>().map_err(|_| "Invalid second")?;
    if !(2000..=2099).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return Err("Date/time values out of valid range");
    }
    Ok(RtcDateTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InstallPhase {
    Select,
    ConfirmErase,
    Done,
}

struct WizardState {
    step: usize, // 0..5
    focus: usize,
    targets: Vec<InstallTarget>,
    selected_target: usize,
    keymap_idx: usize,
    keymap_test: String,
    tz_idx: usize,
    manual_dt: String,
    clock_status: String,
    clock_ok: bool,
    hostname: String,
    create_user: bool,
    full_name: String,
    username: String,
    password: String,
    auto_start_de: bool,
    identity_err: String,
    phase: InstallPhase,
    confirm_focus: usize,
    erase_confirm_input: String,
    erase_err: String,
    use_whole_disk: bool,
    mbr_valid: bool,
    mbr_entries: [MbrEntry; 4],
    mbr_raw_lba0: [u8; 512],
    selected_part: usize,
    new_part_mib: String,
    part_msg: String,
    logs: Vec<String>,
    install_ok: bool,
    net_status: String,
}

impl WizardState {
    fn new() -> Self {
        let targets = probe_targets();
        let (rc_host, rc_km, rc_tz, rc_de) = {
            let vfs = VFS.lock();
            let rc = vfs.read("/etc/rc.conf").and_then(|b| String::from_utf8(b).ok());
            let host = rc
                .as_deref()
                .and_then(|s| get_kv_value(s, "hostname"))
                .unwrap_or_else(|| String::from("legacyos-amd64"));
            let km = rc
                .as_deref()
                .and_then(|s| get_kv_value(s, "keymap"))
                .unwrap_or_else(|| String::from(current_keymap()));
            let tz = rc
                .as_deref()
                .and_then(|s| get_kv_value(s, "timezone"))
                .unwrap_or_else(|| String::from("UTC"));
            let de = rc
                .as_deref()
                .and_then(|s| get_kv_value(s, "auto_start_de"))
                .map(|v| v.trim().eq_ignore_ascii_case("YES"))
                .unwrap_or(false);
            (host, km, tz, de)
        };

        let keymap_idx = KEYMAPS
            .iter()
            .position(|(code, _)| code.eq_ignore_ascii_case(&rc_km))
            .unwrap_or(0);
        let tz_idx = TIMEZONES
            .iter()
            .position(|z| z.id.eq_ignore_ascii_case(&rc_tz))
            .unwrap_or(0);

        let dt = read_cmos_rtc();
        let manual_dt = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
        );

        let net_status = match crate::net::snapshot() {
            Some(s) if s.ip != [0; 4] => format!(
                "{} ({}) UP - {}",
                s.ifname,
                s.driver_name,
                crate::net::format_ipv4(s.ip)
            ),
            Some(s) => format!(
                "{} ({}) link={}",
                s.ifname,
                s.driver_name,
                if s.link_up { "UP (no IP)" } else { "DOWN" }
            ),
            None => String::from("Not initialized yet (press Probe Network)"),
        };

        let mut ws = Self {
            step: 0,
            focus: 0,
            targets,
            selected_target: 0,
            keymap_idx,
            keymap_test: String::new(),
            tz_idx,
            manual_dt,
            clock_status: String::from("CMOS hardware UTC RTC ready."),
            clock_ok: true,
            hostname: rc_host,
            create_user: true,
            full_name: String::from("LegacyOS User"),
            username: String::from("user"),
            password: String::new(),
            auto_start_de: rc_de,
            identity_err: String::new(),
            phase: InstallPhase::Select,
            confirm_focus: 2, // Default to Cancel for safety
            erase_confirm_input: String::new(),
            erase_err: String::new(),
            use_whole_disk: true,
            mbr_valid: false,
            mbr_entries: [MbrEntry::default(); 4],
            mbr_raw_lba0: [0u8; 512],
            selected_part: 0,
            new_part_mib: String::from("64"),
            part_msg: String::new(),
            logs: Vec::new(),
            install_ok: false,
            net_status,
        };
        ws.load_selected_disk_mbr();
        ws
    }

    fn load_selected_disk_mbr(&mut self) {
        self.part_msg.clear();
        self.mbr_valid = false;
        self.mbr_entries = [MbrEntry::default(); 4];
        self.mbr_raw_lba0 = [0u8; 512];
        let Some(tgt) = self.targets.get(self.selected_target) else { return };
        if !tgt.is_physical_disk() {
            return;
        }
        if let Some(sec0) = read_target_lba0(tgt) {
            self.mbr_raw_lba0 = sec0;
            let (ents, valid) = parse_mbr_table(&sec0);
            self.mbr_valid = valid;
            self.mbr_entries = ents;
            if let Some(idx) = ents.iter().position(|e| e.ptype == MBR_LEGACYFS_TYPE && !e.is_empty()) {
                self.selected_part = idx;
            } else {
                self.selected_part = 0;
            }
            self.part_msg = if valid {
                String::from("Read live MBR partition table from LBA 0.")
            } else {
                String::from("Blank/unpartitioned disk (no 0x55AA MBR yet).")
            };
        } else {
            self.part_msg = String::from("Disk detected (could not read LBA 0).")
        }
    }

    fn add_partition_in_slot(&mut self, slot: usize) {
        let Some(tgt) = self.targets.get(self.selected_target) else { return };
        let total = tgt.total_sectors_512();
        if total <= 4096 {
            self.part_msg = String::from("[ERR] Disk too small for partitioning.");
            return;
        }
        let req_mib = self.new_part_mib.trim().parse::<u64>().unwrap_or(64).max(2);
        let req_secs = req_mib.saturating_mul(2048);

        // Find free non-overlapping range starting at LBA 2048 (excluding target slot itself).
        let mut cursor = 2048u64;
        let mut ranges: Vec<(u64, u64)> = self
            .mbr_entries
            .iter()
            .enumerate()
            .filter(|(i, e)| *i != slot && !e.is_empty())
            .map(|(_, e)| (e.start_lba as u64, e.end_lba()))
            .collect();
        ranges.sort_by_key(|r| r.0);

        let mut chosen_start = None;
        let mut max_avail = 0u64;
        for (rs, re) in &ranges {
            if *rs > cursor && *rs - cursor >= 2048 {
                chosen_start = Some(cursor);
                max_avail = *rs - cursor;
                break;
            }
            if *re > cursor {
                cursor = ((*re + 2047) / 2048) * 2048;
            }
        }
        if chosen_start.is_none() && total > cursor + 2048 {
            chosen_start = Some(cursor);
            max_avail = total - cursor;
        }
        let Some(start) = chosen_start else {
            self.part_msg = String::from("[ERR] No free unallocated disk space left.");
            return;
        };
        let secs = req_secs.min(max_avail).min(u32::MAX as u64) as u32;
        if secs < 2048 {
            self.part_msg = String::from("[ERR] Free gap < 1 MiB.");
            return;
        }
        self.mbr_entries[slot] = MbrEntry {
            bootable: self.mbr_entries.iter().all(|e| !e.bootable),
            ptype: MBR_LEGACYFS_TYPE,
            start_lba: start as u32,
            sectors: secs,
        };
        self.mbr_valid = true;
        self.use_whole_disk = false;
        self.selected_part = slot;
        self.part_msg = format!(
            "Staged Slot {} (0x4C LegacyFS): {} MiB @ LBA {}.",
            slot + 1,
            secs / 2048,
            start
        );
    }

    fn resolved_partition_span(&self, total_sectors: u64) -> Result<(u32, u32, [MbrEntry; 4]), String> {
        if self.use_whole_disk {
            let start = 2048u32;
            if total_sectors <= start as u64 + 1024 {
                return Err(String::from("Disk too small (< 2 MiB after MBR alignment)."));
            }
            let secs = (total_sectors - start as u64).min(u32::MAX as u64) as u32;
            let entries = [
                MbrEntry {
                    bootable: true,
                    ptype: MBR_LEGACYFS_TYPE,
                    start_lba: start,
                    sectors: secs,
                },
                MbrEntry::default(),
                MbrEntry::default(),
                MbrEntry::default(),
            ];
            return Ok((start, secs, entries));
        }
        let mut ents = self.mbr_entries;
        let sel = ents[self.selected_part];
        if sel.is_empty() || sel.sectors < 2048 {
            return Err(format!(
                "MBR Slot {} is empty or < 1 MiB. Click '+ New 0x4C Part' or switch to Whole Disk.",
                self.selected_part + 1
            ));
        }
        if (sel.start_lba as u64) < 64 || sel.end_lba() > total_sectors {
            return Err(String::from("Selected MBR partition exceeds physical disk bounds."));
        }
        ents[self.selected_part].ptype = MBR_LEGACYFS_TYPE;
        Ok((sel.start_lba, sel.sectors, ents))
    }
}

struct Layout {
    dlg: UiRect,
    cx: usize,
    cy: usize,
    cw: usize,
}

fn compute_layout(surf: &SurfaceDesc) -> Layout {
    let dw = surf.width.saturating_sub(64).min(880).max(580);
    let dh = surf.height.saturating_sub(64).min(560).max(400);
    let dx = (surf.width.saturating_sub(dw)) / 2;
    let dy = (surf.height.saturating_sub(dh)) / 2;
    Layout {
        dlg: UiRect::new(dx, dy, dw, dh),
        cx: dx + 22,
        cy: dy + 46,
        cw: dw.saturating_sub(44),
    }
}

fn draw_line(surf: &SurfaceDesc, x: usize, y: usize, text: &str, fg: u32, bg: Option<u32>) {
    unsafe { draw_text_on_surface(surf, x, y, text, fg, bg) };
}

fn draw_btn(surf: &SurfaceDesc, x: usize, y: usize, label: &str, focused: bool, danger: bool) -> usize {
    let pad = 16;
    let bw = label.len() * CELL_W + pad;
    let bh = CELL_H + 8;
    let bg = if focused {
        if danger { C_WARN } else { C_SEL_BG }
    } else {
        0x00_CBD5E1
    };
    let fg = if focused { C_TITLE_FG } else { C_TEXT };
    unsafe {
        fill_rect_fast(surf, x, y, bw, bh, bg);
        draw_rect_border(surf, UiRect::new(x, y, bw, bh), if focused { C_TEXT } else { C_BORDER }, 1);
    }
    draw_line(surf, x + pad / 2, y + 4, label, fg, None);
    bw
}

fn draw_input(surf: &SurfaceDesc, x: usize, y: usize, w: usize, val: &str, focused: bool, masked: bool) {
    let h = CELL_H + 6;
    let bg = if focused { 0x00_FFFFFF } else { 0x00_E2E8F0 };
    let border = if focused { C_SEL_BG } else { C_BORDER };
    unsafe {
        fill_rect_fast(surf, x, y, w, h, bg);
        draw_rect_border(surf, UiRect::new(x, y, w, h), border, if focused { 2 } else { 1 });
    }
    let shown: String = if masked {
        "*".repeat(val.len().min(36))
    } else {
        val.chars().take(44).collect()
    };
    let disp = if focused { format!("{}_", shown) } else { shown };
    draw_line(surf, x + 8, y + 3, &disp, C_TEXT, None);
}

fn draw_cursor_arrow(surf: &SurfaceDesc, mx: i64, my: i64) {
    const SPRITE: [&[u8]; 14] = [
        b"#             ",
        b"##            ",
        b"#.#           ",
        b"#..#          ",
        b"#...#         ",
        b"#....#        ",
        b"#.....#       ",
        b"#......#      ",
        b"#.......#     ",
        b"#....#####    ",
        b"#..#.#        ",
        b"#.#  #        ",
        b"##   #        ",
        b"#     #       ",
    ];
    for (dy, row) in SPRITE.iter().enumerate() {
        let py = my + dy as i64;
        if py < 0 || py >= surf.height as i64 {
            continue;
        }
        for (dx, &ch) in row.iter().enumerate() {
            if ch == b' ' {
                continue;
            }
            let px = mx + dx as i64;
            if px < 0 || px >= surf.width as i64 {
                continue;
            }
            let col = if ch == b'#' { 0x00_0F172A } else { 0x00_FFFFFF };
            unsafe {
                surf.ptr
                    .add((py as usize) * surf.pitch_pixels + (px as usize))
                    .write_volatile(col);
            }
        }
    }
}

fn render_wizard(surf: &SurfaceDesc, st: &WizardState, mouse: Option<(i64, i64)>) {
    let lay = compute_layout(surf);
    let titles = [
        "Welcome & Hardware Preflight",
        "Keyboard Layout",
        "Timezone & System Clock",
        "System Identity & Boot",
        "Target Disk & Install",
    ];
    unsafe {
        fill_rect_fast(surf, 0, 0, surf.width, surf.height, C_DESKTOP);
        // Dialog drop shadow
        fill_rect_fast(surf, lay.dlg.x + 8, lay.dlg.y + 8, lay.dlg.w, lay.dlg.h, C_SHADOW);
        // Dialog body
        fill_rect_fast(surf, lay.dlg.x, lay.dlg.y, lay.dlg.w, lay.dlg.h, C_PANEL);
        draw_rect_border(surf, lay.dlg, 0x00_FFFFFF, 1);
        // Title bar
        fill_rect_fast(surf, lay.dlg.x, lay.dlg.y, lay.dlg.w, 32, C_TITLE_BG);
        let hdr = format!(
            " LegacyOS Installer  |  Step {} of 5: {} ",
            st.step + 1,
            titles[st.step]
        );
        draw_line(surf, lay.dlg.x + 12, lay.dlg.y + 8, &hdr, C_TITLE_FG, None);

        // Footer bar
        let fy = lay.dlg.y + lay.dlg.h - 28;
        fill_rect_fast(surf, lay.dlg.x, fy, lay.dlg.w, 28, 0x00_CBD5E1);
        draw_line(
            surf,
            lay.dlg.x + 12,
            fy + 6,
            "Arrows/Tab/Mouse: Select  |  Wheel: Scroll  |  Click/Enter: Next  |  Esc: Exit",
            C_TEXT,
            None,
        );
    }

    let x = lay.cx;
    let mut y = lay.cy;

    match st.step {
        0 => {
            let cpu = detect_cpu();
            let mem = *MEMORY_SUMMARY.lock();
            draw_line(surf, x, y, "Welcome to the LegacyOS System Installer (LGFS / x86_64).", C_TEXT, None);
            y += 24;
            draw_line(surf, x, y, "Detected Hardware Summary:", C_TITLE_BG, None);
            y += 20;
            unsafe {
                fill_rect_fast(surf, x, y, lay.cw, 154, C_INNER);
                draw_rect_border(surf, UiRect::new(x, y, lay.cw, 154), C_BORDER, 1);
            }
            let c_str = format!("CPU:     {} ({} cores @ ~{} MHz)", cpu.brand, cpu.logical_cores, cpu.tsc_mhz);
            let m_str = format!("Memory:  {} MiB usable ({} free 4K frames)", mem.usable_bytes >> 20, mem.free_frames);
            let n_str = format!("Network: {}", st.net_status);
            let d_str = format!(
                "Storage: {} target(s) ({} physical disk)",
                st.targets.len(),
                st.targets.iter().filter(|t| t.is_physical_disk()).count()
            );
            let k_str = format!("Keymap:  {}   |   Boot DE: {}", current_keymap(), if st.auto_start_de { "YES" } else { "NO" });
            draw_line(surf, x + 12, y + 12, &c_str, C_TEXT, None);
            draw_line(surf, x + 12, y + 36, &m_str, C_TEXT, None);
            draw_line(surf, x + 12, y + 60, &n_str, C_TEXT, None);
            draw_line(surf, x + 12, y + 84, &d_str, C_TEXT, None);
            draw_line(surf, x + 12, y + 108, &k_str, C_TEXT, None);
            if let Some(t) = st.targets.first() {
                let first_str = format!("Primary: {}", t.title());
                draw_line(surf, x + 12, y + 130, &first_str, C_MUTED, None);
            }

            let by = lay.dlg.y + lay.dlg.h - 76;
            let w0 = draw_btn(surf, x, by, "Continue ->", st.focus == 0, false);
            let w1 = draw_btn(surf, x + w0 + 14, by, "Probe Network / DHCP", st.focus == 1, false);
            draw_btn(surf, x + w0 + w1 + 28, by, "Exit Installer", st.focus == 2, true);
        }
        1 => {
            draw_line(surf, x, y, "Select your console & desktop keyboard layout:", C_TEXT, None);
            y += 24;
            for (i, (code, label)) in KEYMAPS.iter().enumerate() {
                let row = UiRect::new(x, y, lay.cw, 26);
                let sel = i == st.keymap_idx;
                let foc = st.focus == i;
                let bg = if foc { C_SEL_BG } else if sel { 0x00_BFDBFE } else { C_INNER };
                let fg = if foc { C_SEL_FG } else { C_TEXT };
                unsafe {
                    fill_rect_fast(surf, row.x, row.y, row.w, row.h, bg);
                    draw_rect_border(surf, row, C_BORDER, 1);
                }
                let txt = format!(" ({}) [{:2}] {}", if sel { "*" } else { " " }, code, label);
                draw_line(surf, row.x + 8, row.y + 5, &txt, fg, None);
                y += 30;
            }
            y += 10;
            draw_line(surf, x, y, "Live Keyboard Test Box (Tab or move down to type & test active layout):", C_TITLE_BG, None);
            y += 20;
            draw_input(surf, x, y, lay.cw, &st.keymap_test, st.focus == KEYMAPS.len(), false);

            let by = lay.dlg.y + lay.dlg.h - 76;
            let w0 = draw_btn(surf, x, by, "<- Back", st.focus == KEYMAPS.len() + 1, false);
            draw_btn(surf, x + w0 + 14, by, "Next: Timezone ->", st.focus == KEYMAPS.len() + 2, false);
        }
        2 => {
            let dt_utc = read_cmos_rtc();
            let tz = TIMEZONES[st.tz_idx];
            let dt_loc = apply_tz_offset(dt_utc, tz.offset_hours);
            let live_line = format!(
                "UTC: {:04}-{:02}-{:02} {:02}:{:02}:{:02}  |  Local ({}): {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                dt_utc.year, dt_utc.month, dt_utc.day, dt_utc.hour, dt_utc.minute, dt_utc.second,
                tz.id, dt_loc.year, dt_loc.month, dt_loc.day, dt_loc.hour, dt_loc.minute, dt_loc.second
            );
            draw_line(surf, x, y, &live_line, C_TITLE_BG, None);
            y += 22;
            let tz_count = TIMEZONES.len();
            for (i, z) in TIMEZONES.iter().enumerate() {
                let row = UiRect::new(x, y, lay.cw, 22);
                let sel = i == st.tz_idx;
                let foc = st.focus == i;
                let bg = if foc { C_SEL_BG } else if sel { 0x00_BFDBFE } else { C_INNER };
                let fg = if foc { C_SEL_FG } else { C_TEXT };
                unsafe {
                    fill_rect_fast(surf, row.x, row.y, row.w, row.h, bg);
                }
                let line = format!(" ({}) {:18}  {}", if sel { "*" } else { " " }, z.id, z.label);
                draw_line(surf, row.x + 6, row.y + 3, &line, fg, None);
                y += 23;
            }
            y += 8;
            let w_sntp = draw_btn(surf, x, y, "Sync Clock via SNTP (pool.ntp.org)", st.focus == tz_count, false);
            let max_st_chars = (lay.cx + lay.cw).saturating_sub(x + w_sntp + 16) / CELL_W;
            let st_clip: String = st.clock_status.chars().take(max_st_chars).collect();
            draw_line(surf, x + w_sntp + 12, y + 6, &st_clip, if st.clock_ok { C_OK } else { C_WARN }, None);
            y += 32;
            draw_line(surf, x, y + 5, "Manual UTC (YYYY-MM-DD HH:MM:SS):", C_TEXT, None);
            let in_x = x + 310;
            let in_w = lay.cw.saturating_sub(420).max(160);
            draw_input(surf, in_x, y, in_w, &st.manual_dt, st.focus == tz_count + 1, false);
            draw_btn(surf, in_x + in_w + 10, y - 1, "Write RTC", st.focus == tz_count + 2, false);

            let by = lay.dlg.y + lay.dlg.h - 76;
            let w0 = draw_btn(surf, x, by, "<- Back", st.focus == tz_count + 3, false);
            draw_btn(surf, x + w0 + 14, by, "Next: Identity ->", st.focus == tz_count + 4, false);
        }
        3 => {
            draw_line(surf, x, y, "Configure system hostname, administrator account, and boot mode:", C_TEXT, None);
            y += 28;
            draw_line(surf, x, y + 5, "Hostname:", C_TEXT, None);
            draw_input(surf, x + 210, y, lay.cw.saturating_sub(210), &st.hostname, st.focus == 0, false);
            y += 34;

            let cb_bg = if st.focus == 1 { C_SEL_BG } else { C_INNER };
            let cb_fg = if st.focus == 1 { C_SEL_FG } else { C_TEXT };
            unsafe {
                fill_rect_fast(surf, x, y, lay.cw, 26, cb_bg);
                draw_rect_border(surf, UiRect::new(x, y, lay.cw, 26), C_BORDER, 1);
            }
            let c_txt = format!(" [{}] Create / Configure Administrator Account (wheel + sudo)", if st.create_user { "X" } else { " " });
            draw_line(surf, x + 8, y + 5, &c_txt, cb_fg, None);
            y += 34;

            draw_line(surf, x, y + 5, "Full Name:", if st.create_user { C_TEXT } else { C_MUTED }, None);
            draw_input(surf, x + 210, y, lay.cw.saturating_sub(210), &st.full_name, st.focus == 2, false);
            y += 32;
            draw_line(surf, x, y + 5, "Username:", if st.create_user { C_TEXT } else { C_MUTED }, None);
            draw_input(surf, x + 210, y, lay.cw.saturating_sub(210), &st.username, st.focus == 3, false);
            y += 32;
            draw_line(surf, x, y + 5, "Password:", if st.create_user { C_TEXT } else { C_MUTED }, None);
            draw_input(surf, x + 210, y, lay.cw.saturating_sub(210), &st.password, st.focus == 4, true);
            y += 38;

            let de_bg = if st.focus == 5 { C_SEL_BG } else { C_INNER };
            let de_fg = if st.focus == 5 { C_SEL_FG } else { C_TEXT };
            unsafe {
                fill_rect_fast(surf, x, y, lay.cw, 26, de_bg);
                draw_rect_border(surf, UiRect::new(x, y, lay.cw, 26), C_BORDER, 1);
            }
            let d_txt = format!(" [{}] Auto-start WayLegacy Desktop Environment on Boot (auto_start_de)", if st.auto_start_de { "X" } else { " " });
            draw_line(surf, x + 8, y + 5, &d_txt, de_fg, None);
            y += 34;

            if !st.identity_err.is_empty() {
                draw_line(surf, x, y, &st.identity_err, C_WARN, None);
            }

            let by = lay.dlg.y + lay.dlg.h - 76;
            let w0 = draw_btn(surf, x, by, "<- Back", st.focus == 6, false);
            draw_btn(surf, x + w0 + 14, by, "Next: Target Disk ->", st.focus == 7, false);
        }
        _ => match st.phase {
            InstallPhase::Select => {
                draw_line(surf, x, y, "Select installation target & MBR partition layout:", C_TEXT, None);
                y += 22;
                let tc = st.targets.len();
                for (i, tgt) in st.targets.iter().enumerate() {
                    let row = UiRect::new(x, y, lay.cw, 24);
                    let sel = i == st.selected_target;
                    let foc = st.focus == i;
                    let bg = if foc { C_SEL_BG } else if sel { 0x00_BFDBFE } else { C_INNER };
                    let fg = if foc { C_SEL_FG } else { C_TEXT };
                    unsafe {
                        fill_rect_fast(surf, row.x, row.y, row.w, row.h, bg);
                        draw_rect_border(surf, row, C_BORDER, 1);
                    }
                    let line = format!(" ({}) {}", if sel { "*" } else { " " }, tgt.title());
                    draw_line(surf, row.x + 8, row.y + 4, &line, fg, None);
                    y += 26;
                }

                y += 6;
                let chosen = &st.targets[st.selected_target];
                if chosen.is_physical_disk() {
                    // Partitioning controls
                    let mode_label = if st.use_whole_disk {
                        "Mode: Whole Disk (Erase & 1x 0x4C LegacyFS)"
                    } else {
                        "Mode: Custom MBR Partition (Format Selected Slot)"
                    };
                    let wm = draw_btn(surf, x, y, mode_label, st.focus == tc, false);
                    let _ = draw_btn(surf, x + wm + 10, y, "Re-read MBR", st.focus == tc + 1, false);
                    y += 28;

                    for slot in 0..4usize {
                        let e = st.mbr_entries[slot];
                        let row = UiRect::new(x, y, lay.cw, 20);
                        let sel_s = !st.use_whole_disk && st.selected_part == slot;
                        let foc_s = st.focus == tc + 2 + slot;
                        let bg = if foc_s { C_SEL_BG } else if sel_s { 0x00_BFDBFE } else { C_INNER };
                        let fg = if foc_s { C_SEL_FG } else { C_TEXT };
                        unsafe {
                            fill_rect_fast(surf, row.x, row.y, row.w, row.h, bg);
                            draw_rect_border(surf, row, C_BORDER, 1);
                        }
                        let desc = if e.is_empty() {
                            format!(" [Slot {}]  (Empty unallocated MBR entry)", slot + 1)
                        } else {
                            format!(
                                " [Slot {}] {} {:11} (0x{:02X})  start={}  {} MiB",
                                slot + 1,
                                if e.bootable { "*" } else { " " },
                                part_type_name(e.ptype),
                                e.ptype,
                                e.start_lba,
                                e.sectors / 2048
                            )
                        };
                        draw_line(surf, row.x + 6, row.y + 2, &desc, fg, None);
                        y += 22;
                    }
                    y += 6;
                    draw_line(surf, x, y + 5, "New MiB:", C_TEXT, None);
                    draw_input(surf, x + 76, y, 72, &st.new_part_mib, st.focus == tc + 6, false);
                    let w_add = draw_btn(surf, x + 156, y, "+ New 0x4C Part", st.focus == tc + 7, false);
                    let w_boot = draw_btn(surf, x + 156 + w_add + 8, y, "Boot *", st.focus == tc + 8, false);
                    let _ = draw_btn(surf, x + 156 + w_add + w_boot + 16, y, "Del Slot", st.focus == tc + 9, true);
                    y += 28;
                    if !st.part_msg.is_empty() {
                        let col = if st.part_msg.starts_with("[ERR]") { C_WARN } else { C_MUTED };
                        draw_line(surf, x, y, &st.part_msg, col, None);
                    }
                } else {
                    unsafe {
                        fill_rect_fast(surf, x, y, lay.cw, 54, C_INNER);
                        draw_rect_border(surf, UiRect::new(x, y, lay.cw, 54), C_OK, 1);
                    }
                    draw_line(surf, x + 10, y + 16, "ram0 Mode: Applies configuration & user account to live memory VFS safely.", C_OK, None);
                }

                let by = lay.dlg.y + lay.dlg.h - 76;
                let w0 = draw_btn(surf, x, by, "<- Back", st.focus == tc + 10, false);
                draw_btn(surf, x + w0 + 14, by, "Install LegacyOS", st.focus == tc + 11, chosen.is_physical_disk());
            }
            InstallPhase::ConfirmErase => {
                let chosen = &st.targets[st.selected_target];
                unsafe {
                    fill_rect_fast(surf, x, y + 8, lay.cw, 178, 0x00_FEE2E2);
                    draw_rect_border(surf, UiRect::new(x, y + 8, lay.cw, 178), C_WARN, 2);
                }
                draw_line(surf, x + 14, y + 20, "CRITICAL WARNING - REAL DISK ERASE & LEGACYFS FORMAT", C_WARN, None);
                let tline = format!("Target Disk: {}", chosen.title());
                draw_line(surf, x + 14, y + 46, &tline, C_TEXT, None);
                let mode_desc = if st.use_whole_disk {
                    String::from("Action: ERASE ENTIRE DISK (overwrite MBR LBA 0 + format LegacyFS)")
                } else {
                    let e = st.mbr_entries[st.selected_part];
                    format!(
                        "Action: ERASE & FORMAT MBR Slot {} (LBA {}, {} MiB -> LegacyFS 0x4C)",
                        st.selected_part + 1,
                        e.start_lba,
                        e.sectors / 2048
                    )
                };
                draw_line(surf, x + 14, y + 70, &mode_desc, C_TEXT, None);
                draw_line(surf, x + 14, y + 96, "All existing data in the target MBR/partition will be permanently lost.", C_WARN, None);
                draw_line(surf, x + 14, y + 126, "Type ERASE to confirm:", C_TEXT, None);
                draw_input(surf, x + 216, y + 120, 180, &st.erase_confirm_input, st.confirm_focus == 0, false);
                if !st.erase_err.is_empty() {
                    draw_line(surf, x + 14, y + 158, &st.erase_err, C_WARN, None);
                }

                let by = lay.dlg.y + lay.dlg.h - 76;
                let w0 = draw_btn(surf, x, by, "CONFIRM ERASE & INSTALL", st.confirm_focus == 1, true);
                draw_btn(surf, x + w0 + 14, by, "Cancel", st.confirm_focus == 2, false);
            }
            InstallPhase::Done => {
                draw_line(
                    surf,
                    x,
                    y,
                    if st.install_ok { "Installation & Verification Output:" } else { "Installation Log (Errors Encountered):" },
                    if st.install_ok { C_OK } else { C_WARN },
                    None,
                );
                y += 22;
                let box_h = lay.dlg.h.saturating_sub(150);
                unsafe {
                    fill_rect_fast(surf, x, y, lay.cw, box_h, C_TERM_BG);
                    draw_rect_border(surf, UiRect::new(x, y, lay.cw, box_h), C_BORDER, 1);
                }
                let max_lines = (box_h.saturating_sub(12)) / (CELL_H + 2);
                let max_cols = (lay.cw.saturating_sub(20)) / CELL_W;
                let start = st.logs.len().saturating_sub(max_lines);
                for (i, line) in st.logs[start..].iter().enumerate() {
                    let col = if line.starts_with("[ERR]") {
                        0x00_F87171
                    } else if line.starts_with("[OK]") {
                        0x00_4ADE80
                    } else {
                        C_TERM_FG
                    };
                    let clip: String = line.chars().take(max_cols).collect();
                    draw_line(surf, x + 10, y + 8 + i * (CELL_H + 2), &clip, col, None);
                }

                let by = lay.dlg.y + lay.dlg.h - 76;
                let w0 = draw_btn(surf, x, by, "Return to Shell", st.confirm_focus == 0, false);
                draw_btn(surf, x + w0 + 14, by, "Reboot Machine", st.confirm_focus == 1, true);
            }
        },
    }

    if let Some((mx, my)) = mouse {
        draw_cursor_arrow(surf, mx, my);
    }
}

fn log_and_draw(surf: &SurfaceDesc, st: &mut WizardState, msg: String) {
    st.logs.push(msg);
    render_wizard(surf, st, None);
}

fn validate_identity(st: &mut WizardState) -> bool {
    let host = sanitize_field(&st.hostname);
    if host.is_empty() {
        st.identity_err = String::from("[ERR] Hostname cannot be empty.");
        return false;
    }
    st.hostname = host;
    if st.create_user {
        let fnm = sanitize_field(&st.full_name);
        let usr = String::from(st.username.trim());
        if fnm.is_empty() {
            st.identity_err = String::from("[ERR] Full Name cannot be empty.");
            return false;
        }
        if !is_valid_username(&usr) {
            st.identity_err = String::from("[ERR] Username must be 1-24 ASCII letters, digits, '_', '-', '.'.");
            return false;
        }
        if st.password.is_empty() {
            st.identity_err = String::from("[ERR] Password cannot be empty when creating an admin account.");
            return false;
        }
        st.full_name = fnm;
        st.username = usr;
    }
    st.identity_err.clear();
    true
}

fn add_user_to_group(group_txt: &str, group_name: &str, user: &str) -> String {
    let mut out = String::new();
    let mut updated = false;
    for line in group_txt.lines() {
        if let Some((gname, _)) = line.split_once(':') {
            if gname == group_name {
                let members_part = line.rsplit(':').next().unwrap_or("");
                let already = members_part.split(',').any(|m| m.trim() == user);
                if already {
                    out.push_str(line);
                } else if members_part.is_empty() {
                    out.push_str(line);
                    out.push_str(user);
                } else {
                    out.push_str(line);
                    out.push(',');
                    out.push_str(user);
                }
                out.push('\n');
                updated = true;
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    if !updated {
        out.push_str(&format!("{}:*:0:{}\n", group_name, user));
    }
    out
}

fn copy_vfs_into_volume<D: BlockDevice>(
    surf: &SurfaceDesc,
    st: &mut WizardState,
    mut vol: LegacyFsVolume<D>,
    entries: &[(String, bool, Vec<u8>)],
) -> Result<LegacyFsVolume<D>, String> {
    let tick = KERNEL_TICKS.load(Ordering::Relaxed);
    let mut dirs = 0usize;
    let mut files = 0usize;
    let mut total_bytes = 0usize;

    for (path, is_dir, _) in entries {
        if *is_dir {
            vol.mkdir(path, tick)
                .map_err(|e| format!("mkdir {} failed: {}", path, e.as_str()))?;
            dirs += 1;
        }
    }
    log_and_draw(surf, st, format!("[OK] Created {} directories on LegacyFS target.", dirs));

    for (path, is_dir, data) in entries {
        if !*is_dir {
            vol.write_file(path, data, tick)
                .map_err(|e| format!("write {} ({}B) failed: {}", path, data.len(), e.as_str()))?;
            files += 1;
            total_bytes += data.len();
            if files % 16 == 0 {
                log_and_draw(
                    surf,
                    st,
                    format!("  Writing system files... ({} files, {} KiB)", files, total_bytes / 1024),
                );
            }
        }
    }
    log_and_draw(
        surf,
        st,
        format!("[OK] Wrote {} files ({} KiB) to disk volume.", files, total_bytes / 1024),
    );
    Ok(vol)
}

fn execute_install(surf: &SurfaceDesc, st: &mut WizardState, session: &mut SessionContext) {
    st.phase = InstallPhase::Done;
    st.confirm_focus = 0;
    st.logs.clear();
    st.install_ok = false;

    let km_code = KEYMAPS[st.keymap_idx].0;
    let tz = TIMEZONES[st.tz_idx];
    let target = st.targets[st.selected_target].clone();

    log_and_draw(surf, st, format!("Starting LegacyOS installation -> {}", target.title()));

    // 1. Apply and save /etc/rc.conf + live kernel state
    set_keymap(km_code);
    fb_console::set_hostname(&st.hostname);
    {
        let mut vfs = VFS.lock();
        let rc = vfs.read("/etc/rc.conf").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
        let rc = set_kv_value(&rc, "hostname", &st.hostname, true);
        let rc = set_kv_value(&rc, "keymap", km_code, true);
        let rc = set_kv_value(&rc, "timezone", tz.id, true);
        let rc = set_kv_value(&rc, "tz_offset", &format!("{}", tz.offset_hours), false);
        let rc = set_kv_value(&rc, "auto_start_de", if st.auto_start_de { "YES" } else { "NO" }, true);
        vfs.write("/etc/rc.conf", rc.into_bytes());
    }
    log_and_draw(
        surf,
        st,
        format!(
            "[OK] Updated /etc/rc.conf (host={}, keymap={}, tz={}, auto_start_de={})",
            st.hostname, km_code, tz.id, if st.auto_start_de { "YES" } else { "NO" }
        ),
    );

    // 2. Create/update administrator user if enabled
    if st.create_user {
        let mut vfs = VFS.lock();
        let passwd_txt = vfs.read("/etc/passwd").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
        let mut users = parse_passwd(&passwd_txt);
        let uid = if let Some(existing) = users.iter_mut().find(|u| u.username == st.username) {
            existing.full_name = st.full_name.clone();
            existing.role = UserRole::Admin;
            existing.uid
        } else {
            let new_u = next_uid(&users);
            users.push(UserRecord {
                username: st.username.clone(),
                full_name: st.full_name.clone(),
                uid: new_u,
                role: UserRole::Admin,
                home: format!("/home/{}", st.username),
            });
            new_u
        };
        let shadow_txt = vfs.read("/etc/shadow").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
        let salt = unsafe { core::arch::x86_64::_rdtsc() } ^ ((uid as u64) << 32) ^ 0x494E_5354;
        let new_shadow = upsert_shadow_entry(&shadow_txt, &st.username, salt, &st.password);
        let new_passwd = serialize_passwd(&users);
        let grp_txt = vfs.read("/etc/group").and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
        let new_grp = add_user_to_group(&grp_txt, "wheel", &st.username);
        let home = format!("/home/{}", st.username);

        vfs.mkdir(&home);
        vfs.ensure_user_home_dirs_locked(&st.username);
        vfs.write("/etc/passwd", new_passwd.into_bytes());
        vfs.write("/etc/shadow", new_shadow.into_bytes());
        vfs.write("/etc/group", new_grp.into_bytes());
        let profile = format!(
            "# LegacyOS User Profile\nUSER={}\nHOME={}\nKEYMAP={}\nTZ={}\nXDG_DESKTOP_DIR={}/Desktop\n",
            st.username, home, km_code, tz.id, home
        );
        vfs.write(&format!("{}/.profile", home), profile.into_bytes());

        session.username = st.username.clone();
        session.full_name = st.full_name.clone();
        session.uid = uid;
        session.role = UserRole::Admin;
        log_and_draw(surf, st, format!("[OK] Configured admin user '{}' (uid={}, group=wheel, XDG home).", st.username, uid));
    }

    if !target.is_physical_disk() {
        let _ = crate::persist::sync_vfs();
        st.install_ok = true;
        log_and_draw(surf, st, String::from("[OK] Live RAM VFS configuration applied cleanly."));
        return;
    }

    // 3. Update /etc/fstab with target physical root mount before snapshotting VFS to disk
    {
        let new_fstab = format!(
            "# Device       Mountpoint    FStype    Options     Dump  Pass\n{}          /             legacyfs  rw,noatime  1     1\ndevfs         /dev          devfs     rw          0     0\nprocfs        /proc         procfs    rw          0     0\n",
            target.device_node()
        );
        VFS.lock().write("/etc/fstab", new_fstab.into_bytes());
        log_and_draw(surf, st, format!("[OK] Updated /etc/fstab root -> {}", target.device_node()));
    }

    // Snapshot all VFS paths & bytes so disk I/O runs without holding VFS lock
    let snapshot_entries: Vec<(String, bool, Vec<u8>)> = {
        let vfs = VFS.lock();
        let list = vfs.list_entries();
        let mut out = Vec::with_capacity(list.len());
        for (path, _, is_dir) in list {
            let data = if is_dir { Vec::new() } else { vfs.read(&path).unwrap_or_default() };
            out.push((path, is_dir, data));
        }
        out
    };
    log_and_draw(surf, st, format!("Snapshotted {} VFS entries for disk installation.", snapshot_entries.len()));

    let total_secs_512 = target.total_sectors_512();
    let (part_start_512, part_secs_512, mbr_entries) = match st.resolved_partition_span(total_secs_512) {
        Ok(v) => v,
        Err(e) => {
            log_and_draw(surf, st, format!("[ERR] Partition check failed: {}", e));
            return;
        }
    };
    let existing_boot = if st.use_whole_disk { None } else { Some(&st.mbr_raw_lba0[..]) };
    let mbr = build_mbr_table(&mbr_entries, existing_boot);

    match target {
        InstallTarget::AhciDisk { bus, dev, func, abar_phys, port, .. } => {
            unsafe { pci_enable_mmio_busmaster(bus, dev, func) };
            let Some(abar) = (unsafe { map_mmio_pages(abar_phys, 2) }) else {
                log_and_draw(surf, st, String::from("[ERR] Failed to map AHCI ABAR MMIO."));
                return;
            };
            let Some((dma_phys, dma_virt)) = alloc_dma_page() else {
                log_and_draw(surf, st, String::from("[ERR] Failed to allocate DMA bounce page."));
                return;
            };

            if let Err(e) = unsafe { ahci_write_sectors(abar, port, 0, &mbr, dma_virt, dma_phys) } {
                free_dma_page(dma_phys);
                log_and_draw(surf, st, format!("[ERR] Writing MBR LBA 0 failed: {}", e));
                return;
            }
            log_and_draw(surf, st, format!("[OK] Wrote MBR table (0x4C LegacyFS start={}, sectors={}) at LBA 0.", part_start_512, part_secs_512));

            let fs_blocks = ((part_secs_512 as u64) / 8).min(16_384).max(128) as u32;
            let blk_dev = AhciPartitionDev::from_mapped(
                abar,
                port,
                part_start_512 as u64,
                fs_blocks,
                dma_phys,
                dma_virt,
            );
            log_and_draw(surf, st, format!("Erasing & formatting LegacyFS ({} x 4 KiB blocks = {} MiB)...", fs_blocks, (fs_blocks * 4) / 1024));
            let vol = match LegacyFsVolume::mkfs(blk_dev, "LegacyOS-Root", VFS_RAM_INODES) {
                Ok(v) => v,
                Err(e) => {
                    log_and_draw(surf, st, format!("[ERR] mkfs failed: {}", e.as_str()));
                    return;
                }
            };
            let vol = match copy_vfs_into_volume(surf, st, vol, &snapshot_entries) {
                Ok(v) => v,
                Err(e) => {
                    log_and_draw(surf, st, format!("[ERR] {}", e));
                    return;
                }
            };
            let fsck = vol.fsck();
            let stats = vol.stats();
            drop(vol);
            if fsck.valid {
                crate::persist::register_mounted_target(
                    PersistTarget::Ahci {
                        abar_phys,
                        port,
                        part_start_sector: part_start_512 as u64,
                        total_blocks: fs_blocks,
                    },
                    &snapshot_entries,
                );
                st.install_ok = true;
                log_and_draw(
                    surf,
                    st,
                    format!(
                        "[OK] fsck PASSED: files={} blks={} crc_err={} | IO rd={} wr={} | Persistent Sync Active",
                        fsck.checked_files, fsck.checked_blocks, fsck.crc_mismatches, stats.read_ops, stats.write_ops
                    ),
                );
            } else {
                log_and_draw(surf, st, format!("[ERR] fsck failed: {:?}", fsck.errors.first()));
            }
        }
        InstallTarget::NvmeDisk { block_size, .. } => {
            let bs = block_size as u64;
            let secs_per_blk = (bs / 512).max(1);
            let part_start = (part_start_512 as u64 + secs_per_blk - 1) / secs_per_blk;
            let mut lba0 = vec![0u8; block_size as usize];
            lba0[..512].copy_from_slice(&mbr);
            if let Err(e) = crate::nvme::write(0, &lba0).and_then(|_| crate::nvme::flush()) {
                log_and_draw(surf, st, format!("[ERR] NVMe MBR write failed: {:?}", e));
                return;
            }
            log_and_draw(surf, st, format!("[OK] Wrote MBR at NVMe LBA 0 (start={}, secs={}).", part_start, part_secs_512));

            let fs_blocks = (((part_secs_512 as u64) * 512) / (BLOCK_SIZE as u64)).min(16_384).max(128) as u32;
            let blk_dev = NvmePartitionDev::new(part_start, block_size, fs_blocks);
            log_and_draw(surf, st, format!("Erasing & formatting NVMe LegacyFS ({} x 4 KiB blocks = {} MiB)...", fs_blocks, (fs_blocks * 4) / 1024));
            let vol = match LegacyFsVolume::mkfs(blk_dev, "LegacyOS-Root", VFS_RAM_INODES) {
                Ok(v) => v,
                Err(e) => {
                    log_and_draw(surf, st, format!("[ERR] NVMe mkfs failed: {}", e.as_str()));
                    return;
                }
            };
            let vol = match copy_vfs_into_volume(surf, st, vol, &snapshot_entries) {
                Ok(v) => v,
                Err(e) => {
                    log_and_draw(surf, st, format!("[ERR] {}", e));
                    return;
                }
            };
            let _ = crate::nvme::flush();
            let fsck = vol.fsck();
            let stats = vol.stats();
            drop(vol);
            if fsck.valid {
                crate::persist::register_mounted_target(
                    PersistTarget::Nvme {
                        part_start_lba: part_start,
                        ns_block_size: block_size,
                        total_blocks: fs_blocks,
                    },
                    &snapshot_entries,
                );
                st.install_ok = true;
                log_and_draw(
                    surf,
                    st,
                    format!(
                        "[OK] NVMe fsck PASSED: files={} blks={} crc_err={} | IO rd={} wr={} | Persistent Sync Active",
                        fsck.checked_files, fsck.checked_blocks, fsck.crc_mismatches, stats.read_ops, stats.write_ops
                    ),
                );
            } else {
                log_and_draw(surf, st, format!("[ERR] NVMe fsck failed: {:?}", fsck.errors.first()));
            }
        }
        InstallTarget::AtaDisk { io_base, slave, .. } => {
            if let Err(e) = unsafe { ata_write_sectors(io_base, slave, 0, &mbr) } {
                log_and_draw(surf, st, format!("[ERR] ATA MBR LBA 0 write failed: {}", e));
                return;
            }
            log_and_draw(surf, st, format!("[OK] Wrote MBR at ATA LBA 0 (start={}, sectors={}).", part_start_512, part_secs_512));

            let fs_blocks = ((part_secs_512 as u64) / 8).min(16_384).max(128) as u32;
            let blk_dev = AtaPartitionDev::new(io_base, slave, part_start_512 as u64, fs_blocks);
            log_and_draw(surf, st, format!("Erasing & formatting ATA LegacyFS ({} x 4 KiB blocks = {} MiB)...", fs_blocks, (fs_blocks * 4) / 1024));
            let vol = match LegacyFsVolume::mkfs(blk_dev, "LegacyOS-Root", VFS_RAM_INODES) {
                Ok(v) => v,
                Err(e) => {
                    log_and_draw(surf, st, format!("[ERR] ATA mkfs failed: {}", e.as_str()));
                    return;
                }
            };
            let vol = match copy_vfs_into_volume(surf, st, vol, &snapshot_entries) {
                Ok(v) => v,
                Err(e) => {
                    log_and_draw(surf, st, format!("[ERR] {}", e));
                    return;
                }
            };
            let fsck = vol.fsck();
            let stats = vol.stats();
            drop(vol);
            if fsck.valid {
                crate::persist::register_mounted_target(
                    PersistTarget::Ata {
                        io_base,
                        slave,
                        part_start_sector: part_start_512 as u64,
                        total_blocks: fs_blocks,
                    },
                    &snapshot_entries,
                );
                st.install_ok = true;
                log_and_draw(
                    surf,
                    st,
                    format!(
                        "[OK] ATA fsck PASSED: files={} blks={} crc_err={} | IO rd={} wr={} | Persistent Sync Active",
                        fsck.checked_files, fsck.checked_blocks, fsck.crc_mismatches, stats.read_ops, stats.write_ops
                    ),
                );
            } else {
                log_and_draw(surf, st, format!("[ERR] ATA fsck failed: {:?}", fsck.errors.first()));
            }
        }
        InstallTarget::RamOnly => {}
    }
}

#[derive(Clone, Copy)]
enum ClickTarget {
    Focus(usize),
    Activate(usize),
    Confirm(usize),
}

fn btn_rect(x: usize, y: usize, label: &str) -> (UiRect, usize) {
    let bw = label.len() * CELL_W + 16;
    let bh = CELL_H + 8;
    (UiRect::new(x, y, bw, bh), bw)
}

fn rect_has(r: UiRect, mx: usize, my: usize) -> bool {
    mx >= r.x && mx < r.x + r.w && my >= r.y && my < r.y + r.h
}

fn hit_test_wizard(surf: &SurfaceDesc, st: &WizardState, mx: usize, my: usize) -> Option<ClickTarget> {
    let lay = compute_layout(surf);
    let x = lay.cx;
    let mut y = lay.cy;
    let by = lay.dlg.y + lay.dlg.h - 76;
    let input_h = CELL_H + 6;

    match st.step {
        0 => {
            let (r0, w0) = btn_rect(x, by, "Continue ->");
            let (r1, w1) = btn_rect(x + w0 + 14, by, "Probe Network / DHCP");
            let (r2, _) = btn_rect(x + w0 + w1 + 28, by, "Exit Installer");
            if rect_has(r0, mx, my) { return Some(ClickTarget::Activate(0)); }
            if rect_has(r1, mx, my) { return Some(ClickTarget::Activate(1)); }
            if rect_has(r2, mx, my) { return Some(ClickTarget::Activate(2)); }
        }
        1 => {
            y += 24;
            for i in 0..KEYMAPS.len() {
                if rect_has(UiRect::new(x, y, lay.cw, 26), mx, my) {
                    return Some(ClickTarget::Activate(i));
                }
                y += 30;
            }
            y += 30;
            if rect_has(UiRect::new(x, y, lay.cw, input_h), mx, my) {
                return Some(ClickTarget::Focus(KEYMAPS.len()));
            }
            let (r0, w0) = btn_rect(x, by, "<- Back");
            let (r1, _) = btn_rect(x + w0 + 14, by, "Next: Timezone ->");
            if rect_has(r0, mx, my) { return Some(ClickTarget::Activate(KEYMAPS.len() + 1)); }
            if rect_has(r1, mx, my) { return Some(ClickTarget::Activate(KEYMAPS.len() + 2)); }
        }
        2 => {
            let tz_count = TIMEZONES.len();
            y += 22;
            for i in 0..tz_count {
                if rect_has(UiRect::new(x, y, lay.cw, 22), mx, my) {
                    return Some(ClickTarget::Activate(i));
                }
                y += 23;
            }
            y += 8;
            let (rs, w_sntp) = btn_rect(x, y, "Sync Clock via SNTP (pool.ntp.org)");
            if rect_has(rs, mx, my) { return Some(ClickTarget::Activate(tz_count)); }
            let _ = w_sntp;
            y += 32;
            let in_x = x + 310;
            let in_w = lay.cw.saturating_sub(420).max(160);
            if rect_has(UiRect::new(in_x, y, in_w, input_h), mx, my) {
                return Some(ClickTarget::Focus(tz_count + 1));
            }
            let (rw, _) = btn_rect(in_x + in_w + 10, y - 1, "Write RTC");
            if rect_has(rw, mx, my) { return Some(ClickTarget::Activate(tz_count + 2)); }
            let (r0, w0) = btn_rect(x, by, "<- Back");
            let (r1, _) = btn_rect(x + w0 + 14, by, "Next: Identity ->");
            if rect_has(r0, mx, my) { return Some(ClickTarget::Activate(tz_count + 3)); }
            if rect_has(r1, mx, my) { return Some(ClickTarget::Activate(tz_count + 4)); }
        }
        3 => {
            y += 28;
            if rect_has(UiRect::new(x + 210, y, lay.cw.saturating_sub(210), input_h), mx, my) {
                return Some(ClickTarget::Focus(0));
            }
            y += 34;
            if rect_has(UiRect::new(x, y, lay.cw, 26), mx, my) {
                return Some(ClickTarget::Activate(1));
            }
            y += 34;
            if rect_has(UiRect::new(x + 210, y, lay.cw.saturating_sub(210), input_h), mx, my) {
                return Some(ClickTarget::Focus(2));
            }
            y += 32;
            if rect_has(UiRect::new(x + 210, y, lay.cw.saturating_sub(210), input_h), mx, my) {
                return Some(ClickTarget::Focus(3));
            }
            y += 32;
            if rect_has(UiRect::new(x + 210, y, lay.cw.saturating_sub(210), input_h), mx, my) {
                return Some(ClickTarget::Focus(4));
            }
            y += 38;
            if rect_has(UiRect::new(x, y, lay.cw, 26), mx, my) {
                return Some(ClickTarget::Activate(5));
            }
            let (r0, w0) = btn_rect(x, by, "<- Back");
            let (r1, _) = btn_rect(x + w0 + 14, by, "Next: Target Disk ->");
            if rect_has(r0, mx, my) { return Some(ClickTarget::Activate(6)); }
            if rect_has(r1, mx, my) { return Some(ClickTarget::Activate(7)); }
        }
        _ => match st.phase {
            InstallPhase::Select => {
                y += 22;
                let tc = st.targets.len();
                for i in 0..tc {
                    if rect_has(UiRect::new(x, y, lay.cw, 24), mx, my) {
                        return Some(ClickTarget::Activate(i));
                    }
                    y += 26;
                }
                y += 6;
                if st.targets[st.selected_target].is_physical_disk() {
                    let mode_label = if st.use_whole_disk {
                        "Mode: Whole Disk (Erase & 1x 0x4C LegacyFS)"
                    } else {
                        "Mode: Custom MBR Partition (Format Selected Slot)"
                    };
                    let (rm, wm) = btn_rect(x, y, mode_label);
                    let (rr, _) = btn_rect(x + wm + 10, y, "Re-read MBR");
                    if rect_has(rm, mx, my) { return Some(ClickTarget::Activate(tc)); }
                    if rect_has(rr, mx, my) { return Some(ClickTarget::Activate(tc + 1)); }
                    y += 28;
                    for slot in 0..4usize {
                        if rect_has(UiRect::new(x, y, lay.cw, 20), mx, my) {
                            return Some(ClickTarget::Activate(tc + 2 + slot));
                        }
                        y += 22;
                    }
                    y += 6;
                    if rect_has(UiRect::new(x + 76, y, 72, input_h), mx, my) {
                        return Some(ClickTarget::Focus(tc + 6));
                    }
                    let (ra, w_add) = btn_rect(x + 156, y, "+ New 0x4C Part");
                    let (rb, w_boot) = btn_rect(x + 156 + w_add + 8, y, "Boot *");
                    let (rd, _) = btn_rect(x + 156 + w_add + w_boot + 16, y, "Del Slot");
                    if rect_has(ra, mx, my) { return Some(ClickTarget::Activate(tc + 7)); }
                    if rect_has(rb, mx, my) { return Some(ClickTarget::Activate(tc + 8)); }
                    if rect_has(rd, mx, my) { return Some(ClickTarget::Activate(tc + 9)); }
                }
                let (r0, w0) = btn_rect(x, by, "<- Back");
                let (r1, _) = btn_rect(x + w0 + 14, by, "Install LegacyOS");
                if rect_has(r0, mx, my) { return Some(ClickTarget::Activate(tc + 10)); }
                if rect_has(r1, mx, my) { return Some(ClickTarget::Activate(tc + 11)); }
            }
            InstallPhase::ConfirmErase => {
                if rect_has(UiRect::new(x + 216, y + 120, 180, input_h), mx, my) {
                    return Some(ClickTarget::Confirm(0));
                }
                let (r0, w0) = btn_rect(x, by, "CONFIRM ERASE & INSTALL");
                let (r1, _) = btn_rect(x + w0 + 14, by, "Cancel");
                if rect_has(r0, mx, my) { return Some(ClickTarget::Confirm(1)); }
                if rect_has(r1, mx, my) { return Some(ClickTarget::Confirm(2)); }
            }
            InstallPhase::Done => {
                let (r0, w0) = btn_rect(x, by, "Return to Shell");
                let (r1, _) = btn_rect(x + w0 + 14, by, "Reboot Machine");
                if rect_has(r0, mx, my) { return Some(ClickTarget::Confirm(0)); }
                if rect_has(r1, mx, my) { return Some(ClickTarget::Confirm(1)); }
            }
        },
    }
    None
}

fn activate_step(
    surf: &SurfaceDesc,
    st: &mut WizardState,
    session: &mut SessionContext,
    tsc_mhz: u32,
    advance_focus: bool,
    mouse: Option<(i64, i64)>,
) -> bool {
    let km_len = KEYMAPS.len();
    let tz_len = TIMEZONES.len();
    match st.step {
        0 => match st.focus {
            0 => {
                st.step = 1;
                st.focus = st.keymap_idx;
            }
            1 => {
                st.net_status = String::from("Probing NIC & requesting DHCP...");
                render_wizard(surf, st, mouse);
                st.net_status = match crate::net::ensure_online(tsc_mhz) {
                    Ok(s) if s.ip != [0; 4] => format!(
                        "{} ({}) UP - {}",
                        s.ifname,
                        s.driver_name,
                        crate::net::format_ipv4(s.ip)
                    ),
                    Ok(s) => format!(
                        "{} ({}) link={} (no DHCP lease)",
                        s.ifname,
                        s.driver_name,
                        if s.link_up { "UP" } else { "DOWN" }
                    ),
                    Err(e) => format!("ERR: {}", e),
                };
            }
            _ => return true,
        },
        1 => {
            if st.focus < km_len {
                st.keymap_idx = st.focus;
                let _ = set_keymap(KEYMAPS[st.keymap_idx].0);
                if advance_focus {
                    st.focus = km_len + 2;
                }
            } else if st.focus == km_len + 1 {
                st.step = 0;
                st.focus = 0;
            } else if st.focus == km_len + 2 {
                st.step = 2;
                st.focus = st.tz_idx;
            }
        }
        2 => {
            let manual_idx = tz_len + 1;
            if st.focus < tz_len {
                st.tz_idx = st.focus;
                if advance_focus {
                    st.focus = tz_len + 4;
                }
            } else if st.focus == tz_len {
                st.clock_status = String::from("Syncing via SNTP (pool.ntp.org:123)...");
                st.clock_ok = true;
                render_wizard(surf, st, mouse);
                let res = crate::net::sntp_sync_utc("pool.ntp.org", tsc_mhz)
                    .or_else(|_| crate::net::sntp_sync_utc("time.cloudflare.com", tsc_mhz));
                match res {
                    Ok((unix, srv_ip)) => {
                        let utc = unix_secs_to_rtc(unix);
                        match write_cmos_rtc(utc) {
                            Ok(()) => {
                                st.manual_dt = format!(
                                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                                    utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second
                                );
                                st.clock_ok = true;
                                st.clock_status = format!(
                                    "[OK] Synced from {} & wrote CMOS RTC",
                                    crate::net::format_ipv4(srv_ip)
                                );
                            }
                            Err(e) => {
                                st.clock_ok = false;
                                st.clock_status = format!("RTC write error: {}", e);
                            }
                        }
                    }
                    Err(e) => {
                        st.clock_ok = false;
                        st.clock_status = e;
                    }
                }
            } else if st.focus == manual_idx || st.focus == tz_len + 2 {
                match parse_utc_datetime(&st.manual_dt).and_then(write_cmos_rtc) {
                    Ok(()) => {
                        st.clock_ok = true;
                        st.clock_status = String::from("[OK] Manual UTC time written to CMOS RTC.");
                    }
                    Err(e) => {
                        st.clock_ok = false;
                        st.clock_status = String::from(e);
                    }
                }
            } else if st.focus == tz_len + 3 {
                st.step = 1;
                st.focus = st.keymap_idx;
            } else if st.focus == tz_len + 4 {
                st.step = 3;
                st.focus = 0;
            }
        }
        3 => match st.focus {
            1 => st.create_user = !st.create_user,
            5 => st.auto_start_de = !st.auto_start_de,
            6 => {
                st.step = 2;
                st.focus = st.tz_idx;
            }
            7 => {
                if validate_identity(st) {
                    st.step = 4;
                    st.phase = InstallPhase::Select;
                    st.focus = st.selected_target;
                }
            }
            0 | 2 | 3 | 4 if advance_focus => st.focus += 1,
            _ => {}
        },
        _ => match st.phase {
            InstallPhase::Select => {
                let tc = st.targets.len();
                if st.focus < tc {
                    if st.selected_target != st.focus {
                        st.selected_target = st.focus;
                        st.load_selected_disk_mbr();
                    }
                    if advance_focus {
                        st.focus = tc + 11;
                    }
                } else if st.focus == tc {
                    st.use_whole_disk = !st.use_whole_disk;
                } else if st.focus == tc + 1 {
                    st.load_selected_disk_mbr();
                } else if st.focus >= tc + 2 && st.focus < tc + 6 {
                    st.selected_part = st.focus - (tc + 2);
                    st.use_whole_disk = false;
                } else if st.focus == tc + 7 {
                    st.add_partition_in_slot(st.selected_part);
                } else if st.focus == tc + 8 {
                    let s = st.selected_part;
                    if !st.mbr_entries[s].is_empty() {
                        st.mbr_entries[s].bootable = !st.mbr_entries[s].bootable;
                        st.use_whole_disk = false;
                    }
                } else if st.focus == tc + 9 {
                    let s = st.selected_part;
                    st.mbr_entries[s] = MbrEntry::default();
                    st.part_msg = format!("Cleared MBR Slot {}.", s + 1);
                } else if st.focus == tc + 10 {
                    st.step = 3;
                    st.focus = 0;
                } else if st.focus == tc + 11 {
                    let tgt = st.targets[st.selected_target].clone();
                    if tgt.is_physical_disk() {
                        match st.resolved_partition_span(tgt.total_sectors_512()) {
                            Ok(_) => {
                                st.part_msg.clear();
                                st.erase_confirm_input.clear();
                                st.erase_err.clear();
                                st.phase = InstallPhase::ConfirmErase;
                                st.confirm_focus = 0; // focus the ERASE input box
                            }
                            Err(e) => {
                                st.part_msg = format!("[ERR] {}", e);
                            }
                        }
                    } else {
                        execute_install(surf, st, session);
                    }
                }
            }
            InstallPhase::ConfirmErase => {
                if st.confirm_focus == 0 || st.confirm_focus == 1 {
                    if st.erase_confirm_input.trim() == "ERASE" {
                        execute_install(surf, st, session);
                    } else {
                        st.erase_err = String::from("[ERR] Type ERASE in uppercase to confirm wiping the disk!");
                    }
                } else {
                    st.phase = InstallPhase::Select;
                }
            }
            InstallPhase::Done => {
                if st.confirm_focus == 0 {
                    return true;
                } else {
                    let _ = crate::persist::sync_vfs();
                    reboot_8042();
                }
            }
        },
    }
    false
}

/// Launches the interactive full-screen BSD-style LegacyOS installer TUI (`install`).
pub fn run_install_tui(_rsdp_addr: usize, tsc_mhz: u32, session: &mut SessionContext) {
    let Some(geom) = gfx::geometry() else {
        crate::kprintln!("[install] 32-bpp framebuffer required for interactive installer TUI.");
        return;
    };
    if geom.bpp < 32 {
        crate::kprintln!("[install] Requires 32-bpp framebuffer.");
        return;
    }

    let surf = SurfaceDesc {
        ptr: geom.addr as *mut u32,
        width: geom.width,
        height: geom.height,
        pitch_pixels: geom.pitch_bytes / 4,
    };

    let was_raw = is_raw_key_mode();
    set_raw_key_mode(false);
    drain_input_buffers();
    clamp_mouse_bounds(geom.width as i64, geom.height as i64);
    fb_console::mark_tui_framebuffer_used();

    let mut st = WizardState::new();
    let km_len = KEYMAPS.len();
    let tz_len = TIMEZONES.len();
    let (mut mx, mut my, _, _) = mouse_snapshot();
    let mut dirty = true;

    loop {
        if dirty {
            render_wizard(&surf, &st, Some((mx, my)));
            dirty = false;
        }

        let mut handled_any = false;
        while let Some(ev) = pop_key_event() {
            handled_any = true;
            dirty = true;
            if ev == KEY_ESC || ev == KEY_CTRL_C {
                if st.step == 4 && st.phase == InstallPhase::ConfirmErase {
                    st.phase = InstallPhase::Select;
                    continue;
                }
                set_raw_key_mode(was_raw);
                drain_input_buffers();
                fb_console::restore_console_view();
                return;
            }

            match st.step {
                0 => {
                    let max_f = 2usize;
                    match ev {
                        KEY_UP | KEY_LEFT => st.focus = st.focus.saturating_sub(1),
                        KEY_DOWN | KEY_RIGHT | KEY_TAB => st.focus = (st.focus + 1) % (max_f + 1),
                        b'\n' | b' ' => {
                            if activate_step(&surf, &mut st, session, tsc_mhz, ev == b'\n', Some((mx, my))) {
                                set_raw_key_mode(was_raw);
                                drain_input_buffers();
                                fb_console::restore_console_view();
                                return;
                            }
                        }
                        _ => {}
                    }
                }
                1 => {
                    let max_f = km_len + 2;
                    match ev {
                        KEY_UP => st.focus = st.focus.saturating_sub(1),
                        KEY_DOWN | KEY_TAB => st.focus = (st.focus + 1) % (max_f + 1),
                        KEY_LEFT if st.focus > km_len => st.focus -= 1,
                        KEY_RIGHT if st.focus > km_len && st.focus < max_f => st.focus += 1,
                        b'\x08' if st.focus == km_len => {
                            st.keymap_test.pop();
                        }
                        c if st.focus == km_len && (0x20..=0x7E).contains(&c) => {
                            if st.keymap_test.len() < 42 {
                                st.keymap_test.push(c as char);
                            }
                        }
                        b'\n' | b' ' => {
                            let _ = activate_step(&surf, &mut st, session, tsc_mhz, ev == b'\n', Some((mx, my)));
                        }
                        _ => {}
                    }
                }
                2 => {
                    let max_f = tz_len + 4;
                    let manual_idx = tz_len + 1;
                    match ev {
                        KEY_UP => st.focus = st.focus.saturating_sub(1),
                        KEY_DOWN | KEY_TAB => st.focus = (st.focus + 1) % (max_f + 1),
                        KEY_LEFT if st.focus >= tz_len + 3 => st.focus -= 1,
                        KEY_RIGHT if st.focus >= tz_len + 3 && st.focus < max_f => st.focus += 1,
                        b'\x08' if st.focus == manual_idx => {
                            st.manual_dt.pop();
                        }
                        c if st.focus == manual_idx && (0x20..=0x7E).contains(&c) => {
                            if st.manual_dt.len() < 24 {
                                st.manual_dt.push(c as char);
                            }
                        }
                        b'\n' | b' ' => {
                            let _ = activate_step(&surf, &mut st, session, tsc_mhz, ev == b'\n', Some((mx, my)));
                        }
                        _ => {}
                    }
                }
                3 => {
                    let max_f = 7usize;
                    let text_field = matches!(st.focus, 0 | 2 | 3 | 4);
                    match ev {
                        KEY_UP => st.focus = st.focus.saturating_sub(1),
                        KEY_DOWN | KEY_TAB => st.focus = (st.focus + 1) % (max_f + 1),
                        KEY_LEFT if st.focus == 7 => st.focus = 6,
                        KEY_RIGHT if st.focus == 6 => st.focus = 7,
                        b'\x08' if text_field => {
                            let target = match st.focus {
                                0 => &mut st.hostname,
                                2 => &mut st.full_name,
                                3 => &mut st.username,
                                _ => &mut st.password,
                            };
                            target.pop();
                        }
                        c if text_field && (0x20..=0x7E).contains(&c) => {
                            let target = match st.focus {
                                0 => &mut st.hostname,
                                2 => &mut st.full_name,
                                3 => &mut st.username,
                                _ => &mut st.password,
                            };
                            if target.len() < 32 {
                                target.push(c as char);
                            }
                        }
                        b'\n' | b' ' => {
                            let _ = activate_step(&surf, &mut st, session, tsc_mhz, ev == b'\n', Some((mx, my)));
                        }
                        _ => {}
                    }
                }
                _ => match st.phase {
                    InstallPhase::Select => {
                        let tc = st.targets.len();
                        let max_f = tc + 11;
                        let part_input = st.focus == tc + 6;
                        match ev {
                            KEY_UP => st.focus = st.focus.saturating_sub(1),
                            KEY_DOWN | KEY_TAB => st.focus = (st.focus + 1) % (max_f + 1),
                            KEY_LEFT if st.focus == tc + 11 => st.focus = tc + 10,
                            KEY_RIGHT if st.focus == tc + 10 => st.focus = tc + 11,
                            b'\x08' if part_input => {
                                st.new_part_mib.pop();
                            }
                            c if part_input && c.is_ascii_digit() => {
                                if st.new_part_mib.len() < 7 {
                                    st.new_part_mib.push(c as char);
                                }
                            }
                            b'\n' | b' ' => {
                                let _ = activate_step(&surf, &mut st, session, tsc_mhz, ev == b'\n', Some((mx, my)));
                            }
                            _ => {}
                        }
                    }
                    InstallPhase::ConfirmErase => match ev {
                        KEY_LEFT | KEY_UP => st.confirm_focus = st.confirm_focus.saturating_sub(1),
                        KEY_RIGHT | KEY_DOWN | KEY_TAB => st.confirm_focus = (st.confirm_focus + 1) % 3,
                        b'\x08' if st.confirm_focus == 0 => {
                            st.erase_confirm_input.pop();
                            st.erase_err.clear();
                        }
                        c if st.confirm_focus == 0 && (0x20..=0x7E).contains(&c) => {
                            if st.erase_confirm_input.len() < 12 {
                                st.erase_confirm_input.push(c as char);
                                st.erase_err.clear();
                            }
                        }
                        b'\n' | b' ' => {
                            if activate_step(&surf, &mut st, session, tsc_mhz, true, Some((mx, my))) {
                                set_raw_key_mode(was_raw);
                                drain_input_buffers();
                                fb_console::restore_console_view();
                                return;
                            }
                        }
                        _ => {}
                    },
                    InstallPhase::Done => match ev {
                        KEY_LEFT | KEY_UP => st.confirm_focus = 0,
                        KEY_RIGHT | KEY_DOWN | KEY_TAB => st.confirm_focus = 1 - st.confirm_focus,
                        b'\n' | b' ' => {
                            if activate_step(&surf, &mut st, session, tsc_mhz, true, Some((mx, my))) {
                                set_raw_key_mode(was_raw);
                                drain_input_buffers();
                                fb_console::restore_console_view();
                                return;
                            }
                        }
                        _ => {}
                    },
                },
            }
        }

        let (nx, ny, _, _) = mouse_snapshot();
        if (nx, ny) != (mx, my) {
            mx = nx;
            my = ny;
            dirty = true;
            handled_any = true;
        }

        let scroll = take_mouse_scroll();
        if scroll != 0 {
            handled_any = true;
            dirty = true;
            if st.step == 2 {
                if scroll > 0 {
                    st.tz_idx = (st.tz_idx + 1).min(tz_len - 1);
                } else {
                    st.tz_idx = st.tz_idx.saturating_sub(1);
                }
                st.focus = st.tz_idx;
            } else if st.step == 1 {
                if scroll > 0 {
                    st.keymap_idx = (st.keymap_idx + 1).min(km_len - 1);
                } else {
                    st.keymap_idx = st.keymap_idx.saturating_sub(1);
                }
                let _ = set_keymap(KEYMAPS[st.keymap_idx].0);
                st.focus = st.keymap_idx;
            }
        }

        let (pressed, _) = take_mouse_edges();
        if (pressed & 1) != 0 {
            handled_any = true;
            dirty = true;
            if let Some(hit) = hit_test_wizard(&surf, &st, mx.max(0) as usize, my.max(0) as usize) {
                match hit {
                    ClickTarget::Focus(idx) => {
                        st.focus = idx;
                    }
                    ClickTarget::Activate(idx) => {
                        st.focus = idx;
                        if activate_step(&surf, &mut st, session, tsc_mhz, false, Some((mx, my))) {
                            break;
                        }
                    }
                    ClickTarget::Confirm(idx) => {
                        st.confirm_focus = idx;
                        if activate_step(&surf, &mut st, session, tsc_mhz, false, Some((mx, my))) {
                            break;
                        }
                    }
                }
            }
        }

        if !handled_any {
            x86_64::instructions::hlt();
        }
    }

    set_raw_key_mode(was_raw);
    drain_input_buffers();
    fb_console::restore_console_view();
}

/// Resolves the active integer timezone offset from `/etc/rc.conf` (`tz_offset` or `timezone`).
pub fn active_tz_hours() -> (i32, String) {
    let rc = VFS
        .lock()
        .read("/etc/rc.conf")
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    let tz_name = get_kv_value(&rc, "timezone").unwrap_or_else(|| String::from("UTC"));
    if let Some(off) = get_kv_value(&rc, "tz_offset").and_then(|s| s.trim().parse::<i32>().ok()) {
        return (off, tz_name);
    }
    if let Some(z) = find_timezone(&tz_name) {
        return (z.offset_hours, String::from(z.id));
    }
    (0, String::from("UTC"))
}
