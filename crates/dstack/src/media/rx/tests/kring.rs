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
fn rig(ring: &TestRing, device: &TestDevice) -> (Arc<RxShared>, Intake) {
    rig_at(ring, device, plan(LOOPBACK, 2, false, 1).latency)
}

/// [`rig`] with slot 0's flow at `latency` samples.
fn rig_at(ring: &TestRing, device: &TestDevice, latency: u32) -> (Arc<RxShared>, Intake) {
    rig_for(ring, device, latency, |s| s.pump_intake().unwrap())
}

/// [`rig_at`] with the writer's side `claim`ed.
fn rig_for(
    ring: &TestRing,
    device: &TestDevice,
    latency: u32,
    claim: impl Fn(&Arc<RxShared>) -> Intake,
) -> (Arc<RxShared>, Intake) {
    let s = shared(3);
    // The test's transmitter is loopback, this device's own address: it
    // stands for another PC here (local traffic never reaches a ring,
    // `tests/local.rs`).
    s.set_local_addrs(&[]);
    s.attach_kernel_ring(attached(ring, device));
    let unicast = RxPlan {
        latency,
        ..plan(LOOPBACK, 2, false, 1)
    };
    publish(
        &s,
        &[(0, unicast), (1, multicast(LOOPBACK, 1, 1))],
        &[
            (0, RxRoute { flow: 0, slot: 0 }),
            (1, RxRoute { flow: 0, slot: 1 }),
            (2, RxRoute { flow: 1, slot: 0 }),
        ],
    );
    let mut intake = claim(&s);
    assert_eq!(s.kernel_ring_fallback(), None, "the open ring stays");
    set_clock(NOW_100NS);
    // The new flows' first drain (it empties their sockets).
    assert!(intake.drain_into_rings(Some(ns_of(P0, RATE))));
    (s, intake)
}

#[test]
fn the_ring_s_packets_land_in_their_slots_rings_by_destination() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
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
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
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
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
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
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
    s.set_stamps(false);
    assert!(!s.stamps(), "the sockets stamp nothing");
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
    // Only the slots read from the ring are stamped (their status keys).
    assert!(s.stamped(0) && s.stamped(1));
    assert!(!s.stamped(2), "slot 3 has no flow");
}

#[test]
fn a_slot_whose_pair_the_filter_does_not_hold_is_not_stamped() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    device.refuse.store(true, Ordering::Relaxed);
    let (s, mut intake) = rig(&ring, &device);
    s.set_stamps(false);
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    assert!(!s.stamped(0) && !s.stamped(1));
}

#[test]
fn a_lap_is_counted_as_lost_and_a_full_ring_as_a_full_read() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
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
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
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
    let ring = TestRing::new(MAX_SLOTS);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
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

/// dstack #660: an app's consumer reads the rings up to now after its
/// drain, so the drain leaves nothing in the ring.
#[test]
fn an_app_s_drain_reads_all_the_ring_holds() {
    let ring = TestRing::new(MAX_SLOTS);
    let device = TestDevice::default();
    let latency = plan(LOOPBACK, 2, false, 1).latency;
    let (s, mut intake) = rig_for(&ring, &device, latency, |s| s.app_intake().unwrap());
    let n = 2 * PUMP_DRAIN as u64 + 5;
    for k in 0..n {
        ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 32 * k, 2, 32));
    }
    assert!(intake.drain_into_rings(Some(ns_of(P0 + 32 * n, RATE))));
    assert_eq!((s.lane(0).packets, s.lane(0).late), (n, 0));
    assert_eq!(ring.tail(), n);
}

