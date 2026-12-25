// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! How long the pump's thread was ready and not run (dstack #526): the
//! kernel's own count of a thread's waits for a CPU, read by the pump watch
//! and never by the pump thread.
//!
//! A sleep that returned late ([`super::oversleep_ns`]) has two very
//! different causes: the thread was woken and other work held its CPU
//! (starved), or it was woken late (a kernel lock, a CPU with its
//! interrupts off, which holds the timer itself). This count grows only in
//! the first. Read its growth by size beside a large oversleep:
//!
//! - close to it: starved. The count runs from the wake-up to the CPU, the
//!   oversleep from the timer's target to the clock read after the sleep, so
//!   the growth of one starved wake is a little SMALLER (about 60 us on
//!   dev1, 76 of 76 wakes): never read "under" as "not starved";
//! - a small part of it: not starved, woken late;
//! - in between: both.
//!
//! Reads further apart than [`APART_NS`] give no growth (dstack #686): the
//! sum of minutes of short waits reads like one long starvation.
//!
//! A growth is a whole tick's, the ordinary short waits too (about 15 ms in
//! 250 ms on a busy box), so beside a small oversleep it says nothing about
//! the wake.
//!
//! Linux only: elsewhere no thread is named and nothing is read.

/// The calling thread's id as `/proc/self/task` names it; 0 where there is
/// none (off Linux).
pub fn thread() -> u32 {
    std::fs::read_link("/proc/thread-self")
        .ok()
        .and_then(|link| link.file_name()?.to_str()?.parse().ok())
        .unwrap_or(0)
}

/// The time `thread` of this process was ready and not run since its start,
/// ns; `None` where the kernel does not say (off Linux, an ended thread, a
/// kernel that does not count).
pub fn wait_ns(thread: u32) -> Option<u64> {
    waited(&std::fs::read_to_string(format!("/proc/self/task/{thread}/schedstat")).ok()?)
}

/// The wait in a `schedstat` line: its second number (the time run, the
/// time waited for a CPU, the times run). `None` when it says the thread
/// never ran: a kernel with the count switched off prints zeros.
pub fn waited(schedstat: &str) -> Option<u64> {
    let mut words = schedstat.split_whitespace().skip(1);
    let wait = words.next()?.parse().ok()?;
    let ran: u64 = words.next()?.parse().ok()?;
    (ran > 0).then_some(wait)
}

/// The furthest two reads may lie apart for their growth to count: four of
/// the daemon's ticks.
pub const APART_NS: u64 = 1_000_000_000;

/// The largest growth of a thread's wait between two reads, since the last
/// [`RunWait::take`].
#[derive(Debug, Default)]
pub struct RunWait {
    /// When the count was last read, and the count.
    seen: Option<(u64, u64)>,
    peak: Option<u64>,
}

impl RunWait {
    pub const fn new() -> Self {
        RunWait {
            seen: None,
            peak: None,
        }
    }

    /// A read of the count at `now_ns`: its growth since the read before is
    /// a new peak when larger. After an unread one (`None`), or one more
    /// than [`APART_NS`] ago, the read is a first.
    pub fn read(&mut self, now_ns: u64, wait_ns: Option<u64>) {
        if let (Some(now), Some((at, seen))) = (wait_ns, self.seen)
            && now_ns.saturating_sub(at) <= APART_NS
        {
            self.peak = self.peak.max(Some(now.saturating_sub(seen)));
        }
        self.seen = wait_ns.map(|w| (now_ns, w));
    }

    /// The peak since the last call, whole µs, and a fresh start for the
    /// next; `None` when no growth was read.
    pub fn take(&mut self) -> Option<u64> {
        self.peak.take().map(|ns| ns / 1_000)
    }
}

#[cfg(test)]
mod tests;
