// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Received sound laid down by its time (dstack #720, out of vswitcher for
//! streamer): for an app that cuts sound to pictures or files and needs to
//! know which moment each sample belongs to, not to play it on a clock of
//! its own ([`crate::bridge::Player`]).
//!
//! [`Taped`] is a [`crate::Kept`] device with two RX channels. A thread of
//! its own pulls them every 5 ms ([`crate::bridge::RxPull`]), converts them
//! to 48 kHz whatever the network's rate, and writes them on a [`Tape`]: the
//! last ten seconds, left and right, by the place in samples since 1970 on
//! the computer's clock. The place of a sample is the time it is to be
//! heard, its stamp plus the device's latency, with the delay of the
//! converter and of the pull taken out. So the same sound has the same
//! place after every restart, to a sample or two, as long as the computer's
//! clock keeps to the network's (dsync).
//!
//! Sound stays in one piece while its time is no more than 2 ms off (a
//! clock that is steered, or set by so little): its place is then that much
//! off until it is further. Further off, and whenever the device's latency
//! was set anew, it goes on at its time, counted as a jump.
//!
//! Such a device can send too ([`Taped::start_both`], dstack #728): the app
//! writes its sound on a second [`Tape`], and each sample leaves at its
//! place, whatever the network's rate; a receiver hears it its own latency
//! later. Write it 0.1 s or more ahead. What is written is taken at once,
//! up to 0.2 s ahead, and cannot be changed any more. What is not written
//! in time leaves as silence ([`Sent`]): 30 ms before its place, and the
//! device's work margin and block, together some 40 ms unless
//! [`crate::Config::work_margin_ns`] says more.
//!
//! ```no_run
//! use std::sync::Arc;
//! use dlink::tape::{Tape, Taped, place};
//! use dlink::{Config, Place};
//!
//! let config = Config::new("streamer", "/var/lib/streamer/dlink.toml")
//!     .rx(["In L", "In R"])
//!     .network_rate(96_000);
//! let tape = Arc::new(Tape::default());
//! let sound = Taped::start(config, Place::Iface("eth0.70".into()), Arc::clone(&tape)).unwrap();
//! // The sound of a picture that began at this time, ns since 1970.
//! let from = place(1_800_000_000_033_333_300);
//! if tape.reaches(from + 1600) {
//!     let frames = tape.read(from, 1600);
//! }
//! println!("{:?}, comes: {}", sound.counts(), sound.comes());
//! ```

use std::sync::{Mutex, MutexGuard, PoisonError};

mod counts;
mod device;
mod head;
mod stylus;

pub use counts::{Counts, Sent};
pub use device::Taped;

/// Samples of a channel in a second of the tape.
pub const RATE: u32 = 48_000;
/// How many places a [`Tape`] keeps: ten seconds.
pub const LENGTH: u64 = 10 * RATE as u64;

/// Left and right, between -1 and 1.
pub type Frame = [f32; 2];

/// The sound of the last ten seconds by its time. Places are counted in
/// samples since 1970 ([`place`]). One that nobody wrote to is silent.
pub struct Tape(Mutex<Loop>);

struct Loop {
    /// Place `p` is at `p % LENGTH`, `None` where nobody wrote.
    frames: Vec<Option<Frame>>,
    /// The place of the first sound, once there is one.
    begin: Option<u64>,
    /// The place after the last one written.
    end: u64,
}

impl Default for Tape {
    fn default() -> Self {
        Self(Mutex::new(Loop {
            frames: vec![None; LENGTH as usize],
            begin: None,
            end: 0,
        }))
    }
}

impl std::fmt::Debug for Tape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tape")
            .field("end", &held(&self.0).end)
            .finish_non_exhaustive()
    }
}

/// The place on the tape of a time in ns since 1970, the nearest one (0
/// before 1970).
pub fn place(ns: i64) -> u64 {
    u64::try_from(length(ns)).unwrap_or(0)
}

