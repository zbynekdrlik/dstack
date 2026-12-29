// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use std::net::Ipv4Addr;

use dstack::clock::{ManualClock, PtpClock};
use dstack::media::ring::Ring;

use super::*;
use crate::tape::place;

const RATE: u32 = 96_000;
/// The device's latency, samples of the network.
const LATENCY: u64 = 1_440;
/// The media clock at the start, ns, and how far the computer's is from it.
const START: u64 = 5_000_000_000_000;
const APART: i64 = 1_800_000_000_000_000_000;

/// A deck on a clock the test moves; nothing is routed to its channels, so
/// all of its sound is silence, whose places the tape still tells.
fn deck() -> (Deck, Arc<ManualClock>) {
    let rings: Arc<[Ring]> = (0..2).map(|_| Ring::new()).collect::<Vec<_>>().into();
    let rx = Arc::new(RxShared::new(RATE, Ipv4Addr::LOCALHOST, rings).unwrap());
    let clock = Arc::new(ManualClock::new(START));
    let stylus = Stylus::new(RATE).unwrap();
    let pull = RxPull::new(
        rx.app_intake().unwrap(),
        Arc::clone(&clock) as Arc<dyn PtpClock>,
        Arc::clone(&rx),
        vec![0, 1],
        Arc::clone(stylus.fifo()),
        LATENCY,
        RATE,
    );
    let pull = pull.unwrap();
    (Deck { pull, rx, stylus }, clock)
}

/// dstack #720: a thread held up for as long as the device keeps the sound
/// (0.34 s) goes on in one piece, at the same place; held up longer, the
/// sound is gone, and it goes on at its time, a jump.
#[test]
fn a_thread_held_up_goes_on_at_the_right_time() {
    let (mut deck, clock) = deck();
    let tape = Tape::default();
    let mut turn = |ms: u64| {
        clock.sleep_until(START + ms * 1_000_000);
        let wall = || clock.now_ns().unwrap() as i64 + APART;
        let jumped = deck.turn(&tape, wall);
        // How far the tape is behind the time.
        let now = place(START as i64 + APART + ms as i64 * 1_000_000);
        let behind = (0..1_000).find(|n| tape.reaches(now - n));
        (jumped, behind)
    };
    assert_eq!(turn(0), (false, None), "nothing came yet");
    let (jumped, behind) = turn(5);
    let behind = behind.unwrap();
    assert!(!jumped && behind < 200, "the converter's delay: {behind}");
    let near = |behind: Option<u64>, of: u64| behind.unwrap().abs_diff(of) <= 32;
    for ms in [10, 15, 355, 360] {
        let (jumped, now) = turn(ms);
        assert!(!jumped && near(now, behind), "{ms} ms: {now:?}, {behind}");
    }
    // 342 ms are 32,832 samples, more than are kept: it starts again there.
    assert_eq!(turn(702), (false, None));
    let (jumped, now) = turn(707);
    assert!(jumped && near(now, behind), "{now:?}, {behind}");
    let (jumped, now) = turn(712);
    assert!(!jumped && near(now, behind), "{now:?}, {behind}");
}
