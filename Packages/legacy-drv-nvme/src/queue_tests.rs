use crate::queue::*;
use crate::{NvmeCqEntry, NvmeSqEntry};

#[test]
fn struct_layouts_match_the_spec() {
    // Submission entries are 64 bytes and completions 16 bytes (the CC.IOSQES/IOCQES values depend on it).
    assert_eq!(core::mem::size_of::<NvmeSqEntry>(), 64);
    assert_eq!(core::mem::size_of::<NvmeCqEntry>(), 16);
    assert_eq!(CC_ENABLE_4K, 0x0046_0001);
}

#[test]
fn cap_decoding() {
    // MQES=0x3FFF, TO=0x14 (10.5 s), DSTRD=0, CSS bit 37 set, MPSMIN=0, MPSMAX=4
    let raw: u64 = 0x3FFF | (0x14 << 24) | (1 << 37) | (4 << 52);
    let c = Cap::decode(raw);
    assert_eq!(c.max_entries(), 0x4000);
    assert_eq!(c.timeout_ms(), 10_500);
    assert_eq!(c.doorbell_stride(), 4);
    assert!(c.nvm_command_set);
    assert_eq!((c.mpsmin, c.mpsmax), (0, 4));
    assert_eq!(Cap::decode(2 << 32).doorbell_stride(), 16);
    // MQES is zero based; the largest encodable queue (65536) does not fit a u16, so it saturates.
    assert_eq!(Cap::decode(0xFFFF).max_entries(), u16::MAX);
}

#[test]
fn doorbells() {
    assert_eq!(sq_tail_doorbell(0, 4), 0x1000);
    assert_eq!(cq_head_doorbell(0, 4), 0x1004);
    assert_eq!(sq_tail_doorbell(1, 4), 0x1008);
    assert_eq!(cq_head_doorbell(1, 4), 0x100C);
    assert_eq!(sq_tail_doorbell(1, 8), 0x1010);
}

#[test]
fn cid_never_zero_or_ffff() {
    let mut a = CidAlloc::new();
    let mut seen_wrap = false;
    for _ in 0..140_000 {
        let c = a.next();
        assert!(c != 0 && c != 0xFFFF);
        if c == 1 {
            seen_wrap = true;
        }
    }
    assert!(seen_wrap);
}

#[test]
fn command_encoding() {
    let id = identify(7, CNS_CONTROLLER, 0, 0x1234_5000);
    assert_eq!(id.cdw0, 0x0007_0006);
    assert_eq!((id.prp1, id.cdw10), (0x1234_5000, 1));
    let cq = create_io_cq(2, 1, 64, 0xAAA000, false);
    assert_eq!(cq.cdw0 & 0xFF, ADMIN_CREATE_CQ as u32);
    assert_eq!(cq.cdw10, (63 << 16) | 1);
    assert_eq!(cq.cdw11, 1);
    let sq = create_io_sq(3, 1, 64, 0xBBB000, 1);
    assert_eq!(sq.cdw10, (63 << 16) | 1);
    assert_eq!(sq.cdw11, (1 << 16) | 1);
    let f = set_num_queues(4, 1, 1);
    assert_eq!((f.cdw10, f.cdw11), (7, 0));
    let r = read_write(false, 9, 1, 0x1_2345_6789, 8, 0x1000, 0);
    assert_eq!(r.cdw0 & 0xFF, NVM_READ as u32);
    assert_eq!((r.cdw10, r.cdw11, r.cdw12), (0x2345_6789, 1, 7));
    let w = read_write(true, 9, 1, 0, 1, 0x1000, 0);
    assert_eq!((w.cdw0 & 0xFF, w.cdw12), (NVM_WRITE as u32, 0));
}

#[test]
fn status_decode() {
    let ok = NvmeCqEntry { status: 0x0001, ..Default::default() }; // phase=1, status 0
    assert!(Status::from_cq(&ok).success());
    // SCT=0 SC=0x80 (LBA out of range), phase 1, DNR set
    let st = (0x80u16 << 1) | (1 << 15) | 1;
    let s = Status::from_cq(&NvmeCqEntry { status: st, ..Default::default() });
    assert!(!s.success());
    assert_eq!(s.describe(), "LBA out of range");
    assert!(s.do_not_retry);
    let s2 = Status::from_cq(&NvmeCqEntry { status: (0x02u16 << 1) | (1 << 9), ..Default::default() });
    assert_eq!((s2.sct, s2.code), (1, 2));
    assert_eq!(s2.describe(), "invalid queue size");
}

