// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where a re-centre lands (dstack #615, found gating PR #614): an output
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

/// An app buffer of a `chunk`-frame period and one pump block (dlisten's
/// default at [`CALLBACK`]: the target 608 frames, the excess bound 1216).
fn buffer(chunk: usize) -> AppBuffer {
    AppBuffer::new(
        chunk_ns(chunk as u64, RATE),
        chunk_ns(PUMP_BLOCK as u64, RATE),
    )
}

/// A bridge on fake time, both sides at [`RATE`]: the producer writes
/// `write` frames each time a write is due on the output's frames, the
/// output takes `callback` frames a call after the writes due by then.
/// `write` = `callback` is a pulled output (dlisten's `RxPull`: the
/// callback's pull writes its period just before its fill); `write` =
/// [`PUMP_BLOCK`] is a pump-written FIFO.
struct Bridge {
    fifo: Arc<Fifo>,
    player: Player,
    write: usize,
    callback: usize,
    /// The time on the output's frames, the producer's frames written.
    now: u64,
    written: u64,
    /// Calls so far, and the call whose fill ended the priming.
    calls: usize,
    primed_at: Option<usize>,
    /// The depth after the writes (the top) and after the fill (the foot)
    /// summed, and the count.
    depth_sum: f64,
    depth_n: f64,
}

impl Bridge {
    fn new(write: usize, callback: usize, buffer: AppBuffer) -> Self {
        let fifo = Arc::new(fifo_for(1, RATE));
        let chunk = if write == callback {
            buffer.chunk_ns()
        } else {
            buffer.block_ns()
        };
        let player =
            Player::new(Arc::clone(&fifo), RATE, RATE, buffer, chunk, Arc::default()).unwrap();
        Bridge {
            fifo,
            player,
            write,
            callback,
            now: 0,
            written: 0,
            calls: 0,
            primed_at: None,
            depth_sum: 0.0,
            depth_n: 0.0,
        }
    }

    /// dlisten's shape: a [`CALLBACK`] call at its default buffer.
    fn dlisten(write: usize) -> Self {
        Self::new(write, CALLBACK, buffer(CALLBACK))
    }

    /// One usual output call.
    fn step(&mut self) {
        self.call(self.callback);
    }

    /// One output call of `frames`: the writes due by its end, then its
    /// fill.
    fn call(&mut self, frames: usize) {
        self.now += frames as u64;
        while self.written + self.write as u64 <= self.now {
            self.fifo.push_with(self.write, |_, _| 0.25);
            self.written += self.write as u64;
        }
        let top = self.fifo.len();
        let mut out = vec![0.0; frames];
        self.player.fill_with(&mut out, 1, |x| x);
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
    /// blocks, so a call's first block starts 0, 32, 64 or 96 frames into
    /// it, and a priming (and a re-centre) ends at a call's first block,
    /// so its mean differs by that phase.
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
/// blocks in its call as the priming's end ([`Bridge::align`]). Up to
/// v0.6.297 the re-centre skipped to the bare target after the call that
/// saw the excess, 176 frames (3.7 ms) under the prime's level (target +
/// half the swing and half a call, less that call), and the controller
/// (5 ppm/s) left it there for minutes: rx_pull's mean wait read 7.47 and
/// 8.87 ms against 12.667 on windows-2025.
#[test]
fn a_re_centre_lands_where_a_prime_does() {
    for write in [CALLBACK, PUMP_BLOCK] {
        let mut b = Bridge::dlisten(write);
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

/// A held output whose next call asks for twice its usual frames (a
/// catch-up call through `fill_with`, or a big call short of the buffer
/// through `fill_pulled`, which opens no gap) re-centres at that call's
/// first block and must end the call where a usual call primed at its
/// start ends: landing for the usual call instead ran the rest of the big
/// call a call under the prime's sawtooth (the first fix's draft: 383
/// frames against 655 in dlisten's shape). A 512-frame call (4 whole
/// converter blocks: no phase to align) at a set 20 ms, so the landing
/// stays under half the excess bound.
#[test]
fn a_catch_up_call_twice_the_usual_one_ends_on_the_prime_s_sawtooth() {
    const CALL: usize = 512;
    for write in [CALL, PUMP_BLOCK] {
        let mut b = Bridge::new(write, CALL, buffer(CALL).set(Some(20_000_000)));
        b.run(10);
        b.mean();
        b.run(100);
        let primed = b.mean();
        b.hold(4 * CALL as u64);
        b.call(2 * CALL);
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
            "write {write}: the mean depth after the catch-up {after:.1} frames, after a prime {primed:.1}"
        );
    }
}

/// The landing is the priming's level for a usual call less that call,
/// plus what this call takes after its first block, at most half the
/// excess bound over the target. dlisten's shape (level 912 = 608 + (480 +
/// 128) / 2, bound 1216): a usual call lands at 784, a call twice the
/// usual one a call higher (with a bound wide enough), and a level past
/// the cap (a callback far wider than the app's chunk) lands on the cap,
/// so the next call never re-centres again.
#[test]
fn a_re_centre_lands_on_the_priming_s_level_under_half_the_bound() {
    assert_eq!(recentre_level(912, 480, 480, 128, 608, 1216), 784);
    assert_eq!(recentre_level(912, 960, 480, 128, 608, 2432), 1264);
    assert_eq!(recentre_level(912, 960, 480, 128, 608, 1216), 1216);
    assert_eq!(recentre_level(1500, 480, 480, 128, 608, 1216), 1216);
    assert_eq!(recentre_level(1343, 480, 480, 128, 608, 1216), 1215);
    assert_eq!(recentre_level(100, 1, 1, 128, 608, 1216), 0);
}
