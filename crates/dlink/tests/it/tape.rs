// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #720: the sound of a real device on a tape by its time
//! ([`dlink::tape`]). A sender codes each sample's own time into its level;
//! a [`Taped`] device hears it, and what lies at a place must say that
//! place's time, the same in every run and after a restart of the
//! device. A mark that is off, or missing because the sender
//! was held up, is looked for again: only a place that never comes right
//! fails.

use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use dlink::tape::{Counts, Frame, RATE, Sent, Tape, Taped, place};
use dlink::{Block, Clock, Config, HostError, Link, Map, Phase, Place, Ports, Process, Stopped};

use crate::one_device;

const NETWORK: u32 = 96_000;
/// The ramp's length, samples of the network: 100 ms.
const RAMP: u64 = 9_600;

/// The time of each sample in its block as its level: a ramp of 100 ms, -0.5 to 0.5 on
/// the left, the other way round on the right.
struct Ramp;

impl Process for Ramp {
    fn process(&mut self, block: &mut Block<'_>) {
        let Some(start) = block.start() else { return };
        for (side, sign) in [(0, 1.0), (1, -1.0)] {
            for (sample, out) in (start..).zip(block.output(side).iter_mut()) {
                *out = sign * ((sample % RAMP) as f64 / RAMP as f64 - 0.5);
            }
        }
    }
}

fn sender(dir: &Path) -> Link {
    let config = Config::new("tape-sends", dir.join("sends.toml"))
        .tx(["L", "R"])
        .sample_rate(NETWORK)
        .work_margin_ns(12_000_000);
    let map = Map {
        rx: vec![],
        tx: vec![0, 1],
    };
    let place = Place::Ip(Ipv4Addr::LOCALHOST);
    Link::start_on(&config, &place, map, Ramp, Clock::System).unwrap()
}

fn hears(dir: &Path) -> Config {
    Config::new("tape-hears", dir.join("hears.toml"))
        .rx(["L", "R"])
        .network_rate(NETWORK)
        .network_latency_ns(1_000_000)
        .receive_buffer_ns(14_000_000)
        .ports(Ports {
            arc: 4441,
            cmc: 8801,
            flows: 4456,
        })
        .process_id(1)
        .subscribe(1, "L", "tape-sends")
        .subscribe(2, "R", "tape-sends")
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    place(now.unwrap().as_nanos() as i64)
}

/// How many places later than its block's time the sound lies, the median of
/// 0.2 s that came just now and whole, both sides right.
fn late(tape: &Tape) -> f64 {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let count = RATE as usize / 5;
        let from = now() - 2 * count as u64;
        let ramp = (RAMP * u64::from(RATE) / u64::from(NETWORK)) as f64;
        let mut lates: Vec<f64> = (from..)
            .zip(tape.read(from, count))
            // Near its jump the filter bends the ramp.
            .filter(|(_, [left, right])| left.abs() < 0.4 && (left + right).abs() < 1e-3)
            .map(|(place, [left, _])| {
                let sent = (f64::from(left) + 0.5) * ramp;
                (place as f64 % ramp - sent).rem_euclid(ramp)
            })
            .collect();
        lates.sort_by(f64::total_cmp);
        let middle = lates.get(lates.len() / 2).copied().unwrap_or_default();
        // A place or two on the ramp's jump read as anything.
        let apart = |late: &&f64| (**late - middle).abs() > 0.1;
        let off = lates.iter().filter(apart).count();
        if lates.len() > count * 7 / 10 && off <= 8 {
            return middle;
        }
        assert!(
            Instant::now() < end,
            "no whole sound: {} of {count} places, {off} of them apart from {middle}",
            lates.len(),
        );
    }
}

