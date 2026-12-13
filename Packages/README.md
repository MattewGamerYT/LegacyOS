# LegacyOS Driver & System Packages (`Packages/`)

Each subdirectory here is a standalone Rust `#![no_std]` library or hardware driver compiled for `x86_64-unknown-none`, wrapped into a native `.kl` (`LXKL`) or `.ex` (`LXEX`) binary, and distributed as a checksummed `.rpkg` (`RPKG`) archive in `Packages/dist/`.

| Package Crate | Output `.rpkg` | Installed Payload | Target Subsystem / Hardware |
| --- | --- | --- | --- |
| `legacy-pkg-base` | `core-kernel-base.rpkg` | `/lib/liblegacy_core.kl`, 8 `/bin/*.ex` | Core ABI, init/sysinfo/uptime/calc binaries & `/etc/*` |
| `legacy-lib-bsd` | `lib-legacy-bsd.rpkg` | `/lib/libbsd_compat.kl` | BSD errno, `strlcpy`, sysctl MIBs & ring buffers |
| `legacy-lib-cfg` | `lib-legacy-cfg.rpkg` | `/lib/liblegacy_cfg.kl` | `/etc/rc.conf`, `/etc/sysctl.conf`, `/etc/download-repo.xml` |
| `legacy-lib-sys` | `lib-legacy-sys.rpkg` | `/lib/liblegacy_sys.kl` | `.ex` Runtime ABI & task scheduling descriptors |
| `legacy-lib-gfx` | `lib-legacy-gfx.rpkg` | `/lib/liblegacy_gfx.kl` | 64-bit ARGB8888 blitter, fast RAM fills & circles |
| `legacy-lib-ui` | `lib-legacy-ui.rpkg` | `/lib/liblegacy_ui.kl` | Theme presets (`legacy-vt`, `amber`, `nord`, etc.) & chrome |
| `legacy-lib-tui` | `lib-legacy-tui.rpkg` | `/lib/liblegacy_tui.kl` | Framebuffer full-screen editor text buffer |
| `legacy-lib-vulkan` | `lib-legacy-vulkan.rpkg` | `/lib/libvulkan_icd.kl` | Vulkan 1.3 Loader ABI, SPIR-V validator & raster fallback |
| `legacy-lib-net` | `lib-legacy-net.rpkg` | `/lib/liblegacy_net.kl` | Zero-copy Ethernet II, ARP, IPv4 & RFC 1071 checksums |
| `legacy-lib-fs` | `lib-legacy-fs.rpkg` | `/lib/liblegacy_fs.kl` | GPT (`EFI PART`) & FAT32 BPB storage parser |
| `legacy-lib-elf` | `lib-legacy-elf.rpkg` | `/lib/liblegacy_elf.kl` | x86_64 ELF64 header & `PT_LOAD` segment loader bridge |
| `legacy-lib-auth` | `lib-legacy-auth.rpkg` | `/lib/liblegacy_auth.kl` | `/etc/passwd`, salted shadow hashes, admin & root RBAC |
| `legacy-lib-wm` | `lib-legacy-wm.rpkg` | `/lib/liblegacy_wm.kl` | DirtyRect cursor acceleration, dock layout & WM chrome |
| `legacy-lib-audio` | `lib-legacy-audio.kl` | `/lib/liblegacy_audio.kl` | Duration parser (`5s`/`500ms`), tone synth & boot chime |
| `legacy-lib-archive` | `lib-legacy-archive.rpkg` | `/lib/liblegacy_archive.kl` | IEEE 802.3 CRC-32 & POSIX `ustar` tar header checksums |
| `legacy-drv-e1000` | `driver-e1000-nic.rpkg` | `/lib/drv_e1000.kl` | Intel 82540EM/82545EM Gigabit NIC |
| `legacy-drv-ahci` | `driver-ahci-sata.rpkg` | `/lib/drv_ahci.kl` | AHCI SATA Storage Controllers |
| `legacy-drv-ata` | `driver-ata-pio.rpkg` | `/lib/drv_ata.kl` | Legacy IDE / ATA PIO IDENTIFY & fallback storage |
| `legacy-drv-nvme` | `driver-nvme-pcie.rpkg` | `/lib/drv_nvme.kl` | NVMe PCIe Gen3/Gen4 Storage Controllers |
| `legacy-drv-hda` | `driver-hda-audio.rpkg` | `/lib/drv_hda.kl` | Intel/AMD High Definition Audio (HDA) |
| `legacy-drv-hdmi` | `driver-hdmi-display.rpkg` | `/lib/drv_hdmi.kl` | EDID 1.4, CTA-861 HDMI VSDB & AMD GPU HDMI Audio |
| `legacy-drv-xhci` | `driver-xhci-usb.rpkg` | `/lib/drv_xhci.kl` | USB 3.0 / 3.1 xHCI Host Controllers |
| `legacy-drv-usb-legacy` | `driver-usb-legacy.rpkg` | `/lib/drv_usb_legacy.kl` | UHCI / OHCI / EHCI USB 1.0–2.0 Host Controllers |
| `legacy-drv-ps2` | `driver-ps2-hid.rpkg` | `/lib/drv_ps2.kl` | i8042 PS/2 Keyboard & IRQ12 Mouse HID decoder |
| `legacy-drv-pcspkr` | `driver-pcspkr-beep.rpkg` | `/lib/drv_pcspkr.kl` | PIT Channel 2 (`0x42`/`0x61`) speaker tone generator |
| `legacy-drv-rtc` | `driver-cmos-rtc.rpkg` | `/lib/drv_rtc.kl` | CMOS MC146818 (`0x70`/`0x71`) BCD clock driver |
| `legacy-drv-vbox` | `driver-vbox-guest.rpkg` | `/lib/drv_vbox.kl` | Oracle VirtualBox VMMDev & VMSVGA |
| `legacy-drv-amdgpu` | `driver-amdgpu-probe.rpkg` | `/lib/drv_amdgpu.kl` | AMD RX 5500 XT (Navi 14) & Ryzen 4750G Vega |
| `legacy-drv-nvidia` | `driver-nvidia-gpu.rpkg` | `/lib/drv_nvidia.kl` | NVIDIA GeForce/RTX PCI & `NV_PMC_BOOT_0` probe |
| `legacy-drv-generic` | `driver-generic-pc.rpkg` | `/lib/drv_generic.kl` | Universal x86_64 PCI class fallback driver |
| `legacy-drv-virtio` | `driver-virtio-pci.rpkg` | `/lib/drv_virtio.kl` | VirtIO PCI Network, Block & GPU devices |
| `legacy-drv-acpi-ec` | `driver-acpi-ec.rpkg` | `/lib/drv_acpi_ec.kl` | ACPI SMBus & thermal controller probe |
