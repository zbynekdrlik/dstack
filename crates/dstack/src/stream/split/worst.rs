// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Each second's worst drain (dstack #526): the pump watch's line gives
//! every field of ONE drain, the one with the longest wall time that
//! second, so they never mix two drains (the two peaks `drain_max_us` and
//! `drain_max_datagrams` can come from different drains).
//!
//! One writer, the pump thread ([`WorstWriter::record`], which holds its
//! own copy of the second's worst), writes the record through a seqlock
//! of atomics ([`WorstDrains`]): the sequence word goes up by one before
//! the fields are written and by one after, and a reader keeps a read only
//! when the word was even and the same before and after it, so it never
//! sees a torn record. The watch closes a second once a second
//! ([`WorstDrains::take`]) by moving the epoch word; the writer's next
//! drain starts a fresh record for the new second when the watch already
//! read its newest write, else it carries that record into the new second
//! (a drain that landed just at the take: reported in the next second, or
//! in both when the writer looked between the watch's epoch move and its
//! read, never lost, never mixed). Nothing allocates, locks or logs.

use std::sync::atomic::{AtomicU64, Ordering, fence};

use crate::media::rx::DrainShape;

/// How many times [`WorstDrains::take`] reads while the writer is inside a
/// write before it gives up that second (`None`, the record carried to the
/// next).
const TRIES: usize = 64;

/// One drain as recorded: its wall time, the time since the drain before
/// it started (`None` for the first) and its [`DrainShape`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Drain {
    pub wall_ns: u64,
    pub gap_ns: Option<u64>,
    pub shape: DrainShape,
}

/// A second's worst drain as the pump watch's line gives it (whole µs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WorstDrain {
    /// Its wall time (`worst_drain_us`).
    pub us: u64,
    pub datagrams: u64,
    pub slots: u64,
    pub slot_max: u64,
    pub capped: bool,
    /// From the drain before it to its start (`None`: the pump's first).
    pub gap_us: Option<u64>,
    /// Its longest single `recv`.
    pub read_max_us: u64,
    /// Its reads over [`crate::media::rx::SLOW_READ_NS`].
    pub slow_reads: u64,
}

impl From<Drain> for WorstDrain {
    fn from(d: Drain) -> Self {
        WorstDrain {
            us: d.wall_ns / 1_000,
            datagrams: d.shape.datagrams,
            slots: d.shape.slots,
            slot_max: d.shape.slot_max,
            capped: d.shape.capped,
            gap_us: d.gap_ns.map(|ns| ns / 1_000),
            read_max_us: d.shape.read_max_ns / 1_000,
            slow_reads: d.shape.slow_reads,
        }
    }
}

/// The shared record (see the module): written by the pump thread, taken
/// by the pump watch.
#[derive(Debug, Default)]
pub struct WorstDrains {
    /// Odd while the writer writes; the writes so far, twice, otherwise.
    seq: AtomicU64,
    /// The second the watch has open: moved by one at each take.
    epoch: AtomicU64,
    /// The sequence word of the watch's last good read.
    taken: AtomicU64,
    /// The record's second.
    tag: AtomicU64,
    wall_ns: AtomicU64,
    /// The gap plus 1 ([`gap_word`]), 0 for none.
    gap: AtomicU64,
    datagrams: AtomicU64,
    slots: AtomicU64,
    slot_max: AtomicU64,
    capped: AtomicU64,
    read_max_ns: AtomicU64,
    slow_reads: AtomicU64,
}

