use super::*;

use super::plan::new_flow;
use crate::clock;

use crate::clock::ManualClock;
use crate::media::packet::write;
use crate::media::tx::ns_of;
use crate::wire::tests::Rng;

mod arrival;
mod destinations;
mod inherit;
mod kring;
mod local;
mod mean_age;
mod network_p99;
mod other_base;
mod rejoin;
mod reopen;
mod reorder;
mod resend;
mod source;
mod split;
mod start;
mod under_pump;
mod unplaced;

const RATE: u32 = 96_000;
const MS: u64 = 1_000_000;
const LOOPBACK: Ipv4Addr = Ipv4Addr::LOCALHOST;
/// Every wait in these tests ends.
const BOUND: Duration = Duration::from_secs(5);

fn shared(rings: usize) -> Arc<RxShared> {
    let rings: Arc<[Ring]> = (0..rings).map(|_| Ring::new()).collect::<Vec<_>>().into();
    Arc::new(RxShared::new(RATE, LOOPBACK, rings).unwrap())
}

fn plan(src: Ipv4Addr, nslots: u8, live: bool, generation: u32) -> RxPlan {
    RxPlan {
        src: Some(src),
        bps: 3,
        nslots,
        latency: 192,
        delay: 0,
        block: 0,
        live,
        generation,
        group: None,
    }
}

/// Publishes `plans` (slot, plan) and `routes` (RX channel, route).
fn publish(s: &RxShared, plans: &[(usize, RxPlan)], routes: &[(usize, RxRoute)]) {
    s.publish(
        |slot| {
            plans
                .iter()
                .find(|(s, _)| *s == slot)
                .map_or(RxPlan::default(), |(_, p)| *p)
        },
        |rx| routes.iter().find(|(r, _)| *r == rx).map(|(_, r)| *r),
    );
}

/// A transmitter's socket at `ip`, its reads bounded.
fn transmitter(ip: Ipv4Addr) -> UdpSocket {
    let s = UdpSocket::bind((ip, 0)).unwrap();
    s.set_read_timeout(Some(Duration::from_millis(200)))
        .unwrap();
    s
}

/// Waits until a datagram sent is in its socket (or group's) for a read.
fn settle() {
    std::thread::sleep(Duration::from_millis(30));
}

fn slot_addr(s: &RxShared, slot: usize) -> SocketAddr {
    s.local_addr(slot).unwrap()
}

/// A 24-bit packet of `nslots` slots and `frames` frames whose first frame
/// is position `pos`; slot `s` of frame `f` holds `value(pos + f, s)`.
fn packet_at(pos: u64, nslots: usize, frames: usize) -> Vec<u8> {
    let mut out = vec![0u8; MAX_DATAGRAM];
    let (secs, sub) = clock::stamp(pos, RATE);
    let n = write(&mut out, secs, sub, nslots, 3, frames, |f, s| {
        value(pos + f as u64, s)
    });
    out.truncate(n);
    out
}

/// A left-justified 24-bit sample naming its position and slot.
fn value(p: u64, s: usize) -> i32 {
    let v = ((p as u32)
        .wrapping_mul(7)
        .wrapping_add(s as u32 * 1_000_003))
        & 0x00ff_ffff;
    (v << 8) as i32
}

/// Every slot's counts summed: what the thread read of `slot`.
fn read_of(c: RxCounts) -> u64 {
    c.packets + c.refused + c.stray
}

/// Passes until slot `slot` has read `n` datagrams (bounded).
fn pump(rx: &mut Receiver, slot: usize, n: u64, now: Option<u64>, mono: u64) {
    let deadline = Instant::now() + BOUND;
    loop {
        rx.wait(Duration::from_millis(20)).unwrap();
        rx.pass(now, mono);
        if read_of(rx.shared.lane(slot)) >= n {
            return;
        }
        assert!(Instant::now() < deadline, "only {:?}", rx.shared.lane(slot));
    }
}

#[test]
fn a_plan_and_a_route_round_trip_through_their_words() {
    for p in [
        plan(Ipv4Addr::new(10, 0, 0, 11), 8, true, u32::MAX),
        RxPlan {
            src: Some(Ipv4Addr::new(255, 255, 255, 255)),
            bps: 4,
            nslots: 1,
            latency: u32::from(u16::MAX),
            delay: u16::MAX,
            block: 511,
            live: false,
            generation: 0,
            group: None,
        },
        plan(Ipv4Addr::UNSPECIFIED, 0, false, 7),
        RxPlan {
            group: Some(SocketAddrV4::new(
                Ipv4Addr::new(239, 255, 255, 255),
                u16::MAX,
            )),
            ..plan(Ipv4Addr::new(10, 0, 0, 12), 2, false, 3)
        },
        RxPlan {
            group: Some(SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 1), 1)),
            ..plan(Ipv4Addr::new(10, 0, 0, 12), 2, false, 3)
        },
    ] {
        assert_eq!(RxPlan::from_words(p.words()), p, "{p:?}");
    }
    // The playout is kept in 16 bits, the block in 9.
    let mut big = plan(Ipv4Addr::new(10, 0, 0, 11), 8, true, 7);
    big.latency = u32::MAX;
    big.block = 512 + 32;
    let back = RxPlan::from_words(big.words());
    assert_eq!((back.latency, back.block), (u32::from(u16::MAX), 32));
    assert_eq!(RxPlan::default().words(), [0, 0, 0]);
    assert_eq!(
        RxPlan::from_words([u64::MAX, 0, u64::MAX]),
        RxPlan::default()
    );
    for r in [
        RxRoute { flow: 0, slot: 0 },
        RxRoute { flow: 31, slot: 7 },
        RxRoute { flow: 5, slot: 2 },
    ] {
        assert_eq!(RxRoute::from_word(RxRoute::word(Some(r))), Some(r));
    }
    assert_eq!(RxRoute::word(None), 0);
    assert_eq!(RxRoute::from_word(0), None);
    assert_eq!(RxRoute::from_word(0x7fff_ffff_ffff_ffff), None);
}

#[test]
fn publish_hands_over_what_changed_and_the_thread_reads_it() {
    let s = shared(4);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    let v0 = s.routes_version.load(Ordering::SeqCst);
    let p = plan(LOOPBACK, 2, true, 1);
    publish(
        &s,
        &[(3, p)],
        &[
            (1, RxRoute { flow: 3, slot: 1 }),
            (2, RxRoute { flow: 3, slot: 0 }),
        ],
    );
    assert_eq!(s.routes_version.load(Ordering::SeqCst), v0 + 1);
    // The same again changes nothing.
    publish(
        &s,
        &[(3, p)],
        &[
            (1, RxRoute { flow: 3, slot: 1 }),
            (2, RxRoute { flow: 3, slot: 0 }),
        ],
    );
    assert_eq!(s.routes_version.load(Ordering::SeqCst), v0 + 1);
    rx.pass(None, 0);
    assert_eq!(rx.lanes()[3].plan, p);
    assert_eq!(rx.lanes()[3].targets, [(1, 1), (0, 2)]);
    assert!(rx.lanes()[0].targets.is_empty());
    // A route moves: one version more; the old slot loses it.
    publish(
        &s,
        &[(3, p), (4, p)],
        &[
            (1, RxRoute { flow: 4, slot: 0 }),
            (2, RxRoute { flow: 3, slot: 0 }),
        ],
    );
    assert_eq!(s.routes_version.load(Ordering::SeqCst), v0 + 2);
    rx.pass(None, 0);
    assert_eq!(rx.lanes()[3].targets, [(0, 2)]);
    assert_eq!(rx.lanes()[4].targets, [(0, 1)]);
    // Every route gone, every plan cleared.
    publish(&s, &[], &[]);
    rx.pass(None, 0);
    assert!(
        rx.lanes()
            .iter()
            .all(|l| l.targets.is_empty() && l.plan == RxPlan::default())
    );
    // A route past our slots or channel slots is never followed.
    s.routes[0].store(
        RxRoute::word(Some(RxRoute { flow: 40, slot: 0 })),
        Ordering::SeqCst,
    );
    s.routes[1].store(
        RxRoute::word(Some(RxRoute { flow: 0, slot: 8 })),
        Ordering::SeqCst,
    );
    s.routes_version.fetch_add(1, Ordering::SeqCst);
    rx.pass(None, 0);
    assert!(rx.lanes().iter().all(|l| l.targets.is_empty()));
}

