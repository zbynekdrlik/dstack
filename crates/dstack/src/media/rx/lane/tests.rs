// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use super::*;

#[test]
fn placed_frames_join_the_run_they_touch_and_a_gap_starts_another() {
    let mut p = Placed::default();
    assert!(!p.covers(0, 1));
    p.add(0, 32);
    p.add(32, 64);
    assert!(p.covers(0, 64), "joined at the edge");
    p.add(96, 128);
    assert!(!p.covers(64, 96), "the gap is no run");
    assert!(!p.covers(32, 128), "two runs are not one");
    assert!(p.covers(96, 128));
    // A filler of the gap joins the newest run it touches.
    p.add(64, 96);
    assert!(p.covers(64, 128));
    // A packet past a run's start but inside it, and one overlapping.
    p.add(120, 140);
    assert!(p.covers(96, 140));
    assert!(!p.covers(96, 141));
    p.clear();
    assert!(!p.covers(0, 32));
}

#[test]
fn past_the_runs_it_keeps_the_oldest_is_forgotten() {
    let mut p = Placed::default();
    for k in 0..PLACED_RUNS as u64 + 1 {
        p.add(64 * k, 64 * k + 32);
    }
    assert!(!p.covers(0, 32), "forgotten: a copy of it plays again");
    assert!(p.covers(64, 96));
    let last = 64 * PLACED_RUNS as u64;
    assert!(p.covers(last, last + 32));
}
