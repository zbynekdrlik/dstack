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
    for rate in [96_000, 48_000, 44_100] {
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

/// A thread held up for 0.15 s loses nothing of what was written; held up
/// longer than anything was laid down, it goes on at the right time.
#[test]
fn a_thread_held_up_goes_on_at_the_right_time() {
    let mut rig = Rig::new(96_000);
    let begins = place(wall(100));
    let ramp = |n: u64| (n % 4800) as f32 / 4800.0 - 0.5;
    let frames: Vec<Frame> = (0..places(1_500)).map(|n| [ramp(n), 0.0]).collect();
    rig.tape.write(begins, &frames);
    let mut run = |turns: &mut dyn Iterator<Item = u64>, until: u64| {
        for ms in turns {
            rig.turn(ms);
            rig.fill(ms);
        }
        rig.fill(until);
        // How far the last sample's level is from what its place says.
        let last = rig.from + rig.left.0.len() as u64 - 1;
        let at = place(ns_of(last, 96_000) as i64 + APART);
        let off = rig.left.0.last().unwrap() - f64::from(ramp(at - begins));
        (rig.sent, off.abs() < 1e-3)
    };
    assert_eq!(run(&mut (0..305).step_by(5), 450), (Sent::default(), true));
    let (sent, right) = run(&mut (455..505).step_by(5), 900);
    assert_eq!((sent, right), (Sent::default(), false), "nothing laid down");
    let (sent, right) = run(&mut (900..1_000).step_by(5), 995);
    assert!(right, "{sent:?}");
    // From 0.2 s after the last turn at 500 ms to 20 ms after the next one.
    assert!(sent.silent.abs_diff(places(220)) < places(5), "{sent:?}");
    assert_eq!(sent.jumps, 0);
}

#[test]
fn a_clock_that_was_set_is_a_jump() {
    let mut rig = Rig::new(RATE);
    rig.tape.write(place(wall(0)), &level(0.5, places(2_000)));
    rig.turn(0);
    assert_eq!(rig.sent, Sent::default());
    let mut turn = |media: u64, wall: i64| {
        rig.head.turn(&rig.tape, Some((media, wall)), &mut rig.sent);
        (rig.sent.jumps, rig.head.next.unwrap().stamp)
    };
    // The computer's clock alone: 1 ms is let go, 3 ms are followed.
    assert_eq!(turn(START + 5 * MS, wall(6)).0, 0);
    assert_eq!(turn(START + 10 * MS, wall(13)).0, 1);
    // The media clock goes back and on by an hour.
    let ahead = |stamp: u64, media| stamp - to_samples(media, RATE);
    for (n, media) in [(2, START - 3_600_000 * MS), (3, START)] {
        let (jumps, stamp) = turn(media, wall(15));
        assert_eq!(jumps, n);
        assert!(ahead(stamp, media) < places(250), "{stamp}");
    }
    assert_eq!(rig.sent.silent, 0, "a jump is no silence");
    rig.head.turn(&rig.tape, None, &mut rig.sent);
    assert!(rig.head.next.is_none(), "no clock, no place");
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