#[test]
fn frames_of_24_bit_big_endian_land_at_their_stamps_across_the_seconds_wrap() {
    // Three uptimes: ten years, just before the 32-bit seconds wrap, and
    // the wrap itself crossed inside the packets.
    let wrap = (u64::from(u32::MAX) + 1) * u64::from(RATE);
    for p0 in [10 * 365 * 86_400 * u64::from(RATE), wrap - 2_000, wrap - 64] {
        let s = shared(3);
        // Synthetic times against the kernel's real receive stamps: the
        // arrival is the age at the read only without a stamp (dstack #350;
        // the stamped arrival is `tests/arrival.rs`'s).
        s.set_stamps(false);
        let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
        // Slot 0 feeds RX 1 and RX 2, slot 1 RX 3; slot 2 nobody.
        publish(
            &s,
            &[(5, plan(LOOPBACK, 3, true, 1))],
            &[
                (0, RxRoute { flow: 5, slot: 0 }),
                (1, RxRoute { flow: 5, slot: 0 }),
                (2, RxRoute { flow: 5, slot: 1 }),
            ],
        );
        let t = transmitter(LOOPBACK);
        for k in 0..3 {
            t.send_to(&packet_at(p0 + 32 * k, 3, 32), slot_addr(&s, 5))
                .unwrap();
        }
        // Our clock: 100 samples after the first packet's first sample.
        let now = ns_of(p0 + 100, RATE);
        pump(&mut rx, 5, 3, Some(now), 0);
        let c = s.lane(5);
        assert_eq!(
            (
                c.packets,
                c.refused,
                c.stray,
                c.late,
                c.out_of_order,
                c.unplaced
            ),
            (3, 0, 0, 0, 0, 0),
            "{c:?}"
        );
        let rings = s.rings();
        let mut got = [0i32; 96];
        for (ring, slot) in [(0, 0), (1, 0), (2, 1)] {
            assert_eq!(rings[ring].read_at(p0, &mut got).holes, 0);
            let want: Vec<i32> = (0..96).map(|f| value(p0 + f, slot)).collect();
            assert_eq!(got.to_vec(), want, "ring {ring} at {p0}");
        }
        // The largest lateness: the first packet's, 100 samples; then reset.
        // The status reads what the last take took, and takes nothing.
        assert_eq!(s.last_lateness(5), 0);
        assert_eq!(s.take_max_lateness(5), 100);
        assert_eq!((s.last_lateness(5), s.last_lateness(5)), (100, 100));
        assert_eq!(s.take_max_lateness(5), 0);
        assert_eq!(s.last_lateness(5), 0);
        assert_eq!(s.take_max_lateness(99), 0);
        assert_eq!(s.last_lateness(99), 0);
        // The manager's view of the packets; nothing failed; slot 5 read
        // out.
        assert_eq!(s.packets()[5], 3);
        assert_eq!(s.packets()[4], 0);
        assert_eq!(c.recv_errors, 0);
        assert_eq!(rx.ready, 0);
    }
}

#[test]
fn the_least_lateness_of_a_second_is_kept_in_ns() {
    // 1000 s of media time: whole ns at every sample position used here.
    let p0 = 1_000 * u64::from(RATE);
    let s = shared(1);
    // Synthetic times against the kernel's real receive stamps: the
    // arrival is the age at the read only without a stamp (dstack #350;
    // the stamped arrival is `tests/arrival.rs`'s).
    s.set_stamps(false);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(
        &s,
        &[(2, plan(LOOPBACK, 1, true, 1))],
        &[(0, RxRoute { flow: 2, slot: 0 })],
    );
    let t = transmitter(LOOPBACK);
    // Our clock 7 ns past sample p0 + 100 (ns_of rounds up: 1 041 667).
    let now = ns_of(p0 + 100, RATE) + 7;
    assert_eq!(now, 1_000_001_041_674);
    // Packets 100, 36 and 68 samples late: the least is p0 + 64's, its
    // stamp 666 667 ns into the second (rounded up), in ns, not samples.
    for pos in [p0, p0 + 64, p0 + 32] {
        t.send_to(&packet_at(pos, 1, 1), slot_addr(&s, 2)).unwrap();
    }
    pump(&mut rx, 2, 3, Some(now), 0);
    // Nothing taken yet: the status's second is none.
    assert_eq!(s.last_min_lateness_ns(2), None);
    assert_eq!(s.take_max_lateness(2), 100);
    assert_eq!(s.last_min_lateness_ns(2), Some(375_007));
    // Read twice, taken once: the status takes nothing.
    assert_eq!(s.last_min_lateness_ns(2), Some(375_007));
    // The next second has its own least, even when it is larger.
    t.send_to(&packet_at(p0 + 10, 1, 1), slot_addr(&s, 2))
        .unwrap();
    pump(&mut rx, 2, 4, Some(now), 0);
    assert_eq!(s.last_min_lateness_ns(2), Some(375_007));
    assert_eq!(s.take_max_lateness(2), 90);
    assert_eq!(s.last_min_lateness_ns(2), Some(1_041_674 - 104_167));
    // A packet stamped after our now is 0 late: a least of 0, not none.
    for pos in [p0 + 50, p0 + 200] {
        t.send_to(&packet_at(pos, 1, 1), slot_addr(&s, 2)).unwrap();
    }
    pump(&mut rx, 2, 6, Some(now), 0);
    assert_eq!(s.take_max_lateness(2), 50);
    assert_eq!(s.last_min_lateness_ns(2), Some(0));
    // Only its own slot judged.
    assert_eq!(s.take_max_lateness(1), 0);
    assert_eq!(s.last_min_lateness_ns(1), None);
}

#[test]
fn a_second_without_packets_has_no_least_lateness() {
    let s = shared(1);
    // Synthetic times against the kernel's real receive stamps: the
    // arrival is the age at the read only without a stamp (dstack #350;
    // the stamped arrival is `tests/arrival.rs`'s).
    s.set_stamps(false);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    // A fresh slot, a taken one and one past the slots: none.
    assert_eq!(s.last_min_lateness_ns(0), None);
    assert_eq!(s.take_max_lateness(0), 0);
    assert_eq!(s.last_min_lateness_ns(0), None);
    assert_eq!(s.take_max_lateness(MAX_FLOWS), 0);
    assert_eq!(s.last_min_lateness_ns(MAX_FLOWS), None);
    publish(
        &s,
        &[(0, plan(LOOPBACK, 1, true, 1))],
        &[(0, RxRoute { flow: 0, slot: 0 })],
    );
    let t = transmitter(LOOPBACK);
    // A packet read before our clock is ready is not placed: not judged.
    t.send_to(&packet_at(5_000, 1, 1), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 1, None, 0);
    s.take_max_lateness(0);
    assert_eq!(s.last_min_lateness_ns(0), None);
    // A placed one is; the second after it, without a packet, is none.
    t.send_to(&packet_at(5_000, 1, 1), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 2, Some(ns_of(5_096, RATE)), 0);
    s.take_max_lateness(0);
    assert_eq!(
        s.last_min_lateness_ns(0),
        Some(ns_of(5_096, RATE) - ns_of(5_000, RATE))
    );
    s.take_max_lateness(0);
    assert_eq!(s.last_min_lateness_ns(0), None);
    // A stray datagram (another address's) is no packet of the flow.
    let other = transmitter(Ipv4Addr::new(127, 0, 0, 2));
    other
        .send_to(&packet_at(5_000, 1, 1), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 3, Some(ns_of(5_096, RATE)), 0);
    assert_eq!(s.lane(0).stray, 1);
    s.take_max_lateness(0);
    assert_eq!(s.last_min_lateness_ns(0), None);
}

#[test]
fn routes_leave_before_the_plans_change_and_join_after() {
    let s = shared(2);
    let r = |flow| RxRoute { flow, slot: 0 };
    publish(&s, &[(3, plan(LOOPBACK, 1, true, 1))], &[(0, r(3))]);
    // RX 1 moves from flow 3 to flow 4 (a new flow), RX 2 joins flow 4:
    // while the plans are written, RX 1's old route is gone and neither new
    // route is there yet.
    let seen = std::cell::RefCell::new(Vec::new());
    s.publish(
        |slot| {
            seen.borrow_mut().push((
                s.routes[0].load(Ordering::SeqCst),
                s.routes[1].load(Ordering::SeqCst),
            ));
            if slot == 4 {
                plan(LOOPBACK, 1, true, 2)
            } else {
                RxPlan::default()
            }
        },
        |rx| (rx < 2).then_some(r(4)),
    );
    assert!(
        seen.borrow().iter().all(|&w| w == (0, 0)),
        "{:?}",
        seen.borrow()
    );
    assert_eq!(seen.borrow().len(), MAX_FLOWS);
    for rx in 0..2 {
        assert_eq!(
            RxRoute::from_word(s.routes[rx].load(Ordering::SeqCst)),
            Some(r(4))
        );
    }
}

#[test]
fn a_route_change_alone_is_read() {
    let s = shared(3);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    let p = plan(LOOPBACK, 2, true, 1);
    publish(&s, &[(0, p)], &[(0, RxRoute { flow: 0, slot: 0 })]);
    rx.pass(None, 0);
    assert_eq!(rx.lanes()[0].targets, [(0, 0)]);
    // The same plan, one more route.
    publish(
        &s,
        &[(0, p)],
        &[
            (0, RxRoute { flow: 0, slot: 0 }),
            (2, RxRoute { flow: 0, slot: 1 }),
        ],
    );
    rx.pass(None, 0);
    assert_eq!(rx.lanes()[0].targets, [(0, 0), (1, 2)]);
}

