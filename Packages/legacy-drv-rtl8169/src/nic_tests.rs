//! Drives `Nic` against a model of the hardware side of the DMA rings: a fake register file whose
//! reset bit clears, and a "device" that completes TX descriptors and fills RX buffers.

use crate::nic::*;
use crate::ring::*;
use std::vec::Vec;

struct Fixture {
    regs: Vec<u8>,
    tx_desc: Vec<Desc>,
    rx_desc: Vec<Desc>,
    tx_buf: Vec<u8>,
    rx_buf: Vec<u8>,
    /// The device's own position in the TX ring: a NIC fetches descriptors in ring order.
    dev_tx: usize,
}

impl Fixture {
    fn new() -> Box<Self> {
        Box::new(Self {
            regs: std::vec![0; 0x100],
            tx_desc: std::vec![Desc::default(); RING_ENTRIES],
            rx_desc: std::vec![Desc::default(); RING_ENTRIES],
            tx_buf: std::vec![0xAA; RING_ENTRIES * RX_BUF_SIZE],
            rx_buf: std::vec![0; RING_ENTRIES * RX_BUF_SIZE],
            dev_tx: 0,
        })
    }
    fn mem(&mut self) -> DmaMem {
        // "Physical" addresses are just the host addresses: the model device dereferences them.
        DmaMem {
            tx_desc: self.tx_desc.as_mut_ptr(),
            tx_desc_phys: self.tx_desc.as_ptr() as u64,
            rx_desc: self.rx_desc.as_mut_ptr(),
            rx_desc_phys: self.rx_desc.as_ptr() as u64,
            tx_bufs: core::array::from_fn(|i| {
                let p = unsafe { self.tx_buf.as_mut_ptr().add(i * RX_BUF_SIZE) };
                BufPtr { virt: p, phys: p as u64 }
            }),
            rx_bufs: core::array::from_fn(|i| {
                let p = unsafe { self.rx_buf.as_mut_ptr().add(i * RX_BUF_SIZE) };
                BufPtr { virt: p, phys: p as u64 }
            }),
        }
    }
    fn reg32(&self, o: usize) -> u32 {
        u32::from_le_bytes(self.regs[o..o + 4].try_into().unwrap())
    }
    /// The device completes every TX descriptor it owns, returning the frames it "put on the wire".
    fn device_transmit(&mut self) -> Vec<Vec<u8>> {
        let mut wire = Vec::new();
        // Walk the ring from the device's own read position and stop at the first descriptor
        // it does not own, exactly as the hardware does.
        loop {
            let d = &mut self.tx_desc[self.dev_tx];
            if d.opts1 & DESC_OWN == 0 {
                break;
            }
            assert!(d.opts1 & FIRST_FRAG != 0 && d.opts1 & LAST_FRAG != 0, "single-fragment frames only");
            let len = (d.opts1 & 0x3FFF) as usize;
            let buf = unsafe { core::slice::from_raw_parts(d.addr as *const u8, len) };
            wire.push(buf.to_vec());
            d.opts1 &= !DESC_OWN; // done
            self.dev_tx = (self.dev_tx + 1) % RING_ENTRIES;
        }
        wire
    }
    /// The device delivers `frame` (without FCS) into the next RX buffer the NIC owns.
    fn device_receive(&mut self, next: &mut usize, frame: &[u8], error: bool) {
        let d = &mut self.rx_desc[*next];
        assert!(d.opts1 & DESC_OWN != 0, "driver left no buffer for the NIC");
        let buf = unsafe { core::slice::from_raw_parts_mut(d.addr as *mut u8, RX_BUF_SIZE) };
        buf[..frame.len()].copy_from_slice(frame);
        let last = d.opts1 & RING_END;
        d.opts1 = last | (frame.len() + FCS_LEN) as u32 | if error { RX_RES } else { 0 }; // OWN cleared
        *next = (*next + 1) % RING_ENTRIES;
    }
}

