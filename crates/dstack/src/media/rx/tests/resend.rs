// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #524, the receiver's half: the ring writer asks a linked flow's
//! holes again (a NACK from the device's resend socket to the source's
//! resend port, after the grace, then every retry, while the lease lives)
//! and places the resent packets the endpoint queued: in time and filling a
//! hole they are recovered, else a duplicate or too late. A resend never
//! counts as a flow packet.

use super::*;
use crate::resend::asking::AskCounts;
use crate::resend::asks::{GRACE_NS, RETRY_NS};
use crate::resend::wire::{self, Datagram};

/// Samples of the grace and the retry at the tests' rate.
const GRACE: u64 = GRACE_NS * RATE as u64 / 1_000_000_000;
const RETRY: u64 = RETRY_NS * RATE as u64 / 1_000_000_000;
/// The flows' first packet's position.
const P0: u64 = 1_000_000_000;
/// The playout point the tests' flows use: 100 ms, so nothing expires
/// unless a test moves far.
const LATENCY: u32 = 9_600;

/// A linked flow on slot 0 (from 127.0.0.1) feeding RX channel 1: its
/// shared state, receiver, transmitter, and the source's resend socket
/// (the NACKs' destination). The endpoint's socket is set and the lease
/// lives.
struct Rig {
    s: Arc<RxShared>,
    rx: Receiver,
    t: UdpSocket,
    source: UdpSocket,
    /// The source's resend address (the slot's target).
    to: SocketAddrV4,
}

fn rig() -> Rig {
    let s = shared(1);
    let rx = Receiver::new(Arc::clone(&s)).unwrap();
    let mut p = plan(LOOPBACK, 1, true, 1);
    p.latency = LATENCY;
    publish(&s, &[(0, p)], &[(0, RxRoute { flow: 0, slot: 0 })]);
    let source = transmitter(LOOPBACK);
    let SocketAddr::V4(to) = source.local_addr().unwrap() else {
        panic!("v4")
    };
    s.publish_resend(|slot| (slot == 0).then_some(to));
    let asking = s.asking().expect("made at the first target");
    asking.set_socket(UdpSocket::bind((LOOPBACK, 0)).unwrap());
    asking.set_lease(0, Some(to), u64::MAX);
    Rig {
        s,
        rx,
        t: transmitter(LOOPBACK),
        source,
        to,
    }
}

impl Rig {
    /// Sends packets `ks` (each 32 frames from [`P0`]) and reads them all.
    fn send(&mut self, ks: &[u64], now: u64) {
        let before = read_of(self.s.lane(0));
        for &k in ks {
            self.t
                .send_to(&packet_at(P0 + 32 * k, 1, 32), slot_addr(&self.s, 0))
                .unwrap();
        }
        pump(
            &mut self.rx,
            0,
            before + ks.len() as u64,
            Some(ns_of(now, RATE)),
            0,
        );
    }

    fn pass(&mut self, now: u64) {
        self.rx.pass(Some(ns_of(now, RATE)), 0);
    }

    fn counts(&self) -> AskCounts {
        self.s.asking().unwrap().counts(0)
    }

    /// The next NACK the source got: its flow port and its ranges.
    fn nack(&self) -> Option<(u16, Vec<wire::Range>)> {
        let mut buf = [0u8; 2048];
        let (n, _) = self.source.recv_from(&mut buf).ok()?;
        match wire::parse(&buf[..n]) {
            Ok(Datagram::Nack { flow_port, ranges }) => {
                Some((flow_port, wire::ranges(ranges).collect()))
            }
            other => panic!("not a NACK: {other:?}"),
        }
    }

    /// Whether no datagram reached the source within a short wait.
    fn quiet(&self) -> bool {
        self.source
            .set_read_timeout(Some(Duration::from_millis(60)))
            .unwrap();
        let mut buf = [0u8; 2048];
        let quiet = self.source.recv_from(&mut buf).is_err();
        self.source
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        quiet
    }

