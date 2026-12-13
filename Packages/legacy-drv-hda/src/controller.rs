//! HD Audio controller: reset, CORB/RIRB verb transport with real response reads, and PCM
//! output/capture streams. Implements [`VerbBus`] so the codec layer runs on real hardware.

use crate::codec::VerbBus;
use crate::{HdaBdlEntry, REG_CORBCTL, REG_CORBLBASE, REG_CORBRP, REG_CORBSIZE, REG_CORBUBASE, REG_CORBWP};
use crate::{REG_GCAP, REG_GCTL, REG_RINTCNT, REG_RIRBCTL, REG_RIRBLBASE, REG_RIRBSIZE, REG_RIRBUBASE, REG_RIRBWP, REG_STATESTS};

const RIRB_OFFSET: usize = 0x400;
const BDL_OFFSET: usize = 0x800;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitError {
    ResetTimeout,
    NoCodecs,
    RingSetupFailed,
}

/// A running controller. All pointers are provided by the kernel (mapped MMIO and DMA memory).
/// Last raw register snapshot, exposed for diagnostics when a verb gets no answer.
#[derive(Debug, Clone, Copy, Default)]
pub struct DebugRegs {
    pub corbctl: u8,
    pub corbwp: u16,
    pub corbrp: u16,
    pub rirbctl: u8,
    pub rirbwp: u16,
    pub rirbsts: u8,
    pub gctl: u32,
    pub statests: u16,
    pub corb_entries: u16,
    pub rirb_entries: u16,
    pub corbsize_reg: u8,
    pub rirbsize_reg: u8,
}

pub struct HdaController {
    bar: *mut u8,
    ring_virt: *mut u8,
    corb_entries: u16,
    rirb_entries: u16,
    corb_wp: u16,
    rirb_rp: u16,
    pub codec_mask: u16,
    pub iss: usize,
    pub oss: usize,
    pub bss: usize,
    pub supports_64bit: bool,
}

#[inline]
unsafe fn rd8(b: *mut u8, o: usize) -> u8 {
    core::ptr::read_volatile(b.add(o))
}
#[inline]
unsafe fn rd16(b: *mut u8, o: usize) -> u16 {
    core::ptr::read_volatile(b.add(o) as *const u16)
}
#[inline]
unsafe fn rd32(b: *mut u8, o: usize) -> u32 {
    core::ptr::read_volatile(b.add(o) as *const u32)
}
#[inline]
unsafe fn wr8(b: *mut u8, o: usize, v: u8) {
    core::ptr::write_volatile(b.add(o), v)
}
#[inline]
unsafe fn wr16(b: *mut u8, o: usize, v: u16) {
    core::ptr::write_volatile(b.add(o) as *mut u16, v)
}
#[inline]
unsafe fn wr32(b: *mut u8, o: usize, v: u32) {
    core::ptr::write_volatile(b.add(o) as *mut u32, v)
}