fn until(what: &str, seconds: u64, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(seconds);
    while !done() {
        assert!(Instant::now() < end, "not within {seconds} s: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn sound_lies_at_its_time_after_every_start_of_the_device() {
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let sends = sender(dir.path());
    // From a block's time to the stamps it is sent with, and the latency of
    // the device that hears it, 15 ms.
    let offset = sends.media().engine().unwrap().offset;
    let latency = offset as f64 * f64::from(RATE) / f64::from(NETWORK) + f64::from(RATE) * 0.015;
    for start in 1..=2 {
        let tape = Arc::new(Tape::default());
        let place = Place::Ip(Ipv4Addr::LOCALHOST);
        let sound =
            Taped::start_on(hears(dir.path()), place, Arc::clone(&tape), Clock::System).unwrap();
        until("the sound comes", 20, || sound.comes());
        let first = late(&tape);
        assert!((first - latency).abs() <= 2.0, "start {start}: {first}");
        assert_eq!(sound.kept().state().phase, Phase::Running);
        let before = sound.counts();
        assert!(before.packets > 100, "{before:?}");
        // The device ends by itself: the next start of it goes on.
        sound.kept().end_device();
        until("the device starts again", 20, || {
            sound.kept().state().starts == 2
        });
        // The counts are up to 0.1 s old: the old device's going is a gap,
        // and only what comes after it is the new one's.
        until("the old one is counted gone", 20, || {
            sound.counts().gaps > before.gaps
        });
        let gone = sound.counts().packets;
        until("its sound comes", 20, || {
            sound.counts().packets > gone + 3_000 && sound.comes()
        });
        let again = late(&tape);
        assert!(
            (again - latency).abs() <= 2.0,
            "start {start} again: {again}"
        );
        let state = sound.kept().state();
        assert_eq!((state.phase, state.starts), (Phase::Running, 2));
        assert_eq!(sound.stop(), Some(Stopped::Done));
    }
    assert_eq!(sends.stop(), Stopped::Done);
}

/// dstack #728: what an app writes on a tape a real device sends, each
/// sample at its place: another one hears it its own latency later, at
/// 96 kHz between two tapes of 48 kHz. Also after a restart of the device
/// that sends.
#[test]
fn sound_from_a_tape_leaves_at_its_place() {
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let here = || Place::Ip(Ipv4Addr::LOCALHOST);
    let config = Config::new("tape-sends", dir.path().join("both.toml"))
        .rx(["In L", "In R"])
        .tx(["L", "R"])
        .network_rate(NETWORK);
    let app = Arc::new(Tape::default());
    let sends = Taped::start_both_on(
        config,
        here(),
        Arc::default(),
        Arc::clone(&app),
        Clock::System,
    )
    .unwrap();
    // As an app that makes the sound of pictures: 1,600 places at once, 0.1 s
    // ahead, the place of each as its level.
    let stop = Arc::new(AtomicBool::new(false));
    let writes = std::thread::spawn({
        let stop = Arc::clone(&stop);
        move || {
            let ramp = RAMP * u64::from(RATE) / u64::from(NETWORK);
            let mut at = now() / 1600 * 1600;
            while !stop.load(Ordering::Relaxed) {
                while at < now() + u64::from(RATE) / 10 {
                    let level = |place| (place % ramp) as f32 / ramp as f32 - 0.5;
                    let frame = |place| [level(place), -level(place)];
                    let frames: Vec<Frame> = (at..at + 1600).map(frame).collect();
                    app.write(at, &frames);
                    at += 1600;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    });
    let tape = Arc::new(Tape::default());
    let hears =
        Taped::start_on(hears(dir.path()), here(), Arc::clone(&tape), Clock::System).unwrap();
    until("the sound comes", 20, || hears.comes() && sends.taken());
    let latency = f64::from(RATE) * 0.015;
    // Both devices round to whole samples, here in steps of half a place:
    // the two together lie 0 to 2 places early. The converters' delays are
    // rounded too, 0.006 of a place beside it: 2.006 was seen (CI,
    // 2.1.2027). Another half place is a fault.
    let near = |late: f64| (late - latency).abs() <= 2.25;
    let first = late(&tape);
    assert!(near(first), "{first}");
    sends.kept().end_device();
    until("the device starts again", 20, || {
        sends.kept().state().starts == 2 && sends.taken()
    });
    let gone = hears.counts().packets;
    until("its sound comes", 20, || {
        hears.counts().packets > gone + 3_000 && hears.comes()
    });
    let again = late(&tape);
    assert!(near(again), "again: {again}");
    // An app that writes no more is heard as silence, and counted.
    stop.store(true, Ordering::Relaxed);
    writes.join().unwrap();
    let before = sends.sent().silent;
    until("a second of silence", 10, || {
        sends.sent().silent > before + u64::from(RATE)
    });
    assert_eq!(sends.sent().jumps, 0);
    assert_eq!(hears.sent(), Sent::default());
    assert!(!hears.taken());
    assert_eq!(hears.stop(), Some(Stopped::Done));
    assert_eq!(sends.stop(), Some(Stopped::Done));
}

#[test]
fn what_no_longer_comes_is_counted_lost() {
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let sends = sender(dir.path());
    let place = Place::Ip(Ipv4Addr::LOCALHOST);
    let tape = Arc::new(Tape::default());
    let sound = Taped::start_on(hears(dir.path()), place, tape, Clock::System).unwrap();
    until("the sound comes", 20, || sound.comes());
    let before = sound.counts().lost;
    let stopped = Instant::now();
    assert_eq!(sends.stop(), Stopped::Done);
    // Two seconds later the device itself counts no more.
    let lost = || sound.counts().lost - before;
    until("four seconds are lost", 10, || {
        // Read before the time it is held against.
        let now = lost();
        let most = (stopped.elapsed().as_secs() + 2) * u64::from(RATE);
        assert!(now <= most, "{now} of {most}: both sides counted");
        now > 4 * u64::from(RATE)
    });
    assert!(!sound.comes());
}

#[test]
fn a_taped_device_waits_for_its_network_and_refuses_what_it_cannot_be() {
    let dir = tempfile::tempdir().unwrap();
    let start = |config| {
        let place = Place::Iface("no-such-net".into());
        Taped::start(config, place, Arc::default())
    };
    let sound = start(hears(dir.path())).unwrap();
    assert_eq!((sound.comes(), sound.counts()), (false, Counts::default()));
    assert_eq!(sound.stop(), None, "nothing ran");
    let refused = |config: Config| match start(config) {
        Err(HostError::Setup(why)) => why,
        other => panic!("not refused: {:?}", other.err()),
    };
    let one = refused(hears(dir.path()).rx(["L"]));
    assert!(one.contains("not 1 and 0"), "{one}");
    let sends = refused(hears(dir.path()).tx(["L"]));
    assert!(sends.contains("not 2 and 1"), "{sends}");
    let named = Config::new("no name for Dante", dir.path().join("n.toml")).rx(["L", "R"]);
    assert!(refused(named).contains("name"));
    let rate = refused(hears(dir.path()).network_rate(0));
    assert!(!rate.is_empty());
}
