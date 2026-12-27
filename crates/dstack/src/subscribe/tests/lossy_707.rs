// SPDX-License-Identifier: MIT OR Apache-2.0
//! dstack #707: a hardware transmitter skipped 15 % of the packets of one
//! of its two flows to us for 48 minutes, and a new request ended it
//! (iemmixer, 27.12.2026). A flow that loses at least 1 % in each of
//! several seconds in a row is given up and asked for again.

use super::*;
use crate::media::late::Loss;

/// Packets a second of a good flow.
const RATE: u64 = 1_000;

/// A receiver of `peer-device`'s TX 1 to 8 (two flows of 4 slots) and
/// `other`'s TX 1, driven as the driver does: four ticks a second and one
/// look of the loss watch.
struct Rig {
    m: Manager,
    net: Shared,
    now: u64,
    packets: [u64; MAX_FLOWS],
    /// The flows running now: what the transmitters send.
    running: Vec<(FlowId, FlowRequest)>,
    /// Every request sent: its second and its first channel.
    asked: Vec<(u64, u16)>,
    stopped: usize,
    /// The rounds with a stop: their datagrams, and RX 5 to 8 then.
    rounds: Vec<(Vec<Action>, [Option<SubStatus>; 4])>,
    answer: Answer,
    /// Socket drops of a losing flow, a second.
    drops: u64,
}

impl Rig {
    fn new() -> Rig {
        let net = Shared {
            records: peer_network(),
            ..Shared::default()
        };
        net.records.add("other", "TX 1", adv(OTHER_IP, 21));
        let mut m = manager();
        for id in 1..=8 {
            m.set(id - 1, Some(sub(&format!("TX {id}"), "peer-device")));
        }
        m.set(8, Some(sub("TX 1", "other")));
        Rig {
            m,
            net,
            now: 0,
            packets: NONE,
            running: Vec::new(),
            asked: Vec::new(),
            stopped: 0,
            rounds: Vec::new(),
            answer: Answer::Granted(handle(1, 1)),
            drops: 0,
        }
    }

    /// One second in which the flow whose first channel is `k` misses
    /// `lost(k, nth request of it)` of its packets.
    fn second(&mut self, lost: impl Fn(u16, usize) -> u64) {
        for _ in 0..4 {
            self.now += TICK_NS;
            let out = self.m.tick(self.now, &self.packets, &self.net);
            if !stops(&out).is_empty() {
                self.stopped += stops(&out).len();
                let shown = std::array::from_fn(|k| self.m.status(4 + k));
                self.rounds.push((out.clone(), shown));
            }
            for (flow, _, req) in requests(&out) {
                let first = req.channels[0].unwrap();
                self.asked.push((self.now / S, first));
                self.running.retain(|(_, r)| r.channels[0] != Some(first));
                if matches!(self.answer, Answer::Granted(_)) {
                    self.running.push((flow, req));
                }
                self.m.answered(flow, self.answer, self.now);
            }
        }
        let mut losses = Vec::new();
        for (flow, req) in &self.running {
            let first = req.channels[0].unwrap();
            let nth = self.asked.iter().filter(|(_, f)| *f == first).count();
            let gone = lost(first, nth);
            self.packets[flow.slot] += RATE - gone;
            if gone > 0 {
                losses.push(Loss {
                    slot: flow.slot,
                    gaps: gone,
                    frames: gone * u64::from(req.fpp),
                    drops: self.drops,
                });
            }
        }
        self.m.note_losses(self.now, &self.packets, &losses);
    }

    fn run(&mut self, seconds: u64, lost: impl Fn(u16, usize) -> u64) {
        for _ in 0..seconds {
            self.second(&lost);
        }
    }

    /// The requests after the first round, of `first`'s flow.
    fn again(&self, first: u16) -> Vec<u64> {
        let of = self.asked.iter().filter(|(_, f)| *f == first);
        of.map(|&(at, _)| at).skip(1).collect()
    }