    /// Queues the packet `k` as a RESEND the endpoint read from the
    /// target.
    fn resend(&self, k: u64) {
        self.resend_from(k, self.to);
    }

    /// Queues the packet `k` as a RESEND the endpoint read from `from`.
    fn resend_from(&self, k: u64, from: SocketAddrV4) {
        let p = packet_at(P0 + 32 * k, 1, 32);
        assert!(self.s.asking().unwrap().push(0, from, &p));
    }

    fn ring(&self, k: u64) -> (Vec<i32>, usize) {
        let mut got = vec![0i32; 32];
        let holes = self.s.rings()[0].read_at(P0 + 32 * k, &mut got).holes;
        (got, holes)
    }
}

fn want(k: u64) -> Vec<i32> {
    (0..32).map(|f| value(P0 + 32 * k + f, 0)).collect()
}

#[test]
fn a_linked_hole_is_asked_after_its_grace_then_every_retry() {
    let mut r = rig();
    // Packet 2 never comes: a hole of one packet, seen at `seen`.
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    r.pass(seen + GRACE - 1);
    assert!(r.quiet(), "within the grace");
    r.pass(seen + GRACE);
    let (port, ranges) = r.nack().expect("a NACK after the grace");
    assert_eq!(port, r.s.ports().unwrap()[0], "our slot's flow port");
    let (secs, sub) = clock::stamp(P0 + 64, RATE);
    assert_eq!(
        ranges,
        [wire::Range {
            secs,
            sub,
            count: 1
        }]
    );
    let c = r.counts();
    assert_eq!((c.nacks, c.asked, c.lost), (1, 1, 1), "{c:?}");
    r.pass(seen + GRACE + RETRY - 1);
    assert!(r.quiet(), "within the retry");
    r.pass(seen + GRACE + RETRY);
    assert!(r.nack().is_some(), "asked again");
    let c = r.counts();
    assert_eq!((c.nacks, c.asked, c.lost), (2, 2, 1), "lost once: {c:?}");
}

#[test]
fn a_resend_in_time_fills_its_hole_and_is_no_flow_packet() {
    let mut r = rig();
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    r.pass(seen + GRACE);
    assert!(r.nack().is_some());
    r.resend(2);
    r.pass(seen + GRACE + 1);
    assert_eq!(r.counts().recovered, 1, "{:?}", r.counts());
    assert_eq!(r.ring(2), (want(2), 0), "the resend's samples placed");
    // Its hole is gone: never asked again, never a gap.
    r.pass(seen + GRACE + 2 * RETRY);
    assert!(r.quiet(), "nothing more to ask");
    r.pass(P0 + 200_000);
    let c = r.s.lane(0);
    assert_eq!(
        (c.packets, c.gaps, c.out_of_order, c.reordered, c.late),
        (3, 0, 0, 0, 0),
        "a resend is no flow packet: {c:?}"
    );
}

#[test]
fn a_resend_that_fills_nothing_is_a_duplicate() {
    let mut r = rig();
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    // Packet 1 came: its resend fills nothing, and writes nothing.
    r.resend(1);
    r.pass(seen + 1);
    let c = r.counts();
    assert_eq!((c.duplicated, c.recovered, c.too_late), (1, 0, 0), "{c:?}");
    assert_eq!(r.ring(1), (want(1), 0));
}

#[test]
fn a_resend_after_its_asked_hole_was_given_up_is_too_late() {
    let mut r = rig();
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    r.pass(seen + GRACE);
    assert!(r.nack().is_some());
    // The hole (ends at packet 3's start) passes the playout point.
    let past = P0 + 32 * 3 + u64::from(LATENCY);
    r.pass(past);
    assert_eq!(r.s.lane(0).gap_frames, 32, "the hole lost");
    r.resend(2);
    // A late resend of a packet never asked (packet 0) is a duplicate.
    r.resend(0);
    r.pass(past + 1);
    let c = r.counts();
    assert_eq!((c.too_late, c.duplicated, c.recovered), (1, 1, 0), "{c:?}");
    assert_eq!(r.s.lane(0).gap_frames, 32, "still lost");
}

