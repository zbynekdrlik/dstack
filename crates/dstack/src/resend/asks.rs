// SPDX-License-Identifier: MIT OR Apache-2.0

//! When a receiver asks again for an RX flow's missing packets (dstack
//! #524, the receiver's half), pure on positions: the RX writer keeps one
//! [`Asks`] beside each flow's open holes (`media/rx/holes.rs`) and calls
//! it at each drain.
//!
//! - **A hole is asked [`GRACE_NS`] after it was first seen**, and again
//!   every [`RETRY_NS`] while it is open: the far trial's timing at the
//!   approved 10 ms reserve (D / 10 and D / 4, `dstack_far::trial::settings`;
//!   stream-snv, 7.12.2026: 3597 of 3597 recovered at D 10 ms). A hole a
//!   reordered packet fills within the grace is never asked. A
//!   `low_latency` device's waits are those shares of the flow's own
//!   latency where it is shorter ([`waits`], dstack #753).
//! - **Who asks** ([`may_ask`]): a `normal` device, and a `low_latency` one
//!   from [`LOW_LATENCY_ASK_NS`] of latency on.
//! - **The asks follow the holes** ([`Asks::follow`]): a hole kept, trimmed
//!   or split keeps its ask state; a hole that is gone (filled, or given
//!   up behind the playout point) drops its ask. An asked hole gone behind
//!   the playout point goes on the given-up list ([`GIVEN_UP`]), so a
//!   resend that comes for it later counts as too late, not a duplicate
//!   (the far buffer's rule, `.claude/rules/far.md`).
//! - **Counting** ([`Due`]): each ask of each packet, and each packet at
//!   its first ask (still missing after the grace: the raw wire loss, which
//!   stays visible whatever the resend recovers, #408); [`Asks::follow`]
//!   returns the packets of the asked holes it gave up (never played,
//!   dstack #583).
//!
//! Fixed arrays: no allocation, no lock, no log (the writer's hot path).

use crate::device::TimingProfile;

/// The first ask of a hole comes this long after it was seen, ns.
pub const GRACE_NS: u64 = 1_000_000;

/// The asks of a hole repeat this often, ns.
pub const RETRY_NS: u64 = 2_500_000;

/// The least device latency at which a `low_latency` device asks, ns (dstack
/// #753). An ordinary reply must come in time: a packet is up to 1.1 ms old
/// at arrival (dasio, 2.1.2027), its hole is seen one packet later (up to
/// 0.33 ms), is asked after the grace (0.3 ms here) and answered 0.2 to
/// 0.4 ms after that (the trials of 7. and 8.12.2026), about 2.1 ms in all.
/// Below it a reply would mostly come too late, for work on the tightest
/// path.
pub const LOW_LATENCY_ASK_NS: u64 = 3_000_000;

/// The least device latency, ns, at which a device on `timing` asks its
/// dstack sources for lost packets: any on `normal`.
pub fn least_latency_ns(timing: TimingProfile) -> u64 {
    match timing {
        TimingProfile::Normal => 0,
        TimingProfile::LowLatency => LOW_LATENCY_ASK_NS,
    }
}

/// Whether a device on `timing` at `latency_ns` asks its dstack sources for
/// lost packets: whether a reply has the time to come.
pub fn may_ask(timing: TimingProfile, latency_ns: u64) -> bool {
    latency_ns >= least_latency_ns(timing)
}

/// The grace and the retry of a flow's asks, samples at `rate`: the
/// constants, or for a `tight` (`low_latency`) device a tenth and a quarter
/// of the flow's `latency` (samples) where those are shorter, at least one
/// sample.
pub fn waits(tight: bool, latency: u64, rate: u32) -> (u64, u64) {
    let of = |ns: u64| ns.saturating_mul(u64::from(rate)) / 1_000_000_000;
    let (grace, retry) = (of(GRACE_NS), of(RETRY_NS));
    if tight {
        (
            grace.min(latency / 10).max(1),
            retry.min(latency / 4).max(1),
        )
    } else {
        (grace, retry)
    }
}

/// The most asks a flow keeps: one per open hole
/// (`media::rx::holes::HOLES`).
pub const MAX_ASKS: usize = 16;

/// The asked holes given up that a flow remembers.
pub const GIVEN_UP: usize = 16;

/// One open hole's ask state.
#[derive(Debug, Clone, Copy, Default)]
struct Ask {
    start: u64,
    end: u64,
    /// When it is asked next, samples.
    next: u64,
    /// Asked at least once.
    asked: bool,
    /// Where its first ask started (its first packet at or after the
    /// playout point then): `lost` counted from here, and `given_up`
    /// counts from here too (dstack #583), never more.
    lost_from: u64,
}

/// What one [`Asks::due`] asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Due {
    /// The ranges written.
    pub ranges: usize,
    /// Packets asked (each ask of each packet).
    pub packets: u64,
    /// Packets asked for the first time: still missing after the grace.
    pub first: u64,
}

