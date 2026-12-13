use crate::ring::*;

#[test]
fn descriptor_is_sixteen_bytes() {
    assert_eq!(DESC_SIZE, 16);
}

#[test]
fn tx_word_bits() {
    let w = tx_opts1(60, false);
    assert_eq!(w, 0x3000_003C | DESC_OWN);
    assert_eq!(w & RING_END, 0);
    // The last slot of the ring carries the end-of-ring marker so the NIC wraps.
    assert_ne!(tx_opts1(60, true) & RING_END, 0);
    // Length never spills into flag bits.
    assert_eq!(tx_opts1(0x7FFF, false) & 0x3FFF, 0x3FFF);
    assert_eq!(tx_opts1(1514, false) & 0x3FFF, 1514);
}

#[test]
fn rx_word_hands_buffer_to_nic() {
    let w = rx_opts1(RX_BUF_SIZE, false);
    assert!(w & DESC_OWN != 0);
    assert_eq!((w & 0x3FFF) as usize, RX_BUF_SIZE);
    assert_eq!(w & (FIRST_FRAG | LAST_FRAG), 0);
}

#[test]
fn rx_decode() {
    // 64-byte frame on the wire = 60 + 4 FCS
    assert_eq!(decode_rx(64), RxResult::Frame(60));
    assert_eq!(decode_rx(1518), RxResult::Frame(1514));
    assert_eq!(decode_rx(64 | RX_RES), RxResult::Bad);
    assert_eq!(decode_rx(10), RxResult::Bad); // runt
    assert_eq!(decode_rx(0), RxResult::Bad);
    // Larger than our buffer.
    assert_eq!(decode_rx((RX_BUF_SIZE + FCS_LEN + 1) as u32), RxResult::Bad);
    // Flag bits above the length field must not change the length.
    assert_eq!(decode_rx(64 | FIRST_FRAG | LAST_FRAG), RxResult::Frame(60));
}

#[test]
fn short_frames_are_padded_not_rejected() {
    assert_eq!(padded_len(14), 60);
    assert_eq!(padded_len(42), 60); // ARP request
    assert_eq!(padded_len(100), 100);
    assert_eq!(padded_len(60), 60);
}

#[test]
fn tx_reserve_limits() {
    let mut q = TxQueue::new(8);
    assert_eq!(q.reserve(5), Err(TxError::TooShort));
    assert_eq!(q.reserve(MAX_FRAME), Err(TxError::TooLong));
    assert_eq!(q.reserve(MAX_FRAME - FCS_LEN).unwrap().0, 0);
    assert_eq!(q.ring.in_flight(), 1);
}

#[test]
fn tx_ring_fills_wraps_and_reclaims() {
    let mut q = TxQueue::new(4);
    let mut owned = [false; 4];
    // One slot is always kept free, so a 4-entry ring holds 3 frames.
    for i in 0..3 {
        let (slot, w) = q.reserve(60).unwrap();
        assert_eq!(slot, i);
        assert_eq!(w & RING_END != 0, i == 3);
        owned[slot] = true;
    }
    assert_eq!(q.reserve(60), Err(TxError::RingFull));
    // The NIC completes the first two.
    owned[0] = false;
    owned[1] = false;
    assert_eq!(q.reclaim(|i| owned[i]), 2);
    assert_eq!(q.ring.in_flight(), 1);
    // The next frame lands in the last slot, which must carry RING_END, then the ring wraps to 0.
    let (slot, w) = q.reserve(100).unwrap();
    assert_eq!(slot, 3);
    assert_ne!(w & RING_END, 0);
    let (slot, w) = q.reserve(100).unwrap();
    assert_eq!(slot, 0);
    assert_eq!(w & RING_END, 0);
}

#[test]
fn reclaim_stops_at_a_slot_the_nic_still_owns() {
    let mut q = TxQueue::new(8);
    for _ in 0..4 {
        q.reserve(60).unwrap();
    }
    // Slot 0 done, slot 1 still in flight, slot 2 done: slot 2 must NOT be reclaimed out of order.
    let owned = |i: usize| i == 1 || i == 3;
    assert_eq!(q.reclaim(owned), 1);
    assert_eq!(q.ring.tail, 1);
}

#[test]
fn rx_poll_in_order_and_recycle() {
    let mut q = RxQueue::new(4);
    let mut words = [rx_opts1(RX_BUF_SIZE, false), rx_opts1(RX_BUF_SIZE, false), rx_opts1(RX_BUF_SIZE, false), rx_opts1(RX_BUF_SIZE, true)];
    assert!(q.poll(|i| words[i]).is_none(), "buffers owned by the NIC are not frames");
    words[0] = 64; // completed, 60-byte frame
    words[1] = 70 | RX_RES; // completed with error
    let (s, r) = q.poll(|i| words[i]).unwrap();
    assert_eq!((s, r), (0, RxResult::Frame(60)));
    let (s, r) = q.poll(|i| words[i]).unwrap();
    assert_eq!((s, r), (1, RxResult::Bad));
    assert!(q.poll(|i| words[i]).is_none());
    // Recycling the last slot keeps the end-of-ring marker.
    assert_ne!(q.recycle_word(3) & RING_END, 0);
    assert_eq!(q.recycle_word(0) & RING_END, 0);
    assert!(q.recycle_word(0) & DESC_OWN != 0);
}

#[test]
fn rx_wraps_and_reads_every_slot_once() {
    let mut q = RxQueue::new(3);
    let mut seen = std::vec::Vec::new();
    let mut words = [64u32, 64, 64];
    for _ in 0..7 {
        if let Some((s, _)) = q.poll(|i| words[i]) {
            seen.push(s);
            words[s] = 64; // pretend a new frame arrives immediately in the recycled buffer
        }
    }
    assert_eq!(seen, [0, 1, 2, 0, 1, 2, 0]);
}
