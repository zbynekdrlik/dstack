// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! What a taped device lost, over all its starts, and whether its sound
//! comes ([`super::Taped`]). The device's own counts begin at 0 with every
//! start, know nothing of the time without a device, and stop two seconds
//! after the last packet.

use std::time::{Duration, Instant};

use dstack::media::rx::{MAX_FLOWS, RxShared};

use super::RATE;

/// A channel that brings nothing for so long no longer comes.
const SILENCE: Duration = Duration::from_secs(2);
/// When nothing at all passes in the device for so long, no sound comes,
/// and the device does not count that.
const STILL: Duration = Duration::from_secs(1);

/// The counts of a [`super::Taped`] device since it was made, over every
/// start of the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    /// Dante packets received.
    pub packets: u64,
    /// Samples missing, in the tape's rate (48 kHz): never received, and
    /// all of the time in which nothing came or no device ran (from one
    /// second on), since the first sound. The channel that misses more
    /// counts: both come in the same packets.
    pub lost: u64,
    /// How often packets were missing between two that came on a flow, and
    /// one for each device that had sound and went.
    pub gaps: u64,
    /// How often the sound did not go on where it ended on the tape (the
    /// thread was held up longer than the device keeps, 0.34 s at 96 kHz;
    /// a clock or the device's latency was set).
    pub jumps: u64,
}

/// What a [`super::Taped`] device that also sends could not send as it was
/// written, since it was made, over every start of the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sent {
    /// Samples that left as silence, in the tape's rate (48 kHz), because
    /// nothing was written there, or too late, from the first place the app
    /// wrote to on. An app that stops writing is counted on; the time in
    /// which no device ran is not.
    pub silent: u64,
    /// How often the sound did not go on where it was on the tape (a clock
    /// was set).
    pub jumps: u64,
}

/// What one start of a device has counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Run {
    pub packets: u64,
    /// In samples of the network.
    pub lost: u64,
    pub gaps: u64,
}

/// What `rx` counted since its start; how many samples passed on the
/// channel that has the fewest, with sound or without; and each channel's
/// samples with sound.
pub(super) fn of(rx: &RxShared) -> (Run, u64, Vec<u64>) {
    let sides: Vec<_> = rx.rings().iter().map(|ring| ring.counters()).collect();
    let (lost, passed) = of_sides(sides.iter().map(|side| (side.written, side.holes)));
    let mut run = Run {
        lost,
        ..Run::default()
    };
    for flow in (0..MAX_FLOWS).map(|flow| rx.lane(flow)) {
        run.packets += flow.packets;
        run.gaps += flow.gaps;
    }
    (run, passed, sides.iter().map(|side| side.written).collect())
}

/// How many samples are missing, and how many passed on the channel that
/// has the fewest, from the written and the missing ones of each. Both
/// channels come in the same packets, so what is missing is not counted
/// twice.
fn of_sides(sides: impl Iterator<Item = (u64, u64)>) -> (u64, u64) {
    let each = sides.map(|(written, holes)| (holes, written + holes));
    let both = each.reduce(|one, other| (one.0.max(other.0), one.1.min(other.1)));
    both.unwrap_or_default()
}

/// The samples of the tape that were not there: those the device counted
/// at the `rate` of the network, and all of the time it was `still`.
fn lost(counted: u64, rate: u32, still: Duration) -> u64 {
    let samples = u64::from(RATE);
    let still = still.as_millis() as u64 * samples / 1000;
    (counted * samples).div_ceil(u64::from(rate)) + still
}

/// All of it together, one look after another.
#[derive(Default)]
pub(super) struct Tally {
    sum: Sum,
    still: Still,
    watch: Watch,
}

impl Tally {
    /// A look at `now` at a running device ([`of`]), or at none (also once
    /// between two starts, since each counts from 0); the
    /// counts (without the jumps, which are the thread's) and whether the
    /// sound comes.
    pub fn look(
        &mut self,
        device: Option<(Run, u64, Vec<u64>)>,
        rate: u32,
        now: Instant,
    ) -> (Counts, bool) {
        let passed = device.as_ref().map_or(0, |(_, passed, _)| *passed);
        let still = self.still.look(passed, now);
        let written = match device {
            Some((run, _, written)) => {
                self.sum.add(run);
                written
            }
            None => {
                self.sum.gone();
                Vec::new()
            }
        };
        let all = self.sum.all();
        let counts = Counts {
            packets: all.packets,
            lost: lost(all.lost, rate, still),
            gaps: all.gaps,
            jumps: 0,
        };
        (counts, self.watch.look(written, now))
    }
}

/// The time in which nothing at all came, since the first sound. The device
/// counts what is missing only between what comes, and for two seconds
/// after it: then it asks for the sound anew. While it starts again it is
/// not there.
#[derive(Default)]
struct Still {
    /// How much had passed, and when that was so first.
    last: Option<(u64, Instant)>,
    /// The time of all that is over, and of the one that goes on.
    over: Duration,
    lasts: Duration,
}

impl Still {
    /// `passed` is 0 without a device.
    fn look(&mut self, passed: u64, now: Instant) -> Duration {
        match self.last {
            Some((before, then)) if passed == 0 || passed == before => {
                let since = now.duration_since(then);
                if since >= STILL {
                    self.lasts = since;
                }
            }
            None if passed == 0 => {}
            _ => {
                self.over += std::mem::take(&mut self.lasts);
                self.last = Some((passed, now));
            }
        }
        self.over + self.lasts
    }
}

/// The counts of all starts, one after another. Each counts from 0.
#[derive(Default)]
struct Sum {
    before: Run,
    now: Run,
}

impl Sum {
    fn add(&mut self, now: Run) {
        self.now = now;
    }

    /// There is no device: the next one counts from 0.
    fn gone(&mut self) {
        let had_sound = self.now.packets > 0;
        self.before = self.all();
        self.before.gaps += u64::from(had_sound);
        self.now = Run::default();
    }

    fn all(&self) -> Run {
        let (before, now) = (self.before, self.now);
        Run {
            packets: before.packets + now.packets,
            lost: before.lost + now.lost,
            gaps: before.gaps + now.gaps,
        }
    }
}

/// Whether the counts of all channels go up.
#[derive(Default)]
struct Watch {
    /// The counts, and when all of them had gone up.
    last: Option<(Vec<u64>, Instant)>,
    comes: bool,
}

impl Watch {
    fn look(&mut self, written: Vec<u64>, now: Instant) -> bool {
        let (counts, since) = self.last.get_or_insert_with(|| (written.clone(), now));
        if written.len() != counts.len() {
            // A device came, or went: what it counts from now on.
            *counts = written.clone();
        }
        if !written.is_empty() && written.iter().zip(&*counts).all(|(n, m)| n > m) {
            self.comes = true;
            self.last = Some((written, now));
        } else if now.duration_since(*since) >= SILENCE {
            self.comes = false;
            // A device that began anew counts from 0.
            *counts = written;
        }
        self.comes
    }
}

#[cfg(test)]
mod tests;
