// SPDX-License-Identifier: MIT OR Apache-2.0

//! The depth a priming starts from and a re-centre lands on (the module
//! doc of [`super`]: Priming, Re-centre): one computation for both, so a
//! re-centre leaves the sawtooth's mean on the target as a priming does
//! (dstack #615).

use super::{Player, frames_of};

/// Where a re-centre leaves the FIFO, input frames, at the first block of
/// an output call of `call` input frames, the output's usual call `usual`:
/// `level` the priming's level for a usual call
/// ([`Player::start_level`]), less the usual call, plus what this call
/// takes after its first block (`call` - `need`), so the call ends where a
/// usual call primed at its start ends and the next calls run on the
/// prime's sawtooth. A catch-up call twice the usual one (a held output
/// asking for the time held) lands a call higher instead of running the
/// FIFO under the sawtooth, or dry. At most half the excess bound `excess`
/// over the target `target`, so a landing never crosses the bound again
/// (a level over it, a callback far wider than the app's chunk, would
/// re-centre every call); a call too wide for that still runs low.
pub(super) fn recentre_level(
    level: usize,
    call: usize,
    usual: usize,
    need: usize,
    target: usize,
    excess: usize,
) -> usize {
    (level + call)
        .saturating_sub(usual + need)
        .min(target + excess / 2)
}

impl Player {
    /// The depth to start from, input frames, when the priming ends now
    /// with the producer writing `chunk` frames a cycle and its next write
    /// `until_next` from now, frames, the target `target` and the
    /// converter's call `need`: the controller's reads (one after each
    /// call) then average the target over the writer's cycle, as when the
    /// priming ends right after a write (`until_next` = `chunk`: the
    /// target and half of both). A perfectly regular writer whose chunk is
    /// whole calls keeps the reads at one phase against its writes, which
    /// can leave their mean up to a call off; a real writer's jitter (OBS:
    /// ±2 ms) spreads the phase, and rounding the distance to whole calls
    /// measured worse in the soak (dstack #303), so it is taken as it is.
    pub(super) fn phased_level(
        target: usize,
        chunk: usize,
        until_next: usize,
        need: usize,
    ) -> usize {
        (target + until_next + need / 2).saturating_sub(chunk / 2)
    }

    /// [`Player::phased_level`], never under one output call's take: the
    /// output's call `call` and the converter's `need`, input frames
    /// (dstack #317). A producer modelled wider than it writes (dasio's
    /// to-ASIO player took the ASIO buffer for the pump's block), or a
    /// schedule it no longer keeps, re-primed under one call's take, so
    /// every call ran dry and re-primed there again, for minutes. The
    /// floor is the call, not the target: a sawtooth's bottom is under the
    /// target by design (half a chunk), and a floor at the target would put
    /// the mean up to half a chunk over it again (dstack #303).
    pub(super) fn phased_start(
        target: usize,
        chunk: usize,
        until_next: usize,
        need: usize,
        call: usize,
    ) -> usize {
        Self::phased_level(target, chunk, until_next, need).max(call + need)
    }

    /// The depth a priming ends at when it ends at this block, the first
    /// of an output call of `call` input frames, input frames: the target
    /// `target` and the sawtooth's half, so the controller's reads average
    /// the target; `need` the converter's next call. A priming passes the
    /// current call; a re-centre passes the output's usual one and lands
    /// there too ([`recentre_level`]).
    pub(super) fn start_level(&mut self, target: usize, need: usize, call: usize) -> usize {
        // The controller reads the depth after each block, so over a
        // callback it reads half a callback (and a block) under the
        // depth at the callback's start: start that much over the
        // level, so its reads begin at the level, not a callback under.
        // A chunked producer (dsend's 10 ms packets, OBS's 1024-frame
        // ticks) makes the same sawtooth from the other side: the
        // priming ends just after a chunk landed, and the depth falls a
        // whole chunk before the next one (dstack #247: at a target of
        // a chunk and a block, that start alone took the depth down to
        // a dropout). The wider of the two swings is the one to centre.
        let swing = call.max(self.chunk_in);
        // A chunked producer on its own schedule: the depth whose mean
        // is the target at this moment of its cycle (module doc).
        // The caller reads the depth first, then the schedule: a write
        // since the call's start (the producer's own thread) is in both,
        // and one landing between the two reads is in the schedule only,
        // so the start errs a chunk high (drained by the bounded level
        // loop), never a chunk low (a dropout).
        self.look(self.at);
        let now_s = self.schedule_s(self.at);
        (match self.writer.until_next(now_s, self.arrived) {
            Some(until_next) if self.chunk_in > call => Self::phased_start(
                target,
                self.chunk_in,
                frames_of(until_next, self.net_rate),
                need,
                call,
            ),
            _ => target + (swing + need) / 2,
        }) + if self.writer_on_line {
            // On the producer's line the first observation comes
            // after this call's take and the line holds through the
            // call: half a call more, a whole call over the level in
            // all, where the sampled reads average half a call
            // (dstack #303).
            need / 2
        } else {
            0
        }
    }
}