    fn slot_of(&self, first: u16) -> usize {
        let of = |r: &FlowRequest| r.channels[0] == Some(first);
        self.running.iter().find(|(_, r)| of(r)).unwrap().0.slot
    }
}

/// The reported fault: one packet in four gone on the first request, none
/// on the second. The flow is asked for once more, the others never.
#[test]
fn a_flow_that_skips_one_packet_in_four_is_asked_for_again_alone() {
    let mut r = Rig::new();
    let (good, other) = {
        r.run(2, |_, _| 0);
        (r.slot_of(1), r.slot_of(21))
    };
    r.run(
        60,
        |first, nth| if first == 5 && nth == 1 { 250 } else { 0 },
    );
    assert_eq!(r.again(5).len(), 1, "{:?}", r.asked);
    assert!(r.again(1).is_empty() && r.again(21).is_empty());
    assert_eq!(r.stopped, 1);
    assert_eq!((r.slot_of(1), r.slot_of(21)), (good, other));
    for rx in 0..9 {
        assert_eq!(r.m.status(rx), Some(SubStatus::Receiving), "RX {}", rx + 1);
    }
}

/// The stop and the request leave in one round, the stop first; the flow's
/// channels show their flow asked for, never a failure.
#[test]
fn the_stop_and_the_request_leave_together() {
    let mut r = Rig::new();
    r.run(12, |first, _| if first == 5 { 150 } else { 0 });
    let [round] = &r.rounds[..] else {
        panic!("one round with a stop: {:?}", r.rounds);
    };
    let [
        Action::Stop { to, .. },
        Action::Request { to: asked, req, .. },
    ] = &round.0[..]
    else {
        panic!("{round:?}");
    };
    assert_eq!(to, asked);
    assert_eq!(req.channels, [Some(5), Some(6), Some(7), Some(8)]);
    assert_eq!(round.1, [Some(SubStatus::InProgress); 4]);
}

/// Whether a flow that misses `lost` of 1000 packets in seconds `from` to
/// `to`, with `drops` at our socket, is asked for again.
fn asked_again(lost: u64, from: u64, to: u64, drops: u64) -> bool {
    let mut r = Rig::new();
    r.drops = drops;
    for second in 0..30 {
        let bad = (from..to).contains(&second);
        r.second(|first, _| if bad && first == 5 { lost } else { 0 });
    }
    !r.again(5).is_empty()
}

/// 1 % of the packets in each of 5 seconds in a row, no less.
#[test]
fn one_percent_in_each_of_five_seconds_is_steady_loss() {
    assert!(asked_again(10, 10, 15, 0));
    assert!(!asked_again(9, 10, 30, 0), "under 1 %");
    assert!(!asked_again(500, 10, 14, 0), "a burst of 4 s");
    assert!(!asked_again(500, 10, 30, 1), "our own socket dropped");
}

/// A second without loss starts the count again.
#[test]
fn a_clean_second_starts_the_count_again() {
    let mut r = Rig::new();
    for second in 0..60 {
        let bad = second % 5 != 0;
        r.second(|first, _| if bad && first == 5 { 200 } else { 0 });
    }
    assert!(r.again(5).is_empty(), "{:?}", r.asked);
}

/// A flow that stays bad is asked for 5 times, each pause longer, then
/// left as it is; said once.
#[test]
fn a_flow_that_stays_bad_is_cut_five_times_at_most() {
    let log = crate::test_log::Captured::start(tracing::Level::WARN);
    let mut r = Rig::new();
    r.run(7_200, |first, _| if first == 5 { 150 } else { 0 });
    let at = r.again(5);
    assert_eq!(at.len(), 5, "{at:?}");
    let pauses: Vec<u64> = at.windows(2).map(|w| w[1] - w[0]).collect();
    for (pause, least) in pauses.iter().zip([10, 40, 160, 640]) {
        assert!((least..=least + 1).contains(pause), "{pauses:?}");
    }
    assert_eq!(r.m.loss_asks(r.slot_of(5)).unwrap().count, 5);
    assert_eq!(log.text().matches("stays as it is").count(), 1);
    assert_eq!(r.m.status(4), Some(SubStatus::Receiving));
}