fn spin_until(mut f: impl FnMut() -> bool, iters: u32) -> bool {
    for _ in 0..iters {
        if f() {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Ring sizes: the SIZE register reports supported sizes in bits 7:4 (2/16/256 entries);
/// the low two bits select one. Returns `(entries, register_value)` for the largest supported.
pub fn pick_ring_size(size_reg: u8) -> (u16, u8) {
    if size_reg & 0x40 != 0 {
        (256, 0x02)
    } else if size_reg & 0x20 != 0 {
        (16, 0x01)
    } else {
        (2, 0x00)
    }
}

impl HdaController {
    /// Resets the controller and brings up the CORB/RIRB rings.
    ///
    /// # Safety
    /// `bar` must be the mapped HDA MMIO BAR (>= 8 KiB). `ring_virt`/`ring_phys` must describe a
    /// zeroed, physically contiguous 4 KiB DMA page owned exclusively by this controller.
    pub unsafe fn init(bar: *mut u8, ring_virt: *mut u8, ring_phys: u64) -> Result<Self, InitError> {
        // Enter reset, then leave it (spec 4.2.2: CRST must be held low >= 100 us).
        wr32(bar, REG_GCTL, rd32(bar, REG_GCTL) & !1);
        if !spin_until(|| rd32(bar, REG_GCTL) & 1 == 0, 200_000) {
            return Err(InitError::ResetTimeout);
        }
        for _ in 0..20_000 {
            core::hint::spin_loop();
        }
        wr32(bar, REG_GCTL, rd32(bar, REG_GCTL) | 1);
        if !spin_until(|| rd32(bar, REG_GCTL) & 1 != 0, 200_000) {
            return Err(InitError::ResetTimeout);
        }
        // Codecs need up to ~521 us after CRST deasserts to signal presence in STATESTS.
        for _ in 0..400_000 {
            core::hint::spin_loop();
        }
        let codec_mask = rd16(bar, REG_STATESTS) & 0x7FFF;
        if codec_mask == 0 {
            return Err(InitError::NoCodecs);
        }
        let gcap = rd16(bar, REG_GCAP);
        core::ptr::write_bytes(ring_virt, 0, 4096);

        // CORB
        wr8(bar, REG_CORBCTL, 0);
        wr8(bar, RIRBCTL_ALIAS, 0);
        let (corb_entries, corb_sz) = pick_ring_size(rd8(bar, REG_CORBSIZE));
        wr8(bar, REG_CORBSIZE, corb_sz);
        wr32(bar, REG_CORBLBASE, ring_phys as u32);
        wr32(bar, REG_CORBUBASE, (ring_phys >> 32) as u32);
        // Reset the read pointer: set bit 15, wait for it to read back set, clear it, wait for clear.
        wr16(bar, REG_CORBRP, 0x8000);
        if !spin_until(|| rd16(bar, REG_CORBRP) & 0x8000 != 0, 100_000) {
            return Err(InitError::RingSetupFailed);
        }
        wr16(bar, REG_CORBRP, 0);
        if !spin_until(|| rd16(bar, REG_CORBRP) & 0x8000 == 0, 100_000) {
            return Err(InitError::RingSetupFailed);
        }
        wr16(bar, REG_CORBWP, 0);

        // RIRB (8 bytes per entry, after the 1 KiB CORB region)
        let rirb_phys = ring_phys + RIRB_OFFSET as u64;
        let (rirb_entries, rirb_sz) = pick_ring_size(rd8(bar, REG_RIRBSIZE));
        wr8(bar, REG_RIRBSIZE, rirb_sz);
        wr32(bar, REG_RIRBLBASE, rirb_phys as u32);
        wr32(bar, REG_RIRBUBASE, (rirb_phys >> 32) as u32);
        wr16(bar, REG_RIRBWP, 0x8000); // reset write pointer
        // Polled operation: ask for an interrupt only after 255 responses, so the controller never
        // stalls its CORB engine waiting for us to acknowledge (RINTCNT=1 stops it after one verb).
        wr16(bar, REG_RINTCNT, 0xFF);
        wr8(bar, REG_RIRBCTL, 0x02); // DMA enable
        wr8(bar, REG_CORBCTL, 0x02); // DMA enable
        if !spin_until(|| rd8(bar, REG_CORBCTL) & 0x02 != 0, 100_000) {
            return Err(InitError::RingSetupFailed);
        }
        Ok(Self {
            bar,
            ring_virt,
            corb_entries,
            rirb_entries,
            corb_wp: 0,
            rirb_rp: 0,
            codec_mask,
            iss: ((gcap >> 8) & 0xF) as usize,
            oss: ((gcap >> 12) & 0xF) as usize,
            bss: ((gcap >> 3) & 0x1F) as usize,
            supports_64bit: gcap & 1 != 0,
        })
    }

    pub fn debug_regs(&self) -> DebugRegs {
        unsafe {
            DebugRegs {
                corbctl: rd8(self.bar, REG_CORBCTL),
                corbwp: rd16(self.bar, REG_CORBWP),
                corbrp: rd16(self.bar, REG_CORBRP),
                rirbctl: rd8(self.bar, REG_RIRBCTL),
                rirbwp: rd16(self.bar, REG_RIRBWP),
                rirbsts: rd8(self.bar, 0x5D),
                gctl: rd32(self.bar, REG_GCTL),
                statests: rd16(self.bar, REG_STATESTS),
                corb_entries: self.corb_entries,
                rirb_entries: self.rirb_entries,
                corbsize_reg: rd8(self.bar, REG_CORBSIZE),
                rirbsize_reg: rd8(self.bar, REG_RIRBSIZE),
            }
        }
    }

    pub fn codec_addresses(&self) -> impl Iterator<Item = u8> + '_ {
        (0..15u8).filter(move |a| self.codec_mask & (1 << a) != 0)
    }

    /// Byte offset of output stream descriptor `n` (0-based among output streams).
    pub fn output_sd_offset(&self, n: usize) -> usize {
        0x80 + (self.iss + n) * 0x20
    }

    pub fn input_sd_offset(&self, n: usize) -> usize {
        0x80 + n * 0x20
    }

    /// Programs a stream descriptor for a looping buffer and starts DMA.
    ///
    /// # Safety
    /// `bdl_virt` must point at DMA memory with room for `entries` descriptors at `bdl_phys`.
    pub unsafe fn start_stream(&mut self, sd_off: usize, tag: u8, format: u16, buf_phys: u64, buf_len: u32, bdl_virt: *mut HdaBdlEntry, bdl_phys: u64) -> bool {
        let sd = self.bar.add(sd_off);
        // Reset the stream, as the spec requires before reprogramming.
        wr8(sd, 0, 0);
        wr8(sd, 0, 1);
        if !spin_until(|| rd8(sd, 0) & 1 != 0, 50_000) {
            return false;
        }
        wr8(sd, 0, 0);
        if !spin_until(|| rd8(sd, 0) & 1 == 0, 50_000) {
            return false;
        }
        core::ptr::write_volatile(bdl_virt, HdaBdlEntry { address: buf_phys, length: buf_len, ioc: 0 });
        wr8(sd, 0x03, 0x1C); // clear status bits
        wr32(sd, 0x08, buf_len);
        wr16(sd, 0x0C, 0); // last valid index = 0 (single entry)
        wr16(sd, 0x12, format);
        wr32(sd, 0x18, bdl_phys as u32);
        wr32(sd, 0x1C, (bdl_phys >> 32) as u32);
        // SDCTL bits 23:20 = stream tag, bit 1 = RUN.
        let ctl = rd32(sd, 0) & 0x000F_FFFF | ((tag as u32 & 0xF) << 20) | 0x02;
        wr32(sd, 0, ctl);
        true
    }

    /// # Safety
    /// `sd_off` must be a valid stream descriptor offset for this controller.
    pub unsafe fn stop_stream(&mut self, sd_off: usize) {
        let sd = self.bar.add(sd_off);
        wr32(sd, 0, rd32(sd, 0) & !0x02);
        wr8(sd, 0x03, 0x1C);
    }

    /// Current DMA position in bytes within the cyclic buffer (SDnLPIB).
    ///
    /// # Safety
    /// `sd_off` must be a valid stream descriptor offset.
    pub unsafe fn stream_position(&self, sd_off: usize) -> u32 {
        rd32(self.bar.add(sd_off), 0x04)
    }

    pub fn bdl_offset() -> usize {
        BDL_OFFSET
    }
}

const RIRBCTL_ALIAS: usize = REG_RIRBCTL;

impl VerbBus for HdaController {
    fn verb(&mut self, cmd: u32) -> Option<u32> {
        unsafe {
            let corb = self.ring_virt as *mut u32;
            let rirb = self.ring_virt.add(RIRB_OFFSET) as *const u64;
            // Acknowledge any pending response/overrun status before queuing a new command.
            wr8(self.bar, 0x5D, 0x05);
            let next = (self.corb_wp + 1) % self.corb_entries;
            core::ptr::write_volatile(corb.add(next as usize), cmd);
            self.corb_wp = next;
            wr16(self.bar, REG_CORBWP, next);
            // Wait for the controller to publish a response (RIRBWP advances past our read pointer).
            let expect = (self.rirb_rp + 1) % self.rirb_entries;
            let ok = spin_until(|| (rd16(self.bar, REG_RIRBWP) & 0xFF) as u16 % self.rirb_entries == expect, 300_000);
            if !ok {
                #[cfg(feature = "hda-debug")]
                {
                    let _ = (rd8(self.bar, REG_CORBCTL), rd16(self.bar, REG_CORBRP), rd8(self.bar, REG_RIRBCTL), rd8(self.bar, 0x5D));
                }
                return None;
            }
            self.rirb_rp = expect;
            let entry = core::ptr::read_volatile(rirb.add(expect as usize));
            // Clear the response interrupt status bit so the next one can latch.
            wr8(self.bar, 0x5D, 0x05);
            Some(entry as u32)
        }
    }
}
