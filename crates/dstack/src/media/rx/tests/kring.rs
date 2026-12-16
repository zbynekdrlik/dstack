//! The kernel RX ring as a source of the pump's drain (dstack #464): a
//! ring built in memory as dasio's filter writes it, attached to the
//! device as an open at the claim would, read by the real drain.

use super::*;
use crate::media::rx::kring::fixture::{
    HEADERS, TestDevice, TestRing, attached, frame, set_clock, tables,
};
use crate::media::rx::kring::layout::MAX_SLOTS;

/// Ten years of a grandmaster's uptime, as a position.
const P0: u64 = 10 * 365 * 86_400 * RATE as u64;
/// The ring's clock at the drains, 100 ns.
const NOW_100NS: u64 = 50_000_000;

fn sender() -> SocketAddrV4 {
    SocketAddrV4::new(LOOPBACK, 5004)
}

fn group() -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::new(239, 69, 1, 2), 4321)
}

/// Slot 0's own address (a unicast flow comes there).
fn own(s: &RxShared) -> SocketAddrV4 {
    match slot_addr(s, 0) {
        SocketAddr::V4(a) => a,
        SocketAddr::V6(_) => unreachable!(),
    }
}

fn multicast(src: Ipv4Addr, nslots: u8, generation: u32) -> RxPlan {
    RxPlan {
        group: Some(group()),
        ..plan(src, nslots, false, generation)
    }
}

/// A device with a ring attached and slot 0 unicast (2 channel slots,
/// routed to RX 0 and 1), slot 1 the multicast group (1 slot, RX 2), the
/// pump's intake claimed.
fn rig(ring: &mut TestRing, device: &TestDevice) -> (Arc<RxShared>, Intake) {
    let s = shared(3);
    s.attach_kernel_ring(attached(ring, device));
    publish(
        &s,
        &[
            (0, plan(LOOPBACK, 2, false, 1)),
            (1, multicast(LOOPBACK, 1, 1)),
        ],
        &[
            (0, RxRoute { flow: 0, slot: 0 }),
            (1, RxRoute { flow: 0, slot: 1 }),
            (2, RxRoute { flow: 1, slot: 0 }),
        ],
    );
    let mut intake = s.pump_intake().unwrap();
    assert_eq!(s.kernel_ring_fallback(), None, "the open ring stays");
    set_clock(NOW_100NS);
    // The new flows' first drain (it empties their sockets).
    assert!(intake.drain_into_rings(Some(ns_of(P0, RATE))));
    (s, intake)
}

#[test]
fn the_ring_s_packets_land_in_their_slots_rings_by_destination() {
    let mut ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&mut ring, &device);
    // The filter was given both flows' destinations.
    let mut want = vec![own(&s), group()];
    want.sort();
    assert_eq!(tables(&device).last(), Some(&want));
    assert_eq!(s.kernel_ring().unwrap().matches, 2);
    for k in 0..3 {
        ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 32 * k, 2, 32));
        ring.put_datagram(sender(), group(), NOW_100NS, &packet_at(P0 + 32 * k, 1, 32));
    }
    // A packet to a pair no slot receives: dropped and counted.
    let other = SocketAddrV4::new(Ipv4Addr::new(239, 69, 1, 3), 4321);
    ring.put_datagram(sender(), other, NOW_100NS, &packet_at(P0, 1, 32));
    assert!(intake.drain_into_rings(Some(ns_of(P0 + 200, RATE))));
    assert_eq!(s.lane(0).packets, 3);
    assert_eq!(s.lane(1).packets, 3);
    assert_eq!((s.lane(0).stray, s.lane(0).refused), (0, 0));
    let mut got = [0i32; 96];
    assert_eq!(s.rings()[1].read_at(P0, &mut got).holes, 0);
    assert_eq!(got[40], value(P0 + 40, 1));
    assert_eq!(s.rings()[2].read_at(P0, &mut got).holes, 0);
    assert_eq!(got[95], value(P0 + 95, 0));
    // The tail went back to the filter: every packet read.
    assert_eq!(ring.tail(), 7);
    assert_eq!(ring.tail(), ring.head());
    let v = s.kernel_ring().unwrap();
    assert_eq!((v.packets, v.unrouted, v.bad_slots, v.lost), (7, 1, 0, 0));
    assert_eq!(intake.datagrams(), 6);
    // Nothing new: nothing read, nothing counted.
    assert!(intake.drain_into_rings(Some(ns_of(P0 + 200, RATE))));
    assert_eq!(s.kernel_ring().unwrap().packets, 7);
    assert_eq!(s.lane(0).packets, 3);
}

