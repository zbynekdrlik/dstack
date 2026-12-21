// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The RX minute watch's kernel ring line (dstack #464): once a minute,
//! what the ring source lost or dropped in it, so a lap, a full ring or a
//! slot that does not parse is never silent; and once, the filter's detach
//! of the ring. And beside the loss watch's warning, which side of the ring
//! the packets went missing on ([`Sides`]).

use tracing::{info, warn};

use crate::media::rx::kring::KernelRing;

/// The ring source's counts at the last look.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RingMinute {
    seen: Option<KernelRing>,
}

/// What rose in a minute.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RingRise {
    pub packets: u64,
    pub lost: u64,
    pub full_reads: u64,
    pub bad_slots: u64,
    pub unrouted: u64,
    /// The filter detached the ring since the last look.
    pub detached: bool,
}

impl RingMinute {
    pub const fn new() -> Self {
        RingMinute { seen: None }
    }

    /// At a look, the source's state `now` (`None`: no ring): its rise
    /// since the last look (kept for the next); the first look's rise is
    /// from 0.
    pub fn rose(&mut self, now: Option<KernelRing>) -> Option<RingRise> {
        let now = now?;
        let was = self.seen.replace(now);
        let before = |f: fn(&KernelRing) -> u64| was.as_ref().map_or(0, f);
        Some(RingRise {
            packets: now.packets.saturating_sub(before(|k| k.packets)),
            lost: now.lost.saturating_sub(before(|k| k.lost)),
            full_reads: now.full_reads.saturating_sub(before(|k| k.full_reads)),
            bad_slots: now.bad_slots.saturating_sub(before(|k| k.bad_slots)),
            unrouted: now.unrouted.saturating_sub(before(|k| k.unrouted)),
            detached: now.detached && !was.is_some_and(|k| k.detached),
        })
    }
}

/// Logs a minute's rise: the detach once (WARN), losses or a full ring or
/// bad slots (WARN), packets of no flow alone (INFO); a quiet minute says
/// nothing.
pub fn log(r: &RingRise) {
    if r.detached {
        warn!(
            "RX kernel ring detached by the filter (a pause or a rebind of the adapter): our flows read their sockets again"
        );
    }
    if r.lost > 0 || r.full_reads > 0 || r.bad_slots > 0 {
        warn!(
            lost = r.lost,
            full_reads = r.full_reads,
            bad_slots = r.bad_slots,
            unrouted = r.unrouted,
            packets = r.packets,
            "RX kernel ring: packets lost or at risk in the last minute (a lap, a full ring, slots that did not parse)"
        );
    } else if r.unrouted > 0 {
        info!(
            unrouted = r.unrouted,
            packets = r.packets,
            "RX kernel ring: packets of no flow in the last minute, dropped"
        );
    }
}

/// The ring's packets against its slots' socket copies at a loss (dstack
/// #464), over the whole device. In copy mode a frame the filter saw is in
/// both, so `ahead`, the packets read from the ring less the copies dropped
/// from the sockets, keeps its value but for what lies between the two
/// reads: up to a block's packets of every flow, since the ring is read per
/// block and the sockets as they fill. A loss is counted only when the
/// playout passes it, up to the flow's latency after it, so the look before
/// may hold it already: the figure to compare with is two looks back.
/// Lower by the missing packets of all flows, and those well above a
/// block's: the sockets got what the ring did not (the filter or our
/// reader). Kept: neither got them (lost before the filter's copy: the
/// wire, the NIC, a receive path held up). A loss of a few packets is
/// below what this can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sides {
    pub packets: u64,
    pub copies: u64,
    /// `packets` less `copies` now.
    pub ahead: i64,
    /// The same at the look before (a second); `None` without one.
    pub ahead_1s: Option<i64>,
    /// And at the one before that; `None` without one.
    pub ahead_2s: Option<i64>,
}

/// The loss watch's view of the ring: `ahead` at the last two looks, the
/// newer first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RingSides {
    ahead: [Option<i64>; 2],
}

impl RingSides {
    pub const fn new() -> Self {
        RingSides { ahead: [None; 2] }
    }

    /// At a look, the source's state `now`; `None` without a ring the
    /// sockets hold copies of (no ring, a detached one, steal mode).
    pub fn look(&mut self, now: Option<KernelRing>) -> Option<Sides> {
        let Some(k) = now.filter(|k| !k.detached && !k.info.steal) else {
            self.ahead = [None; 2];
            return None;
        };
        let ahead = k.packets.wrapping_sub(k.copies).cast_signed();
        let [ahead_1s, ahead_2s] = self.ahead;
        self.ahead = [Some(ahead), ahead_1s];
        Some(Sides {
            packets: k.packets,
            copies: k.copies,
            ahead,
            ahead_1s,
            ahead_2s,
        })
    }
}

/// Logs [`Sides`] beside a look's loss warnings.
pub fn log_loss(s: &Sides) {
    let word = |a: Option<i64>| a.map_or_else(|| "-".to_string(), |a| a.to_string());
    warn!(
        ring_packets = s.packets,
        socket_copies = s.copies,
        ahead = s.ahead,
        ahead_1s = %word(s.ahead_1s),
        ahead_2s = %word(s.ahead_2s),
        "RX kernel ring at the loss, all flows: ahead (ring packets less socket copies) below ahead_2s by the missing packets points at the ring, ahead kept at a loss before the filter; up to a block of packets is jitter"
    );
}

#[cfg(test)]
mod tests;
