// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #543: the far transport on a lossy, jittery loopback stand-in
//! (`sim/harness.rs`, fake clocks), long runs. The stated bounds: 5 % of
//! the datagrams lost each way, 3 ms + 0-30 ms of jitter, a 100 ms delay
//! burst of 200 ms every 5 s (reordering them behind later ones), the
//! sender's clock up to 300 ppm off. Within them nothing is concealed,
//! nothing comes too late and every released frame is the sender's.

#[path = "sim/harness.rs"]
mod sim;

mod lib {
    pub use dstack_far::receive::{Counts, Due, FarBuffer, Settings};
    pub use dstack_far::send::Packets;
    pub use dstack_far::wire;
}

use dstack_far::receive::Settings;
use sim::{MS, Path, Plan, run, run_with, wifi};

use crate::one_device;

#[test]
fn nothing_is_concealed_within_the_stated_loss_and_jitter() {
    let _one = one_device::hold();
    for (seed, drift) in [(1, 100.0), (2, -100.0), (3, 0.0)] {
        let o = run(Plan {
            rate: 48_000,
            frames: 240,
            drift_ppm: drift,
            seconds: 60,
            step_ns: MS,
            forward: wifi(),
            back: wifi(),
            settle_ns: 20_000 * MS,
            seed,
        });
        let c = o.counts;
        assert_eq!(
            (c.concealed, c.too_late, o.wrong, c.refused),
            (0, 0, 0, 0),
            "{o:?}"
        );
        // The loss and the bursts' reordering happened, and came back.
        assert!(c.lost > 1000 && c.asked >= c.lost, "{o:?}");
        // Every lost packet came back in time, but those still asked at
        // the end.
        assert!(c.lost - c.recovered <= o.pending as u64, "{o:?}");
        assert!(c.duplicates > 100, "{o:?}");
        assert!(o.released > 55 * 48_000, "{o:?}");
        // The fill stays around the buffer (300 ms and a packet, less the
        // newest arrival's jitter).
        assert!(o.fill_min_ms > 100.0 && o.fill_max_ms < 340.0, "{o:?}");
    }
}

/// Half an hour with the sender's clock 300 ppm off either way: the line
/// follows it, the fill stays put and nothing drains.
#[test]
fn the_buffer_holds_against_a_drifting_sender_for_half_an_hour() {
    let _one = one_device::hold();
    for drift in [300.0, -300.0] {
        let o = run(Plan {
            rate: 8_000,
            frames: 40,
            drift_ppm: drift,
            seconds: 1800,
            step_ns: 5 * MS,
            forward: Path {
                jitter_ns: 10 * MS,
                ..Path::clean()
            },
            back: Path::clean(),
            settle_ns: 600_000 * MS,
            seed: 7,
        });
        let c = o.counts;
        assert_eq!((c.concealed, c.too_late, o.wrong), (0, 0, 0), "{o:?}");
        assert!((o.ppm - drift).abs() < 5.0, "{o:?}");
        assert!(o.fill_min_ms > 280.0 && o.fill_max_ms < 320.0, "{o:?}");
    }
}

/// A fixed 1.5 s buffer on a slow Wi-Fi path (dstack #543, the re-ask
/// back-off): 5 % lost each way, 0-30 ms jitter, and every 10 s a 5 s
/// stretch where each way takes 350 ms more (a round trip of ~0.7 s, far
/// past the asks' longest wait). Nothing is concealed, and a lost packet is
/// asked a few times, not the fixed retry's ~100.
#[test]
fn a_fixed_1_5_s_buffer_recovers_on_a_slow_path_with_few_asks() {
    let _one = one_device::hold();
    let slow = Path {
        burst_every_ns: 10_000 * MS,
        burst_len_ns: 5_000 * MS,
        burst_extra_ns: 350 * MS,
        ..wifi()
    };
    for seed in [11, 12, 13] {
        let o = run_with(
            Plan {
                rate: 48_000,
                frames: 240,
                drift_ppm: 0.0,
                seconds: 60,
                step_ns: MS,
                forward: slow,
                back: slow,
                settle_ns: 20_000 * MS,
                seed,
            },
            // v0.6.285's fixed 1.5 s buffer, named (the default is the
            // variable one since v0.6.286: its own test below).
            Settings {
                buffer_ns: 1_500_000_000,
                max_buffer_ns: 1_500_000_000,
                ..Settings::default()
            },
        );
        let c = o.counts;
        assert_eq!((c.concealed, c.too_late, o.wrong), (0, 0, 0), "{o:?}");
        assert!(c.lost > 300, "{o:?}");
        assert!(c.asked <= 4 * c.lost, "{o:?}");
    }
}

/// The default (variable) buffer on the same slow path: the 300 ms floor
/// is shorter than the round trip, so the first slow stretch's resends
/// come too late; each grows the buffer by how late it came, so at most
/// 10 datagrams of the minute are lost (a fixed 300 ms buffer: 286).
#[test]
fn the_variable_default_grows_on_a_slow_path_and_loses_at_most_10_datagrams() {
    let _one = one_device::hold();
    let slow = Path {
        burst_every_ns: 10_000 * MS,
        burst_len_ns: 5_000 * MS,
        burst_extra_ns: 350 * MS,
        ..wifi()
    };
    for seed in [11, 12, 13] {
        let o = run_with(
            Plan {
                rate: 48_000,
                frames: 240,
                drift_ppm: 0.0,
                seconds: 60,
                step_ns: MS,
                forward: slow,
                back: slow,
                settle_ns: 20_000 * MS,
                seed,
            },
            Settings::default(),
        );
        let c = o.counts;
        assert_eq!((o.wrong, c.idles, c.restarts), (0, 0, 0), "{o:?}");
        // A handful too late, all at the first slow stretch's start (a
        // fixed 300 ms buffer: 286 too late, 68640 frames concealed).
        assert!(c.holds >= 1 && c.too_late <= 10, "{o:?}");
        assert!(c.concealed <= 10 * 240, "{o:?}");
        assert!(c.asked <= 4 * c.lost, "{o:?}");
    }
}