#[test]
fn completion_phase_flips_on_wrap() {
    let mut cq = CqState::new(4);
    let fresh = NvmeCqEntry { status: 1, ..Default::default() };
    let stale = NvmeCqEntry { status: 0, ..Default::default() };
    assert!(cq.is_new(&fresh));
    assert!(!cq.is_new(&stale));
    for _ in 0..3 {
        cq.advance();
    }
    assert_eq!((cq.head, cq.phase), (3, true));
    assert_eq!(cq.advance(), 0);
    assert!(!cq.phase);
    // After the wrap a phase-0 entry is the new one and the old phase-1 entry is stale.
    assert!(cq.is_new(&stale));
    assert!(!cq.is_new(&fresh));
}

#[test]
fn submission_ring_full_condition() {
    let mut sq = SqState::new(4);
    assert_eq!(sq.push(), Some((0, 1)));
    assert_eq!(sq.push(), Some((1, 2)));
    assert_eq!(sq.push(), Some((2, 3)));
    assert_eq!(sq.push(), None); // one slot is always kept free
    sq.head_seen = 2;
    assert_eq!(sq.push(), Some((3, 0)));
    assert_eq!(sq.tail, 0);
}

#[test]
fn prp_selection() {
    const P: usize = 4096;
    // One page, aligned.
    assert_eq!(prp_for(0x10000, 4096, P), (0x10000, 0, false));
    // Small transfer inside a page.
    assert_eq!(prp_for(0x10200, 512, P), (0x10200, 0, false));
    // Exactly two pages aligned: PRP2 is the second page.
    assert_eq!(prp_for(0x10000, 8192, P), (0x10000, 0x11000, false));
    // Unaligned start that spills into one extra page.
    assert_eq!(prp_for(0x10800, 4096, P), (0x10800, 0x11000, false));
    // Three pages need a list.
    assert_eq!(prp_for(0x10000, 12288, P), (0x10000, 0, true));
    // Unaligned 8 KiB spans three pages and needs a list.
    assert_eq!(prp_for(0x10800, 8192, P), (0x10800, 0, true));
}

#[test]
fn prp_list_contents() {
    let mut l = [0u64; 8];
    let n = fill_prp_list(&mut l, 0x10000, 4 * 4096, 4096);
    assert_eq!(n, 3);
    assert_eq!(&l[..3], &[0x11000, 0x12000, 0x13000]);
    // Unaligned start: the first page is partial, following entries are page aligned.
    let mut l2 = [0u64; 8];
    let n2 = fill_prp_list(&mut l2, 0x10800, 8192, 4096);
    assert_eq!(n2, 2);
    assert_eq!(&l2[..2], &[0x11000, 0x12000]);
}

#[test]
fn identify_namespace_parse() {
    let mut d = [0u8; 4096];
    d[0..8].copy_from_slice(&0x1D1C_5970u64.to_le_bytes()); // 500 GB class drive
    d[26] = 0x01; // LBA format 1 active
    d[128 + 4..128 + 8].copy_from_slice(&((9u32) << 16).to_le_bytes()); // format 1: 512 B
    d[128..128 + 4].copy_from_slice(&((12u32) << 16).to_le_bytes()); // format 0: 4096 B (inactive)
    let n = NamespaceInfo::parse(&d).unwrap();
    assert_eq!((n.blocks, n.block_size), (0x1D1C_5970, 512));
    assert_eq!(n.bytes(), 0x1D1C_5970u64 * 512);
    d[26] = 0;
    assert_eq!(NamespaceInfo::parse(&d).unwrap().block_size, 4096);
    assert!(NamespaceInfo::parse(&d[..100]).is_none());
    d[128] = 0;
    d[130] = 3; // 8-byte sectors are invalid
    assert!(NamespaceInfo::parse(&d).is_none());
}

#[test]
fn identify_controller_parse() {
    let mut d = [0u8; 4096];
    d[0] = 0x4D;
    d[1] = 0x14; // vendor 0x144D (Samsung)
    d[4..24].copy_from_slice(b"S4EVNX0N123456      ");
    d[24..64].copy_from_slice(b"Samsung SSD 970 EVO Plus 500GB          ");
    d[64..72].copy_from_slice(b"2B2QEXM7");
    d[77] = 9;
    d[516] = 1;
    let c = ControllerIdent::parse(&d).unwrap();
    assert_eq!(c.vendor_id, 0x144D);
    assert_eq!(c.model_str(), "Samsung SSD 970 EVO Plus 500GB");
    assert_eq!(c.serial_str(), "S4EVNX0N123456");
    assert_eq!(c.firmware_str(), "2B2QEXM7");
    assert_eq!(c.max_transfer(4096), 4096 << 9);
    assert_eq!(c.namespaces, 1);
    let mut d2 = d;
    d2[77] = 0;
    assert_eq!(ControllerIdent::parse(&d2).unwrap().max_transfer(4096), u64::MAX);
}