#[test]
fn a_flow_the_filter_does_not_hold_reads_its_socket() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    device.refuse.store(true, Ordering::Relaxed);
    let (s, mut intake) = rig(&ring, &device);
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
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
    ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0, 2, 32));
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    assert_eq!(s.lane(0).packets, 1);
    // Copy mode: the filter puts a frame into the ring, hands it up, then
    // detaches; the next packet reaches the socket only.
    let t = transmitter(LOOPBACK);
    let b = packet_at(P0 + 32, 2, 32);
    ring.put_datagram(sender(), own(&s), NOW_100NS, &b);
    t.send_to(&b, slot_addr(&s, 0)).unwrap();
    ring.detach();
    t.send_to(&packet_at(P0 + 64, 2, 32), slot_addr(&s, 0))
        .unwrap();
    settle();
    // The ring is read once more (its mapping lives until the handle
    // closes), then the socket, whose copy of what the ring gave is
    // dropped: nothing lost, nothing twice.
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    let v = s.kernel_ring().unwrap();
    assert!(v.detached);
    assert_eq!((v.packets, v.copies), (2, 1));
    let c = s.lane(0);
    assert_eq!((c.packets, c.out_of_order, c.gaps), (3, 0, 0), "{c:?}");
    assert_eq!(ring.tail(), 2);
    // From then on the socket alone; the ring is read no more.
    ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 96, 2, 32));
    t.send_to(&packet_at(P0 + 96, 2, 32), slot_addr(&s, 0))
        .unwrap();
    settle();
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    assert_eq!(s.lane(0).packets, 4);
    assert_eq!(ring.tail(), 2);
    s.set_stamps(false);
    assert!(!s.stamped(0), "no ring stamps any more");
}

#[test]
fn a_socket_copy_that_arrives_after_the_head_is_never_dropped_unread() {
    // Review of #464: a datagram the filter delivers after the drain read
    // the head is in the socket while its ring copy is past the drain's
    // window. The socket's copies are dropped before the head is read, so
    // this one stays, and when the ring is then gone (detached) nothing is
    // lost.
    let ring = std::rc::Rc::new(TestRing::new(64));
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
    let to = slot_addr(&s, 0);
    let dst = own(&s);
    let late = packet_at(P0 + 32, 2, 32);
    let filter = std::rc::Rc::clone(&ring);
    crate::media::rx::intake::ring::AFTER_HEAD.with(|h| {
        *h.borrow_mut() = Some(Box::new(move || {
            filter.put_datagram(sender(), dst, NOW_100NS, &late);
            transmitter(LOOPBACK).send_to(&late, to).unwrap();
            settle();
            filter.detach();
        }));
    });
    ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0, 2, 32));
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    assert_eq!(s.lane(0).packets, 1);
    assert_eq!(s.kernel_ring().unwrap().copies, 0, "the late copy stays");
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    let c = s.lane(0);
    assert_eq!((c.packets, c.out_of_order, c.gaps), (2, 0, 0), "{c:?}");
    assert_eq!(s.kernel_ring().unwrap().copies, 1, "its socket copy");
}

#[test]
fn a_slot_coming_to_the_ring_places_what_only_its_socket_holds() {
    // Review of #464: a table the filter took late (a refusal tried
    // again, a ring opened while the flows run, a flow promoted into the
    // 16): the packets from before are only in the socket.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    device.refuse.store(true, Ordering::Relaxed);
    let (s, mut intake) = rig(&ring, &device);
    let t = transmitter(LOOPBACK);
    for k in 0..2 {
        t.send_to(&packet_at(P0 + 32 * k, 2, 32), slot_addr(&s, 0))
            .unwrap();
    }
    device.refuse.store(false, Ordering::Relaxed);
    s.kring.program(&s.rx_destinations());
    // The filter copies the flow from now on: ring first, then the socket.
    for k in 2..4 {
        let p = packet_at(P0 + 32 * k, 2, 32);
        ring.put_datagram(sender(), own(&s), NOW_100NS, &p);
        t.send_to(&p, slot_addr(&s, 0)).unwrap();
    }
    settle();
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    let c = s.lane(0);
    assert_eq!((c.packets, c.out_of_order, c.gaps), (4, 0, 0), "{c:?}");
    let v = s.kernel_ring().unwrap();
    assert_eq!((v.packets, v.copies), (2, 2), "the ring's copies dropped");
    // Then the ring alone, its socket's copies dropped.
    let p = packet_at(P0 + 128, 2, 32);
    ring.put_datagram(sender(), own(&s), NOW_100NS, &p);
    t.send_to(&p, slot_addr(&s, 0)).unwrap();
    settle();
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    assert_eq!(s.lane(0).packets, 5);
    assert_eq!(s.kernel_ring().unwrap().copies, 3);
}

