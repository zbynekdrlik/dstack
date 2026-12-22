//! The low-latency profile's two writers while a kernel RX ring is open
//! (dstack #464, `rx/split.rs`): the pump's claim with a ring and without,
//! the ring's slots read by the pump's drain and their sockets' copies
//! dropped by the RX thread, and every switch between them (a slot joining
//! the ring, leaving it, the ring detached) losing and doubling nothing.
//! The ring is built in memory as dasio's filter writes it; the pump's
//! intake and the RX thread's receiver are the real ones, driven in turn.

use super::*;
use crate::media::rx::kring::fixture::{TestDevice, TestRing, attached, set_clock, tables};
use crate::media::rx::kring::layout::MAX_SLOTS;
use crate::media::rx::split::{self, ASK, GIVEN, LEAVING, RING, THREAD};

/// Ten years of a grandmaster's uptime, as a position.
const P0: u64 = 10 * 365 * 86_400 * RATE as u64;
/// The ring's clock at the drains, 100 ns.
const NOW_100NS: u64 = 50_000_000;
/// PTP now at every drain and pass: past every test packet, within its
/// latency.
const NOW: u64 = P0 + 160;

fn sender() -> SocketAddrV4 {
    SocketAddrV4::new(LOOPBACK, 5004)
}

/// Slot `slot`'s own address (a unicast flow comes there).
fn own(s: &RxShared, slot: usize) -> SocketAddrV4 {
    match slot_addr(s, slot) {
        SocketAddr::V4(a) => a,
        SocketAddr::V6(_) => unreachable!(),
    }
}

/// The filter's table set to `pairs` (a narrowing or a widening).
fn table(s: &RxShared, generation: u64, pairs: Vec<SocketAddrV4>) {
    s.kring.program(&RxDestinations { generation, pairs });
}

/// A low-latency device with a ring attached, slots 0 and 1 unicast flows
/// from loopback (2 channel slots each: RX 0 and 1, RX 2 and 3), the
/// pump's claim and the RX thread's, the filter's table refused when
/// `refuse`.
struct Rig {
    s: Arc<RxShared>,
    pump: Intake,
    rx: Receiver,
}

fn rig(ring: &TestRing, device: &TestDevice) -> Rig {
    let s = shared(4);
    // The test's transmitter is loopback, this device's own address: it
    // stands for another PC here (local traffic never reaches a ring,
    // `tests/local.rs`).
    s.set_local_addrs(&[]);
    s.attach_kernel_ring(attached(ring, device));
    publish(
        &s,
        &[
            (0, plan(LOOPBACK, 2, false, 1)),
            (1, plan(LOOPBACK, 2, false, 1)),
        ],
        &[
            (0, RxRoute { flow: 0, slot: 0 }),
            (1, RxRoute { flow: 0, slot: 1 }),
            (2, RxRoute { flow: 1, slot: 0 }),
            (3, RxRoute { flow: 1, slot: 1 }),
        ],
    );
    let pump = s.ring_intake().expect("a ring: the pump's claim");
    assert!(s.ring_splits());
    assert!(!s.pump_writes(), "the pump writes the ring's slots only");
    let rx = Receiver::new(Arc::clone(&s)).unwrap();
    assert!(rx.intake.as_ref().is_some_and(Intake::splits));
    set_clock(NOW_100NS);
    Rig { s, pump, rx }
}

impl Rig {
    fn split(&self) -> &split::Split {
        self.s.split.get().unwrap()
    }

    fn state(&self, slot: usize) -> u8 {
        self.split().state(slot)
    }

    /// One pump drain before a block.
    fn drain(&mut self) {
        self.pump.drain_into_rings(Some(ns_of(NOW, RATE)));
    }

    /// One RX pass after a short wait (the datagrams sent are in their
    /// sockets, `settle`).
    fn pass(&mut self) {
        // Twice: on Windows the first wait after a slot came back from the
        // ring may end with nothing. Its socket's poll still runs with
        // reads masked (mio's edge trigger), so asking for reads cancels
        // it, the cancel ends that wait, and the next one arms it. The
        // thread's loop makes the same second wait at once.
        for _ in 0..2 {
            self.rx.wait(Duration::from_millis(5)).unwrap();
        }
        self.rx.pass(Some(ns_of(NOW, RATE)), self.s.now_ns());
    }

    fn rx_holds(&self, slot: usize) -> bool {
        self.rx.intake.as_ref().unwrap().holds(slot)
    }

