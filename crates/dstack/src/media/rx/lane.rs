// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A flow slot as the ring writer sees it ([`Lane`]: its plan, routes,
//! source, furthest end and open holes) and as the RX thread sees it
//! ([`Keep`]: its plan, for the group and the keepalives), and how its lost
//! holes are counted.

use std::net::SocketAddrV4;
use std::sync::atomic::Ordering;

use super::counts::RxStats;
use super::holes::{Holes, Lost};
use super::plan::RxPlan;

/// One flow slot as the ring writer ([`super::Intake`]) sees it.
#[derive(Debug)]
pub(super) struct Lane {
    /// The plan cell's version read last.
    pub(super) seen: Option<u32>,
    pub(super) plan: RxPlan,
    /// (channel slot, RX channel) for each RX channel routed here;
    /// allocated for every RX channel, so a rebuild never allocates.
    pub(super) targets: Vec<(usize, usize)>,
    /// Where the flow's audio comes from (also in the slot's stats, for
    /// the keepalives).
    pub(super) source: Option<SocketAddrV4>,
    /// The end of the furthest packet so far, samples.
    pub(super) end: Option<u64>,
    /// The reader's clock ([`super::RxShared::now_ns`]) when `end` last
    /// moved, ns (dstack #489: a flow's end a ring or more behind the
    /// clock is another base's only when the clock moved a ring more than
    /// this time; else the flow was silent and its hole is a loss).
    pub(super) end_mono: u64,
    /// Packets came unplaced since the last placed one (dstack #447: an
    /// idle drain, a clock not ready): the next placed packet starts the
    /// sequence again, after the clock's check on the old end.
    pub(super) restart: bool,
    /// The runs of frames before `end` that no packet has filled yet
    /// (dstack #278): a gap only once lost ([`Holes`]).
    pub(super) holes: Holes,
    /// The PTP time of the writer's last read of the slot that left its
    /// socket empty, ns, and that socket's handle (dstack #350): a packet
    /// read later from it came after it, which brackets its arrival
    /// without a kernel stamp. `None` before one, after a flow change, and
    /// after a read that left datagrams or failed.
    pub(super) read_at: Option<(u64, u64)>,
    /// The asks of the open holes while the flow's resend link is live
    /// (dstack #524, [`crate::resend::asks`]).
    pub(super) asks: crate::resend::asks::Asks,
    /// The frames of the flow's last placed packet (0: none yet): a NACK
    /// counts its holes' packets by it.
    pub(super) fpp: u16,
    /// The drains left in which the slot's switch between its socket and
    /// the kernel RX ring looks for copies (dstack #464, [`SWITCH_DRAINS`]
    /// when it switches, one less at each drain's end; 0: none): a packet
    /// the other source placed already ([`Placed::covers`]) is dropped as
    /// a copy, until one past the furthest end comes, or the clock moved to
    /// another time base.
    pub(super) switch: u8,
    /// Whether this drain records what the slot places ([`Lane::placed`]):
    /// while it touches the ring (dstack #464).
    pub(super) tracks: bool,
    /// The runs of frames the slot placed while it touched the ring.
    pub(super) placed: Placed,
}

/// The drains a switch between a slot's socket and the kernel RX ring
/// looks for copies in: the switch's own and the next (dstack #464).
pub(super) const SWITCH_DRAINS: u8 = 2;

/// The runs of frames a slot placed, newest last (dstack #464): what a
/// switch between its socket and the kernel RX ring may see again from the
/// other source. Only frames actually placed: a hole given up (lost from a
/// full hole set, or expired) is in no run, so a packet that fills it is
/// never a copy. Bounded: past [`PLACED_RUNS`] runs the oldest is
/// forgotten (a copy of it is then placed again, counted `out_of_order`:
/// never a loss).
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Placed {
    runs: [(u64, u64); PLACED_RUNS],
    len: usize,
}

/// The runs [`Placed`] keeps.
pub(super) const PLACED_RUNS: usize = 32;

impl Placed {
    /// Frames `start..end` were placed: they extend the run they touch
    /// (the newest first), else start a new one.
    pub(super) fn add(&mut self, start: u64, end: u64) {
        if let Some(r) = self.runs[..self.len]
            .iter_mut()
            .rev()
            .find(|r| start <= r.1 && end >= r.0)
        {
            r.0 = r.0.min(start);
            r.1 = r.1.max(end);
            return;
        }
        if self.len == PLACED_RUNS {
            self.runs.copy_within(1.., 0);
            self.len -= 1;
        }
        self.runs[self.len] = (start, end);
        self.len += 1;
    }

    /// Whether frames `start..end` lie wholly in one placed run.
    pub(super) fn covers(&self, start: u64, end: u64) -> bool {
        self.runs[..self.len]
            .iter()
            .any(|&(s, e)| s <= start && end <= e)
    }

    pub(super) fn clear(&mut self) {
        self.len = 0;
    }
}

impl Lane {
    pub(super) fn new(channels: usize) -> Self {
        Lane {
            seen: None,
            plan: RxPlan::default(),
            targets: Vec::with_capacity(channels),
            source: None,
            end: None,
            end_mono: 0,
            restart: false,
            holes: Holes::default(),
            read_at: None,
            asks: crate::resend::asks::Asks::default(),
            fpp: 0,
            switch: 0,
            tracks: false,
            placed: Placed::default(),
        }
    }
}

/// One flow slot as the RX thread sees it: the plan's group and its
/// keepalives (dstack #326: the ring writer may be another thread).
#[derive(Debug, Default)]
pub(super) struct Keep {
    /// The plan cell's version read last.
    pub(super) seen: Option<u32>,
    pub(super) plan: RxPlan,
    pub(super) next_keepalive: Option<u64>,
}

/// Holes given up as lost, counted as gaps of their frames; none lost
/// touches no counter.
pub(super) fn count_lost(stats: &RxStats, lost: Option<Lost>) {
    let Some(lost) = lost else { return };
    // dstack #524: each run for the loss warning, BEFORE its gap: the
    // watch that reads a gap (then an acquire fence) sees its run.
    for &(start, end) in lost.runs() {
        stats.runs.record(start, end - start);
    }
    stats.gaps.fetch_add(lost.holes, Ordering::Release);
    stats.gap_frames.fetch_add(lost.frames, Ordering::Relaxed);
    // dstack #408: the newest lost hole's start, plus 1 (0: none yet).
    if let Some(start) = lost.newest {
        let kept = stats.last_lost.load(Ordering::Relaxed).checked_sub(1);
        if newer_loss(kept, start) {
            stats
                .last_lost
                .store(start.saturating_add(1), Ordering::Relaxed);
        }
    }
}

/// Whether a lost hole starting at `start` replaces the kept newest loss
/// (`kept`, `None`: none yet): one later on the same time base, or any on
/// another (a ring or more apart, dstack #379: never a plain max, which
/// would keep an old base's position for good). A hole pushed out of a
/// full set is older than one lost before it, and keeps that date.
pub(super) fn newer_loss(kept: Option<u64>, start: u64) -> bool {
    kept.is_none_or(|k| start > k || super::holes::apart(start, k))
}

#[cfg(test)]
mod tests;
