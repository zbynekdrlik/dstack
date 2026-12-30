// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Sends what an app writes on a tape, each sample at its place (dstack
//! #728): the way out of [`super::Taped`], as [`super::stylus`] is its way
//! in.
//!
//! The tape has a lock, and the device's TX thread waits for none. So the
//! tape's own thread takes the sound ([`Head::turn`]), converts it to the
//! network's rate and lays it ahead of its time into two rings, at the
//! stamps it leaves with; the TX thread only reads them there ([`Lane`]).

use std::sync::{Arc, OnceLock};

use dstack::clock::to_samples;
use dstack::device::DeviceConfig;
use dstack::media::ring::{Ring, SLOTS};
use dstack::media::rx::RxShared;
use dstack::media::tx::ns_of;
use dstack::stream::{Timing, quantize, to_f64};
use dstack_audio_io::{Block, Process};
use dstack_resample::{ConvertError, Converter, Fixed};
use tracing::{info, warn};

use super::counts::Sent;
use super::stylus::NEAR;
use super::{LENGTH, RATE, Tape, place};
use crate::bridge::TxProcess;

/// How many places are converted at once.
const PIECE: usize = 64;
/// Sound that is written so long before its place, ns, is taken at once: a
/// thread held up for as long then changes nothing.
const AHEAD_NS: u64 = 200_000_000;
/// Until so long before the TX thread reads a place, ns, the app may still
/// write it: a few turns of the tape's thread.
const WAITS_NS: u64 = 20_000_000;
/// Sound that begins (anew) begins so long after what the TX thread may
/// read next, ns.
const CLEAR_NS: u64 = 2_000_000;

/// The sound of the TX channels by the stamp it leaves with.
type Rings = Arc<[Ring; 2]>;

/// The tape's thread's side, new for every start of the device.
pub(super) struct Head {
    rings: Rings,
    converter: Converter,
    rate: u32,
    /// How far from now the TX thread reads at most, how long the app's
    /// sound is waited for, and how early it is taken, samples of the
    /// network.
    reads: u64,
    waits: u64,
    ahead: u64,
    next: Option<Next>,
    /// The first stamp laid down since the sound began (anew): what comes
    /// before it only fills the converter.
    from: u64,
    /// Whether the app's sound was seen (and told).
    seen: bool,
    /// One piece before the converter and after it: all of the left
    /// channel, then all of the right one.
    ours: Vec<f64>,
    network: Vec<f64>,
    samples: Vec<i32>,
}

/// Where the sound goes on.
#[derive(Clone, Copy)]
struct Next {
    /// The place on the tape.
    place: u64,
    /// The stamp of what the converter gives next.
    stamp: u64,
}

impl Head {
    /// For the device `config`, and what its TX thread runs.
    pub fn new(config: &DeviceConfig) -> Result<(Self, Lane), ConvertError> {
        let rate = config.sample_rate;
        let converter = Converter::new(RATE, rate, 2, PIECE, Fixed::Input)?;
        let made = converter.output_frames_max();
        let rings: Rings = Arc::new([Ring::new(), Ring::new()]);
        // The pump takes no sound here, so it hands none over early.
        let timing = Timing {
            leads: false,
            ..Timing::of(config)
        };
        let reads = timing.block + timing.margin;
        let head = Self {
            rings: Arc::clone(&rings),
            rate,
            reads,
            waits: reads + to_samples(WAITS_NS, rate),
            ahead: reads + to_samples(AHEAD_NS, rate),
            next: None,
            from: 0,
            seen: false,
            ours: vec![0.0; 2 * PIECE],
            network: vec![0.0; 2 * made],
            samples: vec![0; made],
            converter,
        };
        let lane = Lane {
            rings,
            timing,
            device: Arc::default(),
            samples: vec![0; config.block as usize],
        };
        Ok((head, lane))
    }

