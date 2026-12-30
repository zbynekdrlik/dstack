// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Writes the samples of the network on the tape: converted to its rate,
//! each at its time ([`super::Taped`]).

use std::sync::Arc;

use dstack_resample::{ConvertError, Converter, Fixed};
use tracing::{info, warn};

use super::{Frame, RATE, Tape, place};
use crate::bridge::Fifo;

/// How many samples of the network are converted at once.
const PIECE: usize = 64;
/// How many of them fit between the device and the tape: as many as one
/// pull can give ([`crate::bridge::pull::reach`]), and what waits for a full piece.
const ROOM: usize = dstack::media::ring::SLOTS / 2 + PIECE;
/// Sound goes on where the last one ended as long as its time is no more
/// than so many places (2 ms) away.
pub(super) const NEAR: u64 = RATE as u64 / 500;

/// The converter and the place it writes at, new for every start of the
/// device.
pub(super) struct Stylus {
    /// What came and is not on the tape yet.
    fifo: Arc<Fifo>,
    converter: Converter,
    needle: Needle,
    /// One piece before the converter and after it: all of the left
    /// channel, then all of the right one.
    network: Vec<f64>,
    ours: Vec<f64>,
    /// What one write makes, kept for its room.
    frames: Vec<Frame>,
}

impl Stylus {
    /// For a network with so many samples in a second.
    pub fn new(rate: u32) -> Result<Self, ConvertError> {
        let converter = Converter::new(rate, RATE, 2, PIECE, Fixed::Input)?;
        Ok(Self {
            fifo: Arc::new(Fifo::new(2, ROOM)),
            needle: Needle::default(),
            network: vec![0.0; 2 * PIECE],
            ours: vec![0.0; 2 * converter.output_frames_max()],
            converter,
            frames: Vec::new(),
        })
    }

    /// Where the device's sound goes in.
    pub fn fifo(&self) -> &Arc<Fifo> {
        &self.fifo
    }

    /// Writes what came. It is to be heard until `heard`, ns since 1970,
    /// with the device's `latency`. Whether the sound jumped.
    pub fn write(&mut self, tape: &Tape, heard: i64, latency: u64) -> bool {
        let room = self.ours.len() / 2;
        self.frames.clear();
        while self.fifo.pop_planar(&mut self.network, PIECE) {
            let made = (self.converter).process(&self.network, PIECE, &mut self.ours, room);
            let (_, count) = made.expect("the buffers are as long as the converter wants them");
            let (left, right) = self.ours.split_at(room);
            let both = left.iter().zip(right).take(count);
            self.frames
                .extend(both.map(|(left, right)| [*left as f32, *right as f32]));
        }
        // The converter is a little behind, and what does not fill a piece
        // waits for the next time.
        let waits = (self.fifo.len() as f64 * self.converter.ratio()).round() as usize;
        let behind = self.converter.delay_frames() + self.frames.len() + waits;
        let begins = place(heard).saturating_sub(behind as u64);
        self.needle.write(tape, begins, latency, &self.frames)
    }

    /// Forgets what came and is not written: its time is not known.
    pub fn skip(&mut self) {
        self.fifo.skip(self.fifo.len());
    }
}

/// Where the sound goes on.
#[derive(Default)]
struct Needle {
    /// The place after the last sound, and the latency it was heard with.
    next: Option<(u64, u64)>,
}

impl Needle {
    /// Writes sound that begins at the place `begins` by its time.
    /// Consecutive sound stays in one piece, although each time is a little
    /// off, but not across another latency, which moves the time for good.
    /// Whether it jumped.
    fn write(&mut self, tape: &Tape, begins: u64, latency: u64, frames: &[Frame]) -> bool {
        if frames.is_empty() {
            return false;
        }
        let on = self
            .next
            .filter(|&(next, before)| before == latency && next.abs_diff(begins) <= NEAR);
        let jumped = match (on, self.next) {
            (None, Some((next, _))) => {
                warn!(
                    samples = begins as i64 - next as i64,
                    "dlink tape: the sound jumps, its time is not where the last one ended"
                );
                true
            }
            (None, None) => {
                info!("dlink tape: the sound comes");
                false
            }
            (Some(_), _) => false,
        };
        let at = on.map_or(begins, |(next, _)| next);
        tape.write(at, frames);
        self.next = Some((at + frames.len() as u64, latency));
        jumped
    }
}

// One pull never gives more than fits beside what waits.
const _: () = assert!(ROOM - PIECE == 32_768);

#[cfg(test)]
mod tests;
