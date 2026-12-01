// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Each lost run of a flow slot, one by one (dstack #524): its start on the
//! flow's media timeline and its frames, for the once-a-second loss warning
//! (`media::late::RxWatch`), so a burst's shape (its runs, their lengths and
//! spacing) can be read from the log and lined up with the NIC's counters
//! and the sender. The counts (`gaps`, `gap_frames`) keep the totals.
//!
//! The slot's one writer (the pump, the app's pull or the RX thread,
//! claimed once, dstack #326) records each run into a fixed ring of
//! [`RUNS`] entries of atomics: no lock, no allocation, nothing at all
//! while nothing is lost. A seqlock tells a reader which entries it may
//! trust: the writer counts a run `begun` before its stores and `written`
//! after them. Each reader keeps its own position ([`RunsSeen`], dstack
//! #342's rule: never a window a reader empties, which a second reader
//! would steal), reads what came since, and counts as dropped every run it
//! could not read (more than [`RUNS`] since its last look, or written over
//! while it read).
//!
//! Unlike `stream::wake`'s recent wakes (a sequence word per entry, a reader
//! taking the newest few), the counts here are global: a reader that knows
//! where it stopped knows exactly how many runs it missed, which the
//! warning's `lost_runs_dropped` needs.
//!
//! The writer records a lost hole's run BEFORE it adds the hole to the
//! slot's `gaps` (release, `lane::count_lost`); the watch reads `gaps`, then
//! the runs after an acquire fence, so every run whose gap a warning counts
//! is listed in that warning (or counted dropped). A run recorded just after
//! the counts were read waits in the ring for the line that counts its gap.

use std::sync::atomic::{AtomicU64, Ordering, fence};

use super::RxShared;

/// The runs a slot keeps for its readers: at most this many per look (once
/// a second for the warning); older ones are counted as dropped.
pub const RUNS: usize = 32;

/// One lost run: its first frame on the flow's media timeline (samples)
/// and its frames.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Run {
    pub start: u64,
    pub frames: u64,
}

/// A slot's lost runs, written by its one writer.
#[derive(Debug, Default)]
pub(super) struct Runs {
    /// Runs whose stores have begun, and runs whose stores are done.
    begun: AtomicU64,
    written: AtomicU64,
    starts: [AtomicU64; RUNS],
    frames: [AtomicU64; RUNS],
}

/// What a reader read since its last look ([`RxShared::lost_runs`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LostRuns {
    runs: [Run; RUNS],
    len: usize,
    /// Runs lost since the last look that are not listed: more than
    /// [`RUNS`] came, or the writer wrote over them while they were read.
    pub dropped: u64,
}

impl Default for LostRuns {
    fn default() -> Self {
        LostRuns {
            runs: [Run::default(); RUNS],
            len: 0,
            dropped: 0,
        }
    }
}

impl LostRuns {
    /// The runs read, in the order they were given up (a hole pushed out of
    /// a full set can be older than one listed before it).
    pub fn runs(&self) -> &[Run] {
        &self.runs[..self.len]
    }
}

/// A reader's position in a slot's runs: the runs it has looked at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunsSeen(Option<u64>);

impl RunsSeen {
    /// A reader that has not looked yet.
    pub const NONE: RunsSeen = RunsSeen(None);
}

impl Runs {
    /// The writer: one lost run of `frames` from `start`.
    pub(super) fn record(&self, start: u64, frames: u64) {
        // The one writer reads its own count.
        let i = self.written.load(Ordering::Relaxed);
        let at = (i % RUNS as u64) as usize;
        self.begun.store(i + 1, Ordering::Relaxed);
        // A reader that sees any of the stores below sees `begun` too.
        fence(Ordering::Release);
        self.starts[at].store(start, Ordering::Relaxed);
        self.frames[at].store(frames, Ordering::Relaxed);
        self.written.store(i + 1, Ordering::Release);
    }

    /// A reader at `seen`: the runs written since its last look (none at
    /// its first, which only learns where the writer is), `seen` moved on.
    pub(super) fn read(&self, seen: &mut RunsSeen) -> LostRuns {
        let written = self.written.load(Ordering::Acquire);
        let mut out = LostRuns::default();
        let Some(last) = seen.0.replace(written) else {
            return out;
        };
        // A count below the last look (defensive: a watch lives with its
        // device's `RxShared`): a new count from 0, every run of it new.
        let since = if written >= last {
            written - last
        } else {
            written
        };
        let from = written - since.min(RUNS as u64);
        let mut runs = [Run::default(); RUNS];
        for (k, run) in (from..written).zip(runs.iter_mut()) {
            let at = (k % RUNS as u64) as usize;
            *run = Run {
                start: self.starts[at].load(Ordering::Relaxed),
                frames: self.frames[at].load(Ordering::Relaxed),
            };
        }
        fence(Ordering::Acquire);
        // Run k's entry is written over by run k + RUNS: whatever began
        // since may have torn the oldest read (all of them, when the writer
        // went a whole ring past `written` meanwhile).
        let begun = self.begun.load(Ordering::Relaxed);
        let whole = begun.saturating_sub(RUNS as u64).clamp(from, written);
        let kept = written.saturating_sub(whole);
        let skip = (whole - from) as usize;
        out.len = kept as usize;
        out.runs[..out.len].copy_from_slice(&runs[skip..skip + out.len]);
        out.dropped = since - kept;
        out
    }
}

impl RxShared {
    /// Flow slot `slot`'s lost runs since a reader's last look at `seen`
    /// (dstack #524: each run's start and frames; none at the reader's
    /// first look, which only learns), `seen` moved on. Each reader keeps
    /// its own `seen`, so two readers each get every run.
    pub fn lost_runs(&self, slot: usize, seen: &mut RunsSeen) -> LostRuns {
        self.lanes
            .get(slot)
            .map_or_else(LostRuns::default, |l| l.runs.read(seen))
    }
}

#[cfg(test)]
mod tests;
