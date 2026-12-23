// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! One pump drain's shape (dstack #526): what the drain read and how its
//! reads went, for the pump watch's worst drain of each second
//! ([`crate::stream::split::worst`]). The pump's [`super::Intake::drain`]
//! fills it, timing each `recv` with two [`Instant`] reads (no allocation,
//! no lock, no log, no thread CPU read).

use std::time::Instant;

/// A single read over this long, ns, counts as slow
/// ([`DrainShape::slow_reads`]): 100 us, about 50 times a datagram's usual
/// read on dev1 (dstack #354: about 2 us a datagram).
pub const SLOW_READ_NS: u64 = 100_000;

/// What one drain read (dstack #526): its datagrams, the slots it read,
/// the most datagrams from one slot and whether that slot's read reached
/// its bound ([`super::PUMP_DRAIN`] datagrams, an app's a whole ring of
/// 4-frame packets), and its reads' longest time and how
/// many were slow ([`SLOW_READ_NS`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DrainShape {
    /// The datagrams it read, every one ([`super::Intake::datagrams`]).
    pub datagrams: u64,
    /// The slots it read (every slot with a flow and a socket to read).
    pub slots: u64,
    /// The most datagrams it read from one slot. A new flow's slot is
    /// emptied first (up to [`super::PUMP_DRAIN`]) and then read (up to
    /// the drain's bound), so its count can pass the bound.
    pub slot_max: u64,
    /// That slot's emptying or read reached its bound, so more may wait (the first slot of the largest count).
    pub capped: bool,
    /// Its longest single `recv` call, ns (the last one, that found the
    /// socket empty, included).
    pub read_max_ns: u64,
    /// Its `recv` calls over [`SLOW_READ_NS`].
    pub slow_reads: u64,
}

impl DrainShape {
    /// Runs one read and notes its time ([`DrainShape::noted`]).
    pub(crate) fn time<R>(&mut self, read: impl FnOnce() -> R) -> R {
        let began = Instant::now();
        let got = read();
        self.noted(u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX));
        got
    }

    /// A read that took `ns`: the longest kept, a slow one counted.
    pub(crate) fn noted(&mut self, ns: u64) {
        self.read_max_ns = self.read_max_ns.max(ns);
        if slow(ns) {
            self.slow_reads += 1;
        }
    }

    /// A slot read `datagrams`, stopping at its cap when `capped`: counted,
    /// the largest kept with its cap (a tie keeps the first).
    pub(crate) fn slot(&mut self, datagrams: u64, capped: bool) {
        self.slots += 1;
        if datagrams > self.slot_max {
            self.slot_max = datagrams;
            self.capped = capped;
        }
    }
}

/// Whether a read that took `ns` was slow: over [`SLOW_READ_NS`].
pub(crate) fn slow(ns: u64) -> bool {
    ns > SLOW_READ_NS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_over_100_us_is_slow() {
        assert!(!slow(SLOW_READ_NS));
        assert!(slow(SLOW_READ_NS + 1));
        assert!(!slow(0));
    }

    #[test]
    fn the_longest_read_is_kept_and_the_slow_ones_counted() {
        let mut s = DrainShape::default();
        s.noted(2_000);
        s.noted(SLOW_READ_NS + 1);
        s.noted(150_000);
        s.noted(SLOW_READ_NS);
        s.noted(40_000);
        assert_eq!((s.read_max_ns, s.slow_reads), (150_000, 2));
    }

    #[test]
    fn a_timed_read_returns_its_value_and_notes_its_time() {
        let mut s = DrainShape::default();
        let outer = Instant::now();
        let got = s.time(|| {
            std::thread::sleep(std::time::Duration::from_micros(300));
            7
        });
        let bound = u64::try_from(outer.elapsed().as_nanos()).unwrap();
        assert_eq!(got, 7);
        assert!(s.read_max_ns >= 300_000, "{s:?}");
        assert!(s.read_max_ns <= bound, "{s:?} within {bound}");
        assert_eq!(s.slow_reads, 1);
    }

    #[test]
    fn the_largest_slot_keeps_its_own_cap_and_a_tie_keeps_the_first() {
        let mut s = DrainShape::default();
        s.slot(3, false);
        s.slot(512, true);
        s.slot(512, false);
        s.slot(40, false);
        assert_eq!((s.slots, s.slot_max, s.capped), (4, 512, true));
        let mut s = DrainShape::default();
        s.slot(0, false);
        assert_eq!((s.slots, s.slot_max, s.capped), (1, 0, false));
        s.slot(9, false);
        s.slot(2, true);
        assert_eq!((s.slots, s.slot_max, s.capped), (3, 9, false));
    }
}
