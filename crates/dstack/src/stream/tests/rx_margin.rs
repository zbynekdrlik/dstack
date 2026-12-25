// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! dstack #688: a pump more than W and at most the RX margin late still
//! runs its blocks. stream-snv's OBS (W 6 ms, it sends too) lost received
//! sound 8 times in 33 h with its pump 6.7 to 16.1 ms late, while the
//! samples stood in the RX rings.

use super::*;

/// How late a block may run here: 2.5 blocks past W (1 ms).
const RX_MARGIN: u64 = WORK_MARGIN + 5 * B / 2 + 64;
const TWO: Timing = Timing {
    rx_margin: RX_MARGIN,
    ..TIMING
};

/// RX 1 (the counter) into TX 1, its first media step at `T`; returns the
/// time it asks to wake at.
fn started() -> (Rig, u64) {
    let map = Map {
        rx: vec![0],
        tx: vec![0],
    };
    let mut r = rig_at(map, &[0], &[0], TWO);
    fill(&r, 0, T - 1_000, 40_000, counter);
    let wake = r.pump.media(T, 0);
    (r, wake)
}

#[test]
fn a_pump_later_than_w_keeps_every_received_sample_and_loses_only_what_was_sent() {
    for behind in [WORK_MARGIN + 1, 200, RX_MARGIN] {
        let (mut r, w) = started();
        let ran = r.stats.view().blocks;
        let now = w + behind;
        // The first late block's output stamp, W after its due time. The TX
        // thread sent every stamp before `now` as silence.
        let stamp = w + WORK_MARGIN;
        let sent = usize::try_from(now - stamp).unwrap();
        assert_eq!(engine_at(&r, 0, stamp, sent), (vec![0; sent], sent));
        let wake = r.pump.media(now, 0);
        let blocks = behind / B + 1;
        assert_eq!(wake, w + blocks * B, "{behind}: the schedule goes on");
        let v = r.stats.view();
        assert_eq!((v.rebootstraps, v.missed), (0, 0), "{behind}: {v:?}");
        assert_eq!(v.blocks, ran + blocks, "{behind}");
        // The app got every sample: its copies follow each other, the ones
        // still ahead of the TX thread sent in time.
        let n = usize::try_from(blocks * B).unwrap();
        let want: Vec<i32> = (stamp..).take(n).map(|p| counter(p - D)).collect();
        assert_eq!(engine_at(&r, 0, stamp, n), (want, 0), "{behind}");
        // The blocks with a stamp already sent, no other.
        let late = (now - stamp).div_ceil(B);
        assert!(late < blocks, "some went out in time");
        assert_eq!(v.writes_after_send, late, "{behind}: {v:?}");
    }
}

#[test]
fn a_pump_later_than_the_rx_margin_starts_again() {
    let (mut r, w) = started();
    r.pump.media(w + RX_MARGIN + 1, 0);
    let v = r.stats.view();
    assert_eq!((v.rebootstraps_late, v.rebootstraps), (1, 1), "{v:?}");
    assert_eq!(v.missed, RX_MARGIN / B + 1);
}

#[test]
fn the_rx_margin_is_in_no_path_and_a_schedule_s_own_margin_replaces_it() {
    assert_eq!(TWO.offset(), TIMING.offset());
    assert_eq!(TIMING.rx_margin, TIMING.margin, "W unless set");
    // The TX fill judges its schedule by one margin of its own.
    let own = Blocks::bootstrap(T, TWO).with_margin(WORK_MARGIN);
    let mut late = own;
    assert!(matches!(
        late.next(own.due() + WORK_MARGIN + 1),
        Due::Rebootstrap {
            cause: Cause::Late,
            ..
        }
    ));
}

#[test]
fn the_device_s_rx_margin_is_never_under_its_w() {
    let mut cfg = DeviceConfig::from_toml(TEST_DEVICE).unwrap();
    assert_eq!(cfg.rx_work_margin, None);
    assert_eq!(Timing::of(&cfg).rx_margin, cfg.work_margin);
    cfg.rx_work_margin = Some(1_440);
    let t = Timing::of(&cfg);
    assert_eq!((t.margin, t.rx_margin), (cfg.work_margin, 1_440));
    cfg.work_margin = 2_000;
    assert_eq!(Timing::of(&cfg).rx_margin, 2_000);
    // The engine's counts hand it on (the watch's line reads it there).
    assert_eq!(PumpStats::new(TWO, RATE).timing(), TWO);
}