/// Phase C: the engine's pump reads only a routed channel's ring.
#[test]
fn routed_follows_the_published_routes() {
    let s = shared(3);
    assert!((0..4).all(|rx| !s.routed(rx)), "nothing routed at start");
    let p = plan(LOOPBACK, 2, true, 1);
    publish(
        &s,
        &[(0, p)],
        &[
            (0, RxRoute { flow: 0, slot: 0 }),
            (2, RxRoute { flow: 0, slot: 1 }),
        ],
    );
    let routed: Vec<bool> = (0..4).map(|rx| s.routed(rx)).collect();
    assert_eq!(routed, [true, false, true, false], "RX 4 does not exist");
    // A route that leaves.
    publish(&s, &[(0, p)], &[(2, RxRoute { flow: 0, slot: 0 })]);
    let routed: Vec<bool> = (0..3).map(|rx| s.routed(rx)).collect();
    assert_eq!(routed, [false, false, true]);
}

#[test]
fn a_channel_slot_the_flow_does_not_have_is_never_read() {
    let s = shared(2);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    // A one-slot flow; RX 2 routed to its (missing) second slot.
    publish(
        &s,
        &[(0, plan(LOOPBACK, 1, true, 1))],
        &[
            (0, RxRoute { flow: 0, slot: 0 }),
            (1, RxRoute { flow: 0, slot: 1 }),
        ],
    );
    let t = transmitter(LOOPBACK);
    let now = Some(ns_of(10_032, RATE));
    t.send_to(&packet_at(10_000, 1, 16), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 1, now, 0);
    let mut got = [0i32; 16];
    assert_eq!(s.rings()[0].read_at(10_000, &mut got).holes, 0);
    assert_eq!(s.rings()[1].read_at(10_000, &mut got).start_holes, 16);
}

#[test]
fn the_longest_packet_fits() {
    // One 16-bit slot: (1472 − 9) / 2 frames, the most a datagram holds.
    assert_eq!(FRAMES_MAX, 731);
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    let mut p = plan(LOOPBACK, 1, true, 1);
    p.bps = 2;
    publish(&s, &[(0, p)], &[(0, RxRoute { flow: 0, slot: 0 })]);
    let mut out = vec![0u8; MAX_DATAGRAM];
    let (secs, sub) = clock::stamp(50_000, RATE);
    let n = write(&mut out, secs, sub, 1, 2, FRAMES_MAX, |f, _| {
        ((f as i32) - 300) << 16
    });
    assert_eq!(n, MAX_DATAGRAM - 1);
    let t = transmitter(LOOPBACK);
    t.send_to(&out[..n], slot_addr(&s, 0)).unwrap();
    pump(&mut rx, 0, 1, Some(ns_of(51_000, RATE)), 0);
    assert_eq!(s.lane(0).packets, 1);
    let mut got = vec![0i32; FRAMES_MAX];
    assert_eq!(s.rings()[0].read_at(50_000, &mut got).holes, 0);
    assert_eq!(got[FRAMES_MAX - 1], 430 << 16);
    assert_eq!(got[0], -300 << 16);
}

#[test]
fn two_slots_waiting_are_both_read_in_one_pass() {
    let s = shared(2);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(
        &s,
        &[
            (0, plan(LOOPBACK, 1, true, 1)),
            (1, plan(LOOPBACK, 1, true, 2)),
        ],
        &[],
    );
    let t = transmitter(LOOPBACK);
    t.send_to(&packet_at(1_000, 1, 4), slot_addr(&s, 0))
        .unwrap();
    t.send_to(&packet_at(1_000, 1, 4), slot_addr(&s, 1))
        .unwrap();
    let deadline = Instant::now() + BOUND;
    while rx.ready != 0b11 {
        rx.wait(Duration::from_millis(20)).unwrap();
        assert!(Instant::now() < deadline, "ready {:b}", rx.ready);
    }
    rx.pass(Some(ns_of(1_004, RATE)), 0);
    assert_eq!((s.lane(0).packets, s.lane(1).packets), (1, 1));
    assert_eq!(rx.ready, 0);
}

/// Bounded (in the nextest `mutants` profile's priority list): a mutant
/// that makes a pass loop forever fails here in 5 s, before any test that
/// hangs on it reaches its timeout.
#[test]
fn a_pass_returns_with_every_slot_waiting() {
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(
        &s,
        &[
            (0, plan(LOOPBACK, 1, true, 1)),
            (3, plan(LOOPBACK, 1, true, 2)),
        ],
        &[],
    );
    let t = transmitter(LOOPBACK);
    for slot in [0, 3, 31] {
        for k in 0..100 {
            t.send_to(&packet_at(1_000 + k, 1, 1), slot_addr(&s, slot))
                .unwrap();
        }
    }
    // Every slot marked waiting, most with nothing: one pass returns.
    rx.ready = u32::MAX;
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        rx.pass(Some(ns_of(2_000, RATE)), 0);
        done.send(rx).ok();
    });
    let rx = finished.recv_timeout(BOUND).expect("the pass returned");
    // At most 64 of each: the two flows' and the strays of a slot without
    // one; their slots still waiting, every other cleared.
    assert_eq!((s.lane(0).packets, s.lane(3).packets), (64, 64));
    assert_eq!(s.lane(31).stray, 64);
    assert_eq!(rx.ready, 1 | 1 << 3 | 1 << 31);
}

#[test]
fn a_failed_wait_is_counted_and_napped_on_an_interrupt_is_nothing() {
    let s = shared(1);
    assert!(!failed_wait(&s, &io::Error::from(ErrorKind::Interrupted)));
    assert_eq!(s.poll_errors(), 0);
    assert!(failed_wait(&s, &io::Error::other("poll failed")));
    assert_eq!(s.poll_errors(), 1);
}

#[test]
fn the_thread_s_clock_runs() {
    let s = shared(1);
    let a = s.now_ns();
    std::thread::sleep(Duration::from_millis(5));
    let b = s.now_ns();
    assert!(b >= a + 5 * MS, "{a} {b}");
}

#[test]
fn late_and_out_of_order_packets_are_counted_and_still_placed() {
    let s = shared(1);
    // Synthetic times against the kernel's real receive stamps: the
    // arrival is the age at the read only without a stamp (dstack #350;
    // the stamped arrival is `tests/arrival.rs`'s).
    s.set_stamps(false);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    let mut p = plan(LOOPBACK, 1, true, 1);
    p.latency = 96;
    publish(&s, &[(0, p)], &[(0, RxRoute { flow: 0, slot: 0 })]);
    let t = transmitter(LOOPBACK);
    let base = 1_000_000_000u64;
    let now = ns_of(base + 1_000, RATE);
    // In time (lateness 96: not late), then one 97 behind (late), then one
    // before the end of the furthest (out of order).
    for pos in [base + 1_000 - 96, base + 1_000 - 97, base + 1_000 - 200] {
        t.send_to(&packet_at(pos, 1, 1), slot_addr(&s, 0)).unwrap();
    }
    pump(&mut rx, 0, 3, Some(now), 0);
    let c = s.lane(0);
    assert_eq!((c.packets, c.late, c.out_of_order), (3, 2, 2), "{c:?}");
    assert_eq!(s.take_max_lateness(0), 200);
    // A packet from our future reads as no lateness.
    t.send_to(&packet_at(base + 5_000, 1, 1), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 4, Some(now), 0);
    assert_eq!(s.take_max_lateness(0), 0);
    assert_eq!(s.lane(0).out_of_order, 2);
    let mut one = [0i32; 1];
    for pos in [base + 904, base + 903, base + 800, base + 5_000] {
        assert_eq!(s.rings()[0].read_at(pos, &mut one).holes, 0, "{pos}");
        assert_eq!(one[0], value(pos, 0));
    }
}

#[test]
fn only_the_flow_s_transmitter_counts() {
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(
        &s,
        &[(0, plan(LOOPBACK, 1, true, 1))],
        &[(0, RxRoute { flow: 0, slot: 0 })],
    );
    let base = 1_000_000_000u64;
    let now = ns_of(base, RATE);
    // Another address (loopback's 127.0.0.2), and a slot without a flow.
    let other = transmitter(Ipv4Addr::new(127, 0, 0, 2));
    other
        .send_to(&packet_at(base, 1, 4), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 1, Some(now), 0);
    let t = transmitter(LOOPBACK);
    t.send_to(&packet_at(base, 1, 4), slot_addr(&s, 1)).unwrap();
    pump(&mut rx, 1, 1, Some(now), 0);
    assert_eq!(s.lane(0).stray, 1);
    assert_eq!(s.lane(0).packets, 0);
    assert_eq!(s.lane(1).stray, 1);
    let mut got = [0i32; 4];
    assert_eq!(s.rings()[0].read_at(base, &mut got).start_holes, 4);
    // Neither gets a keepalive.
    for mono in (0..=1_000).step_by(10) {
        rx.pass(Some(now), mono * MS);
    }
    assert_eq!(s.lane(0).keepalives + s.lane(1).keepalives, 0);
    let mut buf = [0u8; 16];
    other.set_nonblocking(true).unwrap();
    assert!(other.recv(&mut buf).is_err());
}

