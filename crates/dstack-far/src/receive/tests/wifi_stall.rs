// SPDX-License-Identifier: MIT OR Apache-2.0

//! The default far buffer and a Wi-Fi stall (dstack #543): on the SNV choir
//! Wi-Fi (10.12.2026) marek-nb's datagrams were held up to ~1 s and then
//! delivered at once; within the old 300 ms buffer that played 0.1-0.7 s
//! of silence, and past the 1 s idle it restarted the stream. The owner
//! chose a ~1.5 s fixed delay for the Wi-Fi senders.

use super::*;

/// Sends 5 s of 5 ms datagrams; those sent during `[from, from + stall)`
/// arrive together at its end, the rest as sent. Releases in 10 ms steps
/// up to each arrival, as the bridge's release thread does. Returns the
/// counts and the frames released.
fn through_a_stall(settings: Settings, from: i64, stall: i64) -> (Counts, usize) {
    let mut b = FarBuffer::new(settings);
    let mut t = 0i64;
    let mut released = 0usize;
    for seq in 0..1000u32 {
        let sent = i64::from(seq) * 5 * MS;
        let arrives = if (from..from + stall).contains(&sent) {
            from + stall
        } else {
            sent
        };
        while t + 10 * MS <= arrives {
            t += 10 * MS;
            released += release(&mut b, t).len();
        }
        give(&mut b, arrives, seq);
    }
    (b.counters().read(), released)
}

#[test]
fn the_default_buffer_plays_through_a_wifi_stall_of_a_second() {
    let (c, released) = through_a_stall(Settings::default(), 2_000 * MS, 1_000 * MS);
    assert_eq!(
        (c.concealed, c.idles, c.restarts, c.too_late, c.lost),
        (0, 0, 0, 0, 0),
        "{c:?}"
    );
    assert_eq!(c.received, 1000);
    assert!(released > 0);
}

#[test]
fn the_default_buffer_starts_at_300_ms_grows_to_the_owner_s_1_5_s_and_idle_comes_after_it() {
    // The variable buffer (dstack #543, owner 10.12.2026): low while the
    // path is calm, up to today's fixed 1.5 s for a stall.
    let s = Settings::default();
    assert_eq!((s.buffer_ns, s.max_buffer_ns), (300_000_000, 1_500_000_000));
    assert!(s.idle_ns > s.max_buffer_ns, "{s:?}");
    // A stall just short of the ceiling still plays through.
    let (c, _) = through_a_stall(s, 2_000 * MS, 1_450 * MS);
    assert_eq!((c.concealed, c.idles, c.restarts), (0, 0, 0), "{c:?}");
    assert_eq!(c.holds, 1, "{c:?}");
}

#[test]
fn the_old_300_ms_buffer_conceals_a_wifi_stall_and_restarts_after_its_idle() {
    // The field's numbers, so the stall shape above is the one that hurt.
    let (c, _) = through_a_stall(T300, 2_000 * MS, 1_000 * MS);
    assert!(c.concealed > 0, "{c:?}");
    assert_eq!(c.idles, 1, "{c:?}");
}
