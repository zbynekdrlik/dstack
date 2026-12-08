// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use crate::resend::wire::{Range, write_hello, write_nack};
use std::net::Ipv4Addr;

const RATE: u32 = 96_000;
const FPP: u16 = 32;
const T: u64 = 1_000_000_000_000;

fn receiver() -> Ipv4Addr {
    Ipv4Addr::new(10, 0, 0, 9)
}

/// The receiver's flow socket (the flow's destination).
fn flow_dest() -> SocketAddrV4 {
    SocketAddrV4::new(receiver(), 29_801)
}

/// The receiver's resend socket (the asker).
fn asker() -> SocketAddr {
    SocketAddr::V4(SocketAddrV4::new(receiver(), 31_849))
}

/// Slot 2 sends to the receiver; slot 0 to someone else.
fn flows() -> Vec<Option<Flow>> {
    let mut f = vec![None; MAX_FLOWS];
    f[0] = Some(flow(SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 7), 29_801)));
    f[2] = Some(flow(flow_dest()));
    f
}

/// A flow to `dest` of `packet`'s shape (201 bytes).
fn flow(dest: SocketAddrV4) -> Flow {
    Flow {
        dest,
        fpp: FPP,
        bytes: 201,
    }
}

fn hello(port: u16) -> Vec<u8> {
    let mut b = Vec::new();
    write_hello(&mut b, port);
    b
}

fn nack(port: u16, ranges: &[Range]) -> Vec<u8> {
    let mut b = Vec::new();
    write_nack(&mut b, port, ranges);
    b
}

/// The range of `count` packets from the one stamped `stamp` (samples).
fn range(stamp: u64, count: u16) -> Range {
    let (secs, sub) = clock::stamp(stamp, RATE);
    Range { secs, sub, count }
}

/// A Dante-shaped packet of stamp `stamp` (its bytes tell it).
fn packet(stamp: u64) -> Vec<u8> {
    let (secs, sub) = clock::stamp(stamp, RATE);
    let mut p = vec![2];
    p.extend_from_slice(&secs.to_be_bytes());
    p.extend_from_slice(&sub.to_be_bytes());
    p.extend((0..192u32).map(|i| (stamp as u32).wrapping_add(i) as u8));
    p
}

/// What the server sent: (bytes, address).
type Sent = Vec<(Vec<u8>, SocketAddr)>;

struct Rig {
    server: Server,
    history: History,
    flows: Vec<Option<Flow>>,
    sent: Sent,
    /// The leases ended while a datagram was handled.
    ended: Vec<(usize, SocketAddrV4, Ended)>,
}

impl Rig {
    fn new() -> Rig {
        Rig {
            server: Server::new(RATE),
            history: History::new(),
            flows: flows(),
            sent: Vec::new(),
            ended: Vec::new(),
        }
    }

    fn on(&mut self, now: u64, from: SocketAddr, d: &[u8]) -> Event {
        let (sent, ended) = (&mut self.sent, &mut self.ended);
        self.server.on_datagram(
            now,
            from,
            d,
            &self.flows,
            &self.history,
            |b, to| {
                sent.push((b.to_vec(), to));
                true
            },
            |slot, lease, why| ended.push((slot, lease.dest, why)),
        )
    }

    /// A lease on slot 2 at `now`, the WELCOME taken.
    fn leased(now: u64) -> Rig {
        let mut rig = Rig::new();
        assert!(matches!(
            rig.on(now, asker(), &hello(29_801)),
            Event::Granted { slot: 2, .. }
        ));
        rig.sent.clear();
        rig
    }

    /// Keeps packets `from..to` (packet indexes) as the TX pass would.
    fn keep(&self, from: u64, to: u64) {
        let kept = self.history.keeping(2).expect("leased");
        for i in from..to {
            let s = i * u64::from(FPP);
            assert!(kept.keep(s, FPP, flow_dest(), &packet(s)));
        }
    }

    fn counts(&self) -> ResendCounts {
        self.server.stats().counts()
    }
}

fn welcome_of(bytes: &[u8]) -> Welcome {
    match wire::parse(bytes) {
        Ok(Datagram::Welcome(w)) => w,
        other => panic!("not a WELCOME: {other:?}"),
    }
}

