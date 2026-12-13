//! LegacyOS audio service.
//!
//! Owns the HD Audio controller for the lifetime of the system: initialises it once, enumerates
//! every codec and port, routes the selected output and input pins, and plays real PCM through a
//! looping DMA buffer. Settings changes (volume, mute, port) are applied by writing codec verbs,
//! so what the user selects is what the hardware does.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use legacy_drv_hda::codec::{self, Codec, DeviceType, Port, VerbBus};
use legacy_drv_hda::controller::HdaController;
use legacy_drv_hda::HdaBdlEntry;
use spin::Mutex;

const OUT_TAG: u8 = 1;
const IN_TAG: u8 = 2;
/// 48 kHz, 16-bit, 2 channels: SDnFMT = base(0) | mult(0) | div(0) | bits(001) | chan(1).
const FORMAT_48K_16_STEREO: u16 = 0x0011;
/// One DMA page of PCM = 1024 stereo frames = ~21.3 ms of audio, looped by the hardware.
const PCM_BYTES: u32 = 4096;

pub struct CodecEntry {
    pub codec: Codec,
    pub ports: Vec<Port>,
}

pub struct AudioService {
    ctrl: HdaController,
    pub codecs: Vec<CodecEntry>,
    pub out_port: Option<(usize, u8)>,
    pub in_port: Option<(usize, u8)>,
    pub volume: u8,
    pub muted: bool,
    pub mic_gain: u8,
    pcm_virt: *mut u8,
    pcm_phys: u64,
    bdl_virt: *mut u8,
    bdl_phys: u64,
    out_sd: Option<usize>,
    cap_virt: *mut u8,
    cap_phys: u64,
    cap_bdl_virt: *mut u8,
    cap_bdl_phys: u64,
    in_sd: Option<usize>,
    pub label: String,
}

// The raw pointers refer to DMA pages owned solely by this service and always accessed under the mutex.
unsafe impl Send for AudioService {}

static AUDIO: Mutex<Option<AudioService>> = Mutex::new(None);
static INIT_TRIED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone)]
pub struct PortInfo {
    pub codec: usize,
    pub nid: u8,
    pub label: &'static str,
    pub is_output: bool,
    pub plugged: Option<bool>,
    pub selected: bool,
    pub color: &'static str,
}

fn color_name(c: u8) -> &'static str {
    match c {
        1 => "Black",
        2 => "Grey",
        3 => "Blue",
        4 => "Green",
        5 => "Red",
        6 => "Orange",
        7 => "Yellow",
        8 => "Purple",
        9 => "Pink",
        0xE => "White",
        _ => "",
    }
}

