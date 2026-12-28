// SPDX-License-Identifier: MIT OR Apache-2.0

//! The variable far buffer (dstack #543, owner 10.12.2026): it starts at
//! its floor, a stall past it holds the release (the buffer grows by the
//! stall, nothing is dropped) up to its ceiling, and a calm path brings it
//! back down slowly by releasing a little faster.

use super::*;

pub(super) const VAR: Settings = Settings {
    buffer_ns: 300_000_000,
    max_buffer_ns: 1_500_000_000,
    nack_grace_ns: 10_000_000,
    nack_retry_ns: 15_000_000,
    idle_ns: 3_000_000_000,
};

/// 5 ms datagrams for `seconds`; those sent during `[from, from + stall)`
/// arrive together at its end; `skip` is never sent. Releases every 10 ms
/// up to each arrival and checks every released frame: silence only
/// before the start, then the sender's frames one after another (none
/// dropped, none repeated) but where a datagram never came. Returns the
/// buffer and its counts, the frames released and the silent frames
/// released inside the stream.
fn run(
    settings: Settings,
    seconds: u32,
    from: i64,
    stall: i64,
    skip: Option<u32>,
) -> (FarBuffer, usize, usize) {
    let mut b = FarBuffer::new(settings);
    let mut t = 0i64;
    let (mut released, mut silent) = (0usize, 0usize);
    let mut next = None::<i64>;
    let mut check = |l: Vec<f64>, released: &mut usize, silent: &mut usize| {
        for x in l {
            *released += 1;
            match next {
                None if x == 0.0 => {}
                None => next = Some((x * 32768.0).round() as i64 + 1),
                Some(n) => {
                    let want = from_i16((n % 32768) as i16);
                    if x == 0.0 && want != 0.0 {
                        *silent += 1;
                    } else {
                        assert_eq!(x, want, "frame {n}");
                    }
                    next = Some(n + 1);
                }
            }
        }
    };
    for seq in 0..seconds * 200 {
        let sent = i64::from(seq) * 5 * MS;
        let arrives = if (from..from + stall).contains(&sent) {
            from + stall
        } else {
            sent
        };
        while t + 10 * MS <= arrives {
            t += 10 * MS;
            let l = release(&mut b, t);
            check(l, &mut released, &mut silent);
        }
        if skip != Some(seq) {
            give(&mut b, arrives, seq);
        }
    }
    (b, released, silent)
}

#[test]
fn the_first_datagram_plays_at_the_floor() {
    let mut b = FarBuffer::new(VAR);
    give(&mut b, 10 * MS, 0);
    assert_eq!(b.due(310 * MS - 1), Due::Silence);
    assert_eq!(b.due(310 * MS), Due::Stream(0));
    assert_eq!(b.status(310 * MS).buffer_ms, 300.0);
}

#[test]
fn a_stall_of_a_second_holds_the_release_and_drops_nothing() {
    let (b, released, silent) = run(VAR, 5, 2_000 * MS, 1_000 * MS, None);
    let c = b.counters().read();
    assert_eq!(
        (
            c.concealed,
            c.too_late,
            c.lost,
            c.idles,
            c.restarts,
            c.holds
        ),
        (0, 0, 0, 0, 0, 1),
        "{c:?}"
    );
    assert_eq!(silent, 0);
    assert!(released > 0);
    // The buffer grew by the hold: the stall less the floor, ~0.7 s.
    let ms = b.status(5_000 * MS).buffer_ms;
    assert!((950.0..=1_050.0).contains(&ms), "{ms}");
}

#[test]
fn a_stall_past_the_ceiling_holds_to_the_ceiling_and_conceals_only_the_rest() {
    let (b, _, silent) = run(VAR, 6, 2_000 * MS, 2_500 * MS, None);
    let c = b.counters().read();
    assert_eq!((c.holds, c.idles, c.restarts), (1, 0, 0), "{c:?}");
    assert_eq!(b.status(6_000 * MS).buffer_ms, 1_500.0);
    // Held 1.2 s (0.3 -> 1.5 s), then the last ~1 s of the stall plays
    // as silence: ~48000 frames, not the 300 ms floor's ~2.2 s.
    assert!((44_000..=52_000).contains(&c.concealed), "{c:?}");
    // A frame whose sample is 0 (every 32768th) cannot be told from
    // silence by its value: at most 2 of them in ~48000.
    assert!(
        (silent..=silent + 2).contains(&(c.concealed as usize)),
        "{c:?} {silent}"
    );
}