#[test]
fn a_hello_from_the_flow_s_receiver_grants_a_lease() {
    let mut rig = Rig::new();
    assert!(!rig.history.leased(2));
    let event = rig.on(T, asker(), &hello(29_801));
    assert_eq!(
        event,
        Event::Granted {
            slot: 2,
            asker: asker(),
            dest: flow_dest()
        }
    );
    assert!(rig.history.leased(2), "the TX pass keeps the flow now");
    assert!(!rig.history.leased(0));
    assert_eq!(rig.sent.len(), 1);
    assert_eq!(rig.sent[0].1, asker(), "the answer goes to the asker");
    assert_eq!(
        welcome_of(&rig.sent[0].0),
        Welcome {
            flow_port: 29_801,
            status: Status::Granted,
            history: 256,
            lease_ms: 3000,
        }
    );
    let lease = rig.server.leases()[2].expect("a lease");
    assert_eq!(
        (lease.asker, lease.dest, lease.until_ns),
        (asker(), flow_dest(), T + LEASE_NS)
    );
    let c = rig.counts();
    assert_eq!((c.hellos, c.granted, c.no_flow), (1, 1, 0));
    assert_eq!(c.send_errors, 0, "a WELCOME sent is no send error");
}

#[test]
fn a_hello_naming_no_flow_of_ours_gets_no_lease() {
    let mut rig = Rig::new();
    // Our receiver's address with another port: answered NoFlow.
    assert_eq!(
        rig.on(T, asker(), &hello(29_802)),
        Event::NoFlow {
            asker: asker(),
            flow_port: 29_802
        }
    );
    assert_eq!(rig.sent.len(), 1);
    assert_eq!(rig.sent[0].1, asker());
    assert_eq!(welcome_of(&rig.sent[0].0).status, Status::NoFlow);
    assert_eq!(welcome_of(&rig.sent[0].0).flow_port, 29_802);
    // Slot 0's receiver (another address of ours) is answered too.
    let other = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 7), 31_849));
    assert!(matches!(rig.on(T, other, &hello(1)), Event::NoFlow { .. }));
    assert_eq!(rig.sent.len(), 2);
    // An address none of our flows goes to: nothing at all, even with a
    // flow's port.
    let stranger = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 8), 31_849));
    assert_eq!(
        rig.on(T, stranger, &hello(29_801)),
        Event::Stranger {
            asker: stranger,
            flow_port: 29_801
        }
    );
    assert_eq!(rig.sent.len(), 2, "no reply to a stranger");
    assert!(rig.server.leases().iter().all(Option::is_none));
    assert!((0..MAX_FLOWS).all(|s| !rig.history.leased(s)));
    let c = rig.counts();
    assert_eq!((c.hellos, c.granted, c.no_flow, c.strangers), (3, 0, 2, 1));
}

#[test]
fn an_ipv6_asker_is_a_stranger() {
    let mut rig = Rig::new();
    let v6 = SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 31_849));
    assert!(matches!(
        rig.on(T, v6, &hello(29_801)),
        Event::Stranger { .. }
    ));
    assert!(rig.sent.is_empty());
    assert!(!rig.history.leased(2));
}

#[test]
fn a_flow_too_wide_to_resend_gets_no_lease() {
    let mut rig = Rig::new();
    rig.flows[2] = Some(Flow {
        bytes: MAX_RESENT_PACKET + 1,
        ..flow(flow_dest())
    });
    assert_eq!(
        rig.on(T, asker(), &hello(29_801)),
        Event::TooWide {
            slot: 2,
            bytes: MAX_RESENT_PACKET + 1
        }
    );
    assert_eq!(welcome_of(&rig.sent[0].0).status, Status::TooWide);
    assert!(!rig.history.leased(2));
    assert_eq!(rig.counts().too_wide, 1);
    // The widest a RESEND carries is leased.
    rig.flows[2] = Some(Flow {
        bytes: MAX_RESENT_PACKET,
        ..flow(flow_dest())
    });
    assert!(matches!(
        rig.on(T, asker(), &hello(29_801)),
        Event::Granted { slot: 2, .. }
    ));
}