#[test]
fn a_coalesced_frame_s_packets_each_place_their_own_payload() {
    // mbc 16.12.2026: the filter split a joined frame into a slot a
    // packet, each with the run's headers (their lengths the whole run's).
    let mut ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&mut ring, &device);
    let packets: Vec<_> = (0..3).map(|k| packet_at(P0 + 32 * k, 2, 32)).collect();
    let run: usize = packets.iter().map(Vec::len).sum();
    for p in &packets {
        let f = frame(sender(), own(&s), p, run);
        ring.put(sender(), own(&s), NOW_100NS, &f, HEADERS, p.len());
    }
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    let c = s.lane(0);
    assert_eq!(
        (c.packets, c.refused, c.gaps, c.out_of_order),
        (3, 0, 0, 0),
        "each packet its own 32 frames: {c:?}"
    );
    let mut got = [0i32; 96];
    assert_eq!(s.rings()[0].read_at(P0, &mut got).holes, 0);
    assert!((0..96).all(|f| got[f] == value(P0 + f as u64, 0)));
}

#[test]
fn copy_mode_s_socket_copy_is_dropped_never_placed_twice() {
    let mut ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&mut ring, &device);
    let t = transmitter(LOOPBACK);
    for k in 0..4 {
        let p = packet_at(P0 + 32 * k, 2, 32);
        ring.put_datagram(sender(), own(&s), NOW_100NS, &p);
        t.send_to(&p, slot_addr(&s, 0)).unwrap();
    }
    settle();
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    let c = s.lane(0);
    assert_eq!((c.packets, c.out_of_order, c.stray), (4, 0, 0), "{c:?}");
    assert_eq!(s.kernel_ring().unwrap().copies, 4);
    // The socket is empty: a later socket datagram is a copy again.
    t.send_to(&packet_at(P0 + 128, 2, 32), slot_addr(&s, 0))
        .unwrap();
    settle();
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    assert_eq!(s.lane(0).packets, 4);
    assert_eq!(s.kernel_ring().unwrap().copies, 5);
}

#[test]
fn the_ring_s_receive_time_is_the_packet_s_arrival() {
    // dstack #464 item 4: the age on the ring's clock is the wake delay,
    // and the status measures what Linux's stamps measure.
    let mut ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&mut ring, &device);
    s.set_stamps(false);
    assert!(s.stamps(), "the ring stamps the arrivals");
    // 2.5 ms before the drain, on the interrupt clock.
    ring.put_datagram(sender(), own(&s), NOW_100NS - 25_000, &packet_at(P0, 2, 32));
    intake.drain_into_rings(Some(ns_of(P0 + 400, RATE)));
    let c = s.lane(0);
    assert_eq!(c.packets, 1);
    assert_eq!(c.wake_delay_peak_us, 2_500);
    // Its arrival 2.5 ms (240 samples) before the read: its age at the
    // arrival is the read's less that.
    assert_eq!(c.lateness_count, 1);
    let at_read = ns_of(P0 + 400, RATE) - ns_of(P0, RATE);
    assert_eq!(c.lateness_sum_ns, at_read - 2_500_000);
    assert_eq!(c.read_wait_sum_ns, 2_500_000);
}

#[test]
fn a_lap_is_counted_as_lost_and_a_full_ring_as_a_full_read() {
    let mut ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&mut ring, &device);
    // A whole ring unread: read, counted full.
    for k in 0..64 {
        ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 32 * k, 2, 32));
    }
    intake.drain_into_rings(Some(ns_of(P0 + 32 * 64, RATE)));
    assert_eq!(s.lane(0).packets, 64);
    let v = s.kernel_ring().unwrap();
    assert_eq!((v.full_reads, v.lost), (1, 0));
    // The head 70 past our tail: 6 passed over, the newest 64 read.
    for k in 64..134 {
        ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 32 * k, 2, 32));
    }
    intake.drain_into_rings(Some(ns_of(P0 + 32 * 134, RATE)));
    let v = s.kernel_ring().unwrap();
    assert_eq!((v.full_reads, v.lost, v.bad_slots), (2, 6, 0));
    assert_eq!(s.lane(0).packets, 128);
    assert_eq!(ring.tail(), 134);
    // A head behind our tail: counted, the tail goes back to it.
    ring.set_head(100);
    intake.drain_into_rings(Some(ns_of(P0 + 32 * 134, RATE)));
    let v = s.kernel_ring().unwrap();
    assert_eq!((v.bad_slots, v.packets), (1, 128));
    assert_eq!(ring.tail(), 100);
}

#[test]
fn a_slot_that_does_not_parse_is_counted_and_dropped() {
    let mut ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&mut ring, &device);
    let p = packet_at(P0, 2, 32);
    let f = frame(sender(), own(&s), &p, p.len());
    // Its number is another ring's; then lengths past its frame.
    let m = crate::media::rx::kring::fixture::meta(
        sender(),
        own(&s),
        NOW_100NS,
        HEADERS,
        p.len(),
        f.len(),
        64,
    );
    ring.write_slot(0, m, &f);
    let m = crate::media::rx::kring::fixture::meta(
        sender(),
        own(&s),
        NOW_100NS,
        HEADERS,
        p.len() + 1,
        f.len(),
        1,
    );
    ring.write_slot(1, m, &f);
    ring.set_head(2);
    ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 32, 2, 32));
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    assert_eq!(s.lane(0).packets, 1);
    let v = s.kernel_ring().unwrap();
    assert_eq!((v.bad_slots, v.packets), (2, 3));
}

