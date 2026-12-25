// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! How long the pump's thread was ready and not run (dstack #526): the
//! kernel's own count of a thread's waits for a CPU, read by the pump watch
//! and never by the pump thread.
//!
//! A sleep that returned late ([`super::oversleep_ns`]) has two very
//! different causes: the thread was woken and other work held its CPUs
//! (starved), or it was not woken at all (a kernel lock, a CPU with its
//! interrupts off). The growth of this count over the ticks of a second
//! tells them apart: under the oversleep, the thread was not starved. A
//! tick's growth holds all of its waits, the ordinary short ones too, so a
//! growth at or over the oversleep makes starvation likely, not certain.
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
/// ns; `None` where the kernel does not say (off Linux, an ended thread).
pub fn wait_ns(thread: u32) -> Option<u64> {
    waited(&std::fs::read_to_string(format!("/proc/self/task/{thread}/schedstat")).ok()?)
}

/// The wait in a `schedstat` line: its second number (the time run, the
/// time waited for a CPU, the times run).
pub fn waited(schedstat: &str) -> Option<u64> {
    schedstat.split_whitespace().nth(1)?.parse().ok()
}

/// The largest growth of a thread's wait between two reads, since the last
/// [`RunWait::take`].
#[derive(Debug, Default)]
pub struct RunWait {
    seen: Option<u64>,
    peak: Option<u64>,
}

impl RunWait {
    pub const fn new() -> Self {
        RunWait {
            seen: None,
            peak: None,
        }
    }

    /// A read of the count: its growth since the read before is a new peak
    /// when larger. After an unread one (`None`) the next read is a first.
    pub fn read(&mut self, wait_ns: Option<u64>) {
        if let (Some(now), Some(seen)) = (wait_ns, self.seen) {
            self.peak = self.peak.max(Some(now.saturating_sub(seen)));
        }
        self.seen = wait_ns;
    }

    /// The peak since the last call, whole µs, and a fresh start for the
    /// next; `None` when no growth was read.
    pub fn take(&mut self) -> Option<u64> {
        self.peak.take().map(|ns| ns / 1_000)
    }
}

#[cfg(test)]
mod tests;
