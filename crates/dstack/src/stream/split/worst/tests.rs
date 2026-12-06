use super::*;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// A drain whose every field is `k` (wall time `wall`), so a torn read
/// shows as fields that disagree.
fn drain(wall: u64, k: u64) -> Drain {
    Drain {
        wall_ns: wall,
        gap_ns: Some(k),
        shape: DrainShape {
            datagrams: k,
            slots: k,
            slot_max: k,
            capped: !k.is_multiple_of(2),
            read_max_ns: k,
            slow_reads: k,
        },
    }
}

#[test]
fn a_second_without_a_drain_has_no_worst() {
    let s = WorstDrains::default();
    assert_eq!(s.take(), None, "before any drain");
    let mut w = WorstWriter::default();
    w.record(&s, drain(5, 1));
    assert_eq!(s.take(), Some(drain(5, 1)));
    assert_eq!(
        s.take(),
        None,
        "a quiet second: the last one's is not repeated"
    );
}

#[test]
fn the_worst_drain_is_the_longest_by_wall_time_and_a_tie_keeps_the_first() {
    let s = WorstDrains::default();
    let mut w = WorstWriter::default();
    w.record(&s, drain(5_000, 1));
    w.record(&s, drain(9_000, 2));
    w.record(&s, drain(7_000, 3));
    w.record(&s, drain(9_000, 4));
    assert_eq!(s.take(), Some(drain(9_000, 2)));
    // The next second starts afresh: a shorter drain is its worst.
    w.record(&s, drain(1_000, 5));
    w.record(&s, drain(800, 6));
    assert_eq!(s.take(), Some(drain(1_000, 5)));
}

#[test]
fn a_drain_after_the_take_s_epoch_move_is_the_next_second_s() {
    let s = WorstDrains::default();
    let mut w = WorstWriter::default();
    w.record(&s, drain(5_000, 1));
    // The watch moves the epoch; the pump's next drain (longer) comes
    // before the watch reads: it is the new second's, the closed one
    // keeps its own.
    let closed = s.close();
    w.record(&s, drain(9_000, 2));
    assert_eq!(s.read(closed), Some(drain(5_000, 1)));
    // Shorter drains of the new second leave its first worst.
    w.record(&s, drain(3_000, 3));
    assert_eq!(s.take(), Some(drain(9_000, 2)));
    // A second after it: afresh, never the last one's again.
    w.record(&s, drain(2_000, 4));
    assert_eq!(s.take(), Some(drain(2_000, 4)));
    assert_eq!(s.take(), None);
}

#[test]
fn the_two_seconds_records_alternate() {
    assert_eq!(parity(0), 0);
    assert_eq!(parity(1), 1);
    assert_eq!(parity(2), 0);
    assert_eq!(parity(7), 1);
    let s = WorstDrains::default();
    let mut w = WorstWriter::default();
    // Three seconds, each read only after the next one's drain.
    for k in 1..4 {
        w.record(&s, drain(100 * k, k));
        let closed = s.close();
        w.record(&s, drain(1, 10 + k));
        assert_eq!(s.read(closed), Some(drain(100 * k, k)), "second {k}");
        assert_eq!(s.take(), Some(drain(1, 10 + k)));
    }
}

#[test]
fn a_record_carries_no_gap_for_the_first_drain_and_rounds_to_whole_us() {
    let s = WorstDrains::default();
    let mut w = WorstWriter::default();
    let first = Drain {
        wall_ns: 74_999,
        gap_ns: None,
        shape: DrainShape {
            datagrams: 512,
            slots: 3,
            slot_max: 512,
            capped: true,
            read_max_ns: 150_999,
            slow_reads: 2,
        },
    };
    w.record(&s, first);
    let got = s.take().unwrap();
    assert_eq!(got, first);
    assert_eq!(
        WorstDrain::from(got),
        WorstDrain {
            us: 74,
            datagrams: 512,
            slots: 3,
            slot_max: 512,
            capped: true,
            gap_us: None,
            read_max_us: 150,
            slow_reads: 2,
        }
    );
    w.record(
        &s,
        Drain {
            gap_ns: Some(1_333_999),
            ..Drain::default()
        },
    );
    let got = s.take().unwrap();
    assert_eq!(got.gap_ns, Some(1_333_999));
    assert_eq!(WorstDrain::from(got).gap_us, Some(1_333));
    assert_eq!(gap_word(Some(0)), 1);
    assert_eq!(gap_word(Some(u64::MAX)), u64::MAX);
    assert_eq!(gap_word(None), 0);
}

/// The seqlock under a concurrent writer: every take gives one drain's
/// fields together, never a mix of two writes.
#[test]
fn a_take_never_mixes_two_drains_under_a_concurrent_writer() {
    let s = Arc::new(WorstDrains::default());
    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let s = Arc::clone(&s);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut w = WorstWriter::default();
            let mut k = 1u64;
            // Every drain longer than the one before: each one is written.
            while !stop.load(Ordering::Relaxed) {
                w.record(&s, drain(k, k));
                k += 1;
            }
            k
        })
    };
    let mut seen = 0;
    let mut last = 0;
    // At least 200 000 takes, and on until a take saw a drain: on a busy
    // 2-vCPU runner the writer may not have run once in the first 200 000
    // (Windows CI, 6.12.2026: "no take saw a drain (1 written)"). The
    // deadline keeps a writer that never writes a failure, not a hang.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut takes = 0u32;
    while (takes < 200_000 || seen == 0) && std::time::Instant::now() < deadline {
        takes += 1;
        if let Some(d) = s.take() {
            let k = d.wall_ns;
            assert_eq!(d, drain(k, k), "torn: {d:?}");
            assert!(k > last, "{k} after {last}: a drain reported twice");
            last = k;
            seen += 1;
        }
    }
    stop.store(true, Ordering::Relaxed);
    let wrote = writer.join().unwrap();
    assert!(seen > 0, "no take saw a drain ({wrote} written)");
}