    /// Takes slot 0 to the ring: the pump asks, the RX thread gives, the
    /// pump takes it (its socket read once) and reads the ring from then on.
    fn take_to_ring(&mut self) {
        self.drain();
        assert_eq!(self.state(0), ASK);
        self.pass();
        assert_eq!(self.state(0), GIVEN);
        assert!(!self.rx_holds(0));
        self.drain();
        assert_eq!(self.state(0), RING);
        assert!(self.pump.holds(0));
    }

    /// Packet `k` (frames from `P0 + 32 k`) of slot `slot` as the filter in
    /// copy mode gives it: into the ring, then up to the socket.
    fn copied(&self, ring: &TestRing, t: &UdpSocket, slot: usize, k: u64) {
        let p = packet_at(P0 + 32 * k, 2, 32);
        ring.put_datagram(sender(), own(&self.s, slot), NOW_100NS, &p);
        t.send_to(&p, slot_addr(&self.s, slot)).unwrap();
    }

    /// Packet `k` of slot `slot` to its socket only.
    fn socket_only(&self, t: &UdpSocket, slot: usize, k: u64) {
        t.send_to(&packet_at(P0 + 32 * k, 2, 32), slot_addr(&self.s, slot))
            .unwrap();
    }

    /// Slot `slot`'s ring RX `rx` holds packets `0..n` exactly once each.
    fn whole(&self, rx: usize, n: u64) {
        let mut got = vec![0i32; 32 * n as usize];
        let read = self.s.rings()[rx].read_at(P0, &mut got);
        assert_eq!(read.holes, 0, "RX {rx}: {read:?}");
        for (f, v) in got.iter().enumerate() {
            assert_eq!(*v, value(P0 + f as u64, 0), "RX {rx} frame {f}");
        }
    }
}

#[test]
fn without_a_ring_the_low_latency_pump_claims_nothing_and_the_rx_thread_writes_as_before() {
    let s = shared(1);
    assert!(s.ring_intake().is_none(), "no ring: no claim");
    assert!(!s.ring_splits() && !s.pump_writes() && !s.app_writes());
    assert!(s.kernel_ring().is_none());
    assert!(s.split.get().is_none(), "nothing of the split is made");
    if cfg!(not(windows)) {
        assert_eq!(
            s.kernel_ring_fallback(),
            Some(crate::media::rx::kring::Fallback::NotWindows)
        );
    }
    // The RX thread's claim is today's: every slot its own, no split.
    publish(
        &s,
        &[(0, plan(LOOPBACK, 1, false, 1))],
        &[(0, RxRoute { flow: 0, slot: 0 })],
    );
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    let intake = rx.intake.as_ref().expect("the RX thread writes");
    assert!(!intake.splits());
    assert!((0..MAX_FLOWS).all(|slot| intake.holds(slot)));
    let t = transmitter(LOOPBACK);
    t.send_to(&packet_at(P0, 1, 32), slot_addr(&s, 0)).unwrap();
    settle();
    pump(&mut rx, 0, 1, Some(ns_of(NOW, RATE)), s.now_ns());
    assert_eq!(s.lane(0).packets, 1);
    // A later pump finds the rings claimed: none for it, ring or not.
    assert!(s.ring_intake().is_none());
}

#[test]
fn with_a_ring_the_pump_places_the_ring_s_slots_and_the_rx_thread_only_drops_their_copies() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    // The filter holds slot 0's pair only (slot 1 past its table, as a
    // flow beyond the 16 pairs): slot 1 stays the RX thread's.
    table(&r.s, 99, vec![own(&r.s, 0)]);
    assert_eq!(tables(&device).last(), Some(&vec![own(&r.s, 0)]));
    r.take_to_ring();
    assert_eq!(r.state(1), THREAD);
    assert!(r.rx_holds(1) && !r.pump.holds(1));
    let t = transmitter(LOOPBACK);
    for k in 0..4 {
        r.copied(&ring, &t, 0, k);
        r.socket_only(&t, 1, k);
    }
    settle();
    // The RX thread writes slot 1 and drops slot 0's copies: it places
    // nothing of a ring slot.
    r.pass();
    assert_eq!(r.s.lane(1).packets, 4);
    assert_eq!(
        r.s.lane(0).packets,
        0,
        "no ring slot written by the RX thread"
    );
    assert_eq!(r.s.kernel_ring().unwrap().copies, 4);
    // The pump places slot 0 from the ring: each packet once.
    r.drain();
    let c = r.s.lane(0);
    assert_eq!(
        (c.packets, c.out_of_order, c.gaps, c.stray),
        (4, 0, 0, 0),
        "{c:?}"
    );
    r.whole(0, 4);
    r.whole(2, 4);
    r.s.set_stamps(false);
    assert!(r.s.stamped(0), "slot 0's arrivals are the ring's");
    assert!(!r.s.stamped(1), "slot 1's are its socket's");
    let v = r.s.kernel_ring().unwrap();
    assert_eq!((v.packets, v.copies, v.unrouted), (4, 4, 0));
    // The pump never reads a ring slot's socket: a datagram there (no ring
    // copy) stays until the RX thread drops it.
    r.socket_only(&t, 0, 4);
    settle();
    r.drain();
    assert_eq!(
        r.s.kernel_ring().unwrap().copies,
        4,
        "the pump left the socket"
    );
    r.pass();
    assert_eq!(
        r.s.kernel_ring().unwrap().copies,
        5,
        "the RX thread dropped it"
    );
    assert_eq!(r.s.lane(0).packets, 4);
}