#[test]
fn a_slot_leaving_the_table_reads_the_ring_once_more_then_its_socket() {
    // Review of #464: the table narrowed (or the flow evicted): what the
    // filter copied before is read from the ring, its socket copy dropped.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
    let t = transmitter(LOOPBACK);
    let p = packet_at(P0, 2, 32);
    ring.put_datagram(sender(), own(&s), NOW_100NS, &p);
    t.send_to(&p, slot_addr(&s, 0)).unwrap();
    settle();
    let only_group = RxDestinations {
        generation: 99,
        pairs: vec![group()],
    };
    s.kring.program(&only_group);
    assert_eq!(tables(&device).last(), Some(&vec![group()]));
    t.send_to(&packet_at(P0 + 32, 2, 32), slot_addr(&s, 0))
        .unwrap();
    settle();
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    let c = s.lane(0);
    assert_eq!((c.packets, c.out_of_order), (2, 0), "{c:?}");
    let v = s.kernel_ring().unwrap();
    assert_eq!((v.packets, v.copies, v.unrouted), (1, 1, 0));
    // Its socket from now on; a stray ring packet of its pair is no slot's.
    ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 64, 2, 32));
    t.send_to(&packet_at(P0 + 64, 2, 32), slot_addr(&s, 0))
        .unwrap();
    settle();
    intake.drain_into_rings(Some(ns_of(P0 + 200, RATE)));
    assert_eq!(s.lane(0).packets, 3);
    assert_eq!(s.kernel_ring().unwrap().unrouted, 1);
}

/// The filter's table narrowed to the multicast flow alone: slot 0 leaves
/// the ring at the next drain.
fn narrow_to_the_group(s: &RxShared) {
    s.kring.program(&RxDestinations {
        generation: 99,
        pairs: vec![group()],
    });
}

#[test]
fn a_switch_ends_on_another_time_base_and_the_flow_is_never_muted() {
    // Second review of #464: a detach while the flow was silent, then the
    // transmitter and our clock on a base 10 s back (dstack #379): every
    // packet ends before the old furthest end, and must still play.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
    ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0, 2, 32));
    intake.drain_into_rings(Some(ns_of(P0 + 100, RATE)));
    ring.detach();
    intake.drain_into_rings(Some(ns_of(P0 + 100, RATE)));
    assert!(s.kernel_ring().unwrap().detached);
    let back = P0 - 10 * u64::from(RATE);
    let t = transmitter(LOOPBACK);
    for k in 0..3 {
        t.send_to(&packet_at(back + 32 * k, 2, 32), slot_addr(&s, 0))
            .unwrap();
    }
    settle();
    intake.drain_into_rings(Some(ns_of(back + 100, RATE)));
    let c = s.lane(0);
    assert_eq!(c.packets, 4, "{c:?}");
    assert_eq!(s.kernel_ring().unwrap().copies, 0);
    let mut got = [0i32; 96];
    assert_eq!(s.rings()[0].read_at(back, &mut got).holes, 0);
    assert_eq!(got[64], value(back + 64, 0));
}

