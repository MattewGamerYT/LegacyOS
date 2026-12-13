#![no_std]

//! LegacyOS High Definition Audio (HDA) & AC97 PCM Driver (`drv_hda.kl`).
//! Supports Intel/AMD HDA (`04:03`) CORB/RIRB codec initialization, D0 power-on,
//! amplifier gain/mute control, and 48kHz 16-bit stereo BDL DMA playback,
//! plus ICH AC97 (`04:01`) PCM descriptor generation.

extern crate alloc;

pub mod codec;
pub mod controller;
#[cfg(test)]
mod codec_tests;

pub const HDA_CLASS: u8 = 0x04;
pub const HDA_SUBCLASS: u8 = 0x03;
pub const AC97_SUBCLASS: u8 = 0x01;

pub const REG_GCAP: usize = 0x00;
pub const REG_VMIN: usize = 0x02;
pub const REG_VMAJ: usize = 0x03;
pub const REG_GCTL: usize = 0x08;
pub const REG_STATESTS: usize = 0x0E;
pub const REG_CORBLBASE: usize = 0x40;
pub const REG_CORBUBASE: usize = 0x44;
pub const REG_CORBWP: usize = 0x48;
pub const REG_CORBRP: usize = 0x4A;
pub const REG_CORBCTL: usize = 0x4C;
pub const REG_CORBSIZE: usize = 0x4E;
pub const REG_RIRBLBASE: usize = 0x50;
pub const REG_RIRBUBASE: usize = 0x54;
pub const REG_RIRBWP: usize = 0x58;
pub const REG_RINTCNT: usize = 0x5A;
pub const REG_RIRBCTL: usize = 0x5C;
pub const REG_RIRBSIZE: usize = 0x5E;