#[test]
fn a_slot_joining_the_ring_in_low_latency_loses_and_doubles_nothing() {
    // The table refused first (the RX thread writes slot 0 from its
    // socket), then taken: the packets before are only in the socket, the
    // ones the filter copied after are in both.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    device.refuse.store(true, Ordering::Relaxed);
    let mut r = rig(&ring, &device);
    let t = transmitter(LOOPBACK);
    r.socket_only(&t, 0, 0);
    settle();
    r.drain();
    assert_eq!(r.state(0), THREAD, "the filter holds nothing: no ask");
    r.pass();
    assert_eq!(r.s.lane(0).packets, 1);
    device.refuse.store(false, Ordering::Relaxed);
    table(&r.s, 99, vec![own(&r.s, 0), own(&r.s, 1)]);
    // Packet 1: the RX thread reads it before it sees the pump's ask (the
    // ask stored after its look, as on two threads), so the ring's copy
    // is still unread when the pump takes the slot.
    r.copied(&ring, &t, 0, 1);
    settle();
    r.pass();
    assert_eq!(r.s.lane(0).packets, 2);
    r.split().ask(0);
    // Packet 2 waits in both, past the RX thread's last read.
    r.copied(&ring, &t, 0, 2);
    settle();
    r.pass();
    assert_eq!(r.state(0), GIVEN);
    assert_eq!(r.s.lane(0).packets, 2, "given: the RX thread reads no more");
    r.drain();
    assert_eq!(r.state(0), RING);
    // Packet 2 placed once (from the socket before the head, the ring's
    // copy dropped), packet 1's ring copy dropped (the RX thread placed it).
    let c = r.s.lane(0);
    assert_eq!((c.packets, c.out_of_order, c.gaps), (3, 0, 0), "{c:?}");
    assert_eq!(r.s.kernel_ring().unwrap().copies, 2);
    // Then the ring alone.
    r.copied(&ring, &t, 0, 3);
    settle();
    r.pass();
    r.drain();
    let c = r.s.lane(0);
    assert_eq!((c.packets, c.out_of_order, c.gaps), (4, 0, 0), "{c:?}");
    r.whole(0, 4);
}

#[test]
fn a_ring_packet_of_a_slot_the_rx_thread_still_writes_is_a_copy_never_lost() {
    // Asked, not given yet: the ring's packets of the slot are copies of
    // what the RX thread places from the socket.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    let t = transmitter(LOOPBACK);
    r.copied(&ring, &t, 0, 0);
    settle();
    r.drain();
    assert_eq!(r.state(0), ASK);
    let v = r.s.kernel_ring().unwrap();
    assert_eq!((v.copies, v.unrouted), (1, 0), "a copy, not unrouted");
    assert_eq!(r.s.lane(0).packets, 0);
    // The RX thread gives without reading; the pump's socket read places it.
    r.pass();
    r.drain();
    assert_eq!(r.state(0), RING);
    let c = r.s.lane(0);
    assert_eq!((c.packets, c.out_of_order), (1, 0), "{c:?}");
    r.whole(0, 1);
}