/// Ten minutes without a bad second and the tries start again: the fault
/// comes back whenever another receiver of the transmitter starts.
#[test]
fn ten_clean_minutes_give_the_tries_back() {
    let bad = |first, _| if first == 5 { 150 } else { 0 };
    let mut r = Rig::new();
    r.run(1_000, bad);
    assert_eq!(r.again(5).len(), 5);
    r.run(590, |_, _| 0);
    r.run(100, bad);
    assert_eq!(r.again(5).len(), 5, "not clean for long enough");
    r.run(601, |_, _| 0);
    let back = r.now / S;
    r.run(9, bad);
    let at = r.again(5);
    assert_eq!(at.len(), 6, "{at:?}");
    assert!(at[5] >= back + 5);
    r.run(9, bad);
    assert_eq!(r.again(5).len(), 7, "the pauses start again too");
}

/// Two losing flows of one transmitter: one after the other, and the one
/// asked for longest ago first, so none waits behind the other for good.
#[test]
fn two_losing_flows_are_asked_for_one_after_the_other() {
    let mut r = Rig::new();
    r.run(60, |first, _| if first == 21 { 0 } else { 150 });
    let (a, b) = (r.again(1), r.again(5));
    assert_eq!((a.len(), b.len()), (2, 1), "{:?}", r.asked);
    assert!(a[0] + 10 <= b[0] && b[0] + 40 <= a[1], "{a:?} {b:?}");
}

/// Each transmitter has its own tries.
#[test]
fn another_transmitter_s_flow_does_not_wait() {
    let mut r = Rig::new();
    r.run(9, |first, _| if first == 1 { 0 } else { 150 });
    r.run(3, |first, _| if first == 1 { 0 } else { 150 });
    assert_eq!(r.again(5), r.again(21));
    assert_eq!(r.again(5).len(), 1);
}

/// While a channel of the flow cannot be asked for (its record is gone),
/// the flow is not given up.
#[test]
fn a_flow_that_could_not_be_asked_for_is_kept() {
    let bad = |first, _| if first == 5 { 150 } else { 0 };
    let mut r = Rig::new();
    r.run(3, |_, _| 0);
    r.net.records.remove("peer-device", "TX 7");
    r.run(20, bad);
    assert_eq!(r.stopped, 0);
    r.net.records.add("peer-device", "TX 7", adv(PEER_IP, 7));
    r.run(1, bad);
    assert_eq!(r.again(5).len(), 1);
}

/// The peer's TX 7 changed to `a` while the flow of TX 5 to 8 loses: the
/// stops in 20 s, and how often it is asked for once the record is back.
fn with_record(a: Advertised) -> (usize, usize) {
    let bad = |first, _| if first == 5 { 150 } else { 0 };
    let mut r = Rig::new();
    r.run(3, |_, _| 0);
    r.net.records.add("peer-device", "TX 7", a);
    r.run(20, bad);
    let stopped = r.stopped;
    r.net.records.add("peer-device", "TX 7", adv(PEER_IP, 7));
    r.run(1, bad);
    (stopped, r.again(5).len())
}

/// Nor while one request cannot carry its channels: at another rate, or
/// with records that disagree (a channel whose own record went is known
/// from an ARC read, with other slots). They would be silent.
#[test]
fn a_flow_no_one_request_could_carry_is_kept() {
    let a = adv(PEER_IP, 7);
    assert_eq!(with_record(Advertised { rate: 48_000, ..a }), (0, 1));
    assert_eq!(with_record(Advertised { nchan: 8, ..a }), (0, 1));
    assert_eq!(with_record(Advertised { bits: 16, ..a }), (0, 1));
    assert_eq!(with_record(Advertised { dbcp1: 0x1101, ..a }), (0, 1));
}