#[test]
fn a_lost_datagram_among_received_ones_never_holds() {
    let (b, _, silent) = run(VAR, 3, i64::MAX, 0, Some(100));
    let c = b.counters().read();
    assert_eq!((c.holds, c.concealed), (0, 240), "{c:?}");
    assert_eq!(silent, 240);
    assert_eq!(b.status(3_000 * MS).buffer_ms, 300.0);
}

#[test]
fn a_fixed_buffer_never_holds() {
    let fixed = Settings {
        max_buffer_ns: 300_000_000,
        ..VAR
    };
    let (b, _, _) = run(fixed, 4, 2_000 * MS, 1_000 * MS, None);
    let c = b.counters().read();
    assert_eq!(c.holds, 0, "{c:?}");
    assert!(c.concealed > 0, "{c:?}");
    assert_eq!(b.status(4_000 * MS).buffer_ms, 300.0);
}

/// 8 kHz, 20 ms datagrams (fast for long runs): a 1 s stall at 10 s, then
/// a calm path. Returns the buffer's ms at each listed minute and the
/// counts.
fn calm_after_a_stall(minutes: &[i64]) -> (Vec<f64>, Counts, f64) {
    let mut b = FarBuffer::new(VAR);
    let mut out = vec![0.0; 2 * 8_000 * CHANNELS];
    let mut ms = Vec::new();
    let mut max_ppm = 0.0f64;
    let mut t = 0i64;
    let last = *minutes.last().unwrap() * 60_000 * MS;
    let (from, stall) = (10_000 * MS, 1_000 * MS);
    let mut seq = 0u32;
    let mut want = minutes.iter().peekable();
    loop {
        let sent = i64::from(seq) * 20 * MS;
        if sent > last {
            break;
        }
        let arrives = if (from..from + stall).contains(&sent) {
            from + stall
        } else {
            sent
        };
        while t + 10 * MS <= arrives {
            t += 10 * MS;
            if let Due::Stream(n) = b.due(t) {
                b.take(n, &mut out);
            }
            max_ppm = max_ppm.max(b.status(t).ppm.abs());
            if let Some(&&m) = want.peek()
                && t >= m * 60_000 * MS
            {
                ms.push(b.status(t).buffer_ms);
                want.next();
            }
        }
        let head = Audio {
            stream: 9,
            seq,
            first: u64::from(seq) * 160,
            rate: 8_000,
            frames: 160,
            resend: false,
        };
        let pcm = vec![0u8; 160 * CHANNELS * 2];
        b.on_packet(arrives, &head, &pcm);
        seq += 1;
    }
    (ms, b.counters().read(), max_ppm)
}

#[test]
fn a_calm_path_brings_the_buffer_back_to_the_floor_slowly() {
    let (ms, c, max_ppm) = calm_after_a_stall(&[1, 9, 20, 45]);
    assert_eq!((c.holds, c.concealed, c.too_late), (1, 0, 0), "{c:?}");
    // Grown by the stall (~0.7 s on the 0.3 s floor); kept while the
    // stall is one of the last 10 minutes' (the worst gap + 100 ms is
    // ~1.1 s, above it).
    assert!(ms[0] >= 950.0 && ms[1] >= 950.0, "{ms:?}");
    // Then down by at most 0.5 ms a second (500 ppm): ~10 min of shrink
    // by 20 min is at most ~300 ms less.
    assert!(ms[2] < ms[1] && ms[2] >= ms[1] - 330.0, "{ms:?}");
    // Back at the floor (the worst gap now 20 ms) by 45 min.
    assert!(ms[3] <= 310.0, "{ms:?}");
    assert!(max_ppm <= 1_000.0, "{max_ppm}");
}

#[test]
fn a_resend_after_its_release_grows_the_buffer_by_how_late_it_came() {
    for (settings, grows) in [
        (VAR, true),
        (
            Settings {
                max_buffer_ns: 300_000_000,
                ..VAR
            },
            false,
        ),
    ] {
        let mut b = FarBuffer::new(settings);
        let mut nack = Vec::new();
        let mut t = 0;
        // 0..200 every 5 ms but 10, asked and never answered in time.
        for seq in 0..200u32 {
            t = i64::from(seq) * 5 * MS;
            release(&mut b, t);
            b.due_nacks(t, &mut nack);
            if seq != 10 {
                give(&mut b, t, seq);
            }
        }
        let late = b.next_frame().unwrap() - head(10).first;
        assert_eq!(give(&mut b, t, 10), Arrival::TooLate);
        let c = b.counters().read();
        assert_eq!(c.too_late, 1);
        let ms = b.status(t).buffer_ms;
        if grows {
            assert_eq!(c.holds, 1, "{c:?}");
            assert!(
                (ms - (300.0 + late as f64 / 48.0)).abs() < 0.01,
                "{ms} {late}"
            );
            // The line waits as long: nothing more is due until it
            // caught up again.
            assert_eq!(b.due(t), Due::Silence);
        } else {
            assert_eq!((c.holds, ms), (0, 300.0), "{c:?}");
        }
    }
}