/// Probes the first HDA controller and sets up the service. Safe to call more than once.
pub fn init() {
    if INIT_TRIED.swap(true, Ordering::AcqRel) {
        return;
    }
    let devs = unsafe { crate::hal::scan_pci() };
    for d in &devs {
        if !(legacy_drv_hda::drv_hda_match(d.class_code, d.subclass) && d.bar0_phys != 0) {
            continue;
        }
        unsafe { crate::hal::pci_enable_mmio_busmaster(d.bus, d.dev, d.func) };
        let Some(bar) = (unsafe { crate::mem::map_mmio_pages(d.bar0_phys, 8) }) else { continue };
        let (Some((ring_phys, ring_virt)), Some((pcm_phys, pcm_virt)), Some((bdl_phys, bdl_virt)), Some((cap_phys, cap_virt)), Some((cbdl_phys, cbdl_virt))) = (
            crate::mem::alloc_dma_page(),
            crate::mem::alloc_dma_page(),
            crate::mem::alloc_dma_page(),
            crate::mem::alloc_dma_page(),
            crate::mem::alloc_dma_page(),
        ) else {
            continue;
        };
        let mut ctrl = match unsafe { HdaController::init(bar, ring_virt, ring_phys) } {
            Ok(c) => c,
            Err(e) => {
                crate::kprintln!("[audio] HDA {:04x}:{:04x} init failed: {:?}", d.vendor_id, d.device_id, e);
                continue;
            }
        };
        let mut codecs = Vec::new();
        let addrs: Vec<u8> = ctrl.codec_addresses().collect();
        for a in addrs {
            match Codec::probe(&mut ctrl, a) {
                Ok(c) => {
                    let ports = c.ports(&mut ctrl);
                    crate::kprintln!("[audio] codec {} vendor {:08x}: {} widgets, {} ports", a, c.vendor_id, c.widgets.len(), ports.len());
                    codecs.push(CodecEntry { codec: c, ports });
                }
                Err(e) => crate::kprintln!("[audio] codec {} probe failed: {:?} regs={:x?}", a, e, ctrl.debug_regs()),
            }
        }
        if codecs.is_empty() {
            continue;
        }
        let label = alloc::format!("{} (HD Audio {:04x}:{:04x})", crate::hal::pci_vendor_name(d.vendor_id), d.vendor_id, d.device_id);
        let mut svc = AudioService {
            ctrl,
            codecs,
            out_port: None,
            in_port: None,
            volume: crate::arch::get_audio_volume(),
            muted: crate::arch::is_audio_muted(),
            mic_gain: 70,
            pcm_virt,
            pcm_phys,
            bdl_virt,
            bdl_phys,
            out_sd: None,
            cap_virt,
            cap_phys,
            cap_bdl_virt: cbdl_virt,
            cap_bdl_phys: cbdl_phys,
            in_sd: None,
            label,
        };
        svc.auto_select();
        *AUDIO.lock() = Some(svc);
        return;
    }
}

pub fn available() -> bool {
    AUDIO.lock().is_some()
}

impl AudioService {
    /// Re-reads jack presence on every codec.
    fn refresh_ports(&mut self) {
        for e in self.codecs.iter_mut() {
            e.ports = e.codec.ports(&mut self.ctrl);
        }
    }

    fn auto_select(&mut self) {
        self.refresh_ports();
        let mut best_out: Option<(usize, u8, i32)> = None;
        let mut best_in: Option<(usize, u8, i32)> = None;
        for (ci, e) in self.codecs.iter().enumerate() {
            if let Some(n) = codec::pick_default_output(&e.ports) {
                let rank = e.ports.iter().find(|p| p.nid == n).map(|p| if p.plugged == Some(true) && p.device == DeviceType::HeadphoneOut { 2 } else { 1 }).unwrap_or(0);
                if e.codec.output_path(n).is_some() && best_out.map_or(true, |b| rank > b.2) {
                    best_out = Some((ci, n, rank));
                }
            }
            if let Some(n) = codec::pick_default_input(&e.ports) {
                if e.codec.input_path(n).is_some() && best_in.is_none() {
                    best_in = Some((ci, n, 0));
                }
            }
        }
        self.out_port = best_out.map(|b| (b.0, b.1));
        self.in_port = best_in.map(|b| (b.0, b.1));
        self.apply_output();
        self.apply_input();
    }

    fn send_all(&mut self, verbs: &[u32]) {
        for &v in verbs {
            let _ = self.ctrl.verb(v);
        }
    }

    /// Silences every other output pin and routes the selected one.
    fn apply_output(&mut self) {
        let Some((ci, nid)) = self.out_port else { return };
        // Disable all output pins first so only the chosen port is live.
        let mut off = Vec::new();
        for (i, e) in self.codecs.iter().enumerate() {
            for p in e.ports.iter().filter(|p| p.is_output) {
                if !(i == ci && p.nid == nid) {
                    off.push(codec::verb12(e.codec.address, p.nid, codec::VERB_SET_PIN_CTL, 0));
                    off.push(codec::verb12(e.codec.address, p.nid, codec::VERB_SET_EAPD, 0));
                }
            }
        }
        self.send_all(&off);
        let mut v = Vec::new();
        let _ = codec::route_output_verbs(&self.codecs[ci].codec, nid, OUT_TAG, self.volume, self.muted, &mut v);
        self.send_all(&v);
    }

    fn apply_input(&mut self) {
        let Some((ci, nid)) = self.in_port else { return };
        let mut v = Vec::new();
        let _ = codec::route_input_verbs(&self.codecs[ci].codec, nid, IN_TAG, self.mic_gain, &mut v);
        self.send_all(&v);
    }

