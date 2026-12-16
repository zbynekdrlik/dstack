// SPDX-License-Identifier: MIT OR Apache-2.0

//! The ring writer's part in resend on request (dstack #524, the
//! receiver's half): the resent packets the endpoint queued, placed before
//! the drain judges holes lost ([`Intake::take_resends`]), and the NACKs of
//! a linked flow's open holes, sent after it ([`Intake::ask`]). Both run on
//! whichever thread writes the rings (the pump, an app's pull, or the RX
//! thread of a `normal` device without an engine), and only once a link
//! had a target (the shared state exists):
//! with every link off they read one empty `OnceLock` and return. No
//! allocation, no lock, no log.

use super::super::counts::RxStats;
use super::super::holes;
use super::super::lane::{Lane, count_lost};
use super::{FRAMES_MAX, Intake, owns, reads_apart};
use crate::clock;
use crate::media::packet;
use crate::media::ring::Ring;
use crate::media::tx::MAX_CHANNELS;
use crate::resend::asking::{AskStats, send_now};
use crate::resend::asks::{GRACE_NS, RETRY_NS, packets};
use crate::resend::wire;

impl Intake {
    /// dstack #524: places each resent packet the endpoint queued
    /// ([`crate::resend::asking::Asking::pop`]) at PTP time `now_ns`
    /// ([`place_resent`]), and counts it; `None` (the clock not ready)
    /// leaves them queued. Nothing with every link off (no shared state).
    /// No allocation, no lock, no log.
    pub(super) fn take_resends(&mut self, now_ns: Option<u64>) {
        let Intake {
            shared,
            lanes,
            buf,
            frames,
            gap,
            split,
            ..
        } = self;
        let (Some(asking), Some(ns)) = (shared.resend.asking.get(), now_ns) else {
            return;
        };
        let rate = shared.rate;
        let now = clock::to_samples(ns, rate);
        while let Some((slot, from, len)) = asking.pop(&mut buf[..]) {
            let (Some(lane), Some(stats)) = (lanes.get_mut(slot), shared.lanes.get(slot)) else {
                continue;
            };
            let step = reads_apart(lane.plan.block, *gap);
            let s = asking.stats(slot);
            // From the slot's target now, which is the flow's own source:
            // a resend queued for a flow the slot no longer holds never
            // fills the new flow's holes.
            // Under the split (dstack #464) only the slot's writer places.
            let ours = owns(*split, slot)
                && from.is_some_and(|f| {
                    asking.target(slot) == Some(f) && lane.plan.src == Some(*f.ip())
                });
            let resent = Resend {
                packet: &buf[..len],
                rate,
                now,
                step,
            };
            let placed = if ours {
                place_resent(lane, stats, &shared.rings, frames, resent)
            } else {
                Resent::Unusable
            };
            let counter = match placed {
                Resent::Recovered => &s.recovered,
                Resent::Duplicate => &s.duplicated,
                Resent::TooLate => &s.too_late,
                Resent::Unusable => &s.dropped,
            };
            AskStats::add(counter, 1);
        }
    }

    /// dstack #524: at PTP time `now_ns` and the RX clock `mono`, each
    /// flow whose resend link is live (a target that is its own source,
    /// unicast, with a lease at `mono`) follows its open holes' asks
    /// ([`crate::resend::asks::Asks::follow`]) and sends the due ones as
    /// one NACK to its target from the endpoint's socket, never waiting
    /// ([`crate::resend::asking::send_now`]); any other flow's asks are
    /// forgotten. No allocation, no lock, no log.
    pub(super) fn ask(&mut self, now_ns: Option<u64>, mono: u64) {
        let Intake {
            shared,
            lanes,
            gap,
            nack,
            split,
            ..
        } = self;
        let Some(asking) = shared.resend.asking.get() else {
            return;
        };
        let (Some(ns), Some(socket)) = (now_ns, asking.socket()) else {
            return;
        };
        let rate = shared.rate;
        let now = clock::to_samples(ns, rate);
        let grace = samples_of(GRACE_NS, rate);
        let retry = samples_of(RETRY_NS, rate);
        for (slot, lane) in lanes.iter_mut().enumerate() {
            // Under the split (dstack #464) the other writer's slot.
            if !owns(*split, slot) {
                continue;
            }
            // The address the NACK goes to is the one whose lease was
            // checked, read once (`Asking::leased`).
            let live = asking
                .leased(slot, mono)
                .filter(|t| lane.plan.group.is_none() && lane.plan.src == Some(*t.ip()));
            let Some(to) = live else {
                lane.asks.clear();
                continue;
            };
            let limit = u64::from(lane.plan.latency) + reads_apart(lane.plan.block, *gap);
            let fpp = u64::from(lane.fpp);
            let given_up = lane.asks.follow(
                lane.holes.open_holes(),
                now,
                grace,
                now.saturating_sub(limit),
                fpp,
            );
            AskStats::add(&asking.stats(slot).given_up, given_up);
            if fpp == 0 {
                continue;
            }
            let mut due = [(0u64, 0u64); wire::MAX_RANGES];
            let d = lane
                .asks
                .due(now, retry, fpp, now.saturating_sub(limit), &mut due);
            if d.ranges == 0 {
                continue;
            }
            let mut ranges = [wire::Range {
                secs: 0,
                sub: 0,
                count: 0,
            }; wire::MAX_RANGES];
            for (r, &(start, end)) in ranges.iter_mut().zip(&due[..d.ranges]) {
                let (secs, sub) = clock::stamp(start, rate);
                let count = u16::try_from(packets(end - start, fpp)).unwrap_or(u16::MAX);
                *r = wire::Range { secs, sub, count };
            }
            let port = shared.slot_ports.get(slot).copied().unwrap_or(0);
            wire::write_nack(nack, port, &ranges[..d.ranges]);
            let s = asking.stats(slot);
            let sent = send_now(socket, nack, to).is_ok();
            AskStats::add(if sent { &s.nacks } else { &s.nack_errors }, 1);
            AskStats::add(&s.asked, d.packets);
            AskStats::add(&s.lost, d.first);
        }
    }
}