#[test]
fn only_the_lease_s_asker_renews_it() {
    let mut rig = Rig::leased(T);
    assert_eq!(
        rig.on(T + 1_000, asker(), &hello(29_801)),
        Event::Renewed { slot: 2 }
    );
    assert_eq!(
        rig.server.leases()[2].unwrap().until_ns,
        T + 1_000 + LEASE_NS
    );
    assert_eq!(rig.sent[0].1, asker());
    assert_eq!(welcome_of(&rig.sent[0].0).status, Status::Granted);
    // Another port of the same receiver: nothing, the lease stays the
    // asker's.
    rig.sent.clear();
    let moved = SocketAddr::V4(SocketAddrV4::new(receiver(), 40_000));
    assert_eq!(
        rig.on(T + 2_000, moved, &hello(29_801)),
        Event::Held {
            slot: 2,
            asker: moved
        }
    );
    assert!(rig.sent.is_empty());
    let lease = rig.server.leases()[2].unwrap();
    assert_eq!(
        (lease.asker, lease.until_ns),
        (asker(), T + 1_000 + LEASE_NS)
    );
    // Once the lease ended, the other port takes it.
    assert!(matches!(
        rig.on(T + 1_000 + LEASE_NS, moved, &hello(29_801)),
        Event::Granted { slot: 2, .. }
    ));
    assert_eq!(rig.ended, [(2, flow_dest(), Ended::Expired)]);
    let c = rig.counts();
    assert_eq!((c.granted, c.held, c.refused, c.ended), (2, 1, 0, 1));
}

#[test]
fn a_nack_is_answered_with_the_kept_packets_byte_for_byte() {
    let mut rig = Rig::leased(T);
    // Packets 100..110 kept; 105 asked twice; 110 never sent.
    rig.keep(100, 110);
    let event = rig.on(
        T + 5,
        asker(),
        &nack(29_801, &[range(105 * 32, 1), range(108 * 32, 3)]),
    );
    assert_eq!(
        event,
        Event::Nack {
            slot: 2,
            resent: 3,
            unavailable: 1,
            capped: 0
        }
    );
    let got: Vec<&[u8]> = rig
        .sent
        .iter()
        .map(|(b, to)| {
            assert_eq!(*to, asker());
            match wire::parse(b) {
                Ok(Datagram::Resend { flow_port, packet }) => {
                    assert_eq!(flow_port, 29_801);
                    packet
                }
                other => panic!("not a RESEND: {other:?}"),
            }
        })
        .collect();
    assert_eq!(got, [packet(105 * 32), packet(108 * 32), packet(109 * 32)]);
    let c = rig.counts();
    assert_eq!((c.nacks, c.resent, c.unavailable, c.refused), (1, 3, 1, 0));
    assert_eq!(c.send_errors, 0, "a RESEND sent is no send error");
}

#[test]
fn a_nack_from_anyone_but_the_lease_s_asker_gets_nothing() {
    let mut rig = Rig::leased(T);
    rig.keep(0, 10);
    let other_port = SocketAddr::V4(SocketAddrV4::new(receiver(), 31_850));
    let other_ip = SocketAddr::from((Ipv4Addr::new(10, 0, 0, 7), 31_849));
    let cases = [(other_port, 29_801), (other_ip, 29_801), (asker(), 29_802)];
    for (from, port) in cases {
        assert_eq!(
            rig.on(T + 1, from, &nack(port, &[range(0, 3)])),
            Event::Refused {
                asker: from,
                flow_port: port
            },
            "{from} {port}"
        );
    }
    assert!(rig.sent.is_empty(), "nothing sent: {:?}", rig.sent);
    // Slot 0's receiver asks without a lease.
    assert!(matches!(
        rig.on(T + 1, other_ip, &nack(29_801, &[range(0, 1)])),
        Event::Refused { .. }
    ));
    assert!(rig.sent.is_empty());
    let c = rig.counts();
    assert_eq!((c.nacks, c.refused, c.resent), (4, 4, 0));
}

#[test]
fn a_nack_without_a_live_lease_gets_nothing() {
    // Never leased.
    let mut rig = Rig::new();
    assert!(matches!(
        rig.on(T, asker(), &nack(29_801, &[range(0, 1)])),
        Event::Refused { .. }
    ));
    // Leased, then asked at the lease's end: refused at exactly until_ns,
    // answered 1 ns before.
    let mut rig = Rig::leased(T);
    rig.keep(0, 4);
    let at_end = T + LEASE_NS;
    assert!(matches!(
        rig.on(at_end - 1, asker(), &nack(29_801, &[range(0, 1)])),
        Event::Nack { resent: 1, .. }
    ));
    assert!(matches!(
        rig.on(at_end, asker(), &nack(29_801, &[range(32, 1)])),
        Event::Refused { .. }
    ));
    assert_eq!(rig.sent.len(), 1);
}

