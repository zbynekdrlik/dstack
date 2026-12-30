// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use std::net::Ipv4Addr;

use super::*;
use crate::Config;
use crate::tape::{Frame, Taped};

const MS: u64 = 1_000_000;
/// The media clock at the start, ns, and how far the computer's is from it.
const START: u64 = 5_000_000_000_000;
const APART: i64 = 1_800_000_000_000_000_000;

fn config(rate: u32) -> DeviceConfig {
    let config = Config::new("tape-sends", "/nowhere/tape.toml")
        .rx(["L", "R"])
        .tx(["L", "R"])
        .sample_rate(rate);
    config.device().unwrap()
}

/// A device whose clocks the test moves: its tape's thread and its TX
/// thread, each block of it at its due time.
struct Rig {
    head: Head,
    lane: Lane,
    tape: Tape,
    sent: Sent,
    rate: u32,
    /// The start of the next block, samples.
    start: u64,
    block: usize,
    /// All that left on the left and on the right, the stamp of the first.
    left: (Vec<f64>, Vec<f64>),
    from: u64,
}

impl Rig {
    fn new(rate: u32) -> Self {
        let (head, lane) = Head::new(&config(rate)).unwrap();
        let block = lane.timing.block;
        let start = to_samples(START, rate) / block * block - block - lane.timing.playout;
        Self {
            from: start + lane.timing.offset(),
            head,
            lane,
            tape: Tape::default(),
            sent: Sent::default(),
            rate,
            start,
            block: block as usize,
            left: Default::default(),
        }
    }

    /// The tape's thread's turn so long after the start, ms.
    fn turn(&mut self, ms: u64) {
        let clocks = Some((START + ms * MS, wall(ms)));
        self.head.turn(&self.tape, clocks, &mut self.sent);
    }

    /// The TX thread fills every block due by then.
    fn fill(&mut self, ms: u64) {
        let now = to_samples(START + ms * MS, self.rate);
        let due = self.lane.timing.block + self.lane.timing.playout;
        while self.start + due <= now {
            let mut out = vec![0.5; 2 * self.block];
            self.lane
                .process(&mut Block::new(self.block, &[], &mut out).at(self.start));
            self.left.0.extend(&out[..self.block]);
            self.left.1.extend(&out[self.block..]);
            self.start += self.block as u64;
        }
    }

    /// The place at which the left channel first gets past `level`, by the
    /// stamp it left with.
    fn rises(&self, level: f64) -> u64 {
        let at = self.left.0.iter().position(|&s| s > level).unwrap();
        let ns = ns_of(self.from + at as u64, self.rate);
        place(ns as i64 + APART)
    }
}

/// The computer's clock so long after the start.
fn wall(ms: u64) -> i64 {
    (START + ms * MS) as i64 + APART
}

fn level(level: f32, count: u64) -> Vec<Frame> {
    vec![[level, -level]; count as usize]
}

/// As many places as so many ms.
const fn places(ms: u64) -> u64 {
    ms * RATE as u64 / 1000
}

#[test]
fn each_sample_leaves_at_its_place() {
    for rate in [96_000, 48_000, 44_100, 88_200, 176_400, 192_000] {
        let mut rig = Rig::new(rate);
        // Written 100 ms ahead in pieces of a picture: silence, then a step.
        let step = place(wall(400)) + 7;
        let mut at = place(wall(100));
        for ms in (0..700).step_by(5) {
            while at < place(wall(ms + 100)) {
                let quiet = step.saturating_sub(at).min(1600);
                let mut frames = level(0.0, quiet);
                frames.extend(level(0.5, 1600 - quiet));
                rig.tape.write(at, &frames);
                at += 1600;
            }
            rig.turn(ms);
            rig.fill(ms);
        }
        let rises = rig.rises(0.25);
        assert!(rises.abs_diff(step) <= 2, "{rate}: {rises}, {step}");
        for (left, right) in rig.left.0.iter().zip(&rig.left.1) {
            assert!((left + right).abs() < 1e-6, "{rate}: {left} {right}");
        }
        let last = *rig.left.0.last().unwrap();
        assert!((last - 0.5).abs() < 1e-3, "{rate}: {last}");
        assert_eq!(rig.sent, Sent::default(), "{rate}");
    }
}