#[test]
fn a_slot_leaving_the_ring_in_low_latency_loses_and_doubles_nothing() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.take_to_ring();
    let t = transmitter(LOOPBACK);
    // Packet 0 read from the ring, its copy dropped.
    r.copied(&ring, &t, 0, 0);
    settle();
    r.pass();
    r.drain();
    // Packet 1 copied before the table narrows, its socket copy not yet
    // dropped; then the filter stops copying slot 0: packet 2 reaches the
    // socket only.
    r.copied(&ring, &t, 0, 1);
    table(&r.s, 100, vec![own(&r.s, 1)]);
    r.socket_only(&t, 0, 2);
    settle();
    r.drain();
    // The pump read the ring once more and gave the lane back.
    assert_eq!(r.state(0), THREAD);
    assert!(!r.pump.holds(0));
    assert_eq!(r.s.lane(0).packets, 2);
    // The RX thread takes it: packet 1's socket copy dropped, packet 2
    // placed.
    r.pass();
    assert!(r.rx_holds(0));
    let c = r.s.lane(0);
    assert_eq!((c.packets, c.out_of_order, c.gaps), (3, 0, 0), "{c:?}");
    assert_eq!(r.s.kernel_ring().unwrap().copies, 2);
    r.whole(0, 3);
    // From then on its socket; a stray ring packet of its pair is no
    // slot's (the filter no longer copies it).
    r.socket_only(&t, 0, 3);
    ring.put_datagram(
        sender(),
        own(&r.s, 0),
        NOW_100NS,
        &packet_at(P0 + 96, 2, 32),
    );
    settle();
    r.pass();
    r.drain();
    let c = r.s.lane(0);
    assert_eq!((c.packets, c.out_of_order), (4, 0), "{c:?}");
    assert_eq!(r.s.kernel_ring().unwrap().unrouted, 1);
    r.whole(0, 4);
}

#[test]
fn a_leaving_slot_s_socket_waits_for_its_writer() {
    // The pump marked slot 0 leaving: the RX thread drops no copy of it
    // any more (`split::drop_copies` reads the state after each read), and
    // places what its socket holds once the lane is back.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.take_to_ring();
    let t = transmitter(LOOPBACK);
    r.socket_only(&t, 0, 0);
    settle();
    r.split().leave(0);
    r.pass();
    assert_eq!(r.s.kernel_ring().unwrap().copies, 0, "left in the socket");
    assert_eq!(r.rx.blocked & 1, 1, "waits for its writer");
    assert!(r.rx.timeout(r.s.now_ns()) > Duration::ZERO, "no spin on it");
    // The table narrows; the leaving drain gives the lane back.
    table(&r.s, 100, vec![own(&r.s, 1)]);
    r.drain();
    assert_eq!(r.state(0), THREAD);
    r.pass();
    let c = r.s.lane(0);
    assert_eq!((c.packets, c.out_of_order), (1, 0), "{c:?}");
}

#[test]
fn a_datagram_read_past_the_ring_s_end_is_placed_though_the_ring_asks_for_the_slot_again() {
    // The table narrows, and before the pump sees it the RX thread's visit
    // reads a datagram that only the socket got: kept, never dropped. The
    // table holds the pair again before the RX thread runs: the kept one
    // is placed before the slot is given, since the pump reads the socket.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.take_to_ring();
    let t = transmitter(LOOPBACK);
    table(&r.s, 100, vec![own(&r.s, 1)]);
    r.socket_only(&t, 0, 0);
    settle();
    r.pass();
    assert_eq!(r.state(0), RING, "the pump has not looked yet");
    assert_eq!(r.s.kernel_ring().unwrap().copies, 0);
    r.drain();
    assert_eq!(r.state(0), THREAD);
    table(&r.s, 101, vec![own(&r.s, 0), own(&r.s, 1)]);
    r.drain();
    assert_eq!(r.state(0), ASK);
    r.pass();
    assert_eq!(r.s.lane(0).packets, 1, "placed first");
    assert_eq!(r.state(0), ASK, "given at the next pass");
    r.pass();
    assert_eq!(r.state(0), GIVEN);
    r.drain();
    assert_eq!(r.state(0), RING);
    r.copied(&ring, &t, 0, 1);
    settle();
    r.pass();
    r.drain();
    let c = r.s.lane(0);
    assert_eq!((c.packets, c.out_of_order, c.gaps), (2, 0, 0), "{c:?}");
    r.whole(0, 2);
}

#[test]
fn a_datagram_kept_from_a_flow_s_socket_never_goes_into_the_group_the_slot_moves_to() {
    // The slot's flow leaves its socket for a group of the same
    // transmitter while a datagram of the old socket is kept: it goes with
    // that socket, as what waits in it does.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.take_to_ring();
    let t = transmitter(LOOPBACK);
    table(&r.s, 100, vec![own(&r.s, 1)]);
    r.socket_only(&t, 0, 0);
    settle();
    r.pass();
    let group = SocketAddrV4::new(Ipv4Addr::new(239, 255, 77, 3), free_port());
    let moved = RxPlan {
        group: Some(group),
        ..plan(LOOPBACK, 2, false, 2)
    };
    publish(
        &r.s,
        &[(0, moved), (1, plan(LOOPBACK, 2, false, 1))],
        &[
            (0, RxRoute { flow: 0, slot: 0 }),
            (1, RxRoute { flow: 0, slot: 1 }),
        ],
    );
    table(&r.s, 101, vec![own(&r.s, 1)]);
    r.drain();
    for _ in 0..3 {
        r.pass();
    }
    assert_eq!(r.state(0), THREAD);
    let c = r.s.lane(0);
    assert_eq!((c.joins, c.packets, c.stray), (1, 0, 1), "{c:?}");
}