#[test]
fn a_fast_arrival_after_a_grow_never_undoes_the_wait() {
    let mut b = FarBuffer::new(VAR);
    let mut nack = Vec::new();
    let mut t = 0;
    for seq in 0..200u32 {
        t = i64::from(seq) * 5 * MS;
        release(&mut b, t);
        b.due_nacks(t, &mut nack);
        if seq != 10 {
            give(&mut b, t, seq);
        }
    }
    assert_eq!(give(&mut b, t, 10), Arrival::TooLate);
    let ms = b.status(t).buffer_ms;
    assert!(ms > 300.0, "{ms}");
    // A datagram 1 s early (its lead far above the target): before
    // anything played it would move the start; after a grow the line
    // keeps waiting.
    assert_eq!(give(&mut b, t, 400), Arrival::Stored);
    assert_eq!(b.due(t), Due::Silence);
    assert_eq!(b.status(t).buffer_ms, ms);
}

#[test]
fn a_restart_after_an_idle_keeps_the_buffer_learned() {
    // A 1 s stall grows the buffer to ~1 s; then 4 s of nothing (past the
    // 3 s idle) restarts the stream: it starts at the buffer learned, not
    // the floor (marek-nb's 3.5-6 s silences, 10.12.2026).
    let (mut b, _, _) = run(VAR, 5, 2_000 * MS, 1_000 * MS, None);
    let grown = b.status(5_000 * MS).buffer_ms;
    assert!(grown >= 950.0, "{grown}");
    let t = 9_100 * MS;
    assert_eq!(b.due(t), Due::Silence);
    assert_eq!(give(&mut b, t, 1000), Arrival::Started);
    assert_eq!(b.counters().read().restarts, 1);
    let ms = b.status(t).buffer_ms;
    assert!((ms - grown).abs() < 1.0, "{ms} after {grown}");
}

#[test]
fn the_shrink_moves_toward_its_goal_by_its_step_never_past_and_never_up() {
    assert_eq!(shrunk(1000.0, 300.0, 24.0), 976.0);
    assert_eq!(shrunk(310.0, 300.0, 24.0), 300.0);
    assert_eq!(shrunk(300.0, 400.0, 24.0), 300.0);
    // 500 ppm of a window: 24 samples a second at 48 kHz, twice in 2 s.
    assert_eq!(shrink_step(48_000.0, 1.0), 24.0);
    assert_eq!(shrink_step(48_000.0, 2.0), 48.0);
    assert_eq!(shrink_step(8_000.0, 0.5), 2.0);
}

#[test]
fn what_a_stream_learned_is_kept_for_10_minutes_after_its_last_datagram() {
    const MIN: i64 = 60_000_000_000;
    let last = 100 * MIN;
    assert!(learned_recent(last + 4_000 * MS, last));
    assert!(learned_recent(last + 5 * MIN, last));
    assert!(learned_recent(last + 10 * MIN - 1, last));
    assert!(!learned_recent(last + 10 * MIN, last));
    assert!(!learned_recent(last + 11 * MIN, last));
}

#[test]
fn one_long_wait_for_the_release_holds_only_up_to_the_ceiling() {
    let mut b = FarBuffer::new(VAR);
    give(&mut b, 0, 0);
    assert_eq!(b.due(300 * MS), Due::Stream(0));
    // Nothing for 2 s, then one release: 1.7 s past the newest frame,
    // held only the 1.2 s up to the 1.5 s ceiling.
    let _ = b.due(2_300 * MS);
    assert_eq!(b.status(2_300 * MS).buffer_ms, 1_500.0);
    // The sender is back: the hold counts.
    give(&mut b, 2_300 * MS, 1);
    assert_eq!(b.counters().read().holds, 1);
}