/// Every record of the peer changed alike: the stops in 12 s of loss on
/// the flow of TX 5 to 8.
fn with_every_record(change: impl Fn(Advertised) -> Advertised) -> usize {
    let mut r = Rig::new();
    r.run(3, |_, _| 0);
    for id in 1..=8 {
        let a = change(adv(PEER_IP, id));
        r.net.records.add("peer-device", &format!("TX {id}"), a);
    }
    r.run(12, |first, _| if first == 5 { 150 } else { 0 });
    r.stopped
}

/// Nor when its transmitter offers fewer slots now than the flow has
/// channels, no frame count that fits, or another rate for all.
#[test]
fn a_flow_its_transmitter_no_longer_offers_whole_is_kept() {
    let slots = |nchan| with_every_record(move |a| Advertised { nchan, ..a });
    assert_eq!((slots(3), slots(4)), (0, 1));
    let none_fits = |a| Advertised {
        fpp_min: 200,
        fpp_max: 200,
        ..a
    };
    assert_eq!(with_every_record(none_fits), 0);
    assert_eq!(with_every_record(|a| Advertised { rate: 48_000, ..a }), 0);
}

/// Two of our RX channels on one TX channel take one slot.
#[test]
fn a_tx_channel_two_of_ours_take_counts_once() {
    let mut r = Rig::new();
    r.m.set(9, Some(sub("TX 5", "peer-device")));
    r.run(12, |first, _| if first == 5 { 150 } else { 0 });
    assert_eq!(r.again(5).len(), 1);
    assert_eq!(r.m.rx_route(9), r.m.rx_route(4));
}

/// Channels of the same transmitter that wait for a TX flow, earlier in RX
/// order, do not take the one the losing flow gives back.
#[test]
fn the_flow_given_back_is_asked_for_by_its_own_channels() {
    let bad = |first, _| if first == 5 { 150 } else { 0 };
    let mut r = Rig::new();
    for rx in 0..4 {
        r.m.set(rx, None);
    }
    r.run(3, |_, _| 0);
    // Seen losing, then the others come in the round it is asked for.
    r.run(5, bad);
    for id in 1..=4 {
        r.m.set(id - 1, Some(sub(&format!("TX {id}"), "peer-device")));
    }
    r.run(5, bad);
    let (round, _) = &r.rounds[0];
    assert!(stops(round).len() == 1 && requests(round).len() == 1);
    assert_eq!(requests(round)[0].2.channels[0], Some(5), "{round:?}");
    r.run(12, |_, _| 0);
    assert_eq!(r.m.status(0), Some(SubStatus::Receiving));
}

/// A device that took its own unicast flow over a coarser multicast one
/// (dstack #297) asks for that unicast flow again, not for the group.
#[test]
fn a_losing_flow_of_our_own_is_not_traded_for_the_coarse_multicast() {
    let net = Shared::default();
    let fine = Advertised {
        fpp_max: 4,
        ..adv(PEER_IP, 1)
    };
    net.records.add("peer-device", "TX 1", fine);
    let cfg = DeviceConfig {
        arc_rx_fpp: Some(4),
        ..cfg()
    };
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("TX 1", "peer-device")));
    let (flow, _, _) = requests(&m.tick(0, &NONE, &net))[0].clone();
    m.answered(flow, Answer::Granted(handle(0, 7)), 0);
    net.set("peer-device", mics());
    let mut packets = NONE;
    let round = (1..20).find_map(|second| {
        packets[flow.slot] += 750;
        let lost = Loss {
            slot: flow.slot,
            gaps: 250,
            frames: 1_000,
            drops: 0,
        };
        m.note_losses(second * S, &packets, &[lost]);
        let out = m.tick(second * S, &packets, &net);
        (!out.is_empty()).then_some(out)
    });
    let round = round.expect("asked again");
    assert!(
        matches!(round[..], [Action::Stop { .. }, Action::Request { .. }]),
        "{round:?}"
    );
}

