//! HD Audio codec layer (Intel HDA specification rev 1.0a, chapter 7).
//!
//! Everything in here is transport independent: it builds verbs, decodes responses and walks the
//! codec's widget graph through a [`VerbBus`]. On hardware the bus is the CORB/RIRB ring pair; the
//! unit tests drive the same code through a register-accurate model of a codec so path finding and
//! pin decoding are checked without needing a sound card.

use alloc::vec::Vec;

// ---- parameter ids (verb 0xF00) -------------------------------------------------------------
pub const PAR_VENDOR_ID: u8 = 0x00;
pub const PAR_REVISION_ID: u8 = 0x02;
pub const PAR_SUBORDINATE_NODE_COUNT: u8 = 0x04;
pub const PAR_FUNCTION_GROUP_TYPE: u8 = 0x05;
pub const PAR_AUDIO_WIDGET_CAP: u8 = 0x09;
pub const PAR_PCM_SIZE_RATE: u8 = 0x0A;
pub const PAR_STREAM_FORMATS: u8 = 0x0B;
pub const PAR_PIN_CAP: u8 = 0x0C;
pub const PAR_AMP_IN_CAP: u8 = 0x0D;
pub const PAR_CONN_LIST_LEN: u8 = 0x0E;
pub const PAR_AMP_OUT_CAP: u8 = 0x12;

pub const FG_AUDIO: u8 = 0x01;

// ---- verbs ----------------------------------------------------------------------------------
pub const VERB_GET_PARAM: u32 = 0xF00;
pub const VERB_GET_CONN_SEL: u32 = 0xF01;
pub const VERB_GET_CONN_LIST: u32 = 0xF02;
pub const VERB_GET_PIN_CTL: u32 = 0xF07;
pub const VERB_GET_PIN_SENSE: u32 = 0xF09;
pub const VERB_GET_CFG_DEFAULT: u32 = 0xF1C;
pub const VERB_SET_CONN_SEL: u32 = 0x701;
pub const VERB_SET_POWER: u32 = 0x705;
pub const VERB_SET_STREAM_CHAN: u32 = 0x706;
pub const VERB_SET_PIN_CTL: u32 = 0x707;
pub const VERB_SET_EAPD: u32 = 0x70C;
pub const VERB_EXEC_PIN_SENSE: u32 = 0x709;
/// 16-bit verbs carry a 4-bit verb id and a 16-bit payload.
pub const VERB16_SET_CONVERTER_FORMAT: u32 = 0x2;
pub const VERB16_SET_AMP_GAIN: u32 = 0x3;
pub const VERB16_GET_AMP_GAIN: u32 = 0xB;

pub const PIN_CTL_OUT_EN: u8 = 1 << 6;
pub const PIN_CTL_HP_EN: u8 = 1 << 7;
pub const PIN_CTL_IN_EN: u8 = 1 << 5;
pub const PIN_CTL_VREF_80: u8 = 0b100;

/// Encodes a 12-bit-verb command: `CAd(4) NID(8) verb(12) payload(8)`.
pub const fn verb12(codec: u8, nid: u8, verb: u32, payload: u8) -> u32 {
    ((codec as u32 & 0xF) << 28) | ((nid as u32) << 20) | ((verb & 0xFFF) << 8) | payload as u32
}

/// Encodes a 4-bit-verb command: `CAd(4) NID(8) verb(4) payload(16)`.
pub const fn verb4(codec: u8, nid: u8, verb: u32, payload: u16) -> u32 {
    ((codec as u32 & 0xF) << 28) | ((nid as u32) << 20) | ((verb & 0xF) << 16) | payload as u32
}

