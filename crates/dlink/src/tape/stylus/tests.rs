// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use super::*;
use crate::tape::place;

const SECOND: i64 = 1_000_000_000;

/// A second of the day that is far from the beginning of the tape.
const NOON: i64 = 43_200 * SECOND;

#[test]
fn sound_goes_on_the_tape_by_the_time_of_its_last_sample() {
    for (rate, off) in [(96_000, 2), (48_000, 2), (44_100, 3)] {
        let tape = Tape::default();
        let mut stylus = Stylus::new(rate).unwrap();
        // Silence, and then a step. It comes in pieces that fit nothing.
        let step = rate as usize / 2 + 7;
        let mut sent = 0;
        while sent < rate as usize {
            let count = (rate as usize - sent).min(777);
            let level = |n: usize| if n < step { 0.0 } else { 0.5 };
            let sides = [1.0, -1.0];
            let fifo = Arc::clone(stylus.fifo());
            let took = fifo.push_with(count, |n, side| level(sent + n) * sides[side]);
            assert_eq!(took, count);
            sent += count;
            let now = NOON + sent as i64 * SECOND / i64::from(rate);
            assert!(!stylus.write(&tape, now, 96), "{rate}: it goes on");
        }
        let place = place(NOON) + step as u64 * u64::from(RATE) / u64::from(rate);
        let heard = tape.read(place - 200, 400);
        let rises = heard.iter().position(|frame| frame[0] >= 0.25).unwrap();
        assert!(rises.abs_diff(200) <= off, "{rate}: {rises}");
        let near = |frame: &Frame, level: f32| {
            (frame[0] - level).abs() < 1e-3 && (frame[1] + level).abs() < 1e-3
        };
        assert!(heard[..100].iter().all(|frame| near(frame, 0.0)), "{rate}");
        assert!(heard[300..].iter().all(|frame| near(frame, 0.5)), "{rate}");
    }
}

/// What waits for a full piece is not on the tape yet, and what is there
/// ends that much earlier.
#[test]
fn what_waits_for_a_full_piece_takes_no_place() {
    let tape = Tape::default();
    let mut stylus = Stylus::new(RATE).unwrap();
    stylus.fifo().push_with(PIECE + 50, |_, _| 0.5);
    assert!(!stylus.write(&tape, NOON, 96));
    let end = place(NOON) - 50;
    assert_eq!([0, 1].map(|n| tape.reaches(end + n)), [true, false]);
    let begins = end - PIECE as u64;
    assert_eq!(tape.read(begins - 1, 2), [[0.0; 2], [0.5; 2]]);
}

/// The most one pull gives fits, whatever waited.
#[test]
fn the_longest_pull_fits_beside_what_waits() {
    let mut stylus = Stylus::new(96_000).unwrap();
    let fifo = Arc::clone(stylus.fifo());
    let most = crate::bridge::pull::reach(fifo.capacity());
    assert_eq!(most, 32_768);
    fifo.push_with(PIECE - 1, |_, _| 0.0);
    stylus.write(&Tape::default(), NOON, 96);
    assert_eq!(fifo.len(), PIECE - 1);
    assert_eq!(fifo.push_with(most, |_, _| 0.0), most);
}

#[test]
fn sound_stays_in_one_piece_until_its_time_is_far_off() {
    let tape = Tape::default();
    let mut needle = Needle::default();
    let one = [[1.0, 1.0]; 48];
    let ms = |n: u64| 48_000_000 + n * 48;
    assert!(!needle.write(&tape, ms(0), 96, &[]));
    assert_eq!(needle.next, None, "nothing came yet");
    assert!(!needle.write(&tape, ms(0), 96, &one));
    assert_eq!(needle.next, Some((ms(1), 96)));
    assert!(!needle.write(&tape, ms(3), 96, &one));
    assert_eq!(needle.next, Some((ms(2), 96)), "2 ms too early");
    assert!(!needle.write(&tape, 0, 96, &[]));
    assert!(!needle.write(&tape, ms(0), 96, &one));
    assert_eq!(needle.next, Some((ms(3), 96)), "2 ms too late");
    assert!(needle.write(&tape, ms(5) + 1, 96, &one));
    assert_eq!(needle.next, Some((ms(6) + 1, 96)), "one sample more");
    assert!(needle.write(&tape, ms(4), 96, &one));
    assert_eq!(needle.next, Some((ms(5), 96)), "one sample less");
    let heard = tape.read(ms(2), 250);
    assert_eq!(heard[47], [1.0; 2]);
    assert_eq!([48, 95, 144, 145].map(|n| heard[n]), [[0.0; 2]; 4]);
    assert_eq!([96, 143].map(|n| heard[n]), [[1.0; 2]; 2]);
}

/// Another latency moves the time for good, however little.
#[test]
fn another_latency_places_the_sound_anew() {
    let tape = Tape::default();
    let mut needle = Needle::default();
    let one = [[1.0, 1.0]; 48];
    assert!(!needle.write(&tape, 48_000_000, 192, &one));
    assert!(needle.write(&tape, 48_000_000, 96, &one));
    assert_eq!(needle.next, Some((48_000_048, 96)));
    assert!(!needle.write(&tape, 48_000_050, 96, &one));
    assert_eq!(needle.next, Some((48_000_096, 96)));
}