/// What is missing leaves as silence and is counted: a hole the app skipped,
/// and what came only after its last moment. What comes just before it is
/// sent.
#[test]
fn what_is_not_written_in_time_is_silent_and_counted() {
    let mut rig = Rig::new(RATE);
    rig.turn(0);
    assert_eq!(rig.sent, Sent::default(), "before the first sound");
    let at = place(wall(100));
    rig.tape.write(at, &level(0.5, places(20)));
    rig.tape.write(at + places(25), &level(0.5, places(5)));
    for ms in (5..80).step_by(5) {
        rig.turn(ms);
        rig.fill(ms);
    }
    // The hole, and the pieces before the sound's first and after its end.
    let hole = rig.sent.silent - places(5);
    assert!(hole < 4 * places(5), "{:?}", rig.sent);
    // 130 ms on, 45 ms before it leaves: in time. Then 10 ms before: not.
    rig.tape.write(at + places(30), &level(0.5, places(10)));
    let before = rig.sent.silent;
    for ms in (80..130).step_by(5) {
        rig.turn(ms);
        rig.fill(ms);
    }
    let missed = rig.sent.silent - before;
    rig.tape.write(at + places(40), &level(0.5, places(10)));
    for ms in (130..300).step_by(5) {
        rig.turn(ms);
        rig.fill(ms);
    }
    let loud = rig.left.0.iter().filter(|s| **s > 0.4).count() as u64;
    assert!(loud.abs_diff(places(35)) <= 2, "{loud}, {missed}");
    assert_eq!(rig.sent.jumps, 0);
}

/// An app that is late from its first write on hears of it, and so does one
/// that stopped before the device started again.
#[test]
fn an_app_that_is_always_late_is_counted() {
    let mut rig = Rig::new(96_000);
    // The device runs already: what it waits for ends 28 ms ahead.
    rig.turn(0);
    for ms in (0..500).step_by(5) {
        rig.tape.write(place(wall(ms + 20)), &level(0.5, places(5)));
        rig.turn(ms);
        rig.fill(ms);
    }
    assert!(rig.left.0.iter().all(|&s| s == 0.0));
    let silent = rig.sent.silent;
    assert!(silent.abs_diff(places(500)) < places(20), "{silent}");
    let tape = std::mem::take(&mut rig.tape);
    let mut rig = Rig::new(96_000);
    rig.tape = tape;
    (500..600).step_by(5).for_each(|ms| rig.turn(ms));
    // The last sound ended at 520 ms; at 595 ms 28 ms more are laid down.
    let silent = rig.sent.silent;
    assert!(silent.abs_diff(places(103)) < places(5), "{silent}");
    // The device ended: nothing is sent, and nothing counted.
    let Rig {
        mut head,
        lane,
        tape,
        mut sent,
        ..
    } = rig;
    drop(lane);
    let before = sent;
    head.turn(&tape, Some((START + 700 * MS, wall(700))), &mut sent);
    assert_eq!(sent, before);
}

const RAMP: u64 = places(100);

/// A level that says its place.
fn ramp(place: u64) -> f64 {
    (place % RAMP) as f64 / RAMP as f64 - 0.5
}

impl Rig {
    /// Writes 1.5 s that say their places, the first at 100 ms.
    fn write_ramp(&mut self) {
        let from = place(wall(100));
        let frame = |place| [ramp(place) as f32, 0.0];
        let frames: Vec<Frame> = (from..from + places(1_500)).map(frame).collect();
        self.tape.write(from, &frames);
    }