/// Something that can execute a verb and return the 32-bit response.
pub trait VerbBus {
    fn verb(&mut self, cmd: u32) -> Option<u32>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WidgetKind {
    AudioOutput,
    AudioInput,
    AudioMixer,
    AudioSelector,
    PinComplex,
    PowerWidget,
    VolumeKnob,
    BeepGenerator,
    Other(u8),
}

impl WidgetKind {
    fn from_cap(cap: u32) -> Self {
        match (cap >> 20) & 0xF {
            0 => Self::AudioOutput,
            1 => Self::AudioInput,
            2 => Self::AudioMixer,
            3 => Self::AudioSelector,
            4 => Self::PinComplex,
            5 => Self::PowerWidget,
            6 => Self::VolumeKnob,
            7 => Self::BeepGenerator,
            n => Self::Other(n as u8),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmpCaps {
    pub offset: u8,
    pub num_steps: u8,
    pub step_size_quarter_db: u8,
    pub can_mute: bool,
}

impl AmpCaps {
    pub fn decode(raw: u32) -> Option<Self> {
        if raw == 0 {
            return None;
        }
        Some(Self {
            offset: (raw & 0x7F) as u8,
            num_steps: ((raw >> 8) & 0x7F) as u8,
            step_size_quarter_db: (((raw >> 16) & 0x7F) as u8) + 1,
            can_mute: raw & (1 << 31) != 0,
        })
    }

    /// Maps a 0..=100 percentage to a hardware gain step.
    pub fn percent_to_step(&self, pct: u8) -> u8 {
        let pct = pct.min(100) as u32;
        ((pct * self.num_steps as u32 + 50) / 100) as u8
    }

    /// Gain in tenths of a dB for a step (offset step is 0 dB).
    pub fn step_to_decidb(&self, step: u8) -> i32 {
        (step as i32 - self.offset as i32) * self.step_size_quarter_db as i32 * 25
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Widget {
    pub nid: u8,
    pub kind: WidgetKind,
    pub cap: u32,
    pub connections: Vec<u8>,
    pub amp_out: Option<AmpCaps>,
    pub amp_in: Option<AmpCaps>,
    pub pin: Option<PinConfig>,
    pub pin_caps: u32,
}

impl Widget {
    pub fn has_amp_out(&self) -> bool {
        self.cap & (1 << 2) != 0
    }
    pub fn has_amp_in(&self) -> bool {
        self.cap & (1 << 1) != 0
    }
    pub fn stereo(&self) -> bool {
        self.cap & 1 != 0
    }
    pub fn has_presence_detect(&self) -> bool {
        self.kind == WidgetKind::PinComplex && self.pin_caps & (1 << 2) != 0
    }
    pub fn can_output(&self) -> bool {
        self.pin_caps & (1 << 4) != 0
    }
    pub fn can_input(&self) -> bool {
        self.pin_caps & (1 << 5) != 0
    }
    pub fn can_headphone_drive(&self) -> bool {
        self.pin_caps & (1 << 3) != 0
    }
}

// ---- pin configuration defaults (HDA spec 7.3.3.31) ---------------------------------------------
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connectivity {
    Jack,
    NoConnection,
    Fixed,
    JackAndInternal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceType {
    LineOut,
    Speaker,
    HeadphoneOut,
    CdIn,
    SpdifOut,
    DigitalOtherOut,
    ModemLine,
    ModemHandset,
    LineIn,
    Aux,
    MicIn,
    Telephony,
    SpdifIn,
    DigitalOtherIn,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Location {
    Rear,
    Front,
    Left,
    Right,
    Top,
    Bottom,
    Special,
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinConfig {
    pub raw: u32,
    pub connectivity: Connectivity,
    pub device: DeviceType,
    pub location: Location,
    pub color: u8,
    pub association: u8,
    pub sequence: u8,
    pub misc_jack_detect_override: bool,
}

impl PinConfig {
    pub fn decode(raw: u32) -> Self {
        let connectivity = match raw >> 30 {
            0 => Connectivity::Jack,
            1 => Connectivity::NoConnection,
            2 => Connectivity::Fixed,
            _ => Connectivity::JackAndInternal,
        };
        let device = match (raw >> 20) & 0xF {
            0x0 => DeviceType::LineOut,
            0x1 => DeviceType::Speaker,
            0x2 => DeviceType::HeadphoneOut,
            0x3 => DeviceType::CdIn,
            0x4 => DeviceType::SpdifOut,
            0x5 => DeviceType::DigitalOtherOut,
            0x6 => DeviceType::ModemLine,
            0x7 => DeviceType::ModemHandset,
            0x8 => DeviceType::LineIn,
            0x9 => DeviceType::Aux,
            0xA => DeviceType::MicIn,
            0xB => DeviceType::Telephony,
            0xC => DeviceType::SpdifIn,
            0xD => DeviceType::DigitalOtherIn,
            _ => DeviceType::Other,
        };
        // Bits 29:28 are the gross location, bits 27:24 the geometric one (HDA spec 7.3.3.31).
        let location = match ((raw >> 28) & 0x3, (raw >> 24) & 0xF) {
            (0x0, 0x1) => Location::Rear,
            (0x0, 0x2) => Location::Front,
            (0x0, 0x3) => Location::Left,
            (0x0, 0x4) => Location::Right,
            (0x0, 0x5) => Location::Top,
            (0x0, 0x6) => Location::Bottom,
            (0x1, _) => Location::Internal,
            _ => Location::Special,
        };
        Self {
            raw,
            connectivity,
            device,
            location,
            color: ((raw >> 12) & 0xF) as u8,
            association: ((raw >> 4) & 0xF) as u8,
            sequence: (raw & 0xF) as u8,
            misc_jack_detect_override: raw & (1 << 8) != 0,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connectivity != Connectivity::NoConnection
    }

    pub fn is_output(&self) -> bool {
        matches!(self.device, DeviceType::LineOut | DeviceType::Speaker | DeviceType::HeadphoneOut | DeviceType::SpdifOut | DeviceType::DigitalOtherOut)
    }

    pub fn is_input(&self) -> bool {
        matches!(self.device, DeviceType::LineIn | DeviceType::MicIn | DeviceType::Aux | DeviceType::CdIn | DeviceType::SpdifIn | DeviceType::DigitalOtherIn)
    }

    pub fn color_name(&self) -> &'static str {
        match self.color {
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
            _ => "Unknown",
        }
    }
}

/// A user-visible audio port, built from a pin widget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    pub nid: u8,
    pub device: DeviceType,
    pub location: Location,
    pub color: u8,
    pub is_output: bool,
    /// `Some(true)` when something is plugged in, `None` when the pin cannot detect presence.
    pub plugged: Option<bool>,
    pub label: &'static str,
}

fn port_label(p: &PinConfig) -> &'static str {
    use DeviceType::*;
    use Location::*;
    match (p.device, p.location) {
        (Speaker, _) => "Speakers",
        (HeadphoneOut, Front) => "Headphones (front)",
        (HeadphoneOut, _) => "Headphones",
        (LineOut, Rear) => "Line out (rear)",
        (LineOut, Front) => "Line out (front)",
        (LineOut, _) => "Line out",
        (SpdifOut, _) => "S/PDIF out",
        (DigitalOtherOut, _) => "Digital out (HDMI/DP)",
        (MicIn, Front) => "Microphone (front)",
        (MicIn, Rear) => "Microphone (rear)",
        (MicIn, Internal) => "Internal microphone",
        (MicIn, _) => "Microphone",
        (LineIn, Front) => "Line in (front)",
        (LineIn, _) => "Line in",
        (Aux, _) => "Auxiliary in",
        (CdIn, _) => "CD in",
        (SpdifIn, _) => "S/PDIF in",
        (DigitalOtherIn, _) => "Digital in",
        _ => "Audio port",
    }
}

/// A discovered codec: widgets plus the audio function group they belong to.
#[derive(Debug, Clone)]
pub struct Codec {
    pub address: u8,
    pub vendor_id: u32,
    pub revision: u32,
    pub afg: u8,
    pub widgets: Vec<Widget>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CodecError {
    NoResponse,
    NoAudioFunctionGroup,
}

fn get_param<B: VerbBus>(bus: &mut B, codec: u8, nid: u8, param: u8) -> Option<u32> {
    bus.verb(verb12(codec, nid, VERB_GET_PARAM, param))
}

/// Reads a node's connection list, expanding range entries (`a-b`) as the spec describes.
pub(crate) fn read_connections<B: VerbBus>(bus: &mut B, codec: u8, nid: u8) -> Vec<u8> {
    let Some(len_raw) = get_param(bus, codec, nid, PAR_CONN_LIST_LEN) else { return Vec::new() };
    let long_form = len_raw & 0x80 != 0;
    let count = (len_raw & 0x7F) as usize;
    let per_word = if long_form { 2 } else { 4 };
    let mut raw: Vec<u16> = Vec::new();
    let mut idx = 0usize;
    while raw.len() < count {
        let Some(w) = bus.verb(verb12(codec, nid, VERB_GET_CONN_LIST, idx as u8)) else { break };
        for k in 0..per_word {
            if raw.len() >= count {
                break;
            }
            raw.push(if long_form { ((w >> (16 * k)) & 0xFFFF) as u16 } else { ((w >> (8 * k)) & 0xFF) as u16 });
        }
        idx += per_word;
    }
    let range_bit = if long_form { 0x8000 } else { 0x80 };
    let mask = range_bit - 1;
    let mut out: Vec<u8> = Vec::new();
    let mut prev: Option<u16> = None;
    for e in raw {
        let is_range = e & range_bit != 0;
        let nid = e & mask;
        if is_range {
            if let Some(p) = prev {
                for n in (p + 1)..=nid {
                    out.push(n as u8);
                }
            } else {
                out.push(nid as u8);
            }
        } else {
            out.push(nid as u8);
        }
        prev = Some(nid);
    }
    out
}

impl Codec {
    /// Enumerates one codec: vendor, audio function group and every widget under it.
    pub fn probe<B: VerbBus>(bus: &mut B, address: u8) -> Result<Codec, CodecError> {
        let vendor_id = get_param(bus, address, 0, PAR_VENDOR_ID).ok_or(CodecError::NoResponse)?;
        if vendor_id == 0 || vendor_id == 0xFFFF_FFFF {
            return Err(CodecError::NoResponse);
        }
        let revision = get_param(bus, address, 0, PAR_REVISION_ID).unwrap_or(0);
        let root = get_param(bus, address, 0, PAR_SUBORDINATE_NODE_COUNT).ok_or(CodecError::NoResponse)?;
        let (fg_start, fg_count) = (((root >> 16) & 0xFF) as u8, (root & 0xFF) as u8);
        let mut afg = None;
        for n in fg_start..fg_start.saturating_add(fg_count) {
            if let Some(t) = get_param(bus, address, n, PAR_FUNCTION_GROUP_TYPE) {
                if (t & 0xFF) as u8 == FG_AUDIO {
                    afg = Some(n);
                    break;
                }
            }
        }
        let afg = afg.ok_or(CodecError::NoAudioFunctionGroup)?;
        let sub = get_param(bus, address, afg, PAR_SUBORDINATE_NODE_COUNT).ok_or(CodecError::NoResponse)?;
        let (w_start, w_count) = (((sub >> 16) & 0xFF) as u8, (sub & 0xFF) as u8);
        let mut widgets = Vec::new();
        for nid in w_start..w_start.saturating_add(w_count) {
            let Some(cap) = get_param(bus, address, nid, PAR_AUDIO_WIDGET_CAP) else { continue };
            let kind = WidgetKind::from_cap(cap);
            let mut w = Widget { nid, kind, cap, connections: Vec::new(), amp_out: None, amp_in: None, pin: None, pin_caps: 0 };
            if cap & (1 << 8) != 0 {
                w.connections = read_connections(bus, address, nid);
            }
            // Amp caps: a widget with the "override" bit has its own; otherwise it inherits the AFG's.
            let own_out = cap & (1 << 3) != 0;
            let own_in = cap & (1 << 3) != 0;
            if w.has_amp_out() {
                let raw = if own_out { get_param(bus, address, nid, PAR_AMP_OUT_CAP) } else { get_param(bus, address, afg, PAR_AMP_OUT_CAP) };
                w.amp_out = raw.and_then(AmpCaps::decode);
            }
            if w.has_amp_in() {
                let raw = if own_in { get_param(bus, address, nid, PAR_AMP_IN_CAP) } else { get_param(bus, address, afg, PAR_AMP_IN_CAP) };
                w.amp_in = raw.and_then(AmpCaps::decode);
            }
            if kind == WidgetKind::PinComplex {
                w.pin_caps = get_param(bus, address, nid, PAR_PIN_CAP).unwrap_or(0);
                if let Some(cfg) = bus.verb(verb12(address, nid, VERB_GET_CFG_DEFAULT, 0)) {
                    w.pin = Some(PinConfig::decode(cfg));
                }
            }
            widgets.push(w);
        }
        Ok(Codec { address, vendor_id, revision, afg, widgets })
    }

    pub fn widget(&self, nid: u8) -> Option<&Widget> {
        self.widgets.iter().find(|w| w.nid == nid)
    }

    /// Finds a DAC that can feed `pin`, returning the chain `[dac, ..., pin]` (depth limited to avoid cycles).
    pub fn output_path(&self, pin: u8) -> Option<Vec<u8>> {
        fn walk(c: &Codec, nid: u8, depth: u8, trail: &mut Vec<u8>) -> bool {
            if depth > 6 {
                return false;
            }
            let Some(w) = c.widget(nid) else { return false };
            trail.push(nid);
            if w.kind == WidgetKind::AudioOutput {
                return true;
            }
            for &src in &w.connections {
                if trail.contains(&src) {
                    continue;
                }
                if walk(c, src, depth + 1, trail) {
                    return true;
                }
            }
            trail.pop();
            false
        }
        let mut trail = Vec::new();
        if walk(self, pin, 0, &mut trail) {
            trail.reverse();
            Some(trail)
        } else {
            None
        }
    }

    /// Finds the ADC reached from `pin` going the capture direction, returning `[pin, ..., adc]`.
    pub fn input_path(&self, pin: u8) -> Option<Vec<u8>> {
        for adc in self.widgets.iter().filter(|w| w.kind == WidgetKind::AudioInput) {
            fn reaches(c: &Codec, from: u8, target: u8, depth: u8, trail: &mut Vec<u8>) -> bool {
                if depth > 6 {
                    return false;
                }
                let Some(w) = c.widget(from) else { return false };
                trail.push(from);
                if from == target {
                    return true;
                }
                for &src in &w.connections {
                    if trail.contains(&src) {
                        continue;
                    }
                    if reaches(c, src, target, depth + 1, trail) {
                        return true;
                    }
                }
                trail.pop();
                false
            }
            let mut trail = Vec::new();
            if reaches(self, adc.nid, pin, 0, &mut trail) {
                trail.reverse();
                return Some(trail);
            }
        }
        None
    }

    /// User-visible ports built from connected pin widgets. Presence is read through `bus`.
    pub fn ports<B: VerbBus>(&self, bus: &mut B) -> Vec<Port> {
        let mut out = Vec::new();
        for w in &self.widgets {
            let Some(cfg) = w.pin else { continue };
            if !cfg.is_connected() || !(cfg.is_output() || cfg.is_input()) {
                continue;
            }
            let plugged = if w.has_presence_detect() {
                // Execute then read sense (some codecs need the trigger before the read).
                let _ = bus.verb(verb12(self.address, w.nid, VERB_EXEC_PIN_SENSE, 0));
                bus.verb(verb12(self.address, w.nid, VERB_GET_PIN_SENSE, 0)).map(|s| s & 0x8000_0000 != 0)
            } else if cfg.connectivity == Connectivity::Fixed {
                Some(true)
            } else {
                None
            };
            out.push(Port { nid: w.nid, device: cfg.device, location: cfg.location, color: cfg.color, is_output: cfg.is_output(), plugged, label: port_label(&cfg) });
        }
        out
    }
}

/// Builds the verbs that route a stream to an output pin and open the path.
///
/// `stream_tag` is 1..=15. The result is meant to be sent in order.
pub fn route_output_verbs(codec: &Codec, pin: u8, stream_tag: u8, gain_pct: u8, mute: bool, out: &mut Vec<u32>) -> Option<()> {
    let path = codec.output_path(pin)?;
    let a = codec.address;
    for (i, &nid) in path.iter().enumerate() {
        let w = codec.widget(nid)?;
        out.push(verb12(a, nid, VERB_SET_POWER, 0)); // D0
        match w.kind {
            WidgetKind::AudioOutput => {
                out.push(verb12(a, nid, VERB_SET_STREAM_CHAN, stream_tag << 4));
            }
            _ => {}
        }
        // Select the previous hop on selector-like widgets.
        if i > 0 && w.connections.len() > 1 {
            if let Some(idx) = w.connections.iter().position(|&c| c == path[i - 1]) {
                out.push(verb12(a, nid, VERB_SET_CONN_SEL, idx as u8));
            }
        }
        if let Some(caps) = w.amp_out {
            let step = if mute { 0 } else { caps.percent_to_step(gain_pct) };
            let mute_bit = if mute && caps.can_mute { 0x80 } else { 0 };
            // Set output amp (bit 15), both channels (bits 13,12), gain in low 7 bits, mute bit 7.
            out.push(verb4(a, nid, VERB16_SET_AMP_GAIN, 0xB000 | mute_bit as u16 | step as u16));
        }
        if let Some(caps) = w.amp_in {
            // Unmute the input amp that connects to the previous hop; leave others muted.
            if i > 0 {
                let idx = w.connections.iter().position(|&c| c == path[i - 1]).unwrap_or(0) as u16;
                let step = caps.num_steps.min(caps.offset) as u16;
                out.push(verb4(a, nid, VERB16_SET_AMP_GAIN, 0x7000 | (idx << 8) | step));
            }
        }
    }
    // Finally configure the pin itself.
    let pin_w = codec.widget(pin)?;
    let cfg = pin_w.pin?;
    let mut ctl = PIN_CTL_OUT_EN;
    if cfg.device == DeviceType::HeadphoneOut && pin_w.can_headphone_drive() {
        ctl |= PIN_CTL_HP_EN;
    }
    out.push(verb12(a, pin, VERB_SET_PIN_CTL, ctl));
    out.push(verb12(a, pin, VERB_SET_EAPD, 0x02));
    Some(())
}

/// Builds the verbs that route an input pin to an ADC on `stream_tag`.
pub fn route_input_verbs(codec: &Codec, pin: u8, stream_tag: u8, gain_pct: u8, out: &mut Vec<u32>) -> Option<()> {
    let path = codec.input_path(pin)?;
    let a = codec.address;
    for (i, &nid) in path.iter().enumerate() {
        let w = codec.widget(nid)?;
        out.push(verb12(a, nid, VERB_SET_POWER, 0));
        if w.kind == WidgetKind::AudioInput {
            out.push(verb12(a, nid, VERB_SET_STREAM_CHAN, stream_tag << 4));
        }
        // The path is [pin, ..., adc]; each widget after the pin selects its predecessor.
        if i > 0 && w.connections.len() > 1 {
            if let Some(idx) = w.connections.iter().position(|&c| c == path[i - 1]) {
                out.push(verb12(a, nid, VERB_SET_CONN_SEL, idx as u8));
            }
        }
        if let Some(caps) = w.amp_in {
            let idx = if i > 0 { w.connections.iter().position(|&c| c == path[i - 1]).unwrap_or(0) as u16 } else { 0 };
            let step = caps.percent_to_step(gain_pct) as u16;
            out.push(verb4(a, nid, VERB16_SET_AMP_GAIN, 0x7000 | (idx << 8) | step));
        }
    }
    let pin_w = codec.widget(pin)?;
    let mut ctl = PIN_CTL_IN_EN;
    if pin_w.pin?.device == DeviceType::MicIn {
        ctl |= PIN_CTL_VREF_80;
    }
    out.push(verb12(a, pin, VERB_SET_PIN_CTL, ctl));
    Some(())
}

/// Chooses the best output pin: a plugged-in headphone jack wins, then line-out, then speakers.
pub fn pick_default_output(ports: &[Port]) -> Option<u8> {
    let rank = |p: &Port| -> i32 {
        let plugged = p.plugged == Some(true);
        match (p.device, plugged) {
            (DeviceType::HeadphoneOut, true) => 100,
            (DeviceType::LineOut, true) => 90,
            (DeviceType::Speaker, _) => 50,
            (DeviceType::LineOut, false) => 20,
            (DeviceType::HeadphoneOut, false) => 10,
            (DeviceType::DigitalOtherOut, _) | (DeviceType::SpdifOut, _) => if plugged { 80 } else { 1 },
            _ => 0,
        }
    };
    ports.iter().filter(|p| p.is_output).max_by_key(|p| rank(p)).map(|p| p.nid)
}

pub fn pick_default_input(ports: &[Port]) -> Option<u8> {
    let rank = |p: &Port| -> i32 {
        let plugged = p.plugged == Some(true);
        match (p.device, plugged, p.location) {
            (DeviceType::MicIn, true, _) => 100,
            (DeviceType::MicIn, false, Location::Internal) => 60,
            (DeviceType::MicIn, _, _) => 30,
            (DeviceType::LineIn, true, _) => 70,
            (DeviceType::LineIn, false, _) => 10,
            _ => 0,
        }
    };
    ports.iter().filter(|p| !p.is_output).max_by_key(|p| rank(p)).map(|p| p.nid)
}
