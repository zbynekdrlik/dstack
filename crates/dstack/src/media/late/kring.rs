// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The RX minute watch's kernel ring line (dstack #464): once a minute,
//! what the ring source lost or dropped in it, so a lap, a full ring or a
//! slot that does not parse is never silent; and once, the filter's detach
//! of the ring.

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

#[cfg(test)]
mod tests;