#[test]
fn nothing_is_asked_without_a_live_lease_or_from_another_source() {
    let mut r = rig();
    r.s.asking().unwrap().set_lease(0, Some(r.to), 0);
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    r.pass(seen + GRACE);
    assert!(r.quiet(), "no lease");
    // The lease back: the hole is asked a grace after the writer sees it
    // asked again.
    r.s.asking().unwrap().set_lease(0, Some(r.to), u64::MAX);
    r.pass(seen + GRACE + 1);
    assert!(r.quiet());
    r.pass(seen + 2 * GRACE + 1);
    assert!(r.nack().is_some());
    // A target that is not the flow's source is never asked, even with a
    // lease of its own.
    let elsewhere = SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 2), 9);
    r.s.publish_resend(|slot| (slot == 0).then_some(elsewhere));
    r.s.asking()
        .unwrap()
        .set_lease(0, Some(elsewhere), u64::MAX);
    let before = r.counts();
    r.pass(seen + 2 * GRACE + 2 * RETRY);
    r.pass(seen + 2 * GRACE + 4 * RETRY);
    let c = r.counts();
    assert_eq!(
        (c.nacks, c.nack_errors),
        (before.nacks, before.nack_errors),
        "{c:?}"
    );
    assert!(r.quiet(), "another source");
}

#[test]
fn a_new_source_is_never_asked_on_the_lease_of_the_one_before() {
    let mut r = rig();
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    // The control side moved the slot's target to another source of the
    // same address (another resend port): the first's lease never counts
    // for it. It is asked only once it granted its own lease.
    let second = transmitter(LOOPBACK);
    let SocketAddr::V4(to2) = second.local_addr().unwrap() else {
        panic!("v4")
    };
    r.s.publish_resend(|slot| (slot == 0).then_some(to2));
    r.pass(seen + GRACE);
    r.pass(seen + GRACE + RETRY);
    assert_eq!(r.counts().nacks, 0, "{:?}", r.counts());
    assert!(r.quiet(), "the old source asked nothing either");
    r.s.asking().unwrap().set_lease(0, Some(to2), u64::MAX);
    r.pass(seen + 2 * GRACE + RETRY + 1);
    r.pass(seen + 3 * GRACE + RETRY + 1);
    let mut buf = [0u8; 64];
    let (n, _) = second
        .recv_from(&mut buf)
        .expect("a NACK to the new source");
    assert!(matches!(wire::parse(&buf[..n]), Ok(Datagram::Nack { .. })));
}

#[test]
fn a_resend_from_another_source_than_the_flow_s_fills_nothing() {
    let mut r = rig();
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    // Queued from the source before the slot's target moved: dropped.
    let old = SocketAddrV4::new(LOOPBACK, r.to.port().wrapping_add(1));
    r.resend_from(2, old);
    r.pass(seen + 1);
    let c = r.counts();
    assert_eq!((c.dropped, c.recovered), (1, 0), "{c:?}");
    assert_eq!(r.ring(2).1, 32, "nothing written");
}

#[test]
fn a_late_resend_for_a_hole_still_open_is_too_late() {
    let mut r = rig();
    let seen = P0 + 32 * 4 + 10;
    // Packets 2 and 3 never come: one hole of 2 packets, ending at 128.
    r.send(&[0, 1, 4], seen);
    r.pass(seen + GRACE);
    assert!(r.nack().is_some());
    // Packet 2's start is past the playout point, the hole's end not yet.
    let at = P0 + 64 + u64::from(LATENCY) + 1;
    r.pass(at);
    assert_eq!(r.s.lane(0).gaps, 0, "still open");
    r.resend(2);
    r.pass(at);
    let c = r.counts();
    assert_eq!((c.too_late, c.duplicated), (1, 0), "{c:?}");
}