/// Starts the driver while a "chip" thread clears the self-clearing reset bit, as the hardware does
/// a few microseconds after a software reset is requested.
fn start(fx: &mut Fixture) -> Nic {
    let mem = fx.mem();
    let reg = fx.regs.as_mut_ptr() as usize;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    let chip = std::thread::spawn(move || {
        let cmd = (reg + REG_CHIP_CMD) as *mut u8;
        while !flag.load(std::sync::atomic::Ordering::Relaxed) {
            unsafe {
                let v = core::ptr::read_volatile(cmd);
                if v & CMD_RESET != 0 {
                    core::ptr::write_volatile(cmd, v & !CMD_RESET);
                }
            }
            std::thread::yield_now();
        }
    });
    let n = unsafe { Nic::start(fx.regs.as_mut_ptr(), mem).unwrap() };
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    chip.join().unwrap();
    n
}

fn frame(tag: u8, len: usize) -> Vec<u8> {
    (0..len).map(|i| tag.wrapping_add(i as u8)).collect()
}

#[test]
fn bring_up_programs_the_documented_registers() {
    let mut fx = Fixture::new();
    let (txp, rxp) = (fx.tx_desc.as_ptr() as u64, fx.rx_desc.as_ptr() as u64);
    let _n = start(&mut fx);
    assert_eq!(fx.reg32(REG_TX_DESC_LO) as u64 | (fx.reg32(REG_TX_DESC_HI) as u64) << 32, txp);
    assert_eq!(fx.reg32(REG_RX_DESC_LO) as u64 | (fx.reg32(REG_RX_DESC_HI) as u64) << 32, rxp);
    assert_eq!(fx.regs[REG_CHIP_CMD] & (CMD_RX_ENABLE | CMD_TX_ENABLE), CMD_RX_ENABLE | CMD_TX_ENABLE);
    assert_eq!(fx.regs[REG_CFG9346], CFG9346_LOCK, "config registers are locked again after setup");
    assert_eq!(u16::from_le_bytes([fx.regs[REG_INTR_MASK], fx.regs[REG_INTR_MASK + 1]]), 0);
    // Every RX buffer is owned by the NIC and only the last carries the end marker.
    assert!(fx.rx_desc.iter().all(|d| d.opts1 & DESC_OWN != 0));
    assert_eq!(fx.rx_desc.iter().filter(|d| d.opts1 & RING_END != 0).count(), 1);
    assert_ne!(fx.rx_desc[RING_ENTRIES - 1].opts1 & RING_END, 0);
    assert_ne!(fx.tx_desc[RING_ENTRIES - 1].opts1 & RING_END, 0);
    assert!(fx.tx_desc.iter().all(|d| d.opts1 & DESC_OWN == 0));
}

#[test]
fn reset_that_never_completes_is_reported() {
    // A register file where the reset bit sticks: model by pointing at memory that re-asserts it.
    // The driver writes CMD_RESET and polls; with a stuck bit it must give up with an error.
    struct Stuck(Box<[u8; 0x100]>);
    let mut fx = Fixture::new();
    let mut stuck = Stuck(Box::new([CMD_RESET; 0x100]));
    let mem = fx.mem();
    // The stuck bit is rewritten by nobody, so reading returns CMD_RESET forever.
    let r = unsafe { Nic::start(stuck.0.as_mut_ptr(), mem) };
    assert!(matches!(r, Err(NicError::ResetTimeout)));
}

#[test]
fn transmit_delivers_exact_bytes_and_pads_short_frames() {
    let mut fx = Fixture::new();
    let mut n = start(&mut fx);
    let big = frame(0x10, 300);
    n.send(&big).unwrap();
    assert_eq!(fx.regs[REG_TX_POLL], TX_POLL_NPQ, "doorbell rung");
    let wire = fx.device_transmit();
    assert_eq!(wire, std::vec![big.clone()]);

    // A 42-byte ARP-sized frame goes out padded with zeros to 60, never leaking the 0xAA fill.
    let arp = frame(0x70, 42);
    n.send(&arp).unwrap();
    let wire = fx.device_transmit();
    assert_eq!(wire[0].len(), 60);
    assert_eq!(&wire[0][..42], &arp[..]);
    assert!(wire[0][42..].iter().all(|&b| b == 0));
}