    fn ensure_output_stream(&mut self) -> Option<usize> {
        if let Some(sd) = self.out_sd {
            return Some(sd);
        }
        if self.ctrl.oss == 0 {
            return None;
        }
        let sd = self.ctrl.output_sd_offset(0);
        // Tell the DAC which format the stream carries, on the selected path.
        if let Some((ci, nid)) = self.out_port {
            if let Some(path) = self.codecs[ci].codec.output_path(nid) {
                let a = self.codecs[ci].codec.address;
                let dac = path[0];
                let _ = self.ctrl.verb(codec::verb4(a, dac, codec::VERB16_SET_CONVERTER_FORMAT, FORMAT_48K_16_STEREO));
            }
        }
        let ok = unsafe { self.ctrl.start_stream(sd, OUT_TAG, FORMAT_48K_16_STEREO, self.pcm_phys, PCM_BYTES, self.bdl_virt as *mut HdaBdlEntry, self.bdl_phys) };
        if ok {
            self.out_sd = Some(sd);
            Some(sd)
        } else {
            None
        }
    }

    fn fill_tone(&mut self, freq: u32) {
        let buf = unsafe { core::slice::from_raw_parts_mut(self.pcm_virt, PCM_BYTES as usize) };
        legacy_drv_hda::fill_pcm_16bit_stereo(buf, freq, 48_000, 100, false);
    }

    fn start_capture(&mut self) -> bool {
        if self.in_sd.is_some() {
            return true;
        }
        if self.ctrl.iss == 0 || self.in_port.is_none() {
            return false;
        }
        let sd = self.ctrl.input_sd_offset(0);
        if let Some((ci, nid)) = self.in_port {
            if let Some(path) = self.codecs[ci].codec.input_path(nid) {
                let a = self.codecs[ci].codec.address;
                let adc = *path.last().unwrap();
                let _ = self.ctrl.verb(codec::verb4(a, adc, codec::VERB16_SET_CONVERTER_FORMAT, FORMAT_48K_16_STEREO));
            }
        }
        unsafe { core::ptr::write_bytes(self.cap_virt, 0, PCM_BYTES as usize) };
        let ok = unsafe { self.ctrl.start_stream(sd, IN_TAG, FORMAT_48K_16_STEREO, self.cap_phys, PCM_BYTES, self.cap_bdl_virt as *mut HdaBdlEntry, self.cap_bdl_phys) };
        if ok {
            self.in_sd = Some(sd);
        }
        ok
    }

    fn stop_capture(&mut self) {
        if let Some(sd) = self.in_sd.take() {
            unsafe { self.ctrl.stop_stream(sd) };
        }
    }
}

// ----------------------------------------------------------------------------- public API

pub fn set_volume(pct: u8) {
    crate::arch::set_audio_volume(pct);
    if let Some(s) = AUDIO.lock().as_mut() {
        s.volume = pct.min(100);
        s.apply_output();
    }
}

pub fn set_muted(muted: bool) {
    crate::arch::set_audio_muted(muted);
    if let Some(s) = AUDIO.lock().as_mut() {
        s.muted = muted;
        s.apply_output();
    }
}

pub fn set_mic_gain(pct: u8) {
    if let Some(s) = AUDIO.lock().as_mut() {
        s.mic_gain = pct.min(100);
        s.apply_input();
    }
}

pub fn mic_gain() -> u8 {
    AUDIO.lock().as_ref().map(|s| s.mic_gain).unwrap_or(0)
}

/// All ports on all codecs with their current plug state and selection.
pub fn ports() -> Vec<PortInfo> {
    let mut g = AUDIO.lock();
    let Some(s) = g.as_mut() else { return Vec::new() };
    s.refresh_ports();
    let mut v = Vec::new();
    for (ci, e) in s.codecs.iter().enumerate() {
        for p in &e.ports {
            let selected = if p.is_output { s.out_port == Some((ci, p.nid)) } else { s.in_port == Some((ci, p.nid)) };
            v.push(PortInfo { codec: ci, nid: p.nid, label: p.label, is_output: p.is_output, plugged: p.plugged, selected, color: color_name(p.color) });
        }
    }
    v
}

