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
    (
        Deck {
            pull,
            rx,
            stylus,
            out: None,
            start: 1,
        },
        clock,
    )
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

/// Sound whose time is not known (the media clock went away in the middle
/// of a turn) is not kept to be laid down at a wrong one.
#[test]
fn sound_without_a_time_is_dropped() {
    let (mut deck, clock) = deck();
    let tape = Tape::default();
    deck.turn(&tape, || APART);
    clock.sleep_until(START + 5_000_000);
    let goes = || {
        clock.set_ready(false);
        APART
    };
    assert!(!deck.turn(&tape, goes));
    assert_eq!(deck.pull.stats().frames(), 480);
    assert!(deck.stylus.fifo().is_empty());
    assert!(!tape.reaches(1), "nothing written");
}

/// dstack #728: a deck that also sends takes the app's tape by its own two
/// clocks; what was not in time is counted.
#[test]
fn a_deck_that_sends_takes_the_app_s_tape() {
    let config = Config::new("tape-sends", "/nowhere/tape.toml")
        .rx(["L", "R"])
        .tx(["L", "R"])
        .sample_rate(RATE);
    let (head, _lane) = Head::new(&config.device().unwrap()).unwrap();
    let (mut deck, clock) = deck();
    let app = Arc::new(Tape::default());
    deck.out = Some((head, Arc::clone(&app)));
    let mut sent = Sent::default();
    let mut send = |deck: &mut Deck, ms: u64| {
        clock.sleep_until(START + ms * 1_000_000);
        let wall = || clock.now_ns().unwrap() as i64 + APART;
        deck.send(wall, &mut sent);
        sent
    };
    let at = place(START as i64 + APART + 100_000_000);
    app.write(at, &[[0.5; 2]; 480]);
    assert_eq!(send(&mut deck, 0), Sent::default());
    // It ends at 110 ms: from then on each 100 ms are 100 ms of silence.
    let silent = send(&mut deck, 160).silent;
    let later = send(&mut deck, 260).silent - silent;
    assert!(
        silent > 0 && later.abs_diff(4_800) <= 64,
        "{silent}, {later}"
    );
}

/// Dropped, the app's side takes the deck away, and with it the ports.
#[test]
fn nothing_is_left_of_a_device_after_its_stop() {
    let shared = Arc::<Shared>::default();
    let (deck, clock) = deck();
    *held(&shared.deck) = Some(deck);
    drop(Cleared(Arc::clone(&shared)));
    assert!(held(&shared.deck).is_none());
    assert_eq!(Arc::strong_count(&clock), 1);
}
