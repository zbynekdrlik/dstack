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
    net: Fake,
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
        let net = peer_network();
        net.add("other", "TX 1", adv(OTHER_IP, 21));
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
    r.run(5, bad);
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
    r.net.remove("peer-device", "TX 7");
    r.run(20, bad);
    assert_eq!(r.stopped, 0);
    r.net.add("peer-device", "TX 7", adv(PEER_IP, 7));
    r.run(1, bad);
    assert_eq!(r.again(5).len(), 1);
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
