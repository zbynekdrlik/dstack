// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Each second's worst drain (dstack #526): the pump watch's line gives
//! every field of ONE drain, the one with the longest wall time that
//! second, so they never mix two drains (the two peaks `drain_max_us` and
//! `drain_max_datagrams` can come from different drains).
//!
//! One writer, the pump thread ([`WorstWriter::record`], which keeps its
//! own copy of the open second's worst), and one taker, the pump watch
//! ([`WorstDrains::take`], once a second). The watch closes a second by
//! moving the epoch word; each drain belongs to the second whose epoch it
//! read. Two records alternate by the epoch's parity, so the pump writes
//! the new second's record while the watch reads the closed one's. One
//! sequence word guards both: the writer makes it odd BEFORE it reads the
//! epoch and even after its write. After the watch's epoch move, a write
//! still under way for the closed second keeps the word odd (the watch
//! waits until it is even), and any later write reads the new epoch
//! (sequentially consistent order) and goes to the other record, so the
//! closed record holds still while the watch reads it. So every drain is
//! reported in exactly one second, its own or, when it read the epoch
//! just after the move, the next; never twice, never torn. Nothing allocates, locks or
//! logs.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::media::rx::DrainShape;

/// How many times [`WorstDrains::take`] reads while the pump is inside a
/// write before it gives that second up (`None`): a write is a few stores,
/// so only a pump preempted inside one, at the take, holds it that long.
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

/// One second's record.
#[derive(Debug, Default)]
struct Record {
    /// Its second's epoch plus 1 (0: never written).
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

/// The shared records (see the module): written by the pump thread, taken
/// by the pump watch.
#[derive(Debug, Default)]
pub struct WorstDrains {
    /// Odd while the writer reads the epoch and writes; even otherwise.
    seq: AtomicU64,
    /// The second the watch has open: moved by one at each take.
    epoch: AtomicU64,
    /// Second `e`'s record is `records[parity(e)]`.
    records: [Record; 2],
}

impl WorstDrains {
    /// The second the watch has open now (the writer's first look).
    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// Closes the open second and returns its worst drain (the pump watch,
    /// once a second); `None` when that second had no drain, or when the
    /// pump stayed inside a write for all of the take's 64 reads.
    pub fn take(&self) -> Option<Drain> {
        self.read(self.close())
    }

    /// Moves the epoch on; returns the second it closed.
    fn close(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::SeqCst)
    }

    /// The closed second `closed`'s record, once no write is under way
    /// (the word even after the epoch's move: no later write touches it).
    fn read(&self, closed: u64) -> Option<Drain> {
        let r = &self.records[parity(closed)];
        for _ in 0..TRIES {
            if !self.seq.load(Ordering::SeqCst).is_multiple_of(2) {
                std::thread::yield_now();
                continue;
            }
            let tag = r.tag.load(Ordering::Relaxed);
            let d = Drain {
                wall_ns: r.wall_ns.load(Ordering::Relaxed),
                gap_ns: r.gap.load(Ordering::Relaxed).checked_sub(1),
                shape: DrainShape {
                    datagrams: r.datagrams.load(Ordering::Relaxed),
                    slots: r.slots.load(Ordering::Relaxed),
                    slot_max: r.slot_max.load(Ordering::Relaxed),
                    capped: r.capped.load(Ordering::Relaxed) == 1,
                    read_max_ns: r.read_max_ns.load(Ordering::Relaxed),
                    slow_reads: r.slow_reads.load(Ordering::Relaxed),
                },
            };
            return (tag == closed + 1).then_some(d);
        }
        None
    }
}

/// The record of second `epoch`: the two alternate.
fn parity(epoch: u64) -> usize {
    (epoch % 2) as usize
}

/// A gap's word: ns plus 1, 0 for `None` (the first drain). A gap of
/// `u64::MAX` ns saturates.
fn gap_word(gap_ns: Option<u64>) -> u64 {
    gap_ns.map_or(0, |ns| ns.saturating_add(1))
}

/// The pump thread's side: the open second and its worst drain so far.
#[derive(Debug, Default)]
pub struct WorstWriter {
    /// The second of `worst` (`None`: no drain yet).
    tag: Option<u64>,
    worst: Drain,
}

impl WorstWriter {
    /// A drain `d` (the pump thread): written to `shared` when it is the
    /// first of its second or longer than that second's worst so far.
    pub fn record(&mut self, shared: &WorstDrains, d: Drain) {
        if !self.beats(shared.epoch(), &d) {
            return;
        }
        shared.seq.fetch_add(1, Ordering::SeqCst);
        // Read again inside the write: a take since the first look closed
        // that second, and this drain is the new one's.
        let epoch = shared.epoch();
        if self.beats(epoch, &d) {
            self.tag = Some(epoch);
            self.worst = d;
            write(&shared.records[parity(epoch)], epoch, &d);
        }
        shared.seq.fetch_add(1, Ordering::Release);
    }

    /// Whether `d` is the worst of second `epoch` so far: its first, or
    /// longer than its worst (a tie keeps the first).
    fn beats(&self, epoch: u64, d: &Drain) -> bool {
        self.tag != Some(epoch) || d.wall_ns > self.worst.wall_ns
    }
}

/// Writes `d` as second `epoch`'s record `r` (inside the writer's odd
/// sequence word).
fn write(r: &Record, epoch: u64, d: &Drain) {
    r.tag.store(epoch + 1, Ordering::Relaxed);
    r.wall_ns.store(d.wall_ns, Ordering::Relaxed);
    r.gap.store(gap_word(d.gap_ns), Ordering::Relaxed);
    r.datagrams.store(d.shape.datagrams, Ordering::Relaxed);
    r.slots.store(d.shape.slots, Ordering::Relaxed);
    r.slot_max.store(d.shape.slot_max, Ordering::Relaxed);
    r.capped.store(u64::from(d.shape.capped), Ordering::Relaxed);
    r.read_max_ns.store(d.shape.read_max_ns, Ordering::Relaxed);
    r.slow_reads.store(d.shape.slow_reads, Ordering::Relaxed);
}

#[cfg(test)]
mod tests;
