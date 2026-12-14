// SPDX-License-Identifier: MIT OR Apache-2.0

//! The playback trouble watch (dstack #600): which counter rose when.
//!
//! The status line every 10 s carries the totals only (underruns,
//! re-centres, output gaps). On mbc (14.12.2026) 86 ten-second windows
//! had a rise and nothing in the log said what came with it, so the cause
//! could not be told from the log: a held output callback, a pull that
//! started again, an excess skip, a converter refusal. The main thread
//! looks every tick (250 ms) and logs one line with each counter's rise
//! since the last line, at most once a second, so a storm costs one line
//! a second and a single event shows within a tick.

/// The least time between two trouble lines, ms.
pub const MIN_APART_MS: u64 = 1000;

/// The counters the watch follows (lifetime totals).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// The FIFO could not serve the converter (a refill follows).
    pub underruns: u64,
    /// Excess skips back to the target.
    pub recentres: u64,
    /// Re-primes after the producer's schedule moved.
    pub resyncs: u64,
    /// Producer frames dropped on a full FIFO.
    pub overflows: u64,
    /// Blocks played as silence because the converter refused them.
    pub convert_errors: u64,
    /// The output's own gaps (a callback held past its buffer).
    pub output_gaps: u64,
    /// The RX pull started again at now (a gap past the FIFO, a clock
    /// step).
    pub pull_restarts: u64,
}

impl Counts {
    /// The rise from `before` to `self`, counter by counter; `None` when a
    /// counter went back (a new player: no rise can be told).
    fn since(&self, before: &Counts) -> Option<Counts> {
        Some(Counts {
            underruns: self.underruns.checked_sub(before.underruns)?,
            recentres: self.recentres.checked_sub(before.recentres)?,
            resyncs: self.resyncs.checked_sub(before.resyncs)?,
            overflows: self.overflows.checked_sub(before.overflows)?,
            convert_errors: self.convert_errors.checked_sub(before.convert_errors)?,
            output_gaps: self.output_gaps.checked_sub(before.output_gaps)?,
            pull_restarts: self.pull_restarts.checked_sub(before.pull_restarts)?,
        })
    }

    /// Whether any counter is above 0.
    pub fn any(&self) -> bool {
        *self != Counts::default()
    }
}

/// The watch: the counts at its last line and when that was.
#[derive(Debug)]
pub struct Watch {
    logged: Counts,
    logged_at_ms: Option<u64>,
}

impl Watch {
    /// A watch whose first rise counts from `start`.
    pub fn new(start: Counts) -> Self {
        Watch {
            logged: start,
            logged_at_ms: None,
        }
    }

    /// The look at `now_ms` with the counts `now`: the rise since the last
    /// line when something rose and [`MIN_APART_MS`] passed since that line
    /// (the rise then covers every look in between). A counter that went
    /// back starts the watch again from `now` and reports nothing.
    pub fn look(&mut self, now: Counts, now_ms: u64) -> Option<Counts> {
        let Some(rise) = now.since(&self.logged) else {
            self.logged = now;
            return None;
        };
        if !rise.any() {
            return None;
        }
        if let Some(at) = self.logged_at_ms
            && now_ms.saturating_sub(at) < MIN_APART_MS
        {
            return None;
        }
        self.logged = now;
        self.logged_at_ms = Some(now_ms);
        Some(rise)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(underruns: u64, recentres: u64, output_gaps: u64) -> Counts {
        Counts {
            underruns,
            recentres,
            output_gaps,
            ..Counts::default()
        }
    }

    #[test]
    fn nothing_rose_logs_nothing() {
        let mut w = Watch::new(counts(5, 5, 2));
        assert_eq!(w.look(counts(5, 5, 2), 0), None);
        assert_eq!(w.look(counts(5, 5, 2), 10_000), None);
    }

    #[test]
    fn a_rise_is_logged_with_each_counter_s_own_rise() {
        let mut w = Watch::new(counts(124, 122, 63));
        let start = Counts {
            pull_restarts: 3,
            resyncs: 1,
            overflows: 7,
            convert_errors: 0,
            ..counts(124, 122, 63)
        };
        let mut w2 = Watch::new(start);
        let now = Counts {
            pull_restarts: 4,
            resyncs: 3,
            overflows: 10,
            convert_errors: 2,
            ..counts(125, 124, 64)
        };
        assert_eq!(
            w2.look(now, 250),
            Some(Counts {
                underruns: 1,
                recentres: 2,
                resyncs: 2,
                overflows: 3,
                convert_errors: 2,
                output_gaps: 1,
                pull_restarts: 1,
            })
        );
        assert_eq!(w.look(counts(125, 122, 63), 250), Some(counts(1, 0, 0)));
    }

    #[test]
    fn a_second_rise_within_a_second_waits_and_is_then_logged_with_the_first_rest() {
        let mut w = Watch::new(counts(0, 0, 0));
        assert_eq!(w.look(counts(1, 0, 0), 1_000), Some(counts(1, 0, 0)));
        // 250 ms and 999 ms after the line: held back.
        assert_eq!(w.look(counts(2, 1, 0), 1_250), None);
        assert_eq!(w.look(counts(3, 1, 1), 1_999), None);
        // A second after the line: everything since it, at once.
        assert_eq!(w.look(counts(3, 1, 1), 2_000), Some(counts(2, 1, 1)));
        // Nothing rose since: quiet, however long.
        assert_eq!(w.look(counts(3, 1, 1), 60_000), None);
    }

    #[test]
    fn the_first_rise_is_logged_at_once_whatever_the_clock_reads() {
        let mut w = Watch::new(counts(0, 0, 0));
        assert_eq!(w.look(counts(0, 0, 1), 0), Some(counts(0, 0, 1)));
    }

    #[test]
    fn a_counter_that_went_back_starts_the_watch_again_without_a_line() {
        let mut w = Watch::new(counts(10, 10, 10));
        // A new player: its counts start at 0.
        assert_eq!(w.look(counts(0, 0, 0), 5_000), None);
        // Its first rise counts from there.
        assert_eq!(w.look(counts(1, 1, 0), 5_250), Some(counts(1, 1, 0)));
    }

    #[test]
    fn any_tells_a_zero_rise_from_one_counter_up() {
        assert!(!Counts::default().any());
        for c in [
            Counts {
                underruns: 1,
                ..Counts::default()
            },
            Counts {
                recentres: 1,
                ..Counts::default()
            },
            Counts {
                resyncs: 1,
                ..Counts::default()
            },
            Counts {
                overflows: 1,
                ..Counts::default()
            },
            Counts {
                convert_errors: 1,
                ..Counts::default()
            },
            Counts {
                output_gaps: 1,
                ..Counts::default()
            },
            Counts {
                pull_restarts: 1,
                ..Counts::default()
            },
        ] {
            assert!(c.any(), "{c:?}");
        }
    }
}