/// `ns` in samples at `rate`, rounded down.
fn samples_of(ns: u64, rate: u32) -> u64 {
    ns.saturating_mul(u64::from(rate)) / 1_000_000_000
}

/// What a resent packet did ([`place_resent`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resent {
    /// It filled (part of) an open hole in time: written into the rings.
    Recovered,
    /// In time, it filled nothing (the original came, or a resend did);
    /// or it came late for a hole never asked and given up.
    Duplicate,
    /// It came too late to play: past the playout point while its hole
    /// was open or asked (held or given up), or behind a ring's read; its
    /// hole stays, lost as a gap.
    TooLate,
    /// Not the flow's: from another source than the slot's flow's now (a
    /// flow changed while it was on its way), a multicast or empty slot, a
    /// packet that does not read as its format, another time base's.
    Unusable,
}

/// One resent packet to place ([`place_resent`]): its bytes, the device's
/// rate, the PTP now (samples) and the reader's step past the playout
/// point ([`reads_apart`]).
#[derive(Debug, Clone, Copy)]
struct Resend<'a> {
    packet: &'a [u8],
    rate: u32,
    now: u64,
    step: u64,
}

/// A resent packet of `lane`'s flow (dstack #524): in time and filling an
/// open hole, its samples go into the rings routed to its slots and the
/// hole is filled; it never counts as a flow packet (no `packets`, `late`,
/// ages, reorder or source), so what the flow socket shows is unchanged.
/// Late (by the flow's latency and the step, or behind the reader's read
/// of a ring), it is too late for a hole still open or asked, else a
/// duplicate. No allocation, no lock, no log.
fn place_resent(
    lane: &mut Lane,
    stats: &RxStats,
    rings: &[Ring],
    frames: &mut [[i32; FRAMES_MAX]; MAX_CHANNELS],
    r: Resend<'_>,
) -> Resent {
    if lane.plan.src.is_none() || lane.plan.group.is_some() {
        return Resent::Unusable;
    }
    let nslots = usize::from(lane.plan.nslots);
    let header = packet::read_header(r.packet);
    let read = (nslots <= MAX_CHANNELS)
        .then(|| {
            packet::read_frames(r.packet, nslots, usize::from(lane.plan.bps), |f, s, v| {
                frames[s][f] = v;
            })
            .ok()
        })
        .flatten();
    let (Some((secs, sub)), Some(nframes @ 1..)) = (header, read) else {
        return Resent::Unusable;
    };
    let pos = clock::from_stamp(secs, sub, r.rate, r.now);
    if holes::apart(pos, r.now) {
        return Resent::Unusable;
    }
    if r.now.saturating_sub(pos) > u64::from(lane.plan.latency) + r.step {
        // Its hole still open (it ends past the playout point) or given
        // up after an ask: it came too late to play. Else the original
        // came (or a resend did).
        let open = lane
            .holes
            .open_holes()
            .iter()
            .any(|&(s, e)| (s..e).contains(&pos));
        return if open || lane.asks.asked_at(pos) {
            Resent::TooLate
        } else {
            Resent::Duplicate
        };
    }
    let end = pos.saturating_add(nframes as u64);
    if !lane
        .holes
        .open_holes()
        .iter()
        .any(|&(s, e)| pos < e && s < end)
    {
        return Resent::Duplicate;
    }
    // A ring already read past its start (the reader reads a flow whole
    // blocks late, so within the latency and step): too late, nothing
    // written (no ring count moves, nothing of it plays), and its hole
    // stays to be lost at the playout point, a gap as the audio was
    // missing. The check is exact when the reader is this writer's own
    // thread (the pump, or the app's pull) and nothing else reads; with
    // the RX thread as the writer (a daemon without an engine), or a
    // ring also read by the checks or an Echo source, a read can come
    // between: the writes' late count then still marks it too late, and
    // the ring's `late` moves only in that window.
    let targets = || {
        lane.targets
            .iter()
            .filter(|&&(s, _)| s < nslots)
            .filter_map(|&(s, rx)| Some((s, rings.get(rx)?)))
    };
    if targets().any(|(_, ring)| ring.read_end() > pos) {
        return Resent::TooLate;
    }
    let late = targets()
        .map(|(s, ring)| ring.write_at(pos, &frames[s][..nframes]).late)
        .fold(0, usize::max);
    if late != 0 {
        return Resent::TooLate;
    }
    let (_, lost) = lane.holes.fill(pos, end);
    count_lost(stats, lost);
    Resent::Recovered
}