/// How many places so many ns are, to the nearest one.
pub fn length(ns: i64) -> i64 {
    let samples = i128::from(ns) * i128::from(RATE);
    // It is less than what it is made from.
    (samples + 500_000_000).div_euclid(1_000_000_000) as i64
}

impl Tape {
    /// Writes `frames` from the place `at` on, and there the tape ends:
    /// what was on it further on (before the clock was set back) is gone.
    /// Places skipped since the last write are silent. A write ten seconds
    /// or more from the end of the last one (the first sound, a clock that
    /// was set) begins a new tape.
    pub fn write(&self, at: u64, frames: &[Frame]) {
        let tape = &mut *held(&self.0);
        if at.abs_diff(tape.end) >= LENGTH {
            tape.frames.fill(None);
            (tape.begin, tape.end) = (Some(at), at);
        }
        for silent in tape.end..at {
            tape.frames[index(silent)] = None;
        }
        for (place, frame) in (at..).zip(frames) {
            tape.frames[index(place)] = Some(*frame);
        }
        let end = at + frames.len() as u64;
        for gone in end..tape.end {
            tape.frames[index(gone)] = None;
        }
        tape.end = end;
    }

    /// Whether the sound has come up to this place (excluded): what is
    /// before it changes only when the sound jumps back ([`Counts::jumps`]).
    pub fn reaches(&self, place: u64) -> bool {
        held(&self.0).end >= place
    }

    /// All that came from this place on, and the place after it, where the
    /// next call goes on. A place ten seconds or more from the end gives
    /// nothing and the end.
    pub fn since(&self, place: u64) -> (Vec<Frame>, u64) {
        let tape = held(&self.0);
        let from = match tape.end.abs_diff(place) < LENGTH {
            true => place,
            false => tape.end,
        };
        let frames = (from..tape.end).map(|place| tape.frames[index(place)].unwrap_or_default());
        (frames.collect(), tape.end)
    }

    /// The sound of `count` places from this one on, silent where nothing
    /// came (yet) or it is no longer kept.
    pub fn read(&self, from: u64, count: usize) -> Vec<Frame> {
        let tape = held(&self.0);
        let kept = tape.end.saturating_sub(LENGTH)..tape.end;
        let places = (from..).take(count);
        places
            .map(|place| match kept.contains(&place) {
                true => tape.frames[index(place)].unwrap_or_default(),
                false => [0.0; 2],
            })
            .collect()
    }
}

/// What [`Tape::cut`] found in a piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cut {
    /// Places with sound.
    written: u64,
    /// Places without, since the tape's first sound.
    missing: u64,
}

impl Tape {
    /// The piece from the place `from` on into `out`, all of the left
    /// channel and then all of the right one, silent where nothing is.
    /// `None` when the tape has not come up to its end yet, unless it is
    /// the `last` moment.
    fn cut(&self, from: u64, out: &mut [f64], last: bool) -> Option<Cut> {
        let tape = held(&self.0);
        let (left, right) = out.split_at_mut(out.len() / 2);
        if tape.end < from + left.len() as u64 && !last {
            return None;
        }
        let kept = tape.end.saturating_sub(LENGTH)..tape.end;
        let mut cut = Cut {
            written: 0,
            missing: 0,
        };
        for ((place, left), right) in (from..).zip(left).zip(right) {
            let frame = tape.frames[index(place)].filter(|_| kept.contains(&place));
            if frame.is_some() {
                cut.written += 1;
            } else if tape.has(place) {
                cut.missing += 1;
            }
            [*left, *right] = frame.unwrap_or_default().map(f64::from);
        }
        Some(cut)
    }

    /// Whether the tape's first sound is no later than this place.
    fn has(&self, place: u64) -> bool {
        held(&self.0).has(place)
    }
}

impl Loop {
    fn has(&self, place: u64) -> bool {
        self.begin.is_some_and(|begin| begin <= place)
    }
}

fn index(place: u64) -> usize {
    (place % LENGTH) as usize
}

/// The lock, also after a thread that held it panicked: every state behind
/// one here is whole between two statements.
fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