#[test]
fn a_multicast_flow_is_never_asked_and_its_resends_are_dropped() {
    let mut r = rig();
    let mut p = plan(LOOPBACK, 1, true, 1);
    p.latency = LATENCY;
    p.group = Some(SocketAddrV4::new(Ipv4Addr::new(239, 1, 2, 3), 4321));
    publish(&r.s, &[(0, p)], &[(0, RxRoute { flow: 0, slot: 0 })]);
    r.pass(P0);
    r.resend(2);
    r.pass(P0 + 10 * GRACE);
    let c = r.counts();
    assert_eq!((c.nacks, c.dropped, c.recovered), (0, 1, 0), "{c:?}");
    assert!(r.quiet());
}

#[test]
fn every_link_off_makes_nothing_and_asks_nothing() {
    let s = shared(1);
    let mut rx = Receiver::new(Arc::clone(&s)).unwrap();
    let mut p = plan(LOOPBACK, 1, true, 1);
    p.latency = LATENCY;
    publish(&s, &[(0, p)], &[(0, RxRoute { flow: 0, slot: 0 })]);
    s.publish_resend(|_| None);
    assert!(s.asking().is_none(), "not made with every link off");
    let t = transmitter(LOOPBACK);
    for k in [0, 1, 3] {
        t.send_to(&packet_at(P0 + 32 * k, 1, 32), slot_addr(&s, 0))
            .unwrap();
    }
    let seen = P0 + 32 * 4;
    pump(&mut rx, 0, 3, Some(ns_of(seen, RATE)), 0);
    rx.pass(Some(ns_of(seen + 10 * GRACE, RATE)), 0);
    assert!(s.asking().is_none());
}

#[test]
fn a_test_drop_loses_every_nth_packet_before_it_counts() {
    let mut r = rig();
    r.s.drop_flow_packets(3);
    let seen = P0 + 32 * 7;
    for k in 0..6 {
        r.t.send_to(&packet_at(P0 + 32 * k, 1, 32), slot_addr(&r.s, 0))
            .unwrap();
    }
    // A dropped packet counts nowhere: wait for the four kept.
    pump(&mut r.rx, 0, 4, Some(ns_of(seen, RATE)), 0);
    settle();
    r.pass(seen);
    let c = r.s.lane(0);
    assert_eq!(c.packets, 4, "{c:?}");
    assert_eq!((r.ring(2).1, r.ring(5).1), (32, 32), "never written");
    assert_eq!(r.ring(1), (want(1), 0));
}

#[test]
fn a_resend_that_comes_in_the_drain_its_hole_is_lost_is_too_late() {
    let mut r = rig();
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    r.pass(seen + GRACE);
    assert!(r.nack().is_some());
    // Queued before the pass whose first look gives the hole up: it came
    // too late to play, never a duplicate.
    r.resend(2);
    r.pass(P0 + 32 * 3 + u64::from(LATENCY));
    let c = r.counts();
    assert_eq!((c.too_late, c.duplicated, c.recovered), (1, 0, 0), "{c:?}");
    assert_eq!(r.s.lane(0).gap_frames, 32, "lost");
}

#[test]
fn a_hole_asked_before_a_lease_ended_is_asked_again_a_grace_after_it_returns() {
    let mut r = rig();
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    r.pass(seen + GRACE);
    assert!(r.nack().is_some());
    let s = Arc::clone(&r.s);
    let asking = s.asking().unwrap();
    asking.set_lease(0, Some(r.to), 0);
    let back = seen + GRACE + 2 * RETRY;
    r.pass(back);
    assert!(r.quiet(), "no lease");
    asking.set_lease(0, Some(r.to), u64::MAX);
    // Its asks were forgotten with the lease: seen anew, after a grace.
    r.pass(back + 1);
    r.pass(back + GRACE);
    assert!(r.quiet(), "within the new grace");
    r.pass(back + 1 + GRACE);
    assert!(r.nack().is_some(), "asked again");
}

