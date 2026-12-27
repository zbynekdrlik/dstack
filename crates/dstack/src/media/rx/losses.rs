// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! What the once-a-second loss watch keeps for the loss figures (dstack
//! #673, [`crate::info::loss_figures`]): the kernel's drops as a count that
//! only grows (one read of its table can miss a socket's row) and the
//! newest loss's wall time (its media position dates it only while the
//! clock's time base stands). And where each slot's counts stood when its
//! flow began, so the losses per flow ([`crate::info::flow_losses`], dstack
//! #710) are the flow's own.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use super::{MAX_FLOWS, RxShared};

/// The watch's figures, summed over the flow slots.
#[derive(Debug, Default)]
pub(super) struct Seen {
    drops: AtomicU64,
    drops_known: AtomicBool,
    /// 0: none yet.
    last_unix_ms: AtomicU64,
}

/// [`RxShared::losses_seen`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LossesSeen {
    /// Datagrams the kernel dropped at our flow slots' own sockets (the
    /// unicast flows'; a group socket's are not read) since the watch's first
    /// look; `None` where they cannot be read.
    pub socket_drops: Option<u64>,
    /// The newest loss's wall time, ms since the Unix epoch.
    pub last_unix_ms: Option<u64>,
}

/// One flow's begin.
#[derive(Debug, Clone, Copy)]
struct Begin {
    number: u32,
    unix_ms: u64,
    packets: u64,
    gaps: u64,
    lost_frames: u64,
    /// The counts are the flow's from here on.
    counting: bool,
}

/// Each slot's newest flow's begin; the control side's only.
#[derive(Debug, Default)]
pub(super) struct Begins(Mutex<[Option<Begin>; MAX_FLOWS]>);

/// [`RxShared::flow_losses`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FlowCounts {
    /// The flow's begin, ms since the Unix epoch.
    pub began_unix_ms: u64,
    pub packets: u64,
    pub gaps: u64,
    pub lost_frames: u64,
}

impl RxShared {
    /// The flows as they are now, `flow_of` a slot's number and whether its
    /// audio may come (granted, or multicast); `None`: no flow. A flow
    /// counts from the first call that finds it so and is not its first:
    /// the RX thread takes a new plan over a moment after its publish, and
    /// only then counts the holes the slot's last flow left open.
    pub(crate) fn begin_flows(&self, flow_of: impl Fn(usize) -> Option<(u32, bool)>) {
        let mut begins = self.begins.0.lock().unwrap_or_else(PoisonError::into_inner);
        for (slot, begin) in begins.iter_mut().enumerate() {
            let Some((number, running)) = flow_of(slot) else {
                continue;
            };
            let known = begin.filter(|b| b.number == number);
            if known.is_some_and(|b| b.counting) {
                continue;
            }
            let lane = self.lane(slot);
            *begin = Some(Begin {
                number,
                unix_ms: known.map_or_else(crate::stream::wake::unix_ms_now, |b| b.unix_ms),
                packets: lane.packets,
                gaps: lane.gaps,
                lost_frames: lane.gap_frames,
                counting: running && known.is_some(),
            });
        }
    }

    /// Slot `slot`'s counts, set (tests of the control side).
    #[cfg(test)]
    pub(crate) fn count_for_test(&self, slot: usize, packets: u64, gaps: u64, frames: u64) {
        let l = &self.lanes[slot];
        l.packets.store(packets, Ordering::Relaxed);
        l.gaps.store(gaps, Ordering::Relaxed);
        l.gap_frames.store(frames, Ordering::Relaxed);
    }

    /// What the flow `number` in `slot` counted since it began; `None`
    /// when it is not the slot's.
    pub fn flow_losses(&self, slot: usize, number: u32) -> Option<FlowCounts> {
        let begins = self.begins.0.lock().unwrap_or_else(PoisonError::into_inner);
        let b = (*begins.get(slot)?).filter(|b| b.number == number)?;
        if !b.counting {
            return Some(FlowCounts {
                began_unix_ms: b.unix_ms,
                ..FlowCounts::default()
            });
        }
        let lane = self.lane(slot);
        Some(FlowCounts {
            began_unix_ms: b.unix_ms,
            packets: lane.packets - b.packets,
            gaps: lane.gaps - b.gaps,
            lost_frames: lane.gap_frames - b.lost_frames,
        })
    }

    /// One look of the loss watch: `drops` more datagrams dropped (`None`:
    /// not readable) and the wall time of the look's newest loss (`None`:
    /// no loss: the kept one stays).
    pub(crate) fn note_losses(&self, drops: Option<u64>, last_unix_ms: Option<u64>) {
        if let Some(n) = drops {
            self.losses.drops.fetch_add(n, Ordering::Relaxed);
            self.losses.drops_known.store(true, Ordering::Relaxed);
        }
        if let Some(ms) = last_unix_ms {
            self.losses.last_unix_ms.store(ms, Ordering::Relaxed);
        }
    }

    /// What the loss watch kept, as of its last look.
    pub fn losses_seen(&self) -> LossesSeen {
        LossesSeen {
            socket_drops: self
                .losses
                .drops_known
                .load(Ordering::Relaxed)
                .then(|| self.losses.drops.load(Ordering::Relaxed)),
            last_unix_ms: Some(self.losses.last_unix_ms.load(Ordering::Relaxed))
                .filter(|&ms| ms != 0),
        }
    }
}
