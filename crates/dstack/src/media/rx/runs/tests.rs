use std::sync::Arc;

use super::*;

fn starts(l: &LostRuns) -> Vec<u64> {
    l.runs().iter().map(|r| r.start).collect()
}

#[test]
fn a_reader_s_first_look_only_learns() {
    let r = Runs::default();
    r.record(10, 32);
    // Between records the writer's two counts agree.
    assert_eq!(r.begun.load(Ordering::Relaxed), 1);
    assert_eq!(r.written.load(Ordering::Relaxed), 1);
    let mut seen = RunsSeen::default();
    assert_eq!(r.read(&mut seen), LostRuns::default());
    r.record(100, 64);
    r.record(200, 96);
    assert_eq!(r.begun.load(Ordering::Relaxed), 3);
    let l = r.read(&mut seen);
    assert_eq!(
        l.runs(),
        [
            Run {
                start: 100,
                frames: 64
            },
            Run {
                start: 200,
                frames: 96
            }
        ]
    );
    assert_eq!(l.dropped, 0);
    // Nothing new: nothing listed.
    assert_eq!(r.read(&mut seen), LostRuns::default());
}

#[test]
fn more_runs_than_kept_list_the_newest_and_count_the_rest() {
    let r = Runs::default();
    let mut seen = RunsSeen::default();
    r.read(&mut seen);
    for k in 0..RUNS as u64 + 8 {
        r.record(k * 100, k + 1);
    }
    let l = r.read(&mut seen);
    assert_eq!(l.runs().len(), RUNS);
    assert_eq!(l.dropped, 8);
    assert_eq!(
        l.runs()[0],
        Run {
            start: 800,
            frames: 9
        }
    );
    assert_eq!(
        l.runs()[RUNS - 1],
        Run {
            start: (RUNS as u64 + 7) * 100,
            frames: RUNS as u64 + 8
        }
    );
    // Exactly RUNS since the last look: all listed.
    for k in 0..RUNS as u64 {
        r.record(k, 1);
    }
    let l = r.read(&mut seen);
    assert_eq!((l.runs().len(), l.dropped), (RUNS, 0));
    assert_eq!(starts(&l), (0..RUNS as u64).collect::<Vec<_>>());
}

#[test]
fn two_readers_each_see_every_run() {
    let r = Runs::default();
    let (mut a, mut b) = (RunsSeen::default(), RunsSeen::default());
    r.read(&mut a);
    r.read(&mut b);
    r.record(1, 1);
    assert_eq!(starts(&r.read(&mut a)), [1]);
    r.record(2, 1);
    assert_eq!(starts(&r.read(&mut b)), [1, 2]);
    assert_eq!(starts(&r.read(&mut a)), [2]);
}

#[test]
fn runs_the_writer_began_over_while_read_are_dropped_never_listed() {
    let r = Runs::default();
    let mut seen = RunsSeen::default();
    for k in 0..30 {
        r.record(k, 1);
    }
    r.read(&mut seen);
    for k in 30..40 {
        r.record(k, 1);
    }
    // As if the writer had begun run 63 while this look read: runs 30 and
    // 31's entries (31 and 32 over them) may be torn.
    r.begun.store(64, Ordering::Relaxed);
    let l = r.read(&mut seen);
    assert_eq!(starts(&l), (32..40).collect::<Vec<_>>());
    assert_eq!(l.dropped, 2);
    // One begun past those written, as the writer always leaves it between
    // its stores: nothing within the last RUNS is torn.
    for k in 40..45 {
        r.record(k, 1);
    }
    r.begun.store(46, Ordering::Relaxed);
    let l = r.read(&mut seen);
    assert_eq!(starts(&l), (40..45).collect::<Vec<_>>());
    assert_eq!(l.dropped, 0);
    // The writer a whole ring past what this look read: every run dropped.
    for k in 45..48 {
        r.record(k, 1);
    }
    r.begun.store(48 + RUNS as u64 + 5, Ordering::Relaxed);
    let l = r.read(&mut seen);
    assert_eq!((l.runs().len(), l.dropped), (0, 3));
}

#[test]
fn a_count_below_the_last_look_is_a_new_count_from_0() {
    let r = Runs::default();
    let mut seen = RunsSeen(Some(50));
    r.record(7, 1);
    let l = r.read(&mut seen);
    assert_eq!((starts(&l), l.dropped), (vec![7], 0));
    r.record(8, 1);
    assert_eq!(starts(&r.read(&mut seen)), [8]);
    // At the last look's count exactly: nothing new.
    assert_eq!(r.read(&mut seen), LostRuns::default());
}

#[test]
fn a_reader_beside_the_writer_never_lists_a_torn_run() {
    // Each run's frames equal its start: a torn entry would mix two runs.
    let r = Arc::new(Runs::default());
    const N: u64 = 200_000;
    let mut seen = RunsSeen::default();
    r.read(&mut seen);
    let w = Arc::clone(&r);
    let writer = std::thread::spawn(move || {
        for k in 1..=N {
            w.record(k, k);
        }
    });
    let (mut listed, mut dropped, mut last) = (0u64, 0u64, 0u64);
    loop {
        let done = writer.is_finished();
        let l = r.read(&mut seen);
        for run in l.runs() {
            assert_eq!(run.start, run.frames, "torn: {run:?}");
            assert!(run.start > last, "{} after {last}", run.start);
            last = run.start;
        }
        listed += l.runs().len() as u64;
        dropped += l.dropped;
        if done {
            break;
        }
    }
    writer.join().unwrap();
    assert_eq!(listed + dropped, N);
    assert_eq!(last, N, "the newest run is listed");
}