#[test]
fn a_grow_keeps_its_buffer_through_minutes_of_calm() {
    let mut b = FarBuffer::new(VAR);
    let mut nack = Vec::new();
    let mut t = 0;
    for seq in 0..200u32 {
        t = i64::from(seq) * 5 * MS;
        release(&mut b, t);
        b.due_nacks(t, &mut nack);
        if seq != 10 {
            give(&mut b, t, seq);
        }
    }
    assert_eq!(give(&mut b, t, 10), Arrival::TooLate);
    let grown = b.status(t).buffer_ms;
    // Two calm minutes: the grow's need is one of the last 10 minutes',
    // so the buffer stays.
    for seq in 200..24_200u32 {
        t = i64::from(seq) * 5 * MS;
        release(&mut b, t);
        give(&mut b, t, seq);
    }
    let c = b.counters().read();
    assert_eq!((c.holds, c.too_late), (1, 1), "{c:?}");
    assert!((b.status(t).buffer_ms - grown).abs() < 0.01, "{grown}");
}

#[test]
fn a_release_up_to_the_newest_frame_is_no_stall_yet() {
    let mut b = FarBuffer::new(VAR);
    give(&mut b, 0, 0);
    // At 305 ms the line is exactly at datagram 0's end: all of it plays,
    // nothing is missing past it yet.
    assert_eq!(b.due(305 * MS), Due::Stream(240));
    // Datagram 1 comes on time: no stall was there to count.
    give(&mut b, 305 * MS, 1);
    assert_eq!(b.counters().read().holds, 0);
}

#[test]
fn a_copy_of_an_old_datagram_during_a_stall_is_no_new_stall() {
    let mut b = FarBuffer::new(VAR);
    for seq in 0..10u32 {
        give(&mut b, i64::from(seq) * 5 * MS, seq);
    }
    // Nothing new after 45 ms: the release runs out at ~350 ms and holds.
    let mut t = 300 * MS;
    while t < 600 * MS {
        release(&mut b, t);
        t += 10 * MS;
    }
    // Not counted yet: a hold is a stall only once the sender is back.
    assert_eq!(b.counters().read().holds, 0);
    // A copy of the newest datagram (no newer audio) and one of an older:
    // the stall goes on.
    assert_eq!(give(&mut b, t, 9), Arrival::Duplicate);
    assert_eq!(give(&mut b, t, 3), Arrival::Duplicate);
    while t < 900 * MS {
        release(&mut b, t);
        t += 10 * MS;
    }
    assert_eq!(b.counters().read().holds, 0);
    // The sender is back: one stall, one hold.
    assert_eq!(give(&mut b, t, 10), Arrival::Stored);
    assert_eq!(b.counters().read().holds, 1);
}

#[test]
fn a_sender_that_stops_is_an_end_not_a_stall() {
    // dcontroller's E2E (12.12.2026): a far sender sends 2 s and stops.
    let mut b = FarBuffer::new(VAR);
    let mut t = 0;
    for seq in 0..400u32 {
        t = i64::from(seq) * 5 * MS;
        release(&mut b, t);
        give(&mut b, t, seq);
    }
    // A copy of the last datagram in between (no newer audio): still an
    // end. Past the idle (3 s after the last datagram) the release waited
    // up to the ceiling and then played silence, all of it after the end.
    while t < 4_000 * MS {
        t += 10 * MS;
        release(&mut b, t);
    }
    // (A copy keeps the stream alive: the idle comes 3 s after it.)
    assert_eq!(give(&mut b, t, 399), Arrival::Duplicate);
    while t < 7_100 * MS {
        t += 10 * MS;
        release(&mut b, t);
    }
    let c = b.counters().read();
    assert_eq!((c.idles, c.holds, c.concealed), (1, 0, 0), "{c:?}");
    // A new stream within 10 minutes starts where the last one was
    // before its end: the floor, not the ceiling.
    t += 60_000 * MS;
    let h = Audio {
        stream: 8,
        ..head(0)
    };
    assert_eq!(b.on_packet(t, &h, &pcm(0)), Arrival::Started);
    assert_eq!(b.status(t).buffer_ms, 300.0);
}

#[test]
fn a_stall_that_comes_back_counts_its_hold_and_the_silence_it_played() {
    // The ceiling's run (above): the sender is back after 2.5 s, so the
    // silence played past its last datagram was a stall's, counted.
    let (b, _, silent) = run(VAR, 6, 2_000 * MS, 2_500 * MS, None);
    let c = b.counters().read();
    assert_eq!(c.holds, 1, "{c:?}");
    assert!(
        c.concealed > 40_000 && (silent..=silent + 2).contains(&(c.concealed as usize)),
        "{c:?}"
    );
}