#[test]
fn transmit_survives_many_more_frames_than_the_ring_holds() {
    let mut fx = Fixture::new();
    let mut n = start(&mut fx);
    let mut sent = Vec::new();
    for i in 0..200u32 {
        let f = frame(i as u8, 60 + (i as usize % 200));
        n.send(&f).unwrap_or_else(|e| panic!("frame {} failed: {:?}", i, e));
        sent.push(f);
        // The device drains the ring after every few frames, like a NIC running behind the CPU.
        if i % 5 == 4 {
            for w in fx.device_transmit() {
                let want = sent.remove(0);
                assert_eq!(w, want);
            }
        }
    }
    for w in fx.device_transmit() {
        assert_eq!(w, sent.remove(0));
    }
    assert!(sent.is_empty());
    assert_eq!(n.tx_frames, 200);
}

#[test]
fn a_full_ring_is_reported_not_overwritten() {
    let mut fx = Fixture::new();
    let mut n = start(&mut fx);
    let mut ok = 0;
    loop {
        match n.send(&frame(1, 100)) {
            Ok(()) => ok += 1,
            Err(NicError::Tx(TxError::RingFull)) => break,
            Err(e) => panic!("{:?}", e),
        }
    }
    assert_eq!(ok, RING_ENTRIES - 1);
    // Once the device completes them the driver recovers.
    fx.device_transmit();
    assert!(n.send(&frame(2, 100)).is_ok());
}

#[test]
fn receive_returns_frames_in_order_without_fcs() {
    let mut fx = Fixture::new();
    let mut n = start(&mut fx);
    let mut out = [0u8; 2048];
    assert_eq!(n.recv(&mut out), None);
    let mut next = 0;
    let a = frame(1, 64);
    let b = frame(9, 1514);
    fx.device_receive(&mut next, &a, false);
    fx.device_receive(&mut next, &b, false);
    assert_eq!(n.recv(&mut out), Some(64));
    assert_eq!(&out[..64], &a[..]);
    assert_eq!(n.recv(&mut out), Some(1514));
    assert_eq!(&out[..1514], &b[..]);
    assert_eq!(n.recv(&mut out), None);
    assert_eq!(n.rx_frames, 2);
}

#[test]
fn errored_frames_are_dropped_and_the_buffer_is_returned() {
    let mut fx = Fixture::new();
    let mut n = start(&mut fx);
    let mut out = [0u8; 2048];
    let mut next = 0;
    fx.device_receive(&mut next, &frame(5, 80), true); // bad frame first
    fx.device_receive(&mut next, &frame(6, 90), false);
    // The bad frame is skipped silently, the good one is delivered.
    assert_eq!(n.recv(&mut out), Some(90));
    assert_eq!(n.rx_errors, 1);
    assert!(fx.rx_desc[0].opts1 & DESC_OWN != 0, "errored buffer was handed back to the NIC");
}

#[test]
fn receive_ring_never_runs_out_over_a_long_stream() {
    let mut fx = Fixture::new();
    let mut n = start(&mut fx);
    let mut out = [0u8; 2048];
    let mut next = 0;
    for i in 0..500u32 {
        let f = frame(i as u8, 60 + (i as usize % 400));
        fx.device_receive(&mut next, &f, false);
        let len = n.recv(&mut out).expect("frame lost");
        assert_eq!(&out[..len], &f[..], "frame {}", i);
    }
    assert_eq!(n.rx_frames, 500);
}

#[test]
fn a_frame_larger_than_the_callers_buffer_is_dropped_not_truncated() {
    let mut fx = Fixture::new();
    let mut n = start(&mut fx);
    let mut next = 0;
    fx.device_receive(&mut next, &frame(3, 1200), false);
    let mut small = [0u8; 100];
    assert_eq!(n.recv(&mut small), None);
    assert_eq!(n.rx_errors, 1);
}