#[test]
fn a_switch_looks_for_copies_at_its_drain_and_the_next_only() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
    for k in 0..2 {
        ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 32 * k, 2, 32));
    }
    intake.drain_into_rings(Some(ns_of(P0 + 100, RATE)));
    narrow_to_the_group(&s);
    let t = transmitter(LOOPBACK);
    // The switch's drain and the next: the socket's copy of a packet the
    // ring placed is dropped.
    t.send_to(&packet_at(P0, 2, 32), slot_addr(&s, 0)).unwrap();
    settle();
    intake.drain_into_rings(Some(ns_of(P0 + 100, RATE)));
    t.send_to(&packet_at(P0, 2, 32), slot_addr(&s, 0)).unwrap();
    settle();
    intake.drain_into_rings(Some(ns_of(P0 + 100, RATE)));
    assert_eq!(s.kernel_ring().unwrap().copies, 2);
    assert_eq!(s.lane(0).out_of_order, 0);
    // From the drain after, the socket is read as without a ring: a
    // repeat is out of order again, never a copy.
    t.send_to(&packet_at(P0, 2, 32), slot_addr(&s, 0)).unwrap();
    settle();
    intake.drain_into_rings(Some(ns_of(P0 + 100, RATE)));
    assert_eq!(s.kernel_ring().unwrap().copies, 2);
    let c = s.lane(0);
    assert_eq!((c.packets, c.out_of_order), (3, 1), "{c:?}");
}

#[test]
fn a_filler_of_a_hole_lost_from_a_full_hole_set_is_no_copy() {
    // Second review of #464: 17 holes, the oldest given up to make room;
    // its packet then comes from the socket at the switch: it plays.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig_at(&ring, &device, 4000);
    for k in 0..18 {
        ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 64 * k, 2, 32));
    }
    let now = ns_of(P0 + 64 * 18, RATE);
    intake.drain_into_rings(Some(now));
    let c = s.lane(0);
    assert_eq!(
        (c.packets, c.gaps),
        (18, 1),
        "the oldest hole given up: {c:?}"
    );
    narrow_to_the_group(&s);
    transmitter(LOOPBACK)
        .send_to(&packet_at(P0 + 32, 2, 32), slot_addr(&s, 0))
        .unwrap();
    settle();
    intake.drain_into_rings(Some(now));
    assert_eq!(s.kernel_ring().unwrap().copies, 0);
    let c = s.lane(0);
    assert_eq!((c.packets, c.out_of_order), (19, 1), "{c:?}");
    let mut got = [0i32; 32];
    s.rings()[0].read_at(P0 + 32, &mut got);
    assert_eq!(got[0], value(P0 + 32, 0), "its samples written");
}

#[test]
fn a_late_filler_of_an_expired_hole_counts_late_as_without_a_ring() {
    // Second review of #464: a hole given up by the expiry, its packet
    // late from the socket at the switch: `late`, never `copies`.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
    ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0, 2, 32));
    ring.put_datagram(sender(), own(&s), NOW_100NS, &packet_at(P0 + 64, 2, 32));
    let now = ns_of(P0 + 1_000, RATE);
    intake.drain_into_rings(Some(now));
    let c = s.lane(0);
    assert_eq!((c.packets, c.gaps), (2, 1), "the hole expired: {c:?}");
    narrow_to_the_group(&s);
    transmitter(LOOPBACK)
        .send_to(&packet_at(P0 + 32, 2, 32), slot_addr(&s, 0))
        .unwrap();
    settle();
    let late_before = s.lane(0).late;
    intake.drain_into_rings(Some(now));
    assert_eq!(s.kernel_ring().unwrap().copies, 0);
    let c = s.lane(0);
    assert_eq!(c.packets, 3, "{c:?}");
    assert_eq!(c.late, late_before + 1);
}

#[test]
fn the_rx_minute_watch_warns_a_minute_s_ring_losses_and_the_detach() {
    use crate::media::late::{MINUTE_NS, RxMinute};
    crate::test_log::undecided();
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let (s, mut intake) = rig(&ring, &device);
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