#[test]
fn garbage_never_panics() {
    let s = shared(2);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(
        &s,
        &[(0, plan(LOOPBACK, 2, true, 1))],
        &[
            (0, RxRoute { flow: 0, slot: 0 }),
            (1, RxRoute { flow: 0, slot: 1 }),
        ],
    );
    let t = transmitter(LOOPBACK);
    let mut rng = Rng::new(0x7e57_0072);
    let now = Some(ns_of(10 * 365 * 86_400 * u64::from(RATE), RATE));
    let mut sent = 0;
    for batch in 0..200 {
        for _ in 0..50 {
            let n = rng.below(1_501);
            let d: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
            t.send_to(&d, slot_addr(&s, 0)).unwrap();
            sent += 1;
        }
        pump(&mut rx, 0, sent, now, batch * 10 * MS);
    }
    let c = s.lane(0);
    assert_eq!(c.packets + c.refused, 10_000, "{c:?}");
    // About one in six random lengths is whole 6-byte frames.
    assert!(c.packets > 1_000 && c.refused > 7_000, "{c:?}");
    assert_eq!(c.stray, 0);
    // A whole packet that is not 24-bit 2-slot frames, or too long, is
    // refused too.
    let mut long = packet_at(0, 1, 1);
    long.resize(MAX_DATAGRAM + 1, 0);
    let refused = c.refused;
    for d in [packet_at(0, 1, 5), packet_at(0, 2, 0), long, vec![2; 9]] {
        t.send_to(&d, slot_addr(&s, 0)).unwrap();
    }
    pump(&mut rx, 0, sent + 4, now, 0);
    assert_eq!(s.lane(0).refused, refused + 4);
}

/// Each keepalive `13 37` waiting on `t`.
fn keepalives(t: &UdpSocket) -> usize {
    t.set_nonblocking(true).unwrap();
    let mut buf = [0u8; 16];
    let mut n = 0;
    while let Ok(len) = t.recv(&mut buf) {
        assert_eq!(&buf[..len], KEEPALIVE);
        n += 1;
    }
    t.set_nonblocking(false).unwrap();
    n
}

#[test]
fn keepalives_are_4_a_second_per_flow_while_its_audio_comes() {
    let s = shared(3);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(
        &s,
        &[
            (0, plan(LOOPBACK, 1, true, 1)),
            (1, plan(LOOPBACK, 1, true, 2)),
            (2, plan(LOOPBACK, 1, false, 3)),
        ],
        &[],
    );
    let ts: Vec<UdpSocket> = (0..3).map(|_| transmitter(LOOPBACK)).collect();
    let now = Some(ns_of(1_000_000_000, RATE));
    for (slot, t) in ts.iter().enumerate() {
        t.send_to(&packet_at(1_000_000_000, 1, 1), slot_addr(&s, slot))
            .unwrap();
        pump(&mut rx, slot, 1, now, 0);
    }
    // One second in 10 ms passes: four each, to each flow's own source.
    for mono in (0..=1_000).step_by(10) {
        rx.pass(now, mono * MS);
    }
    let after_1_s: Vec<usize> = ts.iter().map(keepalives).collect();
    assert_eq!(after_1_s, [4, 4, 0], "the third flow was never granted");
    // No audio since: they end once it is 2 s old (at 250 … 1750 ms).
    for mono in (1_010..=5_000).step_by(10) {
        rx.pass(now, mono * MS);
    }
    let after_5_s: Vec<usize> = ts.iter().map(keepalives).collect();
    assert_eq!(after_5_s, [3, 3, 0]);
    assert_eq!(s.lane(0).keepalives, 7);
    assert_eq!(s.lane(2).keepalives, 0);
    // Audio again: they resume 250 ms after it, never in a burst for the
    // time missed.
    ts[0]
        .send_to(&packet_at(1_000_000_100, 1, 1), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 2, now, 6_000 * MS);
    rx.pass(now, 6_200 * MS);
    assert_eq!(keepalives(&ts[0]), 0);
    // A pass that comes late sends one, and the next is 250 ms after it.
    rx.pass(now, 7_000 * MS);
    assert_eq!(keepalives(&ts[0]), 1);
    rx.pass(now, 7_100 * MS);
    assert_eq!(keepalives(&ts[0]), 0);
    rx.pass(now, 7_250 * MS);
    assert_eq!(keepalives(&ts[0]), 1);
}

#[test]
fn the_wait_ends_for_datagrams_the_next_keepalive_or_at_most_33_ms() {
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    assert_eq!(rx.timeout(0), Duration::from_nanos(WAKE_NS));
    publish(&s, &[(0, plan(LOOPBACK, 1, true, 1))], &[]);
    let t = transmitter(LOOPBACK);
    t.send_to(&packet_at(1_000, 1, 1), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 1, Some(ns_of(1_000, RATE)), 0);
    // The first keepalive is due 250 ms after the audio.
    rx.pass(Some(ns_of(1_000, RATE)), 240 * MS);
    assert_eq!(rx.timeout(240 * MS), Duration::from_millis(10));
    assert_eq!(rx.timeout(100 * MS), Duration::from_nanos(WAKE_NS));
    assert_eq!(rx.timeout(300 * MS), Duration::ZERO);
    // Datagrams waiting: no wait at all.
    rx.ready = 1;
    assert_eq!(rx.timeout(100 * MS), Duration::ZERO);
}

#[test]
fn a_flood_is_read_64_at_a_time_and_the_rest_at_once_after() {
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(&s, &[(0, plan(LOOPBACK, 1, true, 1))], &[]);
    let t = transmitter(LOOPBACK);
    for k in 0..100 {
        t.send_to(&packet_at(1_000 + k, 1, 1), slot_addr(&s, 0))
            .unwrap();
    }
    let deadline = Instant::now() + BOUND;
    while rx.ready == 0 {
        rx.wait(Duration::from_millis(20)).unwrap();
        assert!(Instant::now() < deadline);
    }
    rx.pass(Some(ns_of(2_000, RATE)), 0);
    assert_eq!(s.lane(0).packets, DRAIN as u64);
    assert_eq!(rx.ready, 1, "more wait");
    assert_eq!(rx.timeout(0), Duration::ZERO);
    rx.pass(Some(ns_of(2_000, RATE)), 0);
    assert_eq!(s.lane(0).packets, 100);
    assert_eq!(rx.ready, 0);
}

#[test]
fn nothing_is_placed_before_the_clock_is_ready() {
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(
        &s,
        &[(0, plan(LOOPBACK, 1, true, 1))],
        &[(0, RxRoute { flow: 0, slot: 0 })],
    );
    let t = transmitter(LOOPBACK);
    t.send_to(&packet_at(5_000, 1, 8), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 1, None, 0);
    let c = s.lane(0);
    assert_eq!((c.packets, c.unplaced), (1, 1));
    let mut got = [0i32; 8];
    assert_eq!(s.rings()[0].read_at(5_000, &mut got).start_holes, 8);
    assert_eq!(s.take_max_lateness(0), 0);
    // Its audio still keeps the flow alive.
    rx.pass(None, 250 * MS);
    assert_eq!(keepalives(&t), 1);
}

#[test]
fn a_new_flow_in_the_slot_starts_afresh() {
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(&s, &[(0, plan(LOOPBACK, 1, true, 1))], &[]);
    let t = transmitter(LOOPBACK);
    let now = Some(ns_of(5_000, RATE));
    t.send_to(&packet_at(5_000, 1, 8), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 1, now, 0);
    assert!(rx.lanes()[0].source.is_some());
    assert_eq!(
        s.source(0),
        Some(v4(&t)),
        "dstack #266: the status reads it"
    );
    // The next flow (another generation): no source, no keepalive, no
    // order to keep, until its own audio.
    publish(&s, &[(0, plan(LOOPBACK, 1, true, 2))], &[]);
    rx.pass(now, 250 * MS);
    assert_eq!(keepalives(&t), 0);
    assert_eq!(rx.lanes()[0].source, None);
    assert_eq!(s.source(0), None);
    t.send_to(&packet_at(4_000, 1, 8), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 2, now, 300 * MS);
    assert_eq!(s.lane(0).out_of_order, 0);
    rx.pass(now, 550 * MS);
    assert_eq!(keepalives(&t), 1);
}