#[test]
fn a_leaving_slot_goes_back_only_after_a_drain_read_its_ring_whole() {
    // More than a drain takes of one slot waits in the ring when the slot
    // leaves: it stays leaving (the RX thread leaves the socket alone)
    // until the rest is read.
    let ring = TestRing::new(MAX_SLOTS);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.take_to_ring();
    let n = PUMP_DRAIN as u64 + 5;
    let t = transmitter(LOOPBACK);
    for k in 0..n {
        r.copied(&ring, &t, 0, k);
        // The socket holds the copies: the RX thread drops them as it goes.
        if k % 64 == 63 {
            settle();
            r.pass();
        }
    }
    settle();
    r.pass();
    assert_eq!(r.s.kernel_ring().unwrap().copies, n);
    table(&r.s, 100, vec![own(&r.s, 1)]);
    let now = ns_of(P0 + 32 * n, RATE);
    r.pump.drain_into_rings(Some(now));
    assert_eq!(r.state(0), LEAVING, "the window was cut at PUMP_DRAIN");
    assert_eq!(r.s.lane(0).packets, PUMP_DRAIN as u64);
    r.pass();
    assert!(!r.rx_holds(0));
    r.pump.drain_into_rings(Some(now));
    assert_eq!(r.state(0), THREAD);
    let c = r.s.lane(0);
    assert_eq!((c.packets, c.out_of_order, c.gaps), (n, 0, 0), "{c:?}");
    assert_eq!(ring.tail(), n);
}

#[test]
fn a_detached_ring_in_low_latency_gives_every_slot_back_to_its_socket() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.take_to_ring();
    assert_eq!(r.state(1), RING);
    assert!(!r.rx_holds(1) && r.rx_holds(2), "each slot's own lane");
    let t = transmitter(LOOPBACK);
    r.copied(&ring, &t, 0, 0);
    settle();
    r.pass();
    r.drain();
    assert_eq!(r.s.lane(0).packets, 1);
    // The filter copies packet 1, then detaches; packet 2 reaches the
    // socket only.
    r.copied(&ring, &t, 0, 1);
    ring.detach();
    r.socket_only(&t, 0, 2);
    settle();
    r.drain();
    let v = r.s.kernel_ring().unwrap();
    assert!(v.detached);
    assert_eq!(r.state(0), THREAD);
    assert_eq!(r.s.lane(0).packets, 2, "the ring read once more");
    r.pass();
    let c = r.s.lane(0);
    assert_eq!((c.packets, c.out_of_order, c.gaps), (3, 0, 0), "{c:?}");
    assert_eq!(r.s.kernel_ring().unwrap().copies, 2);
    r.whole(0, 3);
    // From then on the sockets alone: the pump asks for nothing and reads
    // the ring no more.
    ring.put_datagram(
        sender(),
        own(&r.s, 0),
        NOW_100NS,
        &packet_at(P0 + 96, 2, 32),
    );
    r.socket_only(&t, 0, 3);
    settle();
    r.drain();
    assert_eq!(r.state(0), THREAD);
    r.pass();
    assert_eq!(r.s.lane(0).packets, 4);
    assert_eq!(ring.tail(), 2);
    r.s.set_stamps(false);
    assert!(!r.s.stamped(0), "no ring stamps any more");
}

#[test]
fn a_slot_given_while_its_pair_left_goes_straight_back() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.drain();
    assert_eq!(r.state(0), ASK);
    r.pass();
    assert_eq!(r.state(0), GIVEN);
    // The table narrows before the pump takes it.
    table(&r.s, 100, vec![own(&r.s, 1)]);
    let t = transmitter(LOOPBACK);
    r.socket_only(&t, 0, 0);
    settle();
    r.drain();
    assert_eq!(r.state(0), THREAD);
    assert!(!r.pump.holds(0));
    r.pass();
    assert!(r.rx_holds(0));
    assert_eq!(r.s.lane(0).packets, 1);
}

#[test]
fn an_ask_withdrawn_before_the_rx_thread_gives_leaves_the_slot_its_own() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.drain();
    assert_eq!(r.state(0), ASK);
    table(&r.s, 100, vec![own(&r.s, 1)]);
    r.drain();
    assert_eq!(r.state(0), THREAD);
    let t = transmitter(LOOPBACK);
    r.socket_only(&t, 0, 0);
    settle();
    r.pass();
    assert!(r.rx_holds(0));
    assert_eq!(r.s.lane(0).packets, 1);
}