#[derive(Debug, Clone, Copy)]
pub struct HdaControllerInfo {
    pub version_major: u8,
    pub version_minor: u8,
    pub input_streams: u8,
    pub output_streams: u8,
    pub bidir_streams: u8,
    pub supports_64bit: bool,
    pub codec_state_mask: u16,
    pub reset_deasserted: bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HdaBdlEntry {
    pub address: u64,
    pub length: u32,
    pub ioc: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Ac97BdlEntry {
    pub buf_phys: u32,
    pub samples_and_flags: u32,
}

/// Probes Intel/AMD HD Audio MMIO BAR0 registers.
///
/// # Safety
/// `bar0_virt` must point to mapped MMIO memory for HDA BAR0 (at least 4 KiB).
pub unsafe fn probe_hda_mmio(bar0_virt: *const u8) -> HdaControllerInfo {
    let gcap = core::ptr::read_volatile(bar0_virt.add(REG_GCAP) as *const u16);
    let vmin = core::ptr::read_volatile(bar0_virt.add(REG_VMIN));
    let vmaj = core::ptr::read_volatile(bar0_virt.add(REG_VMAJ));
    let gctl = core::ptr::read_volatile(bar0_virt.add(REG_GCTL) as *const u32);
    let statests = core::ptr::read_volatile(bar0_virt.add(REG_STATESTS) as *const u16);

    HdaControllerInfo {
        version_major: vmaj,
        version_minor: vmin,
        output_streams: ((gcap >> 12) & 0x0F) as u8,
        input_streams: ((gcap >> 8) & 0x0F) as u8,
        bidir_streams: ((gcap >> 3) & 0x1F) as u8,
        supports_64bit: (gcap & 1) != 0,
        codec_state_mask: statests & 0x7FFF,
        reset_deasserted: (gctl & 1) != 0,
    }
}

/// Generates a smooth 16-bit signed stereo PCM tone (triangle wave, seamless phase wrap).
pub fn fill_pcm_16bit_stereo(
    pcm_bytes: &mut [u8],
    freq_hz: u32,
    sample_rate: u32,
    volume_pct: u8,
    muted: bool,
) {
    let total_frames = pcm_bytes.len() / 4;
    if total_frames == 0 {
        return;
    }
    if muted || volume_pct == 0 {
        pcm_bytes.fill(0);
        return;
    }

    let clamped_hz = freq_hz.clamp(60, 4000);
    // Snap cycles cleanly to buffer length so looping never clicks
    let cycles = ((clamped_hz * total_frames as u32) / sample_rate.max(8000)).max(1);
    let amp: i32 = ((volume_pct.min(100) as i32) * 20_000) / 100;

    for f in 0..total_frames {
        let phase = ((f as u64 * cycles as u64 * 65536) / total_frames as u64) as u32 & 0xFFFF;
        // Triangle wave in [-32768, 32767]
        let tri: i32 = if phase < 16384 {
            (phase as i32) * 2
        } else if phase < 49152 {
            32767 - (((phase - 16384) as i32) * 2)
        } else {
            -32768 + (((phase - 49152) as i32) * 2)
        };
        let sample = ((tri * amp) / 32768).clamp(-32767, 32767) as i16;
        let bytes = sample.to_le_bytes();
        let off = f * 4;
        pcm_bytes[off] = bytes[0];
        pcm_bytes[off + 1] = bytes[1];
        pcm_bytes[off + 2] = bytes[0];
        pcm_bytes[off + 3] = bytes[1];
    }
}

unsafe fn send_corb_verb(
    bar0_virt: *mut u8,
    corb_virt: *mut u32,
    wp: &mut u16,
    ring_entries: u16,
    codec: u8,
    node: u8,
    verb20: u32,
) {
    let next = (*wp + 1) % ring_entries.max(2);
    let cmd = ((codec as u32) << 28) | ((node as u32) << 20) | (verb20 & 0xF_FFFF);
    core::ptr::write_volatile(corb_virt.add(next as usize), cmd);
    *wp = next;
    core::ptr::write_volatile(bar0_virt.add(REG_CORBWP) as *mut u16, next);
    for _ in 0..800 {
        let rp = core::ptr::read_volatile(bar0_virt.add(REG_CORBRP) as *const u16) & 0xFF;
        if rp == next {
            break;
        }
        core::hint::spin_loop();
    }
}

/// Brings HDA controller out of reset, configures codecs via CORB/RIRB, fills 48kHz PCM DMA,
/// and starts Output Stream 0. Returns `Some(sd_offset)` so caller can stop it after duration.
///
/// # Safety
/// `bar0_virt` must map HDA BAR0 (>= 8 KiB); `ctrl_page_*` and `pcm_page_*` must be 4 KiB DMA pages.
pub unsafe fn hda_start_tone(
    bar0_virt: *mut u8,
    ctrl_page_virt: *mut u8,
    ctrl_page_phys: u64,
    pcm_page_virt: *mut u8,
    pcm_page_phys: u64,
    freq_hz: u32,
    volume_pct: u8,
    muted: bool,
) -> Option<usize> {
    let gctl_ptr = bar0_virt.add(REG_GCTL) as *mut u32;
    let gctl = core::ptr::read_volatile(gctl_ptr);
    if (gctl & 1) == 0 {
        core::ptr::write_volatile(gctl_ptr, gctl | 1);
        for _ in 0..200_000 {
            if (core::ptr::read_volatile(gctl_ptr) & 1) != 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }
    for _ in 0..20_000 {
        core::hint::spin_loop();
    }

    let gcap = core::ptr::read_volatile(bar0_virt.add(REG_GCAP) as *const u16);
    let iss = ((gcap >> 8) & 0x0F) as usize;
    let oss = ((gcap >> 12) & 0x0F) as usize;
    if oss == 0 {
        return None;
    }

    core::ptr::write_bytes(ctrl_page_virt, 0, 4096);
    let pcm_slice = core::slice::from_raw_parts_mut(pcm_page_virt, 4096);
    fill_pcm_16bit_stereo(pcm_slice, freq_hz, 48_000, volume_pct, muted);

    // Stop CORB & RIRB before reconfiguring
    core::ptr::write_volatile(bar0_virt.add(REG_CORBCTL), 0);
    core::ptr::write_volatile(bar0_virt.add(REG_RIRBCTL), 0);

    let corb_cap = core::ptr::read_volatile(bar0_virt.add(REG_CORBSIZE));
    let corb_entries: u16 = if (corb_cap & 0x40) != 0 {
        core::ptr::write_volatile(bar0_virt.add(REG_CORBSIZE), 0x02);
        256
    } else if (corb_cap & 0x20) != 0 {
        core::ptr::write_volatile(bar0_virt.add(REG_CORBSIZE), 0x01);
        16
    } else {
        2
    };
    core::ptr::write_volatile(bar0_virt.add(REG_CORBLBASE) as *mut u32, ctrl_page_phys as u32);
    core::ptr::write_volatile(bar0_virt.add(REG_CORBUBASE) as *mut u32, (ctrl_page_phys >> 32) as u32);
    core::ptr::write_volatile(bar0_virt.add(REG_CORBWP) as *mut u16, 0);
    core::ptr::write_volatile(bar0_virt.add(REG_CORBRP) as *mut u16, 0x8000);
    for _ in 0..5000 {
        if (core::ptr::read_volatile(bar0_virt.add(REG_CORBRP) as *const u16) & 0x8000) != 0 {
            break;
        }
    }
    core::ptr::write_volatile(bar0_virt.add(REG_CORBRP) as *mut u16, 0);

    let rirb_phys = ctrl_page_phys + 0x400;
    let rirb_cap = core::ptr::read_volatile(bar0_virt.add(REG_RIRBSIZE));
    if (rirb_cap & 0x40) != 0 {
        core::ptr::write_volatile(bar0_virt.add(REG_RIRBSIZE), 0x02);
    }
    core::ptr::write_volatile(bar0_virt.add(REG_RIRBLBASE) as *mut u32, rirb_phys as u32);
    core::ptr::write_volatile(bar0_virt.add(REG_RIRBUBASE) as *mut u32, (rirb_phys >> 32) as u32);
    core::ptr::write_volatile(bar0_virt.add(REG_RIRBWP) as *mut u16, 0x8000);
    core::ptr::write_volatile(bar0_virt.add(REG_RINTCNT) as *mut u16, 1);

    core::ptr::write_volatile(bar0_virt.add(REG_CORBCTL), 0x02);
    core::ptr::write_volatile(bar0_virt.add(REG_RIRBCTL), 0x02);

    let statests = core::ptr::read_volatile(bar0_virt.add(REG_STATESTS) as *const u16) & 0x7FFF;
    let codec_mask = if statests == 0 { 1 } else { statests };
    let corb_virt = ctrl_page_virt as *mut u32;
    let mut corb_wp = 0u16;

    let gain_val: u32 = if muted || volume_pct == 0 {
        0x80
    } else {
        ((volume_pct.min(100) as u32 * 0x7F) / 100).min(0x7F)
    };

    for codec in 0..4u8 {
        if (codec_mask & (1 << codec)) == 0 {
            continue;
        }
        send_corb_verb(bar0_virt, corb_virt, &mut corb_wp, corb_entries, codec, 0, 0x705_00);
        send_corb_verb(bar0_virt, corb_virt, &mut corb_wp, corb_entries, codec, 1, 0x705_00);
        for node in 2..=20u8 {
            // Power D0 + Stream 1 Ch 0 + 48kHz 16-bit stereo + Pin Out/HP + EAPD + Gain
            send_corb_verb(bar0_virt, corb_virt, &mut corb_wp, corb_entries, codec, node, 0x705_00);
            send_corb_verb(bar0_virt, corb_virt, &mut corb_wp, corb_entries, codec, node, 0x706_10);
            send_corb_verb(bar0_virt, corb_virt, &mut corb_wp, corb_entries, codec, node, 0x200_11);
            send_corb_verb(bar0_virt, corb_virt, &mut corb_wp, corb_entries, codec, node, 0x707_C0);
            send_corb_verb(bar0_virt, corb_virt, &mut corb_wp, corb_entries, codec, node, 0x70C_02);
            send_corb_verb(
                bar0_virt,
                corb_virt,
                &mut corb_wp,
                corb_entries,
                codec,
                node,
                0x3B0_00 | gain_val,
            );
        }
    }

    // Program Output Stream 0 BDL at ctrl_page + 0x800 (2 x 2048B entries)
    let bdl_virt = ctrl_page_virt.add(0x800) as *mut HdaBdlEntry;
    let bdl_phys = ctrl_page_phys + 0x800;
    core::ptr::write_volatile(
        bdl_virt,
        HdaBdlEntry {
            address: pcm_page_phys,
            length: 2048,
            ioc: 0,
        },
    );
    core::ptr::write_volatile(
        bdl_virt.add(1),
        HdaBdlEntry {
            address: pcm_page_phys + 2048,
            length: 2048,
            ioc: 0,
        },
    );

    let sd_off = 0x80 + iss * 0x20;
    let sd_ctl = bar0_virt.add(sd_off) as *mut u32;
    core::ptr::write_volatile(sd_ctl, 0);
    core::ptr::write_volatile(sd_ctl, 1); // Stream reset
    for _ in 0..10_000 {
        if (core::ptr::read_volatile(sd_ctl) & 1) != 0 {
            break;
        }
    }
    core::ptr::write_volatile(sd_ctl, 0);
    for _ in 0..10_000 {
        if (core::ptr::read_volatile(sd_ctl) & 1) == 0 {
            break;
        }
    }

    core::ptr::write_volatile(bar0_virt.add(sd_off + 0x03), 0x1C);
    core::ptr::write_volatile(bar0_virt.add(sd_off + 0x08) as *mut u32, 4096);
    core::ptr::write_volatile(bar0_virt.add(sd_off + 0x0C) as *mut u16, 1);
    core::ptr::write_volatile(bar0_virt.add(sd_off + 0x12) as *mut u16, 0x0011);
    core::ptr::write_volatile(bar0_virt.add(sd_off + 0x18) as *mut u32, bdl_phys as u32);
    core::ptr::write_volatile(bar0_virt.add(sd_off + 0x1C) as *mut u32, (bdl_phys >> 32) as u32);
    core::ptr::write_volatile(sd_ctl, (1 << 20) | (1 << 1));

    Some(sd_off)
}

/// Stops an active HDA output stream cleanly.
///
/// # Safety
/// `bar0_virt` must map HDA BAR0 and `sd_off` must be a valid stream offset.
pub unsafe fn hda_stop_stream(bar0_virt: *mut u8, sd_off: usize) {
    let sd_ctl = bar0_virt.add(sd_off) as *mut u32;
    let cur = core::ptr::read_volatile(sd_ctl);
    core::ptr::write_volatile(sd_ctl, cur & !(1 << 1));
    core::ptr::write_volatile(bar0_virt.add(sd_off + 0x03), 0x1C);
}

/// Populates a 32-entry ICH AC97 BDL cycling across a 4 KiB PCM page (2048 stereo samples).
///
/// # Safety
/// `bdl_virt` must point to 256+ bytes of DMA RAM and `pcm_page_phys` must be a 4 KiB PCM page.
pub unsafe fn prepare_ac97_bdl_and_pcm(
    bdl_virt: *mut u8,
    pcm_page_virt: *mut u8,
    pcm_page_phys: u64,
    freq_hz: u32,
    volume_pct: u8,
    muted: bool,
) {
    let pcm_slice = core::slice::from_raw_parts_mut(pcm_page_virt, 4096);
    fill_pcm_16bit_stereo(pcm_slice, freq_hz, 48_000, volume_pct, muted);

    let bdl = bdl_virt as *mut Ac97BdlEntry;
    for i in 0..32usize {
        core::ptr::write_volatile(
            bdl.add(i),
            Ac97BdlEntry {
                buf_phys: pcm_page_phys as u32,
                samples_and_flags: 2048, // 2048 16-bit mono-counted slots = 1024 stereo frames = 4096 bytes
            },
        );
    }
}

#[no_mangle]
pub extern "C" fn drv_hda_match(class_code: u8, subclass: u8) -> bool {
    class_code == HDA_CLASS && subclass == HDA_SUBCLASS
}

#[no_mangle]
pub extern "C" fn drv_ac97_match(class_code: u8, subclass: u8) -> bool {
    class_code == HDA_CLASS && subclass == AC97_SUBCLASS
}