    /// How many samples of the last so many ms that left do not say the
    /// place they left at, the computer's clock `apart` from the media one.
    fn wrong(&self, ms: u64, apart: i64) -> usize {
        let count = to_samples(ms * MS, self.rate) as usize;
        let first = self.left.0.len() - count;
        let place_of = |at| place(ns_of(self.from + at as u64, self.rate) as i64 + apart);
        (first..first + count)
            // Near its jump the filter bends the ramp.
            .filter(|&at| ramp(place_of(at)).abs() < 0.4)
            .filter(|&at| (self.left.0[at] - ramp(place_of(at))).abs() > 1e-3)
            .count()
    }
}

/// A thread held up for 0.15 s loses nothing of what was written; held up
/// longer than anything was laid down, it goes on at the right time at
/// once, with no old sound in it.
#[test]
fn a_thread_held_up_goes_on_at_the_right_time() {
    let mut rig = Rig::new(96_000);
    rig.write_ramp();
    for ms in (0..305).step_by(5) {
        rig.turn(ms);
        rig.fill(ms);
    }
    rig.fill(450);
    assert_eq!((rig.sent, rig.wrong(300, APART)), (Sent::default(), 0));
    // The last turn, at 300 ms, laid down 200 ms.
    rig.fill(900);
    let missed = rig.left.0.len();
    for ms in (900..1_000).step_by(5) {
        rig.turn(ms);
        rig.fill(ms);
    }
    // Exactly what left as silence is counted: some 0.4 s.
    let begins = to_samples(START + 110 * MS, 96_000) - rig.from;
    let heard = &rig.left.0[begins as usize..];
    let silent = heard.iter().filter(|s| **s == 0.0).count() as u64 / 2;
    assert!(
        rig.sent.silent.abs_diff(silent) < 40,
        "{silent}, {:?}",
        rig.sent
    );
    assert!(silent.abs_diff(places(400)) < places(4), "{silent}");
    assert_eq!(rig.sent.jumps, 0);
    // From the first loud sample on.
    let loud = (missed..).find(|&at| rig.left.0[at] != 0.0).unwrap();
    let ms = (rig.left.0.len() - loud) as u64 / 96;
    assert!(ms > 85, "{ms}");
    assert_eq!(rig.wrong(ms, APART), 0);
}

/// A turn without a clock changes nothing of what is laid down.
#[test]
fn a_turn_without_a_clock_is_let_go() {
    let mut rig = Rig::new(96_000);
    rig.write_ramp();
    for ms in (0..600).step_by(5) {
        match ms % 100 {
            50 => rig.head.turn(&rig.tape, None, &mut rig.sent),
            _ => rig.turn(ms),
        }
        rig.fill(ms);
    }
    assert_eq!((rig.sent, rig.wrong(450, APART)), (Sent::default(), 0));
}

/// The computer's clock is set, by itself: 1 ms is let go, more is
/// followed at once, over what was already laid down.
#[test]
fn a_clock_that_was_set_is_followed_at_once() {
    for (set, jumps) in [(1, 0), (-1, 0), (3, 1), (50, 1), (-50, 1)] {
        let mut rig = Rig::new(96_000);
        rig.write_ramp();
        for ms in (0..400).step_by(5) {
            rig.turn(ms);
            rig.fill(ms);
        }
        let apart = APART + set * MS as i64;
        for ms in (400..500).step_by(5) {
            let clocks = (START + ms * MS, (START + ms * MS) as i64 + apart);
            rig.head.turn(&rig.tape, Some(clocks), &mut rig.sent);
            rig.fill(ms);
        }
        assert_eq!((rig.sent.jumps, rig.sent.silent), (jumps, 0), "{set}");
        let of = if jumps == 0 { APART } else { apart };
        assert_eq!(rig.wrong(85, of), 0, "{set}");
    }
}