/// How long the RX thread's wait for `up_to` lasted.
fn waited(r: &mut Rig, up_to: Duration) -> Duration {
    let began = Instant::now();
    r.rx.wait(up_to).unwrap();
    began.elapsed()
}

#[test]
fn the_pump_wakes_the_rx_thread_when_a_slot_goes_to_the_ring_and_when_it_comes_back() {
    // Review of #464: without the wake the RX thread first drops a ring
    // slot's copies, or reads a slot given back, after its poll's longest
    // wait (33 ms in production).
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.take_to_ring();
    assert!(
        waited(&mut r, Duration::from_secs(2)) < Duration::from_secs(1),
        "woken when the slots went to the ring"
    );
    // Nothing else wakes it.
    assert!(waited(&mut r, Duration::from_millis(50)) >= Duration::from_millis(40));
    table(&r.s, 100, vec![own(&r.s, 1)]);
    r.drain();
    assert_eq!(r.state(0), THREAD);
    assert!(
        waited(&mut r, Duration::from_secs(2)) < Duration::from_secs(1),
        "woken when slot 0 came back"
    );
}

#[test]
fn a_copy_that_came_after_a_detach_is_placed_never_dropped() {
    // Review of #464: between the filter's detach and the pump's next
    // drain the slot is still the ring's, but the filter puts nothing into
    // the ring any more: a datagram then is no copy.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.take_to_ring();
    ring.detach();
    let t = transmitter(LOOPBACK);
    r.socket_only(&t, 0, 0);
    settle();
    r.pass();
    assert_eq!(r.s.kernel_ring().unwrap().copies, 0, "not dropped");
    r.drain();
    assert_eq!(r.state(0), THREAD);
    r.pass();
    let c = r.s.lane(0);
    assert_eq!((c.packets, c.out_of_order, c.gaps), (1, 0, 0), "{c:?}");
    r.whole(0, 1);
}

#[test]
fn a_copy_that_came_after_a_narrowing_s_ioctl_is_placed_never_dropped() {
    // Review of #464: a narrowing while the pump is between drains sends
    // its IOCTL at once (the pump is idle); until the pump's next drain
    // the slot is still the ring's, but its frames reach the socket only.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.take_to_ring();
    table(&r.s, 100, vec![own(&r.s, 1)]);
    assert_eq!(tables(&device).last(), Some(&vec![own(&r.s, 1)]));
    assert_eq!(r.state(0), RING, "the pump has not drained since");
    let t = transmitter(LOOPBACK);
    r.socket_only(&t, 0, 0);
    settle();
    r.pass();
    assert_eq!(r.s.kernel_ring().unwrap().copies, 0, "not dropped");
    r.drain();
    r.pass();
    let c = r.s.lane(0);
    assert_eq!((c.packets, c.out_of_order, c.gaps), (1, 0, 0), "{c:?}");
    r.whole(0, 1);
}

#[test]
fn a_low_latency_device_without_a_ring_says_why_in_one_info_line_never_a_warning() {
    // Review of #464: a PC whose filter cannot give a ring runs as before;
    // its every device start must not warn.
    use crate::media::rx::kring::Fallback;
    crate::test_log::undecided();
    for why in [
        Fallback::NoAdapter,
        Fallback::NotReady,
        Fallback::OlderFilter,
        Fallback::NoRingFree,
        Fallback::Failed {
            step: crate::media::rx::kring::ioctl::Step::Open,
            code: 5,
        },
        Fallback::NoDevice,
        Fallback::SwitchOff,
    ] {
        let s = shared(1);
        s.kring.offer(Err(why));
        let line = crate::test_log::capture_at(tracing::Level::INFO, || {
            assert!(s.ring_intake().is_none(), "{why:?}: no claim");
        });
        assert_eq!(
            line.matches("RX kernel ring not used").count(),
            1,
            "{why:?}: {line}"
        );
        assert!(line.contains(" INFO "), "{why:?}: {line}");
        assert!(!line.contains("WARN"), "{why:?}: {line}");
        assert_eq!(s.kernel_ring_fallback(), Some(why));
        // The RX thread's claim adds no second line.
        let more = crate::test_log::capture_at(tracing::Level::INFO, || {
            let _rx = Receiver::new(Arc::clone(&s)).unwrap();
        });
        assert!(!more.contains("RX kernel ring"), "{why:?}: {more}");
    }
    // The normal profile's pump still warns about a filter that failed.
    let s = shared(1);
    s.kring.offer(Err(Fallback::NoAdapter));
    let warnings = crate::test_log::capture_warnings(|| {
        let _pump = s.pump_intake().unwrap();
    });
    assert!(warnings.contains("RX kernel ring not used"), "{warnings}");
}

