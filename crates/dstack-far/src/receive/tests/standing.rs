// SPDX-License-Identifier: MIT OR Apache-2.0

//! A path whose delay stays above the buffer's ceiling (dstack #543, two
//! notebooks on Wi-Fi, 19. and 25.12.2026): every datagram came after its
//! release and was dropped, and the stream stayed silent for minutes.

use super::variable::VAR;
use super::*;

/// 5 ms datagrams for `seconds`, each `delay(sent)` ns under way, released
/// every 10 ms. The buffer and, for each second, its concealed frames.
fn through(seconds: i64, delay: impl Fn(i64) -> i64) -> (FarBuffer, Vec<u64>) {
    let mut b = FarBuffer::new(VAR);
    let mut arrivals: Vec<(i64, u32)> = (0..seconds as u32 * 200)
        .map(|seq| {
            let sent = i64::from(seq) * 5 * MS;
            (sent + delay(sent), seq)
        })
        .collect();
    arrivals.sort_unstable();
    let mut arrivals = arrivals.into_iter().peekable();
    let (mut concealed, mut before) = (Vec::new(), 0);
    for tick in 1..=seconds * 100 {
        let t = tick * 10 * MS;
        while let Some((at, seq)) = arrivals.next_if(|a| a.0 <= t) {
            give(&mut b, at, seq);
        }
        release(&mut b, t);
        if tick % 100 == 0 {
            let now = b.counters().read().concealed;
            concealed.push(now - before);
            before = now;
        }
    }
    (b, concealed)
}

#[test]
fn a_delay_that_stays_past_the_ceiling_starts_the_stream_again_once() {
    // From 3 s on every datagram is 2.2 s under way: 0.7 s past the 1.5 s
    // ceiling.
    let (b, concealed) = through(20, |sent| if sent < 3_000 * MS { 0 } else { 2_200 * MS });
    let c = b.counters().read();
    assert_eq!((c.restarts, c.idles), (1, 0), "{c:?} {concealed:?}");
    // The hold's rest, a second of late datagrams, then the audio again.
    assert!(concealed[9..].iter().all(|&n| n == 0), "{concealed:?}");
    assert!(b.status(20_000 * MS).fill_ms > 1_000.0);
}

#[test]
fn a_queue_that_drains_within_a_second_never_starts_the_stream_again() {
    // 2.2 s under way at 3 s, shorter by as much as 0.9 s a second after:
    // late for less than a second, then far ahead of the line.
    let (b, concealed) = through(20, |sent| {
        if sent < 3_000 * MS {
            return 0;
        }
        (2_200 * MS - (sent - 3_000 * MS) * 9).max(0)
    });
    let c = b.counters().read();
    assert_eq!((c.restarts, c.idles), (0, 0), "{c:?} {concealed:?}");
    assert!(concealed[7..].iter().all(|&n| n == 0), "{concealed:?}");
}

/// A stream whose release is at 310 ms, with a new datagram late there.
fn late_at_310() -> FarBuffer {
    let mut b = FarBuffer::new(T300);
    give(&mut b, 0, 0);
    release(&mut b, 310 * MS);
    assert_eq!(give(&mut b, 310 * MS, 1), Arrival::Duplicate);
    b
}

#[test]
fn the_stream_starts_again_a_second_after_the_first_late_datagram() {
    let mut b = late_at_310();
    release(&mut b, 500 * MS);
    assert_eq!(give(&mut b, 1_310 * MS - 1, 2), Arrival::Duplicate);
    assert_eq!(b.counters().read().restarts, 0);
    assert_eq!(give(&mut b, 1_310 * MS, 3), Arrival::Started);
    assert_eq!(b.counters().read().restarts, 1);
}

#[test]
fn only_a_datagram_100_ms_ahead_of_its_release_ends_a_late_time() {
    // At 310 ms the line is at the stream's frame 480: datagram 22 is
    // 100 ms ahead of it, datagram 21 is 95 ms.
    for (seq, then) in [(22, Arrival::Duplicate), (21, Arrival::Started)] {
        let mut b = late_at_310();
        assert_eq!(give(&mut b, 310 * MS, seq), Arrival::Stored);
        release(&mut b, 500 * MS);
        assert_eq!(give(&mut b, 1_310 * MS, 23), then, "after {seq}");
    }
}

#[test]
fn a_copy_of_the_newest_or_one_just_due_never_starts_the_stream_again() {
    // Datagram 0 is the newest taken; datagram 2 begins at the very frame
    // the release stands at, so it is in time.
    for (seq, then) in [(0, Arrival::Duplicate), (2, Arrival::Stored)] {
        let mut b = late_at_310();
        assert_eq!(give(&mut b, 1_310 * MS, seq), then, "datagram {seq}");
        assert_eq!(b.counters().read().restarts, 0);
    }
}
