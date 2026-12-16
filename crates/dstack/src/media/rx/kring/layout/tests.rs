// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use std::net::{Ipv4Addr, SocketAddrV4};

use super::super::fixture::{HEADERS, TestRing, frame, meta};
use super::*;

fn src() -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 10), 4321)
}

fn dst() -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::new(239, 69, 0, 1), 4321)
}

fn header(magic: u32, version: u32, slots: u32, slot_bytes: u32, data: u32) -> [u8; 20] {
    let mut h = [0u8; 20];
    for (i, v) in [magic, version, slots, slot_bytes, data]
        .into_iter()
        .enumerate()
    {
        h[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
    }
    h
}

const BYTES_64: usize = HEADER_BYTES + 64 * SLOT_BYTES;

#[test]
fn the_header_s_words_sit_where_dasio_s_rx_ring_h_puts_them() {
    assert_eq!(OFF_HEAD, 64);
    assert_eq!(OFF_TAIL, 128);
    assert_eq!(OFF_WAKE, 192);
    assert_eq!(OFF_DETACHED, 256);
    assert_eq!((HEADER_BYTES, SLOT_BYTES, META_BYTES), (4096, 2048, 32));
    assert_eq!((MIN_SLOTS, MAX_SLOTS, MAX_FRAME), (64, 4096, 2016));
}

#[test]
fn a_version_1_header_gives_its_slot_count() {
    assert_eq!(MAGIC.to_le_bytes(), *b"DRXR");
    let h = header(MAGIC, 1, 64, 2048, 4096);
    assert_eq!(check_header(&h, BYTES_64), Ok(64));
    let h = header(MAGIC, 1, 4096, 2048, 4096);
    assert_eq!(check_header(&h, HEADER_BYTES + 4096 * SLOT_BYTES), Ok(4096));
}

#[test]
fn a_header_this_reader_does_not_know_is_refused_with_its_reason() {
    let ok = |slots| header(MAGIC, 1, slots, 2048, 4096);
    // A header page alone is no ring, but it has a header to read.
    assert_eq!(
        check_header(&ok(64), HEADER_BYTES),
        Err(LayoutError::Size {
            slots: 64,
            bytes: HEADER_BYTES
        })
    );
    assert_eq!(
        check_header(&ok(64), 4095),
        Err(LayoutError::TooSmall { bytes: 4095 })
    );
    assert_eq!(
        check_header(&header(0x5258_5245, 1, 64, 2048, 4096), BYTES_64),
        Err(LayoutError::Magic(0x5258_5245))
    );
    assert_eq!(
        check_header(&header(MAGIC, 2, 64, 2048, 4096), BYTES_64),
        Err(LayoutError::Version(2))
    );
    assert_eq!(
        check_header(&header(MAGIC, 1, 64, 1024, 4096), BYTES_64),
        Err(LayoutError::SlotBytes(1024))
    );
    assert_eq!(
        check_header(&header(MAGIC, 1, 64, 2048, 8192), BYTES_64),
        Err(LayoutError::DataOffset(8192))
    );
    // Out of range either way, and not a power of 2 inside it.
    for slots in [0, 32, 63, 96, 8192] {
        assert_eq!(
            check_header(&ok(slots), usize::MAX),
            Err(LayoutError::Slots(slots)),
            "{slots}"
        );
    }
    // The slots past the mapping's end.
    assert_eq!(
        check_header(&ok(128), BYTES_64),
        Err(LayoutError::Size {
            slots: 128,
            bytes: BYTES_64
        })
    );
    assert_eq!(
        check_header(&ok(64), BYTES_64 - 1).unwrap_err(),
        LayoutError::Size {
            slots: 64,
            bytes: BYTES_64 - 1
        }
    );
    assert_eq!(
        LayoutError::Version(2).to_string(),
        "layout version 2, this reader reads 1"
    );
}

#[test]
fn a_slot_gives_its_addresses_time_and_payload_from_its_own_offset_and_length() {
    let m = meta(src(), dst(), 123_456_789, HEADERS, 201, HEADERS + 201, 7);
    let p = parse_slot(&m, 7).unwrap();
    assert_eq!(p.time_100ns, 123_456_789);
    assert_eq!(p.src, src());
    assert_eq!(p.dst, dst());
    assert_eq!(p.payload, META_BYTES + HEADERS..META_BYTES + HEADERS + 201);
}

#[test]
fn a_slot_of_another_number_or_with_lengths_past_its_frame_is_refused() {
    let m = meta(src(), dst(), 1, HEADERS, 201, HEADERS + 201, 7);
    assert_eq!(
        parse_slot(&m, 7 + 4096),
        Err(SlotError::Sequence { want: 4103, got: 7 })
    );
    // Only the low 32 bits are compared.
    assert!(parse_slot(&m, 7 + (1 << 32)).is_ok());
    let m = meta(src(), dst(), 1, HEADERS, 202, HEADERS + 201, 7);
    assert_eq!(
        parse_slot(&m, 7),
        Err(SlotError::Lengths {
            frame: (HEADERS + 201) as u16,
            offset: HEADERS as u16,
            len: 202
        })
    );
    let m = meta(src(), dst(), 1, 0, 10, MAX_FRAME + 1, 7);
    assert!(matches!(parse_slot(&m, 7), Err(SlotError::Lengths { .. })));
    // The longest frame and a payload to its very end are fine.
    let m = meta(src(), dst(), 1, MAX_FRAME - 10, 10, MAX_FRAME, 7);
    assert_eq!(
        parse_slot(&m, 7).unwrap().payload,
        META_BYTES + MAX_FRAME - 10..SLOT_BYTES
    );
}

#[test]
fn the_window_reads_from_the_tail_to_the_head_and_counts_a_lap_as_lost() {
    let w = window(10, 4, 64);
    assert_eq!(
        (w.from, w.head, w.lost, w.full, w.back),
        (4, 10, 0, false, false)
    );
    // Every slot unread: full, nothing lost yet.
    let w = window(64, 0, 64);
    assert_eq!((w.from, w.lost, w.full), (0, 0, true));
    // One more than a ring ahead: the oldest packet was passed over.
    let w = window(165, 100, 64);
    assert_eq!((w.from, w.head, w.lost, w.full), (101, 165, 1, true));
    let w = window(1_000_000, 10, 64);
    assert_eq!((w.from, w.lost), (1_000_000 - 64, 1_000_000 - 64 - 10));
    // A head behind the tail: nothing to read.
    let w = window(3, 10, 64);
    assert_eq!(
        (w.from, w.head, w.lost, w.full, w.back),
        (3, 3, 0, false, true)
    );
    // Nothing new.
    let w = window(10, 10, 64);
    assert_eq!(
        (w.from, w.head, w.lost, w.full, w.back),
        (10, 10, 0, false, false)
    );
}

#[test]
fn a_reader_reads_published_slots_and_gives_the_tail_back() {
    let ring = TestRing::new(64);
    let mut reader = Reader::new(ring.mem()).unwrap();
    assert_eq!(reader.slots(), 64);
    assert_eq!(reader.window().head, 0);
    let payload: Vec<u8> = (0..201u8).collect();
    ring.put_datagram(src(), dst(), 55, &payload);
    let w = reader.window();
    assert_eq!((w.from, w.head), (0, 1));
    let p = reader.packet(0).unwrap();
    let mut out = [0u8; 2048];
    assert_eq!(reader.payload(0, &p, &mut out), 201);
    assert_eq!(&out[..201], &payload[..]);
    assert_eq!(ring.tail(), 0, "nothing given back yet");
    reader.release(1);
    assert_eq!(ring.tail(), 1);
    assert_eq!(reader.tail(), 1);
    assert_eq!(reader.window().from, 1);
    assert!(!reader.detached());
    ring.detach();
    assert!(reader.detached());
}

#[test]
fn a_joined_frame_s_slots_give_each_packet_s_payload_whatever_their_headers_say() {
    // mbc 16.12.2026: three packets of a flow joined into one frame; the
    // filter gave each a slot with the run's headers (lengths of 603
    // bytes) and the one packet's payload.
    let ring = TestRing::new(64);
    let reader = Reader::new(ring.mem()).unwrap();
    for k in 0..3u8 {
        let payload = [k + 1; 201];
        let f = frame(src(), dst(), &payload, 3 * 201);
        ring.put(src(), dst(), 900, &f, HEADERS, 201);
    }
    let mut out = [0u8; 2048];
    for n in 0..3u64 {
        let p = reader.packet(n).unwrap();
        assert_eq!(p.time_100ns, 900, "one receive time for the run");
        assert_eq!(reader.payload(n, &p, &mut out), 201);
        assert!(out[..201].iter().all(|&b| u64::from(b) == n + 1));
    }
}

#[test]
fn a_reader_starts_at_the_header_s_tail_and_refuses_a_bad_header() {
    let ring = TestRing::new(64);
    for _ in 0..5 {
        ring.put_datagram(src(), dst(), 1, &[0; 10]);
    }
    let mut first = Reader::new(ring.mem()).unwrap();
    first.release(3);
    let second = Reader::new(ring.mem()).unwrap();
    assert_eq!(second.tail(), 3);
    assert_eq!(second.window().from, 3);
    ring.header(MAGIC, 2, 64, 2048, 4096);
    assert_eq!(
        Reader::new(ring.mem()).unwrap_err(),
        LayoutError::Version(2)
    );
}

#[test]
fn a_payload_that_does_not_fit_the_buffer_copies_nothing() {
    let ring = TestRing::new(64);
    let reader = Reader::new(ring.mem()).unwrap();
    ring.put_datagram(src(), dst(), 1, &[9; 300]);
    let p = reader.packet(0).unwrap();
    let mut small = [0u8; 299];
    assert_eq!(reader.payload(0, &p, &mut small), 0);
    let mut out = [0u8; 300];
    assert_eq!(reader.payload(0, &p, &mut out), 300);
}

#[test]
fn a_copy_stays_inside_its_slot() {
    let ring = TestRing::new(64);
    let mem = ring.mem();
    let mut out = [0u8; 2048];
    // The last slot's last byte, and the last slot's whole.
    assert_eq!(mem.copy(63, SLOT_BYTES - 1..SLOT_BYTES, &mut out), 1);
    assert_eq!(mem.copy(63, 0..SLOT_BYTES, &mut out), SLOT_BYTES);
    // Past the slot, or past the ring.
    assert_eq!(mem.copy(62, SLOT_BYTES - 1..SLOT_BYTES + 1, &mut out), 0);
    assert_eq!(mem.copy(64, 0..1, &mut out), 0);
    assert!(mem.meta(63).is_some());
    assert!(mem.meta(64).is_none());
}

#[test]
fn ring_memory_needs_an_aligned_base_and_a_header_page() {
    let mut words = vec![0u64; HEADER_BYTES / 8 + 1];
    let base: *mut u8 = words.as_mut_ptr().cast();
    // SAFETY: the vector's own bytes; only the checks run.
    unsafe {
        assert!(RingMem::new(std::ptr::null_mut(), HEADER_BYTES).is_none());
        assert!(RingMem::new(base.add(4), HEADER_BYTES).is_none());
        assert!(RingMem::new(base, HEADER_BYTES - 1).is_none());
        let m = RingMem::new(base, HEADER_BYTES).unwrap();
        assert_eq!(m.bytes(), HEADER_BYTES);
        // No slot fits: nothing read, nothing copied.
        assert!(m.meta(0).is_none());
        assert_eq!(m.copy(0, 0..4, &mut [0u8; 4]), 0);
    }
}