#[test]
fn the_rx_thread_s_start_line_names_the_split_only_while_it_runs() {
    crate::test_log::undecided();
    let s = shared(1);
    assert!(s.ring_intake().is_none());
    let line = crate::test_log::capture_at(tracing::Level::INFO, || start_line(&s));
    assert!(line.contains("RX flow sockets' receive buffer"), "{line}");
    assert!(
        !line.contains("ring_split"),
        "as before without a ring: {line}"
    );
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let r = rig(&ring, &device);
    let line = crate::test_log::capture_at(tracing::Level::INFO, || start_line(&r.s));
    assert!(line.contains("ring_split=true"), "{line}");
}

#[test]
fn a_low_latency_device_without_rx_channels_takes_none_of_the_adapter_s_rings() {
    // Review of #464: the filter has 4 rings an adapter; a TX-only device
    // must not take one from a device that receives.
    use crate::media::rx::kring::Fallback;
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let s = shared(0);
    s.kring.offer(Ok(attached(&ring, &device)));
    assert!(s.ring_intake().is_none());
    assert!(s.kernel_ring().is_none(), "no ring opened");
    assert!(s.kring.offered(), "the open was never tried");
    assert_eq!(s.kernel_ring_fallback(), Some(Fallback::NoRx));
    // A device that receives opens it.
    let s = shared(1);
    s.kring.offer(Ok(attached(&ring, &device)));
    assert!(s.ring_intake().is_some());
    assert!(s.kernel_ring().is_some());
}

#[test]
fn only_a_drain_holds_a_reader_of_the_ring() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let r = rig(&ring, &device);
    assert!(r.pump.reads_ring());
    assert!(
        !r.rx.intake.as_ref().unwrap().reads_ring(),
        "the RX thread reads no ring"
    );
    // The RX thread as the one writer (no pump claim) holds none either.
    let s = shared(1);
    s.attach_kernel_ring(attached(&ring, &TestDevice::default()));
    let rx = Receiver::new(Arc::clone(&s)).unwrap();
    assert!(!rx.intake.as_ref().unwrap().reads_ring());
}

/// dstack #464: a loss on a ring slot says which side of the ring missed
/// the packet: here the socket got packet 2 and the ring did not.
#[test]
fn a_loss_on_the_ring_says_whether_the_socket_got_the_packet() {
    use crate::media::late::{EVERY_NS, RxWatch};
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    table(&r.s, 99, vec![own(&r.s, 0)]);
    r.take_to_ring();
    let mut watch = RxWatch::new();
    assert_eq!(logged_warnings(|| watch.watch(0, &r.s, |_| None)), "");
    let t = transmitter(LOOPBACK);
    for k in [0, 1, 3] {
        r.copied(&ring, &t, 0, k);
    }
    r.socket_only(&t, 0, 2);
    settle();
    r.pass();
    r.drain();
    // A look without a loss says nothing.
    assert_eq!(
        logged_warnings(|| watch.watch(EVERY_NS, &r.s, |_| None)),
        ""
    );
    // Packet 2's hole falls behind the playout.
    r.pump.drain_into_rings(Some(ns_of(P0 + 4_000, RATE)));
    let log = logged_warnings(|| watch.watch(2 * EVERY_NS, &r.s, |_| None));
    assert_eq!(log.lines().count(), 2, "{log}");
    assert!(log.contains("slot=0 gaps=1 frames=32"), "{log}");
    assert!(
        log.contains("ring_packets=3 socket_copies=4 ahead=-1 ahead_1s=-1 ahead_2s=0"),
        "{log}"
    );
}

impl Rig {
    /// Both slots read from the ring by the pump.
    fn all_on_the_ring(&mut self) {
        self.take_to_ring();
        assert_eq!(self.state(1), RING);
    }

    /// One RX pass at the thread's clock `mono`, the sockets looked at now.
    fn pass_at(&mut self, mono: u64) {
        self.rx.wait(Duration::ZERO).unwrap();
        self.rx.pass(Some(ns_of(NOW, RATE)), mono);
    }

    fn copies(&self) -> u64 {
        self.s.kernel_ring().unwrap().copies
    }
}

