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

/// mbc's dlisten (dstack #600, 16.12.2026): a WASAPI shared output whose
/// engine reads a 480-frame period from a 1056-frame buffer at each tick
/// (48 kHz), the network at 96 kHz, the default target (10 ms + a pump
/// block), the callback pulling just before its fill
/// ([`Player::fill_pulled`]). Each call is woken at its tick, its pull
/// reads the time since the last pull exactly, and it asks for the room the
/// engine left. One callback held 15 to 19.5 ms past its tick (one tick
/// passed, the buffer not run dry: a call of two periods, no gap) pulls
/// 10 ms + the hold, and the call after it, on its tick, pulls only what is
/// left to it (20 ms less the hold). Up to v0.6.300 the held call's
/// lateness read as an excess: past the bound (from a hold of 18.5 ms at
/// the prime's level, 15.5 ms with the FIFO 3 ms over it) it re-centred,
/// and the short pull after it ran the FIFO dry (the field's pair
/// `underruns=1 recentres=1`, 17 times on 16.12).
mod held_call {
    use super::*;

    const OUT: u32 = 48_000;
    const NET: u32 = 96_000;
    /// The engine's period and the client's buffer, output frames.
    const PERIOD: u64 = 480;
    const WASAPI_BUFFER: u64 = 1056;

    /// The output on fake time: the engine's padding and ticks, the last
    /// pull's time, output frames.
    struct Wasapi {
        fifo: Arc<Fifo>,
        player: Player,
        padding: u64,
        tick: u64,
        last_pull: u64,
        /// The next event's tick (its index).
        next: u64,
        out: Vec<f32>,
    }

    impl Wasapi {
        fn new() -> Self {
            let fifo = Arc::new(fifo_for(1, NET));
            let buffer = AppBuffer::new(chunk_ns(PERIOD, OUT), chunk_ns(PUMP_BLOCK as u64, NET));
            let player = Player::new(
                Arc::clone(&fifo),
                NET,
                OUT,
                buffer,
                buffer.chunk_ns(),
                Arc::default(),
            )
            .unwrap();
            Wasapi {
                fifo,
                player,
                padding: 0,
                tick: 0,
                last_pull: 0,
                next: 1,
                out: vec![0.0; WASAPI_BUFFER as usize],
            }
        }

        /// The next callback, `late` output frames after its tick: the
        /// engine's ticks up to then, the pull, the fill of the room.
        /// Returns the call's frames.
        fn call(&mut self, late: u64) -> u64 {
            let at = self.next * PERIOD + late;
            while self.tick + PERIOD <= at {
                self.tick += PERIOD;
                self.padding = self.padding.saturating_sub(PERIOD);
            }
            let room = WASAPI_BUFFER - self.padding;
            let pulled = ((at - self.last_pull) * u64::from(NET / OUT)) as usize;
            self.last_pull = at;
            self.fifo.push_with(pulled, |_, _| 0.25);
            self.player
                .fill_pulled(pulled, &mut self.out[..room as usize], 1, |x| x as f32);
            self.padding += room;
            // Events of the ticks the call slept through are one event.
            self.next = at / PERIOD + 1;
            room
        }

        /// `calls` calls, each up to 1 ms late (a fixed pattern).
        fn run(&mut self, calls: u64) {
            for _ in 0..calls {
                let late = self.next * 7919 % 13 * 4;
                self.call(late);
            }
        }
    }

    /// One run: settled, the FIFO `over_ms` over its level half a second
    /// before one callback is held `hold_tenths` tenths of a ms past its
    /// tick; returns the re-centres and underruns from there on, and the
    /// output's gaps of the whole run.
    fn held(over_ms: usize, hold_tenths: u64) -> (u64, u64, u64) {
        let mut w = Wasapi::new();
        // 15 s: primed, the level settled.
        w.run(1500);
        let stats = w.player.stats();
        let at = (stats.recentres(), stats.underruns());
        // The controller's offset the field showed before its faults (the
        // foot at 9-11 ms against the prime's 7.7).
        w.fifo.push_with(over_ms * 96, |_, _| 0.25);
        w.run(50);
        let room = w.call(hold_tenths * u64::from(OUT) / 10_000);
        assert_eq!(room, 2 * PERIOD, "a hold of one tick: two periods, no gap");
        w.run(200);
        (
            stats.recentres() - at.0,
            stats.underruns() - at.1,
            stats.output_gaps(),
        )
    }

    #[test]
    fn a_callback_held_one_tick_runs_on_without_a_re_centre_or_a_dropout() {
        let mut faults = Vec::new();
        for over_ms in [0, 1, 2, 3] {
            for hold_tenths in [155, 165, 175, 185, 195] {
                let (recentres, underruns, gaps) = held(over_ms, hold_tenths);
                assert_eq!(gaps, 0, "no hold reached a gap");
                if (recentres, underruns) != (0, 0) {
                    faults.push(format!(
                        "{over_ms} ms over, held {:.1} ms: {recentres} re-centres, {underruns} underruns",
                        hold_tenths as f64 / 10.0
                    ));
                }
            }
        }
        assert!(faults.is_empty(), "{faults:#?}");
    }

    /// A real excess that comes with a held call (a 30 ms burst in the
    /// pull of a call held 19 ms) re-centres once, and lands the held
    /// call's lateness higher than a usual call's landing: the next call's
    /// short pull lacks it, so landing for a usual call ran that call dry.
    #[test]
    fn an_excess_in_a_held_call_lands_its_lateness_higher() {
        let mut w = Wasapi::new();
        w.run(1500);
        let stats = w.player.stats();
        let at = (stats.recentres(), stats.underruns());
        w.fifo.push_with(30 * 96, |_, _| 0.25);
        let room = w.call(19 * u64::from(OUT) / 1000);
        assert_eq!(room, 2 * PERIOD);
        w.run(200);
        assert_eq!(
            (stats.recentres() - at.0, stats.underruns() - at.1),
            (1, 0),
            "one re-centre, no dropout after it"
        );
    }
}
