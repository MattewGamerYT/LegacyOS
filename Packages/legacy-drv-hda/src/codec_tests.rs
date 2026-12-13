//! Unit tests for the codec layer, driven through a software model of a codec's verb interface.
//! The topology follows the Realtek ALC887 layout used on many AM4 boards.

use crate::codec::*;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

struct ModelNode {
    params: BTreeMap<u8, u32>,
    conns: Vec<u8>,
    cfg: u32,
    sense: u32,
}

struct ModelCodec {
    addr: u8,
    nodes: BTreeMap<u8, ModelNode>,
}

fn node(kind: u32, extra_cap: u32, conns: &[u8]) -> ModelNode {
    let mut params = BTreeMap::new();
    let mut cap = (kind << 20) | extra_cap | 1; // stereo
    if !conns.is_empty() {
        cap |= 1 << 8; // connection list present
    }
    params.insert(PAR_AUDIO_WIDGET_CAP, cap);
    ModelNode { params, conns: conns.to_vec(), cfg: 0, sense: 0 }
}

impl ModelCodec {
    /// 0x02/0x03 DAC, 0x04/0x05 ADC, 0x0B/0x0C mixers, 0x14 speaker, 0x15 headphone (presence detect),
    /// 0x18 rear mic, 0x1A line-in, 0x1B line-out, 0x1C unconnected pin.
    fn alc887_like() -> Self {
        let mut nodes = BTreeMap::new();
        let mut root = ModelNode { params: BTreeMap::new(), conns: Vec::new(), cfg: 0, sense: 0 };
        root.params.insert(PAR_VENDOR_ID, 0x10EC_0887);
        root.params.insert(PAR_REVISION_ID, 0x0010_0302);
        root.params.insert(PAR_SUBORDINATE_NODE_COUNT, (1 << 16) | 1);
        nodes.insert(0, root);
        let mut afg = ModelNode { params: BTreeMap::new(), conns: Vec::new(), cfg: 0, sense: 0 };
        afg.params.insert(PAR_FUNCTION_GROUP_TYPE, FG_AUDIO as u32);
        afg.params.insert(PAR_SUBORDINATE_NODE_COUNT, (2 << 16) | 27); // nids 2..=28
        afg.params.insert(PAR_AMP_OUT_CAP, 0x8000_0000 | (3 << 16) | (0x1F << 8) | 0x1F);
        afg.params.insert(PAR_AMP_IN_CAP, 0x8000_0000 | (3 << 16) | (0x1F << 8));
        nodes.insert(1, afg);
        for nid in 2u8..=28 {
            nodes.insert(nid, node(0xF, 0, &[]));
        }
        let out_amp = 1 << 2;
        let in_amp = 1 << 1;
        nodes.insert(0x02, node(0, out_amp, &[]));
        nodes.insert(0x03, node(0, out_amp, &[]));
        nodes.insert(0x04, node(1, in_amp, &[0x0C]));
        nodes.insert(0x05, node(1, in_amp, &[0x0B]));
        nodes.insert(0x0B, node(2, in_amp, &[0x18, 0x1A, 0x02]));
        nodes.insert(0x0C, node(2, in_amp, &[0x18, 0x1A]));
        let pin_out = (1 << 4) | (1 << 2); // output capable + presence detect

        let mut sp = node(4, out_amp, &[0x0C, 0x02]);
        sp.params.insert(PAR_PIN_CAP, 1 << 4);
        sp.cfg = (2 << 30) | (1 << 28) | (1 << 24) | (0x1 << 20) | 0x40; // fixed, internal, speaker
        nodes.insert(0x14, sp);

        let mut hp = node(4, out_amp, &[0x0C, 0x02, 0x03]);
        hp.params.insert(PAR_PIN_CAP, pin_out | (1 << 3));
        hp.cfg = (2 << 24) | (0x2 << 20) | (4 << 12) | 0x11; // jack, front, headphone, green
        nodes.insert(0x15, hp);

        let mut mic = node(4, in_amp, &[]);
        mic.params.insert(PAR_PIN_CAP, (1 << 5) | (1 << 2));
        mic.cfg = (1 << 24) | (0xA << 20) | (9 << 12) | 0x20; // jack, rear, mic, pink
        nodes.insert(0x18, mic);

        let mut li = node(4, in_amp, &[]);
        li.params.insert(PAR_PIN_CAP, (1 << 5) | (1 << 2));
        li.cfg = (1 << 24) | (0x8 << 20) | (3 << 12) | 0x30; // jack, rear, line in, blue
        nodes.insert(0x1A, li);

        let mut lo = node(4, out_amp, &[0x0C, 0x02]);
        lo.params.insert(PAR_PIN_CAP, pin_out);
        lo.cfg = (1 << 24) | (4 << 12) | 0x40; // jack, rear, line out, green
        nodes.insert(0x1B, lo);

        let mut nc = node(4, 0, &[]);
        nc.cfg = 1 << 30; // no physical connection
        nodes.insert(0x1C, nc);
        Self { addr: 0, nodes }
    }
}

