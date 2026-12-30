// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use super::*;

const NOW: u64 = 85_000_000_000_123;

/// Frames that say which they are.
fn count(from: u16, to: u16) -> Vec<Frame> {
    (from..to).map(|n| [f32::from(n), -f32::from(n)]).collect()
}

fn left(tape: &Tape, from: u64, count: usize) -> Vec<f32> {
    tape.read(from, count)
        .iter()
        .map(|frame| frame[0])
        .collect()
}

#[test]
fn a_time_has_its_place() {
    assert_eq!(place(1_000_000_000), 48_000);
    // A slot of the grid begins at a whole number of 100 ns, a little too early.
    assert_eq!(place(1_800_000_000_033_333_300), 86_400_000_001_600);
    assert_eq!(place(10_416), 0);
    assert_eq!(place(10_417), 1);
    assert_eq!(place(-1_000_000_000), 0);
}

#[test]
fn what_was_not_written_is_silent() {
    let tape = Tape::default();
    assert_eq!(left(&tape, NOW, 2), [0.0, 0.0], "nothing yet");
    tape.write(NOW, &count(1, 4));
    tape.write(NOW + 5, &count(6, 8));
    assert_eq!(
        left(&tape, NOW - 1, 9),
        [0.0, 1.0, 2.0, 3.0, 0.0, 0.0, 6.0, 7.0, 0.0]
    );
    assert_eq!(tape.read(NOW + 1, 1), [[2.0, -2.0]], "both sides");
    assert_eq!([7, 8].map(|n| tape.reaches(NOW + n)), [true, false]);
}

#[test]
fn sound_that_comes_again_takes_the_place() {
    let tape = Tape::default();
    tape.write(NOW, &count(1, 6));
    tape.write(NOW + 1, &count(11, 13));
    assert_eq!(left(&tape, NOW, 6), [1.0, 11.0, 12.0, 0.0, 0.0, 0.0]);
    assert_eq!([3, 4].map(|n| tape.reaches(NOW + n)), [true, false]);
    // What was there does not come back after a gap.
    tape.write(NOW + 5, &count(21, 22));
    assert_eq!(left(&tape, NOW, 6), [1.0, 11.0, 12.0, 0.0, 0.0, 21.0]);
}

#[test]
fn it_keeps_ten_seconds() {
    let tape = Tape::default();
    tape.write(NOW, &count(1, 4));
    tape.write(NOW + LENGTH, &count(11, 13));
    assert_eq!(left(&tape, NOW, 4), [0.0, 0.0, 3.0, 0.0]);
    assert_eq!(left(&tape, NOW + LENGTH, 3), [11.0, 12.0, 0.0]);
    // The gap goes over the end of the loop and must not bring anything old back.
    tape.write(NOW + LENGTH + 100, &count(21, 22));
    assert_eq!(left(&tape, NOW + LENGTH + 2, 2), [0.0, 0.0]);
}

#[test]
fn whoever_listens_gets_every_sample_once() {
    let tape = Tape::default();
    assert_eq!(tape.since(0), (vec![], 0));
    tape.write(NOW, &count(1, 4));
    assert_eq!(tape.since(0), (vec![], NOW + 3), "it begins now");
    assert_eq!(tape.since(NOW + 1), (count(2, 4), NOW + 3));
    assert_eq!(tape.since(NOW + 3), (vec![], NOW + 3));
    // It was ahead of a clock that was set back a little.
    assert_eq!(tape.since(NOW + 9), (vec![], NOW + 3));
    tape.write(NOW + LENGTH, &count(7, 8));
    assert_eq!(tape.since(NOW + 1), (vec![], NOW + LENGTH + 1));
    let (kept, _) = tape.since(NOW + 2);
    assert_eq!(kept.len() as u64, LENGTH - 1);
    assert_eq!([kept[0][0], kept[kept.len() - 1][0]], [3.0, 7.0]);
}

#[test]
fn a_clock_that_was_set_begins_a_new_tape() {
    for other in [NOW + 3 * LENGTH, NOW - 3 * LENGTH] {
        let tape = Tape::default();
        tape.write(NOW, &count(1, 4));
        tape.write(other + 1, &count(11, 13));
        assert_eq!(left(&tape, other, 4), [0.0, 11.0, 12.0, 0.0]);
        assert_eq!(left(&tape, NOW, 3), [0.0; 3]);
    }
}

/// dstack #728: a piece for the way out, with what nobody wrote since the
/// tape's first sound. One that is not whole yet is given only at its last
/// moment.
#[test]
fn a_piece_tells_what_nobody_wrote() {
    let tape = Tape::default();
    let cut = |from, last| {
        let mut out = [9.0; 12];
        let cut = tape.cut(from, &mut out, last);
        (cut.map(|cut| (cut.written, cut.missing)), out)
    };
    assert_eq!(cut(NOW, false).0, None, "nothing yet");
    assert_eq!(cut(NOW, true), (Some((0, 0)), [0.0; 12]));
    assert!(!tape.has(NOW));
    tape.write(NOW + 2, &count(1, 2));
    tape.write(NOW + 4, &count(3, 4));
    assert_eq!([1, 2].map(|n| tape.has(NOW + n)), [false, true]);
    assert_eq!(cut(NOW, false).0, None, "one short");
    let (found, out) = cut(NOW, true);
    assert_eq!(found, Some((2, 2)));
    assert_eq!(out[..6], [0.0, 0.0, 1.0, 0.0, 3.0, 0.0]);
    assert_eq!(out[6..], [0.0, 0.0, -1.0, 0.0, -3.0, 0.0]);
    tape.write(NOW + 5, &count(4, 5));
    assert_eq!(cut(NOW, false).0, Some((3, 1)), "it reaches its end");
    // What the tape no longer keeps is not taken for what lies there now.
    tape.write(NOW + LENGTH + 2, &count(7, 8));
    let (found, out) = cut(NOW, false);
    assert_eq!(found, Some((2, 2)));
    assert_eq!(out[2], 0.0);
}