#[test]
fn a_resend_the_reader_already_read_past_is_too_late_and_its_hole_stays_lost() {
    let mut r = rig();
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    r.pass(seen + GRACE);
    assert!(r.nack().is_some());
    // The reader read past packet 2 (the pump reads a flow whole blocks
    // late, so this happens within the flow's latency and step).
    let mut out = vec![0i32; 128];
    r.s.rings()[0].read_at(P0, &mut out);
    r.resend(2);
    r.pass(seen + GRACE + 1);
    let c = r.counts();
    assert_eq!((c.too_late, c.recovered), (1, 0), "{c:?}");
    // Nothing of it was written: the ring counts no late write for it.
    assert_eq!(r.s.rings()[0].counters().late, 0);
    // Its hole was never filled: lost at the playout point.
    r.pass(P0 + 32 * 3 + u64::from(LATENCY));
    assert_eq!(r.s.lane(0).gap_frames, 32);
}

#[test]
fn a_resend_at_the_reader_s_end_is_in_time() {
    let mut r = rig();
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    // The reader read up to packet 2's start, not into it.
    let mut out = vec![0i32; 64];
    r.s.rings()[0].read_at(P0, &mut out);
    r.resend(2);
    r.pass(seen + 1);
    let c = r.counts();
    assert_eq!((c.recovered, c.too_late), (1, 0), "{c:?}");
    assert_eq!(r.ring(2), (want(2), 0));
}

#[test]
fn a_resend_that_only_touches_a_hole_s_end_is_a_duplicate() {
    let mut r = rig();
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    // Packet 3 starts where the hole (packet 2) ends: it fills nothing.
    r.resend(3);
    r.pass(seen + 1);
    let c = r.counts();
    assert_eq!((c.duplicated, c.recovered), (1, 0), "{c:?}");
    assert_eq!(r.ring(2).1, 32, "the hole stays");
}

#[test]
fn a_hole_given_up_counts_its_packets_once_and_a_recovered_one_none() {
    // dstack #583: given_up is the exact "still missing".
    let mut r = rig();
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    r.pass(seen + GRACE);
    assert!(r.nack().is_some());
    assert_eq!(r.counts().given_up, 0, "still open, not given up");
    let past = P0 + 32 * 3 + u64::from(LATENCY);
    r.pass(past);
    assert_eq!(
        (r.counts().lost, r.counts().given_up),
        (1, 1),
        "{:?}",
        r.counts()
    );
    r.pass(past + 2 * RETRY);
    assert_eq!(r.counts().given_up, 1, "once");

    let mut r = rig();
    r.send(&[0, 1, 3], seen);
    r.pass(seen + GRACE);
    r.resend(2);
    r.pass(seen + GRACE + 1);
    r.pass(P0 + 200_000);
    let c = r.counts();
    assert_eq!((c.lost, c.recovered, c.given_up), (1, 1, 0), "{c:?}");
}

/// dstack #753: on a `low_latency` device at 4 ms a hole is asked after
/// 0.4 ms and again after 1 ms, and the resend that comes 0.3 ms after the
/// first ask plays.
#[test]
fn a_tight_receiver_asks_sooner_and_plays_the_resend() {
    let mut r = rig();
    r.s.set_resend_tight(true);
    let at = |us: u64| us * u64::from(RATE) / 1_000_000;
    let mut p = plan(LOOPBACK, 1, true, 1);
    p.latency = u32::try_from(at(4_000)).unwrap();
    publish(&r.s, &[(0, p)], &[(0, RxRoute { flow: 0, slot: 0 })]);
    let seen = P0 + 32 * 4 + 10;
    r.send(&[0, 1, 3], seen);
    r.pass(seen + at(400) - 1);
    assert!(r.quiet(), "within the grace");
    r.pass(seen + at(400));
    assert!(r.nack().is_some(), "asked after 0.4 ms");
    r.pass(seen + at(1_400));
    assert!(r.nack().is_some(), "again 1 ms later");
    r.resend(2);
    r.pass(seen + at(1_700));
    assert_eq!(r.ring(2), (want(2), 0), "in time, whole");
    let c = r.counts();
    assert_eq!((c.recovered, c.too_late), (1, 0), "{c:?}");
}
