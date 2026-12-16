//! A flow from a transmitter on this PC with a kernel RX ring open (dstack
//! #464, mbc 16.12.2026: MBC-SNV-dlisten went silent under v0.6.303). Local
//! traffic never passes the NDIS filter: the ring gets nothing of it, so a
//! slot that drops its socket's copies of such a flow drops the flow. Its
//! packets come to the socket only, and must be placed in every profile.

use super::*;
use crate::media::rx::kring::fixture::{TestDevice, TestRing, attached, set_clock, tables};

/// Ten years of a grandmaster's uptime, as a position.
const P0: u64 = 10 * 365 * 86_400 * RATE as u64;
/// The ring's clock at the drains, 100 ns.
const NOW_100NS: u64 = 50_000_000;
/// PTP now at every drain and pass: past every test packet, within its
/// latency.
const NOW: u64 = P0 + 160;
/// A transmitter on this PC (an address of its own, named local).
const HERE: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 3);
/// A transmitter on another PC.
const THERE: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 4);

fn own(s: &RxShared, slot: usize) -> SocketAddrV4 {
    match slot_addr(s, slot) {
        SocketAddr::V4(a) => a,
        SocketAddr::V6(_) => unreachable!(),
    }
}

/// A device with a ring attached, `HERE` named local, slot 0's flow from
/// `src` (2 channel slots: RX 0 and 1), slot 1's from `THERE` (RX 2, 3).
fn device(ring: &TestRing, dev: &TestDevice, src: Ipv4Addr) -> Arc<RxShared> {
    let s = shared(4);
    s.set_local_addrs(&[HERE]);
    s.attach_kernel_ring(attached(ring, dev));
    flows(&s, src, 1);
    set_clock(NOW_100NS);
    s
}

/// Publishes slot 0's flow from `src` (generation `generation`) and slot
/// 1's from `THERE`.
fn flows(s: &RxShared, src: Ipv4Addr, generation: u32) {
    publish(
        s,
        &[
            (0, plan(src, 2, false, generation)),
            (1, plan(THERE, 2, false, 1)),
        ],
        &[
            (0, RxRoute { flow: 0, slot: 0 }),
            (1, RxRoute { flow: 0, slot: 1 }),
            (2, RxRoute { flow: 1, slot: 0 }),
            (3, RxRoute { flow: 1, slot: 1 }),
        ],
    );
}

/// Packet `k` (frames from `P0 + 32 k`) from `t` to slot 0's socket only,
/// as local traffic reaches it.
fn local_packet(s: &RxShared, t: &UdpSocket, k: u64) {
    t.send_to(&packet_at(P0 + 32 * k, 2, 32), slot_addr(s, 0))
        .unwrap();
}

/// Slot 0's ring RX 0 holds packets `0..n` exactly once each.
fn whole(s: &RxShared, n: u64) {
    let mut got = vec![0i32; 32 * n as usize];
    let read = s.rings()[0].read_at(P0, &mut got);
    assert_eq!(read.holes, 0, "{read:?}");
    for (f, v) in got.iter().enumerate() {
        assert_eq!(*v, value(P0 + f as u64, 0), "frame {f}");
    }
}

#[test]
fn a_local_flow_is_placed_from_its_socket_under_the_normal_profile_s_pump() {
    let ring = TestRing::new(64);
    let dev = TestDevice::default();
    let s = device(&ring, &dev, HERE);
    let mut intake = s.pump_intake().unwrap();
    assert!(intake.drain_into_rings(Some(ns_of(NOW, RATE))));
    let t = transmitter(HERE);
    for k in 0..3 {
        local_packet(&s, &t, k);
    }
    settle();
    intake.drain_into_rings(Some(ns_of(NOW, RATE)));
    let c = s.lane(0);
    assert_eq!((c.packets, c.stray, c.gaps), (3, 0, 0), "{c:?}");
    assert_eq!(s.kernel_ring().unwrap().copies, 0);
    whole(&s, 3);
    s.set_stamps(false);
    assert!(!s.stamped(0), "a local flow is read from its socket");
    // Only the remote flow's pair goes to the filter.
    assert_eq!(tables(&dev).last(), Some(&vec![own(&s, 1)]));
}

#[test]
fn a_local_flow_is_placed_by_the_rx_thread_under_the_low_latency_split() {
    let ring = TestRing::new(64);
    let dev = TestDevice::default();
    let s = device(&ring, &dev, HERE);
    let mut pump_side = s.ring_intake().unwrap();
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    let t = transmitter(HERE);
    let mut cycle = |rx: &mut Receiver| {
        pump_side.drain_into_rings(Some(ns_of(NOW, RATE)));
        rx.wait(Duration::from_millis(5)).unwrap();
        rx.pass(Some(ns_of(NOW, RATE)), s.now_ns());
    };
    // The split settles (the remote slot goes to the ring), packets of the
    // local flow coming all along.
    for k in 0..4 {
        local_packet(&s, &t, k);
        settle();
        cycle(&mut rx);
    }
    let c = s.lane(0);
    assert_eq!((c.packets, c.stray, c.gaps), (4, 0, 0), "{c:?}");
    assert_eq!(s.kernel_ring().unwrap().copies, 0);
    whole(&s, 4);
    assert_eq!(tables(&dev).last(), Some(&vec![own(&s, 1)]));
}

#[test]
fn a_flow_whose_source_moves_here_leaves_the_ring_and_is_placed() {
    // Slot 0's flow re-granted from a transmitter on this PC (a unicast
    // slot keeps its pair): it leaves the filter's table at that publish.
    let ring = TestRing::new(64);
    let dev = TestDevice::default();
    let s = device(&ring, &dev, THERE);
    let mut intake = s.pump_intake().unwrap();
    let mut pairs = vec![own(&s, 0), own(&s, 1)];
    pairs.sort();
    assert_eq!(tables(&dev).last(), Some(&pairs));
    assert!(intake.drain_into_rings(Some(ns_of(NOW, RATE))));
    flows(&s, HERE, 2);
    intake.drain_into_rings(Some(ns_of(NOW, RATE)));
    let t = transmitter(HERE);
    for k in 0..3 {
        local_packet(&s, &t, k);
    }
    settle();
    intake.drain_into_rings(Some(ns_of(NOW, RATE)));
    let c = s.lane(0);
    assert_eq!((c.packets, c.stray, c.gaps), (3, 0, 0), "{c:?}");
    whole(&s, 3);
    assert_eq!(tables(&dev).last(), Some(&vec![own(&s, 1)]));
    // And back to the other PC: on the ring again (the pair the filter
    // holds keeps its place first).
    flows(&s, THERE, 3);
    let mut last = tables(&dev).last().cloned().unwrap();
    last.sort();
    assert_eq!(last, pairs);
}