#[test]
fn ports_and_addresses_are_the_slots_own() {
    let s = shared(1);
    let ports = s.ports().unwrap();
    for (slot, port) in ports.iter().enumerate() {
        assert_ne!(*port, 0);
        assert_eq!(
            slot_addr(&s, slot),
            SocketAddr::V4(SocketAddrV4::new(LOOPBACK, *port))
        );
    }
    let mut sorted = ports.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), MAX_FLOWS);
    assert!(s.local_addr(MAX_FLOWS).is_err());
    assert_eq!(s.lane(MAX_FLOWS), RxCounts::default());
    assert_eq!(s.packets(), [0; MAX_FLOWS]);
    assert_eq!(s.poll_errors(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn the_receive_buffer_is_raised_as_far_as_the_kernel_allows() {
    let max: usize = std::fs::read_to_string("/proc/sys/net/core/rmem_max")
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // The kernel doubles what it grants (its bookkeeping), up to rmem_max.
    assert_eq!(shared(1).recv_buffer(), 2 * RECV_BUFFER_BYTES.min(max));
}

#[test]
fn the_rx_thread_receives_until_stopped() {
    let s = shared(1);
    let start = ns_of(10 * 365 * 86_400 * u64::from(RATE), RATE);
    let clock = Arc::new(ManualClock::new(start));
    publish(
        &s,
        &[(0, plan(LOOPBACK, 1, true, 1))],
        &[(0, RxRoute { flow: 0, slot: 0 })],
    );
    let scheduling = Arc::new(crate::media::tx::Scheduling::new());
    let thread = spawn(clock, Arc::clone(&s), Some(0), Arc::clone(&scheduling)).unwrap();
    let t = transmitter(LOOPBACK);
    let p0 = clock::to_samples(start, RATE) - 64;
    t.send_to(&packet_at(p0, 1, 32), slot_addr(&s, 0)).unwrap();
    let deadline = Instant::now() + BOUND;
    while s.lane(0).packets == 0 {
        assert!(Instant::now() < deadline, "the thread read nothing");
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut got = [0i32; 32];
    assert_eq!(s.rings()[0].read_at(p0, &mut got).holes, 0);
    s.stop();
    let stopped = Instant::now();
    while !thread.is_finished() {
        assert!(
            stopped.elapsed() < Duration::from_secs(1),
            "the thread never ended"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    thread.join().unwrap();
    // dstack #281: the thread recorded what it got of its priority.
    let threads = scheduling.threads();
    assert_eq!(threads.len(), 1, "{threads:?}");
    assert_eq!(threads[0].thread, crate::media::tx::MediaThread::Rx);
    // dstack #694: and the CPU it is kept on.
    assert_eq!(threads[0].cpu, Some(0));
}

#[test]
fn a_routed_channel_takes_its_flow_s_delay_and_follows_its_changes() {
    let s = shared(3);
    let delayed = |d: u16| RxPlan {
        delay: d,
        ..plan(LOOPBACK, 2, true, 1)
    };
    let r = |flow| RxRoute { flow, slot: 0 };
    publish(&s, &[(4, delayed(8))], &[(0, r(4)), (1, r(4))]);
    assert_eq!(
        (s.delay(0), s.delay(1), s.delay(2), s.delay(9)),
        (8, 8, 0, 0)
    );
    publish(&s, &[(4, delayed(3))], &[(0, r(4))]);
    assert_eq!((s.delay(0), s.delay(1)), (3, 0), "RX 2 left the flow");
}

#[test]
fn a_packet_is_late_only_past_its_flow_s_playout_plus_the_block() {
    // Per-flow playout: the pump reads a block B after its first frame's
    // playout point, so the flow's read budget is playout + B.
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    let mut p = plan(LOOPBACK, 1, true, 1);
    p.latency = 32;
    p.block = 16;
    publish(&s, &[(0, p)], &[(0, RxRoute { flow: 0, slot: 0 })]);
    let t = transmitter(LOOPBACK);
    let base = 1_000_000_000u64;
    let now = ns_of(base + 1_000, RATE);
    // Lateness 48 (= 32 + 16): in time; 49: late.
    for pos in [base + 1_000 - 48, base + 1_000 - 49 + 100] {
        t.send_to(&packet_at(pos, 1, 1), slot_addr(&s, 0)).unwrap();
    }
    pump(&mut rx, 0, 2, Some(now), 0);
    assert_eq!(s.lane(0).late, 0, "{:?}", s.lane(0));
    t.send_to(&packet_at(base + 1_000 - 49, 1, 1), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 1, Some(now), 0);
    assert_eq!(s.lane(0).late, 1, "{:?}", s.lane(0));
}

#[test]
fn a_pass_rests_until_its_period_from_the_start_and_never_past_it() {
    assert_eq!(rest_ns(1_000_000, 1_000_000), PASS_NS);
    assert_eq!(rest_ns(1_000_000, 1_000_000 + 20_000), PASS_NS - 20_000);
    assert_eq!(rest_ns(1_000_000, 1_000_000 + PASS_NS), 0);
    assert_eq!(rest_ns(1_000_000, 1_000_000 + PASS_NS + 1), 0);
    assert_eq!(rest_ns(u64::MAX, 0), u64::MAX, "saturates");
}

/// camera-box (dstack #20): a firewall names the RX flow ports, so slot `n`
/// receives on `rx_port_base + n`.
#[test]
fn a_port_base_puts_each_slot_on_its_own_port_and_a_taken_one_is_named() {
    let rings = || -> Arc<[Ring]> { vec![Ring::new()].into() };
    // A base whose 32 ports are free on loopback: tried until one is.
    let (shared, base) = (40_000u16..60_000)
        .step_by(97)
        .find_map(|b| Some((RxShared::new_at(RATE, LOOPBACK, rings(), Some(b)).ok()?, b)))
        .expect("32 free ports in a row on loopback");
    let ports = shared.ports().unwrap();
    for (slot, port) in ports.iter().enumerate() {
        assert_eq!(usize::from(*port), usize::from(base) + slot);
    }
    // While they are held, the same base fails, naming the first port.
    let err = RxShared::new_at(RATE, LOOPBACK, rings(), Some(base)).unwrap_err();
    assert!(
        err.to_string().contains(&format!("RX flow port {base}")),
        "{err}"
    );
    // A base too high for 32 ports.
    let err = RxShared::new_at(RATE, LOOPBACK, rings(), Some(65_530)).unwrap_err();
    assert!(err.to_string().contains("past port 65535"), "{err}");
    drop(shared);
    // Without a base the OS chooses: 32 distinct ports.
    let free = RxShared::new_at(RATE, LOOPBACK, rings(), None)
        .unwrap()
        .ports()
        .unwrap();
    let distinct: std::collections::BTreeSet<_> = free.iter().collect();
    assert_eq!(distinct.len(), MAX_FLOWS);
}

/// A base too high for 32 ports is refused before any port is bound: the
/// Windows runner refused 65531 (an excluded port range), and the error
/// named that port instead of the base's range.
#[test]
fn a_base_past_the_last_port_is_refused_before_any_bind() {
    let rings = || -> Arc<[Ring]> { vec![Ring::new()].into() };
    // One of the ports the base would take is held: a bind in order would
    // fail on it first.
    let held = (65_530u16..=65_535)
        .find_map(|p| std::net::UdpSocket::bind(SocketAddrV4::new(LOOPBACK, p)).ok())
        .expect("a free loopback port in 65530..=65535");
    let err = RxShared::new_at(RATE, LOOPBACK, rings(), Some(65_530)).unwrap_err();
    assert!(err.to_string().contains("past port 65535"), "{err}");
    drop(held);
}

#[test]
fn the_last_flow_port_is_the_base_plus_31_and_none_past_65535() {
    assert_eq!(last_port(40_000), Some(40_031));
    assert_eq!(last_port(65_504), Some(65_535));
    assert_eq!(last_port(65_505), None);
}

/// iemmixer (1.11): a single packet now and then missing from a flow. The
/// stamps are the sequence: a packet that begins past the end of the one
/// before is a gap, and its skipped frames are counted.
#[test]
fn a_packet_that_begins_past_the_last_end_is_a_gap_of_the_frames_skipped() {
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(
        &s,
        &[(0, plan(LOOPBACK, 1, true, 1))],
        &[(0, RxRoute { flow: 0, slot: 0 })],
    );
    let t = transmitter(LOOPBACK);
    let p0 = 1_000_000_000u64;
    let now = ns_of(p0 + 1_000, RATE);
    // Packets of 32 frames: 0, 1, then 3 (2 missing), then 4.
    for k in [0, 1, 3, 4] {
        t.send_to(&packet_at(p0 + 32 * k, 1, 32), slot_addr(&s, 0))
            .unwrap();
    }
    pump(&mut rx, 0, 4, Some(now), 0);
    let c = s.lane(0);
    assert_eq!(
        (c.packets, c.gaps, c.gap_frames, c.out_of_order),
        (4, 1, 32, 0),
        "{c:?}"
    );
    // Packet 2 comes after all: out of order, no second gap.
    t.send_to(&packet_at(p0 + 64, 1, 32), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 5, Some(now), 0);
    let c = s.lane(0);
    assert_eq!((c.gaps, c.gap_frames, c.out_of_order), (1, 32, 1), "{c:?}");
    // One frame short of contiguous, and a gap of one frame.
    t.send_to(&packet_at(p0 + 32 * 5 + 1, 1, 32), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 6, Some(now), 0);
    assert_eq!((s.lane(0).gaps, s.lane(0).gap_frames), (2, 33));
}

/// dstack #379 (stream-obs, 16.11.2026): the clock and the transmitter's
/// stamps went 43.9 days back together (a new PTP time base). The flow's
/// furthest end must follow them: the new base's packets are in order, and
/// a packet missing there is a gap again.
#[test]
fn a_flow_follows_the_clock_when_it_goes_back() {
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(
        &s,
        &[(0, plan(LOOPBACK, 1, true, 1))],
        &[(0, RxRoute { flow: 0, slot: 0 })],
    );
    let t = transmitter(LOOPBACK);
    let step = crate::clock::to_samples(3_792_840_060_134_767, RATE);
    let p0 = step + 1_000_000_000;
    for k in [0, 1] {
        t.send_to(&packet_at(p0 + 32 * k, 1, 32), slot_addr(&s, 0))
            .unwrap();
    }
    pump(&mut rx, 0, 2, Some(ns_of(p0 + 1_000, RATE)), 0);
    // The new base: packets 0, 1, then 3 (2 missing).
    let q0 = p0 - step;
    for k in [0, 1, 3] {
        t.send_to(&packet_at(q0 + 32 * k, 1, 32), slot_addr(&s, 0))
            .unwrap();
    }
    pump(&mut rx, 0, 5, Some(ns_of(q0 + 1_000, RATE)), 0);
    let c = s.lane(0);
    assert_eq!(
        (c.packets, c.out_of_order, c.gaps, c.gap_frames),
        (5, 0, 1, 32),
        "{c:?}"
    );
    // A stray packet of the old base after the step, then the new base's
    // next: the stray opens no 43.9-day hole, so no giant gap is lost.
    for pos in [p0 + 64, q0 + 128] {
        t.send_to(&packet_at(pos, 1, 32), slot_addr(&s, 0)).unwrap();
    }
    pump(&mut rx, 0, 7, Some(ns_of(q0 + 1_000, RATE)), 0);
    let c = s.lane(0);
    assert_eq!(
        (c.packets, c.out_of_order, c.gaps, c.gap_frames),
        (7, 0, 1, 32),
        "{c:?}"
    );
}

#[test]
fn a_socket_s_drops_are_read_from_the_kernel_s_table() {
    // Two lines of /proc/net/udp on a little-endian host: 127.0.0.1:8080
    // with 7 drops, 10.77.7.112:50000 with 0.
    let table = "\
   sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops
  737: 0100007F:1F90 00000000:0000 07 00000000:00000000 00:00000000 00000000  1005        0 35824025 2 0000000000000000 7
 1658: 70074D0A:C350 00000000:0000 07 00000000:00000000 00:00000000 00000000  1005        0 9422 2 0000000000000000 0
";
    if cfg!(target_endian = "little") {
        assert_eq!(udp_drops(table, Ipv4Addr::LOCALHOST, 8080), Some(7));
        assert_eq!(
            udp_drops(table, Ipv4Addr::new(10, 77, 7, 112), 50_000),
            Some(0)
        );
    }
    assert_eq!(
        udp_drops(table, Ipv4Addr::LOCALHOST, 8081),
        None,
        "no such port"
    );
    assert_eq!(udp_drops(table, Ipv4Addr::new(127, 0, 0, 2), 8080), None);
    assert_eq!(udp_drops("", Ipv4Addr::LOCALHOST, 8080), None);
    // The header line is no socket, even if it parsed.
    let header_only = "  1: 0100007F:1F90 0 0 0 0 0 0 0 0 0 0 0 5\n";
    assert_eq!(udp_drops(header_only, Ipv4Addr::LOCALHOST, 8080), None);
}

/// Linux: our own slots' sockets are in the kernel's table, with no drops.
/// One read of the table can miss a row while another test's sockets close
/// (dstack #455, [`RxShared::socket_drops`]), so each slot has to show in
/// one of up to 50 reads, and no read may show a drop.
#[cfg(target_os = "linux")]
#[test]
fn our_slots_drops_read_zero_on_linux() {
    let s = shared(1);
    let mut seen = [false; MAX_FLOWS];
    for _ in 0..50 {
        let drops = s.socket_drops().expect("the table is read on Linux");
        for (seen, drops) in seen.iter_mut().zip(drops) {
            if let Some(drops) = drops {
                assert_eq!(drops, 0);
                *seen = true;
            }
        }
        if seen == [true; MAX_FLOWS] {
            return;
        }
    }
    panic!("slots with no row in any read: {seen:?}");
}

/// dstack #408: the loss warning dates the newest lost packet on the wall
/// clock, from its media position against the media clock's now; the
/// counts keep that position. Without the media clock's now: a dash.
#[test]
fn the_loss_watch_dates_the_newest_lost_packet() {
    use crate::media::late::{EVERY_NS, RxWatch};
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(
        &s,
        &[(0, plan(LOOPBACK, 1, true, 1))],
        &[(0, RxRoute { flow: 0, slot: 0 })],
    );
    let t = transmitter(LOOPBACK);
    let p0 = 1_000_000_000u64;
    let now = ns_of(p0 + 1_000, RATE);
    let mut watch = RxWatch::new();
    let mut dashed = RxWatch::new();
    assert_eq!(
        logged_warnings(|| watch.watch_at(0, None, &s, |_| None)),
        ""
    );
    assert_eq!(logged_warnings(|| dashed.watch(0, &s, |_| None)), "");
    // Packets 0, 2 and 5: the holes at 32 and 96..160 are lost.
    for k in [0, 2, 5] {
        t.send_to(&packet_at(p0 + 32 * k, 1, 32), slot_addr(&s, 0))
            .unwrap();
    }
    pump(&mut rx, 0, 3, Some(now), 0);
    assert_eq!(
        s.lane(0).last_lost_at,
        Some(p0 + 96),
        "the newest lost hole's start"
    );
    // A second of media time after the newest loss's start.
    let media_now = p0 + 96 + u64::from(RATE);
    let before = crate::stream::wake::unix_ms_now();
    let log = logged_warnings(|| watch.watch_at(EVERY_NS, Some(media_now), &s, |_| None));
    let after = crate::stream::wake::unix_ms_now();
    let ms: u64 = log
        .split("last_lost_unix_ms=")
        .nth(1)
        .and_then(|r| r.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("no date: {log}"));
    assert!(
        ms >= before - 1_000 && ms <= after - 1_000,
        "{ms} against {before}..{after} less 1 s: {log}"
    );
    assert!(log.contains("gaps=2 frames=96"), "{log}");
    assert_eq!(s.losses_seen().last_unix_ms, Some(ms), "kept (dstack #673)");
    let log = logged_warnings(|| dashed.watch(EVERY_NS, &s, |_| None));
    assert!(log.contains("last_lost_unix_ms=-"), "{log}");
}

/// dstack #673: the loss figures sum every slot's counts and carry what
/// the watch kept: the newest loss's date, the drops where they are read.
#[test]
fn the_loss_figures_sum_the_flows_and_carry_the_watch_s_date() {
    use crate::info::loss_figures::{AppLosses, LossSlot, RxLosses, figures_of};
    use crate::media::late::{EVERY_NS, RxWatch};
    let s = shared(1);
    let cfg = crate::device::DeviceConfig::from_toml(include_str!(
        "../../../../../config/test-device.toml"
    ))
    .unwrap();
    let rings: Arc<[Ring]> = Vec::new().into();
    let tx = crate::media::tx::TxShared::new(cfg, LOOPBACK, rings, 1, &[]).unwrap();
    let slot = LossSlot::started_at(41);
    let figures = || figures_of(&slot, &s, &tx, None, 43);
    let f = figures();
    assert_eq!((f.run_start_unix_ms, f.read_unix_ms), (41, 43));
    assert_eq!(f.rx, RxLosses::default(), "no look yet: drops not known");
    assert_eq!((f.engine, f.app), (None, None));
    let mut watch = RxWatch::new();
    watch.watch_at(0, None, &s, |_| None);
    for (slot, k) in [(0, 1), (MAX_FLOWS - 1, 10)] {
        let l = &s.lanes[slot];
        l.packets.store(k, Ordering::Relaxed);
        l.gaps.store(2 * k, Ordering::Relaxed);
        l.gap_frames.store(3 * k, Ordering::Relaxed);
        l.late_at_read.store(4 * k, Ordering::Relaxed);
    }
    let before = crate::stream::wake::unix_ms_now();
    // No media clock: a loss with no date came since the last look.
    watch.watch_at(EVERY_NS, None, &s, |_| None);
    let after = crate::stream::wake::unix_ms_now();
    let app = AppLosses {
        missed: 5,
        late: 6,
        startup_missed: 7,
    };
    slot.set_app(app);
    let f = figures();
    let last = f.rx.last_lost_unix_ms.expect("a loss");
    assert!((before..=after).contains(&last), "{last}");
    assert_eq!(
        f.rx,
        RxLosses {
            packets: 11,
            gaps: 22,
            lost_frames: 33,
            last_lost_unix_ms: Some(last),
            unicast_drops: cfg!(target_os = "linux").then_some(0),
            late_packets: 44,
        }
    );
    assert_eq!(f.app, Some(app));
    // The drops add up, a look without a loss or a drop table forgets
    // nothing, and a clock set back dates the next loss as it reads.
    s.note_losses(Some(3), Some(last - 5));
    s.note_losses(Some(4), None);
    s.note_losses(None, None);
    let f = figures();
    assert_eq!(
        (f.rx.unicast_drops, f.rx.last_lost_unix_ms),
        (Some(7), Some(last - 5))
    );
}

/// dstack #524: the loss warning lists each lost run, its start on the
/// flow's media timeline and its frames, and dates the first listed run;
/// a watch's first look only learns, and the next second lists only the
/// runs lost since.
#[test]
fn the_loss_watch_lists_each_lost_run() {
    use crate::media::late::{EVERY_NS, RxWatch};
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(
        &s,
        &[(0, plan(LOOPBACK, 1, true, 1))],
        &[(0, RxRoute { flow: 0, slot: 0 })],
    );
    let t = transmitter(LOOPBACK);
    let p0 = 1_000_000_000u64;
    let mut watch = RxWatch::new();
    // A loss before the first look: never listed.
    for k in [0, 2] {
        t.send_to(&packet_at(p0 + 32 * k, 1, 32), slot_addr(&s, 0))
            .unwrap();
    }
    pump(&mut rx, 0, 2, Some(ns_of(p0 + 1_000, RATE)), 0);
    assert_eq!(
        logged_warnings(|| watch.watch_at(0, None, &s, |_| None)),
        ""
    );
    // Packets 3, 5 and 9 after it: the runs 128..160 and 192..288.
    for k in [3, 5, 9] {
        t.send_to(&packet_at(p0 + 32 * k, 1, 32), slot_addr(&s, 0))
            .unwrap();
    }
    pump(&mut rx, 0, 3, Some(ns_of(p0 + 2_000, RATE)), 0);
    let media_now = p0 + 128 + u64::from(RATE);
    let before = crate::stream::wake::unix_ms_now();
    let log = logged_warnings(|| watch.watch_at(EVERY_NS, Some(media_now), &s, |_| None));
    let after = crate::stream::wake::unix_ms_now();
    assert!(log.contains("gaps=2 frames=128"), "{log}");
    assert!(
        log.contains(&format!(
            "lost_runs={}+32,{}+96 lost_runs_dropped=0 lost_runs_first_unix_ms=",
            p0 + 128,
            p0 + 192
        )),
        "{log}"
    );
    let ms: u64 = log
        .split("lost_runs_first_unix_ms=")
        .nth(1)
        .and_then(|r| r.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("no date: {log}"));
    assert!(
        ms >= before - 1_000 && ms <= after - 1_000,
        "{ms} against {before}..{after} less 1 s: {log}"
    );
    // One more run: the next second lists it alone; no media clock, no date.
    t.send_to(&packet_at(p0 + 32 * 11, 1, 32), slot_addr(&s, 0))
        .unwrap();
    pump(&mut rx, 0, 1, Some(ns_of(p0 + 3_000, RATE)), 0);
    let log = logged_warnings(|| watch.watch_at(2 * EVERY_NS, None, &s, |_| None));
    assert!(
        log.contains(&format!(
            "gaps=1 frames=32 socket_drops=0 last_lost_unix_ms=- lost_runs={}+32 lost_runs_dropped=0 lost_runs_first_unix_ms=-",
            p0 + 320
        )),
        "{log}"
    );
}

/// dstack #524 (review): a run recorded while its gap is not counted yet
/// (the writer records a run, then adds its gap) waits in the ring and is
/// listed by the line that counts its gap, never thrown away; a run
/// recorded before the watch's first look is not listed.
#[test]
fn a_run_waits_for_the_line_that_counts_its_gap() {
    use crate::media::late::{EVERY_NS, RxWatch};
    use std::sync::atomic::Ordering::Relaxed;
    let s = shared(1);
    let stats = &s.lanes[0];
    stats.runs.record(5, 1);
    stats.gaps.fetch_add(1, Relaxed);
    let mut watch = RxWatch::new();
    assert_eq!(
        logged_warnings(|| watch.watch_at(0, None, &s, |_| None)),
        ""
    );
    // A run recorded, its gap not yet added: no line, the run stays.
    stats.runs.record(1_000, 32);
    assert_eq!(
        logged_warnings(|| watch.watch_at(EVERY_NS, None, &s, |_| None)),
        ""
    );
    stats.gaps.fetch_add(1, Relaxed);
    stats.gap_frames.fetch_add(32, Relaxed);
    let log = logged_warnings(|| watch.watch_at(2 * EVERY_NS, None, &s, |_| None));
    assert!(
        log.contains("gaps=1 frames=32 socket_drops=0 last_lost_unix_ms=- lost_runs=1000+32 lost_runs_dropped=0"),
        "{log}"
    );
}

/// The loss watch logs a flow's gap with its slot, count and frames.
#[test]
fn the_loss_watch_logs_a_gap_on_a_real_flow() {
    use crate::media::late::{EVERY_NS, RxWatch};
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(
        &s,
        &[(0, plan(LOOPBACK, 1, true, 1))],
        &[(0, RxRoute { flow: 0, slot: 0 })],
    );
    let t = transmitter(LOOPBACK);
    let p0 = 1_000_000_000u64;
    let now = ns_of(p0 + 1_000, RATE);
    let mut watch = RxWatch::new();
    // dstack #266: the transmitter's name, as the manager would give it.
    let named = |slot: usize| (slot == 0).then(|| "FOH-Card".to_string());
    assert_eq!(logged_warnings(|| watch.watch(0, &s, named)), "");
    for k in [0, 2] {
        t.send_to(&packet_at(p0 + 32 * k, 1, 32), slot_addr(&s, 0))
            .unwrap();
    }
    pump(&mut rx, 0, 2, Some(now), 0);
    assert_eq!(
        logged_warnings(|| watch.watch(EVERY_NS - 1, &s, named)),
        "",
        "inside the second"
    );
    let log = logged_warnings(|| watch.watch(EVERY_NS, &s, named));
    assert_eq!(log.lines().count(), 1, "{log}");
    assert!(log.contains(" WARN "), "{log}");
    assert!(
        log.contains(&format!(
            "device=FOH-Card source={} slot=0 gaps=1 frames=32 socket_drops=0",
            v4(&t)
        )),
        "{log}"
    );
    assert!(log.contains("never reached our socket"), "{log}");
    assert_eq!(logged_warnings(|| watch.watch(2 * EVERY_NS, &s, named)), "");
}

/// What `f` logs at WARN or above on this thread, as text.
fn logged_warnings(f: impl FnOnce()) -> String {
    let buf = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let sink = Arc::clone(&buf);
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || LogSink(Arc::clone(&sink)))
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    crate::test_log::undecided();
    tracing::subscriber::with_default(subscriber, f);
    String::from_utf8(buf.lock().unwrap().clone()).unwrap()
}

struct LogSink(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogSink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `flow_slots` (dstack #1): only that many RX sockets; the rest of the
/// slots have no port.
#[test]
fn only_the_device_s_flow_slots_get_rx_sockets() {
    let rings: Arc<[Ring]> = Vec::new().into();
    let s = RxShared::with_slots(96_000, Ipv4Addr::LOCALHOST, rings, None, 3).unwrap();
    let ports = s.ports().unwrap();
    assert!(ports[..3].iter().all(|&p| p != 0));
    assert!(ports[3..].iter().all(|&p| p == 0));
    assert!(s.local_addr(2).is_ok());
    assert!(s.local_addr(3).is_err());
}

#[test]
fn a_packet_the_ring_refuses_as_read_counts_late_at_read_on_its_flow() {
    // iemmixer, 5.11.2026: a channel counted holes and late samples while
    // its flow counted no late packet. The flow judged a packet late only
    // past playout + block, but the pump had already read its positions.
    let p0 = 1_000 * u64::from(RATE);
    let s = shared(1);
    // Synthetic times against the kernel's real receive stamps: the
    // arrival is the age at the read only without a stamp (dstack #350;
    // the stamped arrival is `tests/arrival.rs`'s).
    s.set_stamps(false);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    publish(
        &s,
        &[(2, plan(LOOPBACK, 1, true, 1))],
        &[(0, RxRoute { flow: 2, slot: 0 })],
    );
    // The reader has read up to p0 + 100.
    let mut out = [0i32; 100];
    assert_eq!(s.rings()[0].read_at(p0, &mut out).start_holes, 100);
    let t = transmitter(LOOPBACK);
    let now = ns_of(p0 + 150, RATE);
    // 60 samples late, below the flow's 192: its first frames were read.
    t.send_to(&packet_at(p0 + 90, 1, 16), slot_addr(&s, 2))
        .unwrap();
    pump(&mut rx, 2, 1, Some(now), 0);
    // 50 samples late, nothing of it read yet.
    t.send_to(&packet_at(p0 + 100, 1, 16), slot_addr(&s, 2))
        .unwrap();
    pump(&mut rx, 2, 2, Some(now), 0);
    let c = s.lane(2);
    assert_eq!((c.packets, c.late, c.late_at_read), (2, 0, 1), "{c:?}");
    assert_eq!(s.rings()[0].counters().late, 10);
    // The peak lateness outlives the heartbeat's take.
    assert_eq!(s.take_max_lateness(2), 60);
    t.send_to(&packet_at(p0 + 140, 1, 1), slot_addr(&s, 2))
        .unwrap();
    pump(&mut rx, 2, 3, Some(now), 0);
    assert_eq!(s.take_max_lateness(2), 10);
    // On time past the reader: still the one packet.
    let c = s.lane(2);
    assert_eq!((c.late_at_read, c.lateness_peak), (1, 60), "{c:?}");
    assert_eq!(s.lane(9).lateness_peak, 0);
}

/// A free UDP port on loopback (bound and released).
fn free_port() -> u16 {
    UdpSocket::bind((LOOPBACK, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A transmitter on loopback that sends to a multicast group on loopback.
fn multicast_transmitter() -> UdpSocket {
    let t = transmitter(LOOPBACK);
    socket2::SockRef::from(&t)
        .set_multicast_if_v4(&LOOPBACK)
        .unwrap();
    t.set_multicast_loop_v4(true).unwrap();
    t
}

#[test]
fn a_slot_whose_plan_names_a_group_joins_it_and_receives_its_flow() {
    let group = SocketAddrV4::new(Ipv4Addr::new(239, 255, 77, 1), free_port());
    let s = shared(2);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    let multicast = RxPlan {
        group: Some(group),
        ..plan(LOOPBACK, 2, false, 1)
    };
    publish(
        &s,
        &[(3, multicast)],
        &[
            (0, RxRoute { flow: 3, slot: 0 }),
            (1, RxRoute { flow: 3, slot: 1 }),
        ],
    );
    rx.pass(None, 0);
    assert_eq!((s.lane(3).joins, s.lane(3).join_errors), (1, 0));
    let t = multicast_transmitter();
    let p0 = 10 * 365 * 86_400 * u64::from(RATE);
    for k in 0..2 {
        t.send_to(&packet_at(p0 + 32 * k, 2, 32), group).unwrap();
    }
    pump(&mut rx, 3, 2, Some(ns_of(p0 + 100, RATE)), 0);
    let c = s.lane(3);
    assert_eq!((c.packets, c.stray, c.late), (2, 0, 0), "{c:?}");
    let mut got = [0i32; 64];
    assert_eq!(s.rings()[1].read_at(p0, &mut got).holes, 0);
    assert_eq!(got[5], value(p0 + 5, 1));
    // The manager's next flow of the same group in the slot: no new join.
    publish(
        &s,
        &[(
            3,
            RxPlan {
                generation: 9,
                ..multicast
            },
        )],
        &[
            (0, RxRoute { flow: 3, slot: 0 }),
            (1, RxRoute { flow: 3, slot: 1 }),
        ],
    );
    rx.pass(None, 0);
    assert_eq!(s.lane(3).joins, 1);
    // No keepalive to a multicast flow, however long it plays.
    rx.pass(Some(ns_of(p0 + 100, RATE)), KEEPALIVE_NS * 4);
    assert_eq!(s.lane(3).keepalives, 0);
    // The plan without the group: the group is left, nothing more is read.
    publish(&s, &[(3, plan(LOOPBACK, 2, false, 2))], &[]);
    rx.pass(None, 0);
    t.send_to(&packet_at(p0 + 64, 2, 32), group).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    rx.wait(Duration::from_millis(20)).unwrap();
    rx.pass(None, 0);
    assert_eq!(read_of(s.lane(3)), 2, "{:?}", s.lane(3));
    assert_eq!(s.lane(3).joins, 1);
}

#[test]
fn a_group_s_datagrams_from_another_sender_are_stray() {
    let group = SocketAddrV4::new(Ipv4Addr::new(239, 255, 77, 2), free_port());
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    // The flow's transmitter is another address than the loopback sender.
    let multicast = RxPlan {
        group: Some(group),
        ..plan(Ipv4Addr::new(10, 0, 0, 99), 1, false, 1)
    };
    publish(&s, &[(0, multicast)], &[(0, RxRoute { flow: 0, slot: 0 })]);
    rx.pass(None, 0);
    multicast_transmitter()
        .send_to(&packet_at(1000, 1, 32), group)
        .unwrap();
    pump(&mut rx, 0, 1, None, 0);
    assert_eq!((s.lane(0).stray, s.lane(0).packets), (1, 0));
}

#[test]
fn only_a_multicast_group_is_joined() {
    let not = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 4321);
    assert_eq!(
        join(LOOPBACK, not).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    // A plan naming one: counted as a failed join, the slot reads nothing.
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    let bad = RxPlan {
        group: Some(not),
        ..plan(LOOPBACK, 1, false, 1)
    };
    publish(&s, &[(0, bad)], &[]);
    rx.pass(None, 0);
    assert_eq!((s.lane(0).joins, s.lane(0).join_errors), (0, 1));
}

#[test]
fn two_of_our_devices_on_one_pc_both_receive_one_group() {
    let group = SocketAddrV4::new(Ipv4Addr::new(239, 255, 77, 3), free_port());
    let a = join(LOOPBACK, group).unwrap();
    let b = join(LOOPBACK, group).unwrap();
    multicast_transmitter()
        .send_to(&packet_at(1000, 1, 32), group)
        .unwrap();
    for s in [a, b] {
        s.set_nonblocking(false).unwrap();
        s.set_read_timeout(Some(BOUND)).unwrap();
        let mut buf = [0u8; 2048];
        let (n, from) = s.recv_from(&mut buf).unwrap();
        assert_eq!(n, packet_at(1000, 1, 32).len());
        assert_eq!(from.ip(), std::net::IpAddr::V4(LOOPBACK));
    }
}

/// Linux only: there a socket bound to the port without sharing makes the
/// join's bind fail; Windows' SO_REUSEADDR lets the join take the port.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_join_is_tried_again_with_the_slot_s_next_flow() {
    // A join that cannot succeed: the group's port taken without sharing.
    // The port is the blocker's own (a port picked free first and bound
    // after could be another test's by then: CI, main, 9.11.2026).
    let blocker = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = blocker.local_addr().unwrap().port();
    let group = SocketAddrV4::new(Ipv4Addr::new(239, 255, 77, 4), port);
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    let p = |generation| RxPlan {
        group: Some(group),
        ..plan(LOOPBACK, 1, false, generation)
    };
    publish(&s, &[(0, p(1))], &[]);
    rx.pass(None, 0);
    assert_eq!((s.lane(0).joins, s.lane(0).join_errors), (0, 1));
    drop(blocker);
    // The manager's next flow of that group in the slot: joined now.
    publish(&s, &[(0, p(2))], &[]);
    rx.pass(None, 0);
    assert_eq!((s.lane(0).joins, s.lane(0).join_errors), (1, 1));
}

#[test]
fn a_stall_asked_for_is_slept_once_by_the_thread() {
    // dstack #326: the test hook that stalls the RX thread as a loaded
    // box's scheduler does.
    let s = shared(1);
    assert!(!s.serve_stall(), "no stall asked");
    s.stall_thread(30 * MS);
    let began = Instant::now();
    assert!(s.serve_stall());
    assert!(began.elapsed() >= Duration::from_millis(30), "slept it out");
    assert!(!s.serve_stall(), "once only");
    // A shorter stall asked during a longer one does not cut it.
    s.stall_thread(40 * MS);
    s.stall_thread(MS);
    let began = Instant::now();
    assert!(s.serve_stall());
    assert!(began.elapsed() >= Duration::from_millis(40));
}

/// A socket's IPv4 address.
fn v4(socket: &UdpSocket) -> SocketAddrV4 {
    match socket.local_addr().unwrap() {
        SocketAddr::V4(a) => a,
        SocketAddr::V6(a) => panic!("not IPv4: {a}"),
    }
}

/// dstack #408 (review): the kept loss date is the newest loss, across
/// batches: a hole pushed out of a full set after a newer one was lost is
/// older and keeps the date; a loss on another time base (a ring or more
/// apart, either way) replaces it, never a plain max (#379).
#[test]
fn the_kept_loss_date_is_the_newest_loss_on_its_time_base() {
    use super::counts::RxStats;
    use super::lane::{count_lost, newer_loss};
    use crate::media::ring::SLOTS;
    let ring = SLOTS as u64;
    assert!(newer_loss(None, 0));
    assert!(newer_loss(Some(500), 501));
    assert!(!newer_loss(Some(500), 500));
    assert!(!newer_loss(Some(500), 0), "an older hole on the same base");
    assert!(!newer_loss(Some(ring), 1), "less than a ring behind");
    assert!(newer_loss(Some(ring), 0), "a ring behind: another base");
    assert!(newer_loss(Some(0), ring), "a ring ahead");
    let s = RxStats::default();
    count_lost(&s, 500, 500 + 32);
    count_lost(&s, 0, 32);
    assert_eq!(
        s.last_lost.load(std::sync::atomic::Ordering::Relaxed),
        501,
        "the newer loss keeps its date"
    );
    count_lost(&s, 500 + 3 * ring, 500 + 3 * ring + 32);
    count_lost(&s, 7, 7 + 32);
    assert_eq!(
        s.last_lost.load(std::sync::atomic::Ordering::Relaxed),
        8,
        "a base gone back replaces it"
    );
    assert_eq!(s.gaps.load(std::sync::atomic::Ordering::Relaxed), 4);
    assert_eq!(
        s.gap_frames.load(std::sync::atomic::Ordering::Relaxed),
        4 * 32
    );
}