/// The media clock is set, alone or with the computer's: a jump, and the
/// sound goes on from there.
#[test]
fn a_media_clock_that_was_set_is_a_jump() {
    let hour = 3_600_000 * MS as i64;
    for (alone, set) in [(true, -hour), (true, hour), (false, -hour), (false, hour)] {
        let mut rig = Rig::new(RATE);
        rig.write_ramp();
        rig.turn(0);
        assert_eq!(rig.sent, Sent::default());
        // Before the app's first sound nothing can jump.
        let media = (START + 200 * MS).wrapping_add_signed(set);
        let tape = Tape::default();
        let begins = if alone { wall(200) } else { wall(200) + set };
        tape.write(place(wall(0)) - places(500), &level(0.5, places(3_000)));
        let turn = |rig: &mut Rig, tape: &Tape| {
            rig.head.next = Some(Next {
                place: place(wall(200)) + places(100),
                stamp: to_samples(START + 300 * MS, RATE),
            });
            rig.head.turn(tape, Some((media, begins)), &mut rig.sent);
            rig.sent
        };
        assert_eq!(turn(&mut rig, &Tape::default()), Sent::default());
        let sent = turn(&mut rig, &tape);
        assert_eq!(sent.jumps, 1, "{alone} {set}");
        let stamp = rig.head.next.unwrap().stamp - to_samples(media, RATE);
        assert!(stamp < places(250), "{alone} {set}: {stamp}");
    }
}

/// Sound laid down after the TX thread read its stamps is counted.
#[test]
fn what_was_read_before_it_was_laid_down_is_counted() {
    // Not when the app has written nothing.
    let mut rig = Rig::new(96_000);
    rig.fill(300);
    rig.turn(100);
    assert_eq!(rig.sent, Sent::default());
    let mut rig = Rig::new(96_000);
    rig.write_ramp();
    // The TX thread is 300 ms further than the clock this thread read.
    rig.fill(300);
    rig.turn(100);
    // 200 ms are laid down, but for the 2 ms it begins after the reader.
    let silent = rig.sent.silent;
    assert!(silent.abs_diff(places(197)) < places(2), "{silent}");
}

/// A latency set in Dante Controller moves the stamps of the same block.
#[test]
fn the_stamps_follow_the_device_s_latency() {
    let (_, mut lane) = Head::new(&config(RATE)).unwrap();
    let rings: Arc<[Ring]> = vec![Ring::new()].into();
    let device = Arc::new(RxShared::new(RATE, Ipv4Addr::LOCALHOST, rings).unwrap());
    let (block, offset) = (lane.timing.block, lane.timing.offset());
    let mut out = vec![0.0; 2 * block as usize];
    lane.process(&mut Block::new(block as usize, &[], &mut out).at(96_000));
    assert_eq!((out[0], lane.timing.offset()), (0.0, offset));
    let playout = u64::from(RATE) / 50;
    device.set_device_latency(20 * MS);
    let _ = lane.device.set(Arc::clone(&device));
    lane.rings[0].put_at(96_000 + block + playout + lane.timing.margin, &[1 << 30]);
    lane.process(&mut Block::new(block as usize, &[], &mut out).at(96_000));
    assert_eq!(out[0], 0.5);
    // A block without a time is left as it is.
    lane.process(&mut Block::new(block as usize, &[], &mut out));
    assert_eq!(out[0], 0.5);
}

#[test]
fn a_device_that_sends_needs_two_channels_of_each() {
    let start = |config: Config| {
        let place = crate::Place::Iface("no-such-net".into());
        Taped::start_both(config, place, Arc::default(), Arc::default())
    };
    let dir = tempfile::tempdir().unwrap();
    let config = || Config::new("tape-both", dir.path().join("both.toml")).rx(["L", "R"]);
    let both = start(config().tx(["L", "R"]).network_rate(96_000)).unwrap();
    assert_eq!((both.sent(), both.taken()), (Sent::default(), false));
    let refused = start(config().tx(["L"])).err().unwrap().to_string();
    assert!(refused.contains("not 2 and 1"), "{refused}");
}
