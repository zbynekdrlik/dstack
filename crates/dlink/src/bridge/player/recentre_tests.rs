// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where a re-centre lands (dstack #612's gate, PR #614): an output
//! thread held past the excess bound comes back to a FIFO that holds the
//! whole time held, the controller re-centres, and the bridge must then
//! run at the depth a fresh prime gives, not half a swing under it.

use super::*;

use crate::bridge::chunk_ns;

const RATE: u32 = 48_000;
/// dlisten's 10 ms output callback, frames.
const CALLBACK: usize = 480;
/// The pump's block, frames.
const PUMP_BLOCK: usize = 128;

/// dlisten's default buffer: its 10 ms period and one pump block (the
/// target 608 frames, the excess bound 1216).
fn buffer() -> AppBuffer {
    AppBuffer::new(
        chunk_ns(CALLBACK as u64, RATE),
        chunk_ns(PUMP_BLOCK as u64, RATE),
    )
}

/// A bridge on fake time, both sides at [`RATE`]: the producer writes
/// `write` frames each time a write is due on the output's frames, the
/// output takes [`CALLBACK`] frames a call after the writes due by then.
/// `write` = [`CALLBACK`] is a pulled output (dlisten's `RxPull`: the
/// callback's pull writes its period just before its fill); `write` =
/// [`PUMP_BLOCK`] is a pump-written FIFO.
struct Bridge {
    fifo: Arc<Fifo>,
    player: Player,
    write: usize,
    /// The time on the output's frames, the producer's frames written.
    now: u64,
    written: u64,
    /// Calls so far, and the call whose fill ended the priming.
    calls: usize,
    primed_at: Option<usize>,
    out: Vec<f64>,
    /// The depth after the writes (the top) and after the fill (the foot)
    /// summed, and the count.
    depth_sum: f64,
    depth_n: f64,
}

impl Bridge {
    fn new(write: usize) -> Self {
        let fifo = Arc::new(fifo_for(1, RATE));
        let chunk = if write == CALLBACK {
            buffer().chunk_ns()
        } else {
            buffer().block_ns()
        };
        let player = Player::new(
            Arc::clone(&fifo),
            RATE,
            RATE,
            buffer(),
            chunk,
            Arc::default(),
        )
        .unwrap();
        Bridge {
            fifo,
            player,
            write,
            now: 0,
            written: 0,
            calls: 0,
            primed_at: None,
            out: vec![0.0; CALLBACK],
            depth_sum: 0.0,
            depth_n: 0.0,
        }
    }

    /// One output call: the writes due by its time, then its fill.
    fn step(&mut self) {
        self.now += CALLBACK as u64;
        while self.written + self.write as u64 <= self.now {
            self.fifo.push_with(self.write, |_, _| 0.25);
            self.written += self.write as u64;
        }
        let top = self.fifo.len();
        self.player.fill_with(&mut self.out, 1, |x| x);
        self.calls += 1;
        if self.primed_at.is_none() && !self.player.stats().priming() {
            self.primed_at = Some(self.calls);
        }
        self.depth_sum += (top + self.fifo.len()) as f64;
        self.depth_n += 2.0;
    }

    fn run(&mut self, calls: usize) {
        for _ in 0..calls {
            self.step();
        }
    }

    /// Calls until the next one is at the same phase of the converter's
    /// blocks as the one that ended the priming: [`CALLBACK`] is 3.75
    /// blocks, so a call's first block starts 0, 32, 64 or 96 frames into it,
    /// and a priming (and a re-centre) ends at a call's first block, so
    /// its mean differs by that phase.
    fn align(&mut self) {
        let primed = self.primed_at.expect("primed");
        while (self.calls + 1) % 4 != primed % 4 {
            self.step();
        }
    }

    /// The output thread held `frames`: time passes, no fill.
    fn hold(&mut self, frames: u64) {
        self.now += frames;
    }

    /// The mean depth since the last call, frames.
    fn mean(&mut self) -> f64 {
        let mean = self.depth_sum / self.depth_n;
        (self.depth_sum, self.depth_n) = (0.0, 0.0);
        mean
    }
}

/// A re-centre after an output hold leaves the bridge at the depth a fresh
/// prime does: the mean over the next second equals the primed one within
/// a few frames, the re-centre at the same phase of the converter's
/// blocks in its call as the priming's end ([`Bridge::align`]). Up to v0.6.298 the re-centre skipped to the bare target
/// after the call that saw the excess, ~176 frames (3.7 ms) under the
/// prime's level (target + half the swing and half a call, less that
/// call), and the controller (5 ppm/s) left it there for minutes: rx_pull's
/// mean wait read 7.47 and 8.87 ms against 12.667 on windows-2025.
#[test]
fn a_re_centre_lands_where_a_prime_does() {
    for write in [CALLBACK, PUMP_BLOCK] {
        let mut b = Bridge::new(write);
        b.run(10);
        b.mean();
        b.run(100);
        b.align();
        let primed = b.mean();
        // A 40 ms hold (four calls: the producer's writes keep their phase
        // against the calls, 1920 frames being whole pump blocks): the next
        // call's first block sees the excess.
        b.hold(4 * CALLBACK as u64);
        b.step();
        let stats = b.player.stats();
        assert_eq!(
            (stats.recentres(), stats.underruns()),
            (1, 0),
            "write {write}"
        );
        b.mean();
        b.run(100);
        let after = b.mean();
        assert_eq!(
            (stats.recentres(), stats.underruns()),
            (1, 0),
            "write {write}: once, and no dropout after"
        );
        assert!(
            (after - primed).abs() <= 16.0,
            "write {write}: the mean depth after the re-centre {after:.1} frames, after a prime {primed:.1}"
        );
    }
}

/// The landing is the priming's level less the call that saw the excess,
/// at most half the excess bound over the target: dlisten's shape (level
/// 912 = 608 + (480 + 128) / 2, bound 1216) lands at 784; a level past
/// that cap (a callback far wider than the app's chunk) lands on the cap,
/// so the next call never re-centres again.
#[test]
fn a_re_centre_lands_on_the_priming_s_level_under_half_the_bound() {
    assert_eq!(recentre_level(912, 128, 608, 1216), 784);
    assert_eq!(recentre_level(1500, 128, 608, 1216), 1216);
    assert_eq!(recentre_level(1345, 128, 608, 1216), 1216);
    assert_eq!(recentre_level(1343, 128, 608, 1216), 1215);
    assert_eq!(recentre_level(100, 128, 608, 1216), 0);
}