    /// Lays down what is due and what the app has written further on.
    /// `clocks` is the media clock and the computer's at one moment, ns;
    /// without them nothing new is known of any place.
    pub fn turn(&mut self, tape: &Tape, clocks: Option<(u64, i64)>, sent: &mut Sent) {
        let Some((media, wall)) = clocks else { return };
        if Arc::strong_count(&self.rings) == 1 {
            // The device ended and its lane with it: nothing is sent.
            return;
        }
        let now = to_samples(media, self.rate);
        // The converter's sound is a little late: what goes in now comes
        // out so many stamps on.
        let delay = self.converter.delay_frames() as u64;
        let rate = self.rate;
        let due = |stamp: u64| {
            let leaves = ns_of(stamp + delay, rate) as i64 - media as i64;
            place(wall.saturating_add(leaves))
        };
        let begins = now + self.reads + to_samples(CLEAR_NS, rate);
        let goes_on = self.next.filter(|next| {
            let time = due(next.stamp).abs_diff(next.place) <= NEAR;
            let late = at_ours(begins.saturating_sub(next.stamp), rate);
            let early = next.stamp > now + self.ahead + self.network.len() as u64;
            let held_up = next.stamp < now + self.reads;
            if time && !early && !held_up {
                return true;
            }
            if !tape.has(next.place) {
                // The app has written nothing that could be missed.
            } else if time && !early && late < LENGTH {
                // The thread was held up for longer than was laid down.
                sent.silent += late;
            } else {
                warn!("dlink tape: a clock was set, the sound that is sent jumps");
                sent.jumps += 1;
            }
            false
        });
        let mut next = goes_on.unwrap_or_else(|| {
            // Laid down anew by its time, over what lies there: first what
            // the converter needs from before it.
            self.converter.reset();
            self.from = begins;
            let stamp = begins.saturating_sub(2 * delay);
            Next {
                place: due(stamp),
                stamp,
            }
        });
        while next.stamp < now + self.ahead {
            // The last moment for this piece.
            let last = next.stamp < now + self.waits + self.network.len() as u64 / 2;
            let Some(cut) = tape.cut(next.place, &mut self.ours, last) else {
                break;
            };
            if cut.written > 0 && !self.seen {
                info!("dlink tape: the app's sound is sent");
                self.seen = true;
            }
            let (made, after) = self.lay(next.stamp);
            if next.stamp >= self.from && tape.has(next.place) {
                // What was read before it was laid down left as silence too.
                sent.silent += cut.missing.max(at_ours(after, rate));
            }
            next = Next {
                place: next.place + PIECE as u64,
                stamp: next.stamp + made,
            };
        }
        self.next = Some(next);
    }

    /// Converts the piece and lays it down from `stamp` on, but nothing
    /// before [`Head::from`]; how long it is, and how much of it the TX
    /// thread had already read.
    fn lay(&mut self, stamp: u64) -> (u64, u64) {
        let room = self.samples.len();
        let made = (self.converter).process(&self.ours, PIECE, &mut self.network, room);
        let (_, count) = made.expect("the buffers are as long as the converter wants them");
        let skip = (self.from.saturating_sub(stamp) as usize).min(count);
        let mut after = 0;
        for (ring, side) in self.rings.iter().zip(self.network.chunks_exact(room)) {
            for (sample, &level) in self.samples.iter_mut().zip(&side[skip..count]) {
                *sample = quantize(level, 32);
            }
            after = ring.put_at(stamp + skip as u64, &self.samples[..count - skip]);
        }
        (count as u64, after as u64)
    }
}

/// So many samples of the network as samples of the tape.
fn at_ours(samples: u64, rate: u32) -> u64 {
    samples * u64::from(RATE) / u64::from(rate)
}

/// The TX thread's side: the sound that lies at the stamps of its block.
/// Neither lock nor system call nor allocation.
pub(super) struct Lane {
    rings: Rings,
    timing: Timing,
    /// The running device, whose latency a controller may set: the stamps
    /// follow it.
    device: Arc<OnceLock<Arc<RxShared>>>,
    samples: Vec<i32>,
}

impl Lane {
    /// Where the device goes once it runs.
    pub fn device(&self) -> Arc<OnceLock<Arc<RxShared>>> {
        Arc::clone(&self.device)
    }
}

impl TxProcess for Lane {
    fn outputs(&self) -> usize {
        self.rings.len()
    }
}

impl Process for Lane {
    fn process(&mut self, block: &mut Block<'_>) {
        let Some(start) = block.start() else { return };
        if let Some(latency) = self.device.get().and_then(|device| device.playout()) {
            self.timing.playout = latency;
        }
        let stamp = start + self.timing.offset();
        for (side, ring) in self.rings.iter().enumerate() {
            let room = self.samples.len();
            let pieces = block.output(side).chunks_mut(room);
            for (from, out) in (stamp..).step_by(room).zip(pieces) {
                let samples = &mut self.samples[..out.len()];
                ring.read_at(from, samples);
                for (out, &sample) in out.iter_mut().zip(&*samples) {
                    *out = to_f64(sample);
                }
            }
        }
    }
}

// What is laid ahead fits the rings at every rate a device runs at.
const _: () = assert!(192 * (AHEAD_NS / 1_000_000) + 192 * 100 < SLOTS as u64);

#[cfg(test)]
mod tests;