#[test]
fn a_nack_of_a_flow_gone_elsewhere_gets_nothing() {
    let mut rig = Rig::leased(T);
    rig.keep(0, 4);
    // The slot's flow now goes to another port of the same receiver.
    rig.flows[2] = Some(flow(SocketAddrV4::new(receiver(), 29_805)));
    assert!(matches!(
        rig.on(T + 1, asker(), &nack(29_805, &[range(0, 1)])),
        Event::Refused { .. }
    ));
    assert!(rig.sent.is_empty());
}

#[test]
fn a_range_past_the_ring_walks_its_newest_packets() {
    let mut rig = Rig::leased(T);
    rig.keep(0, 300);
    // 300 packets asked from packet 0: the ring keeps 44..300; the range's
    // newest 256 (44..300) are walked and resent, its oldest 44 counted
    // unavailable with no lookup.
    let event = rig.on(T + 1, asker(), &nack(29_801, &[range(0, 300)]));
    assert_eq!(
        event,
        Event::Nack {
            slot: 2,
            resent: 256,
            unavailable: 44,
            capped: 0
        }
    );
    let first = match wire::parse(&rig.sent[0].0) {
        Ok(Datagram::Resend { packet, .. }) => packet.to_vec(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        first,
        packet(44 * 32),
        "the walk starts at the ring's oldest"
    );
}

#[test]
fn an_empty_budget_ends_the_walk_without_looking_up() {
    let mut rig = Rig::leased(T);
    rig.keep(0, 256);
    assert!(matches!(
        rig.on(T, asker(), &nack(29_801, &[range(0, 256)])),
        Event::Nack { resent: 256, .. }
    ));
    // Packets never kept: looked up they would read unavailable; with the
    // budget empty they are capped, every range of the NACK.
    let never = 10_000 * 32;
    let event = rig.on(
        T,
        asker(),
        &nack(29_801, &[range(never, 256), range(never + 256 * 32, 300)]),
    );
    assert_eq!(
        event,
        Event::Nack {
            slot: 2,
            resent: 0,
            unavailable: 44,
            capped: 512
        }
    );
}

#[test]
fn a_missing_packet_spends_no_budget() {
    let mut rig = Rig::leased(T);
    rig.keep(300, 556);
    // 200 never kept, then 256 kept: all 256 go out on the full budget.
    let event = rig.on(
        T,
        asker(),
        &nack(29_801, &[range(100 * 32, 200), range(300 * 32, 256)]),
    );
    assert_eq!(
        event,
        Event::Nack {
            slot: 2,
            resent: 256,
            unavailable: 200,
            capped: 0
        }
    );
}

#[test]
fn a_lease_resends_at_most_its_burst_then_its_rate() {
    let mut rig = Rig::leased(T);
    rig.keep(0, 256);
    // The whole ring at once: the burst.
    let first = rig.on(T, asker(), &nack(29_801, &[range(0, 256)]));
    assert_eq!(
        first,
        Event::Nack {
            slot: 2,
            resent: 256,
            unavailable: 0,
            capped: 0
        }
    );
    // Right after it, nothing is left.
    let second = rig.on(T, asker(), &nack(29_801, &[range(0, 2)]));
    assert_eq!(
        second,
        Event::Nack {
            slot: 2,
            resent: 0,
            unavailable: 0,
            capped: 2
        }
    );
    // 750 a second at 96 kHz and 32 frames: 10 ms buys 7 packets.
    let third = rig.on(T + 10_000_000, asker(), &nack(29_801, &[range(0, 10)]));
    assert_eq!(
        third,
        Event::Nack {
            slot: 2,
            resent: 7,
            unavailable: 0,
            capped: 3
        }
    );
    assert_eq!(rig.counts().capped, 5);
}

#[test]
fn a_nack_finds_its_stamps_across_the_seconds_wrap() {
    let mut rig = Rig::leased(T);
    // Packets stamped just past 2^32 seconds of the device's count.
    let base = (1u64 << 32) * u64::from(RATE) + 64;
    let kept = rig.history.keeping(2).unwrap();
    for i in 0..4u64 {
        let s = base + i * u64::from(FPP);
        kept.keep(s, FPP, flow_dest(), &packet(s));
    }
    // The NACK carries the wire's stamp (seconds mod 2^32): 0 s, 64.
    let r = range(base, 2);
    assert_eq!((r.secs, r.sub), (0, 64));
    assert!(matches!(
        rig.on(T, asker(), &nack(29_801, &[r])),
        Event::Nack { resent: 2, .. }
    ));
}

#[test]
fn a_failed_send_is_counted_not_resent() {
    let mut rig = Rig::leased(T);
    rig.keep(0, 4);
    let n = nack(29_801, &[range(0, 3)]);
    let event = rig.server.on_datagram(
        T,
        asker(),
        &n,
        &rig.flows,
        &rig.history,
        |_, _| false,
        |_, _, _| {},
    );
    assert_eq!(
        event,
        Event::Nack {
            slot: 2,
            resent: 0,
            unavailable: 0,
            capped: 0
        }
    );
    let failed_hello = rig.server.on_datagram(
        T,
        asker(),
        &hello(29_801),
        &rig.flows,
        &rig.history,
        |_, _| false,
        |_, _, _| {},
    );
    assert_eq!(failed_hello, Event::Renewed { slot: 2 });
    let c = rig.counts();
    assert_eq!((c.resent, c.send_errors), (0, 4));
}

#[test]
fn other_datagrams_are_ignored_and_a_malformed_one_counted() {
    let mut rig = Rig::leased(T);
    let mut welcome = Vec::new();
    wire::write_welcome(
        &mut welcome,
        &Welcome {
            flow_port: 1,
            status: Status::Granted,
            history: 1,
            lease_ms: 1,
        },
    );
    let mut resend = Vec::new();
    wire::write_resend(&mut resend, 29_801, &packet(0));
    for d in [
        &welcome[..],
        &resend[..],
        b"DSFR\x01\x01\x00\x00",
        &[0x13, 0x37],
    ] {
        assert_eq!(rig.on(T, asker(), d), Event::Ignored);
    }
    assert_eq!(rig.counts().malformed, 0, "not ours is not malformed");
    let mut bad = hello(29_801);
    bad.push(0);
    assert_eq!(rig.on(T, asker(), &bad), Event::Ignored);
    assert_eq!(rig.counts().malformed, 1);
    assert!(rig.sent.is_empty());
    assert_eq!(rig.counts().hellos, 1, "only the lease's own HELLO");
}

#[test]
fn a_lease_ends_at_its_time_and_when_its_flow_changes() {
    let mut rig = Rig::leased(T);
    let mut ended = Vec::new();
    rig.server
        .expire(T + LEASE_NS - 1, &rig.flows, &rig.history, |s, l, w| {
            ended.push((s, l.dest, w))
        });
    assert!(ended.is_empty(), "alive until its time");
    assert!(rig.history.leased(2));
    rig.server
        .expire(T + LEASE_NS, &rig.flows, &rig.history, |s, l, w| {
            ended.push((s, l.dest, w))
        });
    assert_eq!(ended, [(2, flow_dest(), Ended::Expired)]);
    assert!(!rig.history.leased(2), "the TX pass keeps nothing more");
    assert!(rig.server.leases()[2].is_none());

    // A new lease, and the slot's flow ends.
    ended.clear();
    let mut rig = Rig::leased(T);
    rig.flows[2] = None;
    rig.server
        .expire(T + 1, &rig.flows, &rig.history, |s, l, w| {
            ended.push((s, l.dest, w))
        });
    assert_eq!(ended, [(2, flow_dest(), Ended::FlowChanged)]);
    assert!(!rig.history.leased(2));
    assert_eq!(rig.counts().ended, 1);
}

#[test]
fn a_hello_after_the_flow_moved_ends_the_old_lease_and_grants_a_new_one() {
    let mut rig = Rig::leased(T);
    let moved = SocketAddrV4::new(receiver(), 29_805);
    rig.flows[2] = Some(flow(moved));
    // Not expired yet: the old lease ends (counted and reported) before the
    // HELLO for the new port grants a new one.
    assert_eq!(
        rig.on(T + 1, asker(), &hello(29_805)),
        Event::Granted {
            slot: 2,
            asker: asker(),
            dest: moved
        }
    );
    assert_eq!(rig.ended, [(2, flow_dest(), Ended::FlowChanged)]);
    assert_eq!(rig.server.leases()[2].unwrap().dest, moved);
    let c = rig.counts();
    assert_eq!((c.granted, c.ended), (2, 1));
}

#[test]
fn a_budget_refills_at_its_rate_up_to_its_burst() {
    let mut b = Budget::full(0);
    for _ in 0..HISTORY {
        assert!(b.take(0, 750));
    }
    assert!(!b.take(0, 750), "the burst is the ring");
    // 1/750 s buys exactly one packet; 1 ns less buys none.
    let one = 1_000_000_000 / 750 + 1;
    let mut early = b;
    assert!(!early.take(one - 2, 750));
    assert!(b.take(one, 750));
    assert!(!b.take(one, 750));
    // An hour refills only the burst.
    let mut later = b;
    let hour = one + 3_600_000_000_000;
    for _ in 0..HISTORY {
        assert!(later.take(hour, 750));
    }
    assert!(!later.take(hour, 750));
    // A clock read going back refills nothing and moves nothing back.
    let mut back = Budget::full(1_000);
    for _ in 0..HISTORY {
        back.take(1_000, 1);
    }
    assert!(!back.take(10, 1_000_000_000));
    assert!(
        !back.take(1_000, 1_000_000_000),
        "the earlier read is not counted again"
    );
}

#[test]
fn a_lease_s_rate_is_a_quarter_of_its_flow_s() {
    assert_eq!(per_second(96_000, 32), 750);
    assert_eq!(per_second(48_000, 16), 750);
    assert_eq!(per_second(96_000, 16), 1500);
    assert_eq!(per_second(96_000, 0), 24_000, "no fpp reads as 1");
    assert_eq!(per_second(1, 256), 1, "at least one");
}

#[test]
fn the_minute_s_counts_are_the_rises() {
    let before = ResendCounts {
        hellos: 5,
        resent: 10,
        send_errors: 2,
        ..ResendCounts::default()
    };
    let now = ResendCounts {
        hellos: 7,
        granted: 1,
        ended: 1,
        no_flow: 3,
        strangers: 12,
        too_wide: 13,
        held: 14,
        nacks: 4,
        resent: 15,
        unavailable: 6,
        capped: 8,
        refused: 9,
        malformed: 11,
        send_errors: 2,
    };
    assert_eq!(
        now.since(&before),
        ResendCounts {
            hellos: 2,
            granted: 1,
            ended: 1,
            no_flow: 3,
            strangers: 12,
            too_wide: 13,
            held: 14,
            nacks: 4,
            resent: 5,
            unavailable: 6,
            capped: 8,
            refused: 9,
            malformed: 11,
            send_errors: 0,
        }
    );
    assert!(now.since(&now).is_zero());
    assert!(!now.since(&before).is_zero());
    assert!(ResendCounts::default().is_zero());
    // A count lower than before (never in a run) reads 0, never a wrap.
    assert!(before.since(&now).is_zero());
    // Every field alone makes it non-zero.
    for f in 0..14 {
        let mut c = ResendCounts::default();
        let field = [
            &mut c.hellos,
            &mut c.granted,
            &mut c.ended,
            &mut c.no_flow,
            &mut c.strangers,
            &mut c.too_wide,
            &mut c.held,
            &mut c.nacks,
            &mut c.resent,
            &mut c.unavailable,
            &mut c.capped,
            &mut c.refused,
            &mut c.malformed,
            &mut c.send_errors,
        ];
        *field.into_iter().nth(f).unwrap() = 1;
        assert!(!c.is_zero(), "field {f}");
    }
}

#[test]
fn a_key_is_first_once_until_another_comes() {
    let mut last = None;
    assert!(first_of(&mut last, 1));
    assert!(!first_of(&mut last, 1));
    assert!(!first_of(&mut last, 1));
    assert!(first_of(&mut last, 2));
    assert!(first_of(&mut last, 1));
    assert_eq!(last, Some(1));
}

#[test]
fn the_counts_read_every_stat() {
    let s = ResendStats::default();
    let all = [
        &s.hellos,
        &s.granted,
        &s.ended,
        &s.no_flow,
        &s.strangers,
        &s.too_wide,
        &s.held,
        &s.nacks,
        &s.resent,
        &s.unavailable,
        &s.capped,
        &s.refused,
        &s.malformed,
        &s.send_errors,
    ];
    for (i, c) in all.into_iter().enumerate() {
        c.store(i as u64 + 1, Ordering::Relaxed);
    }
    assert_eq!(
        s.counts(),
        ResendCounts {
            hellos: 1,
            granted: 2,
            ended: 3,
            no_flow: 4,
            strangers: 5,
            too_wide: 6,
            held: 7,
            nacks: 8,
            resent: 9,
            unavailable: 10,
            capped: 11,
            refused: 12,
            malformed: 13,
            send_errors: 14,
        }
    );
}