impl WorstDrains {
    /// The second the watch has open now (the writer's look).
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Writes `d` as second `tag`'s record (the pump thread only).
    fn write(&self, tag: u64, d: &Drain) {
        self.seq.fetch_add(1, Ordering::Relaxed);
        fence(Ordering::Release);
        self.tag.store(tag, Ordering::Relaxed);
        self.wall_ns.store(d.wall_ns, Ordering::Relaxed);
        self.gap.store(gap_word(d.gap_ns), Ordering::Relaxed);
        self.datagrams.store(d.shape.datagrams, Ordering::Relaxed);
        self.slots.store(d.shape.slots, Ordering::Relaxed);
        self.slot_max.store(d.shape.slot_max, Ordering::Relaxed);
        self.capped
            .store(u64::from(d.shape.capped), Ordering::Relaxed);
        self.read_max_ns
            .store(d.shape.read_max_ns, Ordering::Relaxed);
        self.slow_reads.store(d.shape.slow_reads, Ordering::Relaxed);
        self.seq.fetch_add(1, Ordering::Release);
    }

    /// Whether the watch read the writer's newest write (the writer's
    /// look at a new second: a fresh record, else the newest carried).
    fn read_newest(&self) -> bool {
        self.taken.load(Ordering::Acquire) == self.seq.load(Ordering::Relaxed)
    }

    /// Closes the open second and returns its worst drain (the pump watch,
    /// once a second); `None` when that second had no drain, or when the
    /// writer stayed inside a write for all of its 64 reads (then the
    /// record goes to the next second).
    pub fn take(&self) -> Option<Drain> {
        let closed = self.epoch.fetch_add(1, Ordering::AcqRel);
        for _ in 0..TRIES {
            let seq = self.seq.load(Ordering::Acquire);
            if !seq.is_multiple_of(2) {
                std::hint::spin_loop();
                continue;
            }
            let tag = self.tag.load(Ordering::Relaxed);
            let d = Drain {
                wall_ns: self.wall_ns.load(Ordering::Relaxed),
                gap_ns: self.gap.load(Ordering::Relaxed).checked_sub(1),
                shape: DrainShape {
                    datagrams: self.datagrams.load(Ordering::Relaxed),
                    slots: self.slots.load(Ordering::Relaxed),
                    slot_max: self.slot_max.load(Ordering::Relaxed),
                    capped: self.capped.load(Ordering::Relaxed) == 1,
                    read_max_ns: self.read_max_ns.load(Ordering::Relaxed),
                    slow_reads: self.slow_reads.load(Ordering::Relaxed),
                },
            };
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) != seq {
                continue;
            }
            self.taken.store(seq, Ordering::Release);
            return (seq > 0 && tag == closed).then_some(d);
        }
        None
    }
}

/// A gap's word: ns plus 1, 0 for `None` (the first drain). A gap of
/// `u64::MAX` ns saturates.
fn gap_word(gap_ns: Option<u64>) -> u64 {
    gap_ns.map_or(0, |ns| ns.saturating_add(1))
}

/// The pump thread's side: the open second and its worst drain so far.
#[derive(Debug, Default)]
pub struct WorstWriter {
    /// The second of `worst`.
    tag: u64,
    worst: Option<Drain>,
}

impl WorstWriter {
    /// A drain `d` (the pump thread): written to `shared` when it is the
    /// open second's longest so far, or the first of a new second.
    pub fn record(&mut self, shared: &WorstDrains, d: Drain) {
        self.record_in(shared.epoch(), shared, d);
    }

    /// [`WorstWriter::record`] at the epoch `epoch` the writer read (a test
    /// gives an older one: a drain that read the epoch before the watch's
    /// take and wrote after it).
    fn record_in(&mut self, epoch: u64, shared: &WorstDrains, d: Drain) {
        let mut changed = false;
        if epoch != self.tag {
            self.tag = epoch;
            if shared.read_newest() {
                self.worst = None;
            }
            // A record the watch has not read goes on into this second.
            changed = self.worst.is_some();
        }
        if self.worst.is_none_or(|w| d.wall_ns > w.wall_ns) {
            self.worst = Some(d);
            changed = true;
        }
        if changed && let Some(w) = &self.worst {
            shared.write(self.tag, w);
        }
    }
}

#[cfg(test)]
mod tests;