/// Routes sound to/from the chosen port. Returns `false` if the port has no usable path.
pub fn select_port(codec_idx: usize, nid: u8, is_output: bool) -> bool {
    let mut g = AUDIO.lock();
    let Some(s) = g.as_mut() else { return false };
    let Some(e) = s.codecs.get(codec_idx) else { return false };
    if is_output {
        if e.codec.output_path(nid).is_none() {
            return false;
        }
        s.out_port = Some((codec_idx, nid));
        // The DAC may differ per port: restart the stream so the new converter gets the format.
        if let Some(sd) = s.out_sd.take() {
            unsafe { s.ctrl.stop_stream(sd) };
        }
        s.apply_output();
    } else {
        if e.codec.input_path(nid).is_none() {
            return false;
        }
        s.stop_capture();
        s.in_port = Some((codec_idx, nid));
        s.apply_input();
    }
    true
}

/// Plays a looping test tone through the selected output and returns once DMA is running.
/// Call [`stop_tone`] afterwards; the compositor thread does not block while it plays.
pub fn start_tone(freq: u32) -> bool {
    let mut g = AUDIO.lock();
    let Some(s) = g.as_mut() else { return false };
    s.fill_tone(freq);
    s.apply_output();
    s.ensure_output_stream().is_some()
}

pub fn stop_tone() {
    if let Some(s) = AUDIO.lock().as_mut() {
        if let Some(sd) = s.out_sd.take() {
            unsafe { s.ctrl.stop_stream(sd) };
        }
    }
}

pub fn is_playing() -> bool {
    AUDIO.lock().as_ref().map(|s| s.out_sd.is_some()).unwrap_or(false)
}

/// Starts capturing from the selected input.
pub fn start_capture() -> bool {
    AUDIO.lock().as_mut().map(|s| s.start_capture()).unwrap_or(false)
}

pub fn stop_capture() {
    if let Some(s) = AUDIO.lock().as_mut() {
        s.stop_capture();
    }
}

/// Peak and RMS level (0..=100) of the most recent captured audio, read straight from the DMA
/// buffer the hardware is writing. Returns `None` if capture is not running.
pub fn input_level() -> Option<(u8, u8)> {
    let g = AUDIO.lock();
    let s = g.as_ref()?;
    s.in_sd?;
    let n = (PCM_BYTES / 2) as usize;
    let samples = unsafe { core::slice::from_raw_parts(s.cap_virt as *const i16, n) };
    let mut peak: i32 = 0;
    let mut sum: u64 = 0;
    for &x in samples {
        let a = (x as i32).abs();
        peak = peak.max(a);
        sum += (a as u64) * (a as u64);
    }
    let rms = legacy_lib_math::isqrt(sum / n as u64) as i32;
    Some((((peak * 100) / 32768) as u8, ((rms * 100) / 32768).min(100) as u8))
}

pub fn label() -> String {
    AUDIO.lock().as_ref().map(|s| s.label.clone()).unwrap_or_else(|| String::from("No HD Audio controller found"))
}

pub fn codec_summary() -> Vec<String> {
    let g = AUDIO.lock();
    let Some(s) = g.as_ref() else { return Vec::new() };
    s.codecs.iter().map(|e| alloc::format!("codec {} {:08x} ({} widgets)", e.codec.address, e.codec.vendor_id, e.codec.widgets.len())).collect()
}

/// Hardware stream positions (SDnLPIB, bytes consumed in the loop buffer) for output and input.
/// A stream that is really running makes these advance; a stalled one stays put.
pub fn stream_positions() -> (Option<u32>, Option<u32>) {
    let g = AUDIO.lock();
    let Some(s) = g.as_ref() else { return (None, None) };
    let o = s.out_sd.map(|sd| unsafe { s.ctrl.stream_position(sd) });
    let i = s.in_sd.map(|sd| unsafe { s.ctrl.stream_position(sd) });
    (o, i)
}