impl VerbBus for ModelCodec {
    fn verb(&mut self, cmd: u32) -> Option<u32> {
        if (cmd >> 28) as u8 != self.addr {
            return None;
        }
        let nid = ((cmd >> 20) & 0xFF) as u8;
        let n = self.nodes.get_mut(&nid)?;
        let payload = (cmd & 0xFF) as u8;
        match (cmd >> 8) & 0xFFF {
            VERB_GET_PARAM if payload == PAR_CONN_LIST_LEN => Some(n.conns.len() as u32),
            VERB_GET_PARAM => Some(*n.params.get(&payload).unwrap_or(&0)),
            VERB_GET_CONN_LIST => {
                let base = payload as usize;
                let mut w = 0u32;
                for k in 0..4 {
                    if let Some(&c) = n.conns.get(base + k) {
                        w |= (c as u32) << (8 * k);
                    }
                }
                Some(w)
            }
            VERB_GET_CFG_DEFAULT => Some(n.cfg),
            VERB_GET_PIN_SENSE => Some(n.sense),
            _ => Some(0),
        }
    }
}

#[test]
fn verb_encoding_matches_spec_examples() {
    assert_eq!(verb12(0, 0, VERB_GET_PARAM, PAR_VENDOR_ID), 0x000F_0000);
    assert_eq!(verb12(2, 0x15, VERB_GET_CFG_DEFAULT, 0), 0x215F_1C00);
    assert_eq!(verb4(0, 4, VERB16_SET_AMP_GAIN, 0xB020), 0x0043_B020);
}

#[test]
fn amp_caps_math() {
    let c = AmpCaps::decode(0x8003_1F1F).unwrap();
    assert_eq!((c.offset, c.num_steps, c.step_size_quarter_db, c.can_mute), (0x1F, 0x1F, 4, true));
    assert_eq!(c.percent_to_step(0), 0);
    assert_eq!(c.percent_to_step(100), 0x1F);
    assert_eq!(c.percent_to_step(50), 16);
    assert_eq!(c.step_to_decidb(0x1F), 0);
    assert_eq!(c.step_to_decidb(0), -0x1F * 4 * 25);
    assert!(AmpCaps::decode(0).is_none());
}

#[test]
fn pin_config_decode() {
    let p = PinConfig::decode(0x0101_4010);
    assert_eq!(p.connectivity, Connectivity::Jack);
    assert_eq!(p.device, DeviceType::LineOut);
    assert_eq!(p.location, Location::Rear);
    assert_eq!(p.color_name(), "Green");
    assert_eq!((p.association, p.sequence), (1, 0));
    assert!(!PinConfig::decode(0x4011_11F0).is_connected());
    let sp = PinConfig::decode(0x9017_0110);
    assert_eq!((sp.connectivity, sp.device, sp.location), (Connectivity::Fixed, DeviceType::Speaker, Location::Internal));
    let mic = PinConfig::decode(0x02A1_9040);
    assert_eq!((mic.device, mic.location, mic.color_name()), (DeviceType::MicIn, Location::Front, "Pink"));
}

#[test]
fn probe_enumerates_codec() {
    let mut m = ModelCodec::alc887_like();
    let c = Codec::probe(&mut m, 0).unwrap();
    assert_eq!((c.vendor_id, c.afg), (0x10EC_0887, 1));
    assert_eq!(c.widget(0x02).unwrap().kind, WidgetKind::AudioOutput);
    assert_eq!(c.widget(0x04).unwrap().kind, WidgetKind::AudioInput);
    assert_eq!(c.widget(0x0B).unwrap().kind, WidgetKind::AudioMixer);
    assert_eq!(c.widget(0x15).unwrap().kind, WidgetKind::PinComplex);
    assert_eq!(c.widget(0x02).unwrap().amp_out.unwrap().num_steps, 0x1F);
    assert_eq!(c.widget(0x0B).unwrap().connections, vec![0x18, 0x1A, 0x02]);
    let mut other = ModelCodec::alc887_like();
    other.addr = 5;
    assert_eq!(Codec::probe(&mut other, 0).unwrap_err(), CodecError::NoResponse);
}

