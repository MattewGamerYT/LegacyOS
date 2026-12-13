# LegacyOS Kernel (`x86_64` Native · Rust · MIT License)

Phase 1 (Kernel-First Architecture + In-OS Customizer) for **LegacyOS**.

## Formats
- **`.ex` (`LXEX`)**: Native x86_64 LegacyOS executable format (`/bin/init.ex`, `/bin/hello.ex`, `/bin/ticks.ex`, `/bin/memfree.ex`, `/bin/bench.ex`, `/bin/sysinfo.ex`, `/bin/uptime.ex`, `/bin/calc.ex`) executed via kernel NX-cleared page slot & `LegacyRuntimeApi`
- **`.kl` (`LXKL`)**: Native x86_64 LegacyOS shared / kernel library with symbol exports
- **`.rpkg` (`RPKG`)**: Native LegacyOS package archive carrying `.ex`, `.kl`, and `/etc/*` configs with FNV-1a integrity verification

## Hardware Auto-Detection & Driver Stack
- Automatically detects **Oracle VirtualBox**, **AMD Bare-Metal Build (Zen + RDNA/Vega optimized)**, **NVIDIA Desktop (GeForce/RTX probe + GOP)**, and **Generic x86_64 PC**
- **Full USB 1.0 / 1.1 / 2.0 / 3.0 / 3.1**: UHCI (`0C:03:00`), OHCI (`0C:03:10`), EHCI (`0C:03:20`), and xHCI (`0C:03:30`) with `xECP` protocol walker (`usb`, `lsusb`, `xhci`)

## Accounts, Startup CLI & Desktop Environment (`startde`)
- **Startup CLI (`vt0` Boot Console)**: Kernel heap initializes before GOP framebuffer setup with allocation-free `fb_console::init`, clean i8042 IRQ1/12 drain, and calibrated PS/2 1:1 mouse Y-axis so CLI and pointer input work cleanly
- **`fetchy`**: Built-in fastfetch-style system & hardware inspector displaying CPU, GPU/Vulkan, Display, Audio stack, Network status, RAM, heap, USB stack, `.rpkg`/`.kl` counts, active profile, theme, and uptime
- **Internet & Audio Hardware Stack**: `netcheck` (`internet`) verifies NIC link/duplex + live e1000 gateway ARP TX/RX roundtrip; `beep <time> [hz]` (e.g. `beep 5s`) drives Intel/AMD HD Audio (CORB/RIRB + 48kHz BDL DMA), ICH AC97 PCM DMA, and PIT Channel 2 speaker audio simultaneously
- **Users & RBAC**: `create user`, `create user --admin`, `user --log-in "u" "p"`, `user --log-in --root "u" "p"`, `user --log-out`, `adduser`, `pw`, `passwd`, `id`, `groups`, `chmod`, `chown`, `chflags`, `su`
- **Files & Text**: `ls`, `cp`, `mv`, `rm`, `mkdir`, `find`, `grep`, `sed`, `awk`, `cat`, `less`, `vi` (`nano`), `tar` (`ustar`), `gzip` / `gunzip`
- **Processes, Disks, Net & Services**: `ps`, `top`, `kill`, `pgrep`, `pkill`, `nice`, `nohup`, `daemon`, `df`, `du`, `mount`, `umount`, `fsck`, `newfs`, `growfs`, `gpart`, `geom`, `zpool`, `zfs`, `ifconfig`, `route`, `netstat`, `sockstat`, `ping`, `traceroute`, `hostname`, `ssh`, `fetch`, `service`, `sysrc`, `rcctl`, `shutdown`, `reboot`, `init`, `dmesg`, `kenv`, `uname`, `sysctl`, `vmstat`, `iostat`, `systat`, `fstat`, `ktrace`, `truss`, `pkg`, `legacy-update`, `man`, `apropos`, `whatis`, `which`, `whereis`, `type`
- **`startde` Desktop Environment**: Twilight lakefront wallpaper + 4 switchable backgrounds, bottom dock with Start menu, live Network (Wi-Fi / Monitor+Ethernet with `X` badge when offline), Audio, Battery & Clock tray, interactive **Files Manager** (extension icons, browse/create/copy/edit/delete, execute `.ex` binaries, inspect `.rpkg`/`.kl`/`.tar`/`.gz`), and **11-section Settings** (Wi-Fi & Net, Display Brightness/Color Profiles/Hz/Quality/Proportions, Background, Audio Volume/Backend, Battery & Power, Accessibility, Passwords, Lock Screen, Users, Clock, System & DE). (`startde --enable` or `auto_start_de="YES"` in `/etc/rc.conf` auto-boots DE)

## Packages & Drivers (`Packages/dist/*.rpkg` — 32 Total)
- **System `.kl` libraries (15 packages)**: `core-kernel-base.rpkg`, `lib-legacy-bsd.rpkg`, `lib-legacy-cfg.rpkg`, `lib-legacy-sys.rpkg`, `lib-legacy-gfx.rpkg`, `lib-legacy-ui.rpkg`, `lib-legacy-tui.rpkg`, `lib-legacy-vulkan.rpkg`, `lib-legacy-net.rpkg`, `lib-legacy-fs.rpkg`, `lib-legacy-elf.rpkg`, `lib-legacy-auth.rpkg`, `lib-legacy-wm.rpkg`, `lib-legacy-audio.rpkg`, `lib-legacy-archive.rpkg`
- **Hardware drivers (17 packages)**: `driver-e1000-nic.rpkg`, `driver-ahci-sata.rpkg`, `driver-ata-pio.rpkg`, `driver-nvme-pcie.rpkg`, `driver-hda-audio.rpkg`, `driver-hdmi-display.rpkg`, `driver-xhci-usb.rpkg`, `driver-usb-legacy.rpkg`, `driver-ps2-hid.rpkg`, `driver-pcspkr-beep.rpkg`, `driver-cmos-rtc.rpkg`, `driver-vbox-guest.rpkg`, `driver-amdgpu-probe.rpkg`, `driver-nvidia-gpu.rpkg`, `driver-generic-pc.rpkg`, `driver-virtio-pci.rpkg`, `driver-acpi-ec.rpkg`

## Build & Boot in Oracle VirtualBox (No QEMU)
```bash
./scripts/install-deps.sh
./scripts/build-os.sh
./scripts/make-iso.sh
./scripts/run-vbox.sh
```