/// A transmitter's multicast flow that loses packets is neither ended nor
/// asked for: it is every receiver's.
#[test]
fn a_losing_multicast_flow_is_left_alone() {
    let mut r = Rig::new();
    for id in 3..=8 {
        r.m.set(id - 1, None);
    }
    r.net.set("peer-device", mics());
    r.run(2, |_, _| 0);
    let slot = (0..MAX_FLOWS)
        .find(|&s| r.m.rx_plan(s).group.is_some())
        .unwrap();
    let other = r.slot_of(21);
    for _ in 0..30 {
        r.now += S;
        r.packets[slot] += 750;
        r.packets[other] += RATE;
        let lost = Loss {
            slot,
            gaps: 250,
            frames: 250 * 32,
            drops: 0,
        };
        r.m.note_losses(r.now, &r.packets, &[lost]);
        assert_eq!(r.m.tick(r.now, &r.packets, &r.net), []);
    }
    assert_eq!(r.m.status(0), Some(SubStatus::ReceivingMulticast));
    assert_eq!(r.m.loss_asks(slot), None);
}

/// Less than one packet missing and nothing come is a pause, not a loss.
#[test]
fn a_part_of_a_packet_is_no_loss() {
    let mut r = Rig::new();
    r.run(3, |_, _| 0);
    let slot = r.slot_of(5);
    for _ in 0..7 {
        let part = Loss {
            slot,
            gaps: 1,
            frames: 15,
            drops: 0,
        };
        r.m.note_losses(r.now, &r.packets, &[part]);
    }
    r.now += 20 * S;
    r.packets[slot] += 1;
    assert_eq!(stops(&r.m.tick(r.now, &r.packets, &r.net)).len(), 0);
}

/// With as many transmitters kept as allowed, another's flow stays as it
/// is; the kept ones' go on.
#[test]
fn the_transmitters_kept_are_bounded() {
    let bad = |first, _| if first == 1 { 0 } else { 150 };
    let kept = |n: usize| {
        let mut r = Rig::new();
        r.run(2, |_, _| 0);
        for k in 0..n {
            let ip = Ipv4Addr::new(10, 0, 1, u8::try_from(k).unwrap());
            let p = super::lossy::Lossy {
                asks: LossAsks {
                    count: 1,
                    last_unix_ms: 1,
                },
                last: 0,
                tries: 1,
                bad: 0,
                told: false,
            };
            r.m.lossy.insert(SocketAddrV4::new(ip, 4455), p);
        }
        r.run(12, bad);
        (r.again(5).len(), r.again(21).len())
    };
    assert_eq!(kept(super::lossy::MAX_LOSSY - 2), (1, 1));
    assert_eq!(kept(super::lossy::MAX_LOSSY).0, 0);
    let one_left = kept(super::lossy::MAX_LOSSY - 1);
    assert_eq!(one_left.0 + one_left.1, 1);
}

/// A transmitter that refuses the new request is asked by the ordinary
/// rule (9 s), which counts no try.
#[test]
fn a_refused_request_is_no_loss_ask() {
    let bad = |first, _| if first == 5 { 150 } else { 0 };
    let mut r = Rig::new();
    r.run(9, bad);
    r.answer = Answer::Refused(status::TOO_MANY_TX_FLOWS);
    r.run(3, bad);
    r.answer = Answer::Granted(handle(1, 2));
    r.run(20, |_, _| 0);
    assert_eq!(r.again(5).len(), 2, "{:?}", r.asked);
    assert_eq!(r.m.loss_asks(r.slot_of(5)).unwrap().count, 1);
}