#[test]
fn path_finding() {
    let mut m = ModelCodec::alc887_like();
    let c = Codec::probe(&mut m, 0).unwrap();
    let p = c.output_path(0x15).unwrap();
    assert_eq!((*p.first().unwrap(), *p.last().unwrap()), (0x02, 0x15));
    assert_eq!(c.output_path(0x1B).unwrap(), vec![0x02, 0x1B]);
    let ip = c.input_path(0x18).unwrap();
    assert_eq!(*ip.first().unwrap(), 0x18);
    assert!(matches!(*ip.last().unwrap(), 0x04 | 0x05));
    assert!(c.output_path(0x18).is_none());
}

#[test]
fn ports_and_presence() {
    let mut m = ModelCodec::alc887_like();
    let c = Codec::probe(&mut m, 0).unwrap();
    let ports = c.ports(&mut m);
    assert!(ports.iter().all(|p| p.nid != 0x1C));
    let hp = ports.iter().find(|p| p.nid == 0x15).unwrap();
    assert_eq!((hp.label, hp.plugged), ("Headphones (front)", Some(false)));
    assert_eq!(ports.iter().find(|p| p.nid == 0x14).unwrap().plugged, Some(true));
    m.nodes.get_mut(&0x15).unwrap().sense = 0x8000_0000;
    let ports = c.ports(&mut m);
    assert_eq!(ports.iter().find(|p| p.nid == 0x15).unwrap().plugged, Some(true));
    assert_eq!(pick_default_output(&ports), Some(0x15));
    m.nodes.get_mut(&0x15).unwrap().sense = 0;
    assert_eq!(pick_default_output(&c.ports(&mut m)), Some(0x14));
}

#[test]
fn default_input_prefers_plugged_mic() {
    let mut m = ModelCodec::alc887_like();
    let c = Codec::probe(&mut m, 0).unwrap();
    assert!(pick_default_input(&c.ports(&mut m)).is_some());
    m.nodes.get_mut(&0x18).unwrap().sense = 0x8000_0000;
    assert_eq!(pick_default_input(&c.ports(&mut m)), Some(0x18));
}

#[test]
fn output_routing_verbs() {
    let mut m = ModelCodec::alc887_like();
    let c = Codec::probe(&mut m, 0).unwrap();
    let mut v = Vec::new();
    route_output_verbs(&c, 0x15, 1, 100, false, &mut v).unwrap();
    assert!(v.contains(&verb12(0, 0x02, VERB_SET_STREAM_CHAN, 0x10)));
    assert!(v.contains(&verb12(0, 0x15, VERB_SET_PIN_CTL, PIN_CTL_OUT_EN | PIN_CTL_HP_EN)));
    assert!(v.contains(&verb4(0, 0x02, VERB16_SET_AMP_GAIN, 0xB000 | 0x1F)));
    assert!(v.contains(&verb12(0, 0x15, VERB_SET_CONN_SEL, 1)));
    let mut mv = Vec::new();
    route_output_verbs(&c, 0x15, 1, 100, true, &mut mv).unwrap();
    assert!(mv.contains(&verb4(0, 0x02, VERB16_SET_AMP_GAIN, 0xB000 | 0x80)));
}

#[test]
fn input_routing_verbs() {
    let mut m = ModelCodec::alc887_like();
    let c = Codec::probe(&mut m, 0).unwrap();
    let mut v = Vec::new();
    route_input_verbs(&c, 0x18, 2, 80, &mut v).unwrap();
    assert!(v.contains(&verb12(0, 0x04, VERB_SET_STREAM_CHAN, 0x20)));
    assert!(v.contains(&verb12(0, 0x18, VERB_SET_PIN_CTL, PIN_CTL_IN_EN | PIN_CTL_VREF_80)));
    assert!(route_input_verbs(&c, 0x14, 1, 50, &mut Vec::new()).is_none());
}

#[test]
fn range_connection_lists_expand() {
    struct Bus;
    impl VerbBus for Bus {
        fn verb(&mut self, cmd: u32) -> Option<u32> {
            match (cmd >> 8) & 0xFFF {
                VERB_GET_PARAM => Some(3),
                // entries: 0x10, range up to 0x12, 0x20
                VERB_GET_CONN_LIST => Some(0x10 | (0x92 << 8) | (0x20 << 16)),
                _ => Some(0),
            }
        }
    }
    assert_eq!(read_connections(&mut Bus, 0, 5), vec![0x10, 0x11, 0x12, 0x20]);
}