#[test]
fn a_drain_takes_at_most_pump_drain_a_slot_and_the_rest_next() {
    let mut ring = TestRing::new(MAX_SLOTS);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&mut ring, &device);
    let n = PUMP_DRAIN as u64 + 5;
    for k in 0..n {
        ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 32 * k, 2, 32));
    }
    assert!(!intake.drain_into_rings(Some(ns_of(P0 + 32 * n, RATE))));
    assert_eq!(s.lane(0).packets, PUMP_DRAIN as u64);
    assert_eq!(ring.tail(), PUMP_DRAIN as u64, "the rest waits in the ring");
    assert!(intake.drain_into_rings(Some(ns_of(P0 + 32 * n, RATE))));
    assert_eq!(s.lane(0).packets, n);
    assert_eq!(ring.tail(), n);
}

#[test]
fn a_flow_the_filter_does_not_hold_reads_its_socket() {
    let mut ring = TestRing::new(64);
    let device = TestDevice::default();
    device.refuse.store(true, Ordering::Relaxed);
    let (s, mut intake) = rig(&mut ring, &device);
    assert_eq!(s.kernel_ring().unwrap().matches, 0);
    let t = transmitter(LOOPBACK);
    t.send_to(&packet_at(P0, 2, 32), slot_addr(&s, 0)).unwrap();
    // The ring's packet of that pair is no slot's.
    ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 32, 2, 32));
    settle();
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    let v = s.kernel_ring().unwrap();
    assert_eq!((v.unrouted, v.copies, v.packets), (1, 0, 1));
    let c = s.lane(0);
    assert_eq!((c.packets, c.stray), (1, 0), "the socket's packet: {c:?}");
}

#[test]
fn a_detached_ring_puts_every_flow_back_on_its_socket() {
    let mut ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&mut ring, &device);
    ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0, 2, 32));
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    assert_eq!(s.lane(0).packets, 1);
    ring.detach();
    // Not read again, even what came before the detach.
    ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 32, 2, 32));
    let t = transmitter(LOOPBACK);
    t.send_to(&packet_at(P0 + 64, 2, 32), slot_addr(&s, 0))
        .unwrap();
    settle();
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    let v = s.kernel_ring().unwrap();
    assert!(v.detached);
    assert_eq!(v.packets, 1);
    assert_eq!(s.lane(0).packets, 2, "the socket's");
    assert_eq!(ring.tail(), 1);
    s.set_stamps(false);
    assert!(!s.stamps(), "no ring stamps any more");
}

#[test]
fn the_rx_minute_watch_warns_a_minute_s_ring_losses_and_the_detach() {
    use crate::media::late::{MINUTE_NS, RxMinute};
    crate::test_log::undecided();
    let mut ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&mut ring, &device);
    let mut minute = RxMinute::new();
    let watch = |m: &mut RxMinute, now| {
        crate::test_log::capture_at(tracing::Level::INFO, || m.watch(now, &s, None, |_| None))
    };
    assert!(
        !watch(&mut minute, 0).contains("RX kernel ring"),
        "the first look learns"
    );
    // A lap: 70 published past our tail.
    for k in 0..70 {
        ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 32 * k, 2, 32));
    }
    intake.drain_into_rings(Some(ns_of(P0 + 32 * 70, RATE)));
    let log = watch(&mut minute, MINUTE_NS);
    assert!(log.contains("packets lost or at risk"), "{log}");
    assert!(log.contains("lost=6 full_reads=1 bad_slots=0"), "{log}");
    // A quiet minute says nothing; the detach is told at once.
    assert!(!watch(&mut minute, 2 * MINUTE_NS).contains("RX kernel ring"));
    ring.detach();
    intake.drain_into_rings(Some(ns_of(P0 + 32 * 70, RATE)));
    let log = watch(&mut minute, 3 * MINUTE_NS);
    assert!(
        log.contains("RX kernel ring detached by the filter"),
        "{log}"
    );
}

#[test]
fn without_a_ring_the_claim_says_why_and_nothing_changes() {
    let s = shared(1);
    assert!(s.kernel_ring().is_none());
    assert_eq!(s.kernel_ring_fallback(), None);
    let _intake = s.pump_intake().unwrap();
    assert!(s.kernel_ring().is_none());
    if cfg!(not(windows)) {
        assert_eq!(
            s.kernel_ring_fallback(),
            Some(crate::media::rx::kring::Fallback::NotWindows)
        );
    }
    // The RX thread's claim on another device.
    let s = shared(1);
    let _rx = Receiver::new(Arc::clone(&s)).unwrap();
    assert_eq!(
        s.kernel_ring_fallback(),
        Some(crate::media::rx::kring::thread_fallback()),
        "the RX thread reads no ring"
    );
}