/// A flow's asks (module doc). No equality: a clear leaves stale entries
/// past its counts, which no reader sees.
#[derive(Debug, Clone, Copy, Default)]
pub struct Asks {
    asks: [Ask; MAX_ASKS],
    len: usize,
    given_up: [(u64, u64); GIVEN_UP],
    /// Holes given up so far; the newest is at `(given - 1) % GIVEN_UP`.
    given: usize,
}

/// Whether `a..b` and `c..d` share a sample.
fn overlap(a: (u64, u64), c: (u64, u64)) -> bool {
    a.0 < c.1 && c.0 < a.1
}

/// The packets of `frames` frames at `fpp` frames a packet (at least 1
/// frame a packet).
pub fn packets(frames: u64, fpp: u64) -> u64 {
    frames.div_ceil(fpp.max(1))
}

impl Asks {
    /// Forgets every ask and the given-up list (the flow changed, or its
    /// lease ended): two stores, so the writer calls it freely.
    pub fn clear(&mut self) {
        self.len = 0;
        self.given = 0;
    }

    /// The open asks, as `(start, end)`.
    pub fn open(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.asks[..self.len].iter().map(|a| (a.start, a.end))
    }

    /// Follows the flow's open `holes` (oldest first, at most
    /// [`MAX_ASKS`]) at `now`, samples: a new hole is asked `grace` from
    /// now; a hole that overlaps an ask keeps its state (holes are only
    /// ever trimmed or split, never merged, so one ask at most: the
    /// first); an asked hole that is gone and ends at or before `before`
    /// (the playout point) is given up. Returns the packets (of `fpp`
    /// frames, at least 1) of the holes given up.
    pub fn follow(
        &mut self,
        holes: &[(u64, u64)],
        now: u64,
        grace: u64,
        before: u64,
        fpp: u64,
    ) -> u64 {
        let mut next = [Ask::default(); MAX_ASKS];
        let mut len = 0;
        for &(start, end) in holes.iter().take(MAX_ASKS) {
            let old = self.asks[..self.len]
                .iter()
                .find(|old| overlap((start, end), (old.start, old.end)));
            next[len] = Ask {
                start,
                end,
                next: old.map_or(now.saturating_add(grace), |o| o.next),
                asked: old.is_some_and(|o| o.asked),
                lost_from: old.map_or(0, |o| o.lost_from),
            };
            len += 1;
        }
        let mut given_up = 0;
        for i in 0..self.len {
            let old = self.asks[i];
            let gone = !next[..len]
                .iter()
                .any(|a| overlap((a.start, a.end), (old.start, old.end)));
            if gone && old.asked && old.end <= before {
                self.given_up[self.given % GIVEN_UP] = (old.start, old.end);
                self.given += 1;
                given_up += packets(old.end.saturating_sub(old.start.max(old.lost_from)), fpp);
            }
        }
        self.asks = next;
        self.len = len;
        given_up
    }

    /// The asks due at `now` (samples) as `(start, end)` ranges into `out`
    /// (at most its length; the rest stay due), oldest first; each one
    /// written is asked next `retry` from now. A range starts at its first
    /// packet (of `fpp` frames, counted from the hole's start) at or after
    /// `before`, the playout point: a packet already behind it is never
    /// asked (it could only come too late), and a hole wholly behind it
    /// not at all.
    pub fn due(
        &mut self,
        now: u64,
        retry: u64,
        fpp: u64,
        before: u64,
        out: &mut [(u64, u64)],
    ) -> Due {
        let fpp = fpp.max(1);
        let mut due = Due::default();
        for ask in self.asks[..self.len].iter_mut() {
            if ask.next > now {
                continue;
            }
            let start = ask
                .start
                .saturating_add(before.saturating_sub(ask.start).div_ceil(fpp) * fpp);
            if start >= ask.end {
                continue;
            }
            let Some(slot) = out.get_mut(due.ranges) else {
                break;
            };
            *slot = (start, ask.end);
            due.ranges += 1;
            let n = packets(ask.end - start, fpp);
            due.packets += n;
            if !ask.asked {
                ask.asked = true;
                ask.lost_from = start;
                due.first += n;
            }
            ask.next = now.saturating_add(retry);
        }
        due
    }

    /// Whether `pos` lies in a hole that was asked: still held (its hole
    /// was lost in this very drain, before [`Asks::follow`] saw it go) or
    /// given up ([`Asks::given_up`]). A resend for it that comes late came
    /// too late, never as a duplicate.
    pub fn asked_at(&self, pos: u64) -> bool {
        self.asks[..self.len]
            .iter()
            .any(|a| a.asked && (a.start..a.end).contains(&pos))
            || self.given_up(pos)
    }

    /// Whether `pos` lies in an asked hole given up behind the playout
    /// point (one of the last [`GIVEN_UP`]).
    pub fn given_up(&self, pos: u64) -> bool {
        self.given_up[..self.given.min(GIVEN_UP)]
            .iter()
            .any(|&(s, e)| (s..e).contains(&pos))
    }
}

#[cfg(test)]
mod tests;
