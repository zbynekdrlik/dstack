// SPDX-License-Identifier: MIT OR Apache-2.0

//! The lossy, jittery stand-in's short runs (for the mutation gate; the
//! long ones are `tests/it/lossy.rs`).

use super::sim::{MS, Path, Plan, run, wifi};

/// The stated bounds (`tests/it/lossy.rs`), 20 s: nothing concealed.
#[test]
fn nothing_is_concealed_within_the_stated_loss_and_jitter_short() {
    let o = run(Plan {
        rate: 48_000,
        frames: 240,
        drift_ppm: 100.0,
        seconds: 20,
        step_ns: MS,
        forward: wifi(),
        back: wifi(),
        settle_ns: 10_000 * MS,
        seed: 11,
    });
    let c = o.counts;
    assert_eq!(
        (c.concealed, c.too_late, o.wrong, c.refused),
        (0, 0, 0, 0),
        "{o:?}"
    );
    assert!(c.lost > 300 && c.asked >= c.lost, "{o:?}");
    assert!(c.lost - c.recovered <= o.pending as u64, "{o:?}");
    assert!(o.fill_min_ms > 100.0 && o.fill_max_ms < 340.0, "{o:?}");
}

/// The line follows a sender 300 ppm fast within minutes.
#[test]
fn the_line_follows_a_fast_sender() {
    let o = run(Plan {
        rate: 8_000,
        frames: 40,
        drift_ppm: 300.0,
        seconds: 420,
        step_ns: 5 * MS,
        forward: Path {
            jitter_ns: 10 * MS,
            ..Path::clean()
        },
        back: Path::clean(),
        settle_ns: 300_000 * MS,
        seed: 7,
    });
    let c = o.counts;
    assert_eq!((c.concealed, c.too_late, o.wrong), (0, 0, 0), "{o:?}");
    assert!((o.ppm - 300.0).abs() < 30.0, "{o:?}");
    assert!(o.fill_min_ms > 285.0 && o.fill_max_ms < 320.0, "{o:?}");
}

/// Past the bounds (most datagrams lost) it conceals, and says so.
#[test]
fn past_the_bounds_it_conceals_and_counts_it() {
    let lossy = Path {
        loss: 0.7,
        ..wifi()
    };
    let o = run(Plan {
        rate: 48_000,
        frames: 240,
        drift_ppm: 0.0,
        seconds: 10,
        step_ns: MS,
        forward: lossy,
        back: lossy,
        settle_ns: 0,
        seed: 4,
    });
    assert!(o.counts.concealed > 0 && o.counts.too_late > 0, "{o:?}");
    assert_eq!(o.wrong, 0, "{o:?}");
}

/// No resends at all (the NACKs all lost): every loss released is a packet
/// of silence.
#[test]
fn without_resends_every_loss_is_a_packet_of_silence() {
    let o = run(Plan {
        rate: 48_000,
        frames: 240,
        drift_ppm: 0.0,
        seconds: 10,
        step_ns: MS,
        forward: Path {
            loss: 0.05,
            ..Path::clean()
        },
        back: Path {
            loss: 1.0,
            ..Path::clean()
        },
        settle_ns: 0,
        seed: 5,
    });
    let c = o.counts;
    assert!(c.lost > 20, "{o:?}");
    assert_eq!(c.recovered, 0, "{o:?}");
    // A loss in the last buffer's worth (60 packets) is not released yet.
    // Whole packets of silence, but for the last one released when the
    // run ends inside it (the release stopped `released % 240` frames in).
    // Nothing else can be partial here: the forward path loses whole
    // datagrams and no resend comes, so a packet is all there or all
    // silence, and only the run's end cuts one.
    let part = c.concealed % 240;
    assert!(part == 0 || part == o.released % 240, "{o:?}");
    assert!(
        c.concealed / 240 <= c.lost && c.concealed / 240 + 60 >= c.lost,
        "{o:?}"
    );
    assert_eq!(o.wrong, 0, "{o:?}");
}