#[test]
fn a_ring_slot_s_copies_are_dropped_once_a_millisecond_not_at_every_arrival() {
    // dstack #464, mbc 22.12.2026: the RX thread emptying the copies at
    // every arrival held the sockets the USB driver's thread was filling;
    // both ran for 3 to 11 ms, the card got no buffer back and lost audio.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.all_on_the_ring();
    let t = transmitter(LOOPBACK);
    let at = r.s.now_ns();
    r.copied(&ring, &t, 0, 0);
    settle();
    r.pass_at(at);
    assert_eq!(r.copies(), 1);
    // The next copy waits for the next visit, and cuts no wait to zero.
    r.copied(&ring, &t, 0, 1);
    settle();
    r.pass_at(at + 400_000);
    assert_eq!(r.copies(), 1, "left in its socket");
    let wait = r.rx.timeout(at + 400_000);
    assert_eq!(wait, Duration::from_micros(600), "until the next visit");
    r.pass_at(at + 1_000_000);
    assert_eq!(r.copies(), 2);
    assert_eq!(
        r.rx.timeout(at + 1_000_000),
        Duration::from_millis(1),
        "the next visit is due without any arrival"
    );
}

#[test]
fn an_arrival_wakes_no_rx_thread_whose_flows_the_ring_carries() {
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.all_on_the_ring();
    r.pass_at(r.s.now_ns());
    let t = transmitter(LOOPBACK);
    for k in 0..3 {
        r.copied(&ring, &t, 0, k);
        settle();
        let up_to = r.rx.timeout(r.s.now_ns()).max(Duration::from_micros(900));
        assert!(
            waited(&mut r, up_to) >= Duration::from_micros(900),
            "slept through the arrival"
        );
    }
}

#[test]
fn a_late_visit_drops_what_a_late_wake_let_gather() {
    // Windows may wake the thread 15 ms late: 24 packets a millisecond on
    // one flow (fpp 4 at 96 kHz) are 360 by then.
    let ring = TestRing::new(MAX_SLOTS);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.all_on_the_ring();
    let t = transmitter(LOOPBACK);
    let at = r.s.now_ns();
    r.pass_at(at);
    for k in 0..360 {
        r.copied(&ring, &t, 0, k);
    }
    settle();
    r.pass_at(at + 15_000_000);
    assert_eq!(r.copies(), 360);
}

#[test]
fn a_slot_back_from_the_ring_wakes_the_rx_thread_at_its_next_datagram() {
    // The copies are read past the poll, so the poll must be armed again
    // when the slot's socket is its source.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.all_on_the_ring();
    let t = transmitter(LOOPBACK);
    let at = r.s.now_ns();
    r.copied(&ring, &t, 0, 0);
    settle();
    r.pass_at(at);
    r.drain();
    table(&r.s, 100, vec![own(&r.s, 1)]);
    r.drain();
    assert_eq!(r.state(0), THREAD);
    r.pass_at(at + 100_000);
    r.pass_at(at + 200_000);
    assert!(r.rx_holds(0));
    r.socket_only(&t, 0, 1);
    assert!(
        waited(&mut r, Duration::from_secs(2)) < Duration::from_secs(1),
        "woken by the datagram"
    );
    r.rx.pass(Some(ns_of(NOW, RATE)), at + 300_000);
    assert_eq!(r.s.lane(0).packets, 2);
    r.whole(0, 2);
}

#[test]
fn a_flow_on_its_socket_keeps_the_rx_thread_waiting_for_arrivals() {
    // Slot 0 on the ring, slot 1 read from its socket: the thread waits in
    // its poll, not to the next visit to slot 0's copies.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    table(&r.s, 99, vec![own(&r.s, 0)]);
    r.take_to_ring();
    assert_eq!(r.state(1), THREAD);
    r.pass_at(r.s.now_ns());
    let intake = r.rx.intake.as_ref().unwrap();
    assert!(intake.next_visit().is_some());
    assert!(!intake.ring_only());
    // Slot 1's flow gone: only the ring's are left.
    publish(
        &r.s,
        &[(0, plan(LOOPBACK, 2, false, 1))],
        &[(0, RxRoute { flow: 0, slot: 0 })],
    );
    r.pass_at(r.s.now_ns());
    assert!(r.rx.intake.as_ref().unwrap().ring_only());
}

#[test]
fn a_slot_whose_group_changed_is_read_once_without_an_arrival() {
    // Windows arms a socket's poll again only at a read that finds it
    // empty: a slot's own socket, read past the poll while on the ring,
    // is read once when the slot leaves a group for it.
    let ring = TestRing::new(64);
    let device = TestDevice::default();
    let mut r = rig(&ring, &device);
    r.pass_at(r.s.now_ns());
    r.rx.ready = 0;
    r.rx.regroup(1);
    assert_eq!(r.rx.ready, 0b10);
}
