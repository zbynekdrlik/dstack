// SPDX-License-Identifier: MIT OR Apache-2.0

use std::net::Ipv4Addr;

use super::*;
use crate::send::{Packets, history_len};
use crate::wire::Audio;

mod command_line;

const MS: i64 = 1_000_000;
/// One datagram's period at Dante's shape, ns (1e9 / 3000, rounded down).
const PERIOD: i64 = 333_333;
/// The tests' start time on the fake clock.
const T0: i64 = 1_000_000_000;

fn sender() -> SocketAddr {
    "10.0.0.2:5004".parse().unwrap()
}

/// `n` datagrams of Dante's shape from one stream (id 9).
fn datagrams(n: usize) -> Vec<Vec<u8>> {
    let mut p = Packets::new(9, RATE, FRAMES);
    let mut out = Vec::new();
    let audio: Vec<f32> = (0..n * FRAMES * CHANNELS)
        .map(|i| (i % 100) as f32 / 1000.0)
        .collect();
    p.push(&audio, |b| out.push(b.to_vec()));
    out
}

fn resend_of(d: &[u8]) -> Vec<u8> {
    let mut r = d.to_vec();
    wire::mark_resend(&mut r, true);
    r
}

fn head_of(d: &[u8]) -> Audio {
    let Ok(Packet::Audio(h, _)) = wire::parse(d) else {
        panic!("not audio")
    };
    h
}

/// A receiver with a 5 ms deadline (grace 0.5 ms, retry 1.25 ms).
fn trial() -> Trial {
    Trial::new(settings(5 * MS as u64, None, None), sender().ip())
}

#[test]
fn dante_s_shape_is_3000_datagrams_of_32_frames_at_96_khz() {
    assert_eq!((RATE, FRAMES, PACKETS_PER_S), (96_000, 32, 3000));
    // One second of audio: 3000 datagrams of 32 frames, each 160 bytes
    // (the 32-byte head and 32 x 2 x 2 bytes of PCM), in sequence.
    let d = datagrams(3000);
    assert_eq!(d.len(), 3000);
    for (k, b) in d.iter().enumerate() {
        assert_eq!(b.len(), wire::AUDIO_HEAD + FRAMES * CHANNELS * 2);
        let h = head_of(b);
        assert_eq!(
            (h.seq, h.first, h.rate, h.frames, h.resend),
            (k as u32, k as u64 * 32, 96_000, 32, false)
        );
    }
    // The sender keeps a second of them for resends.
    assert_eq!(history_len(RATE, FRAMES), 3000);
}

#[test]
fn the_history_resends_a_second_back_and_no_further() {
    let mut p = Packets::new(9, RATE, FRAMES);
    let audio = vec![0.25f32; 3001 * FRAMES * CHANNELS];
    p.push(&audio[..3000 * FRAMES * CHANNELS], |_| {});
    let mut again = Vec::new();
    let one = |first| [Range { first, count: 1 }].into_iter();
    assert_eq!(p.resend(one(0), |b| again.push(head_of(b))), 1);
    assert_eq!(
        (again[0].seq, again[0].frames, again[0].resend),
        (0, 32, true)
    );
    // The 3001st datagram takes datagram 0's place.
    p.push(&audio[3000 * FRAMES * CHANNELS..], |_| {});
    assert_eq!(p.resend(one(0), |_| {}), 0);
    assert_eq!(p.resend(one(1), |_| {}), 1);
}

#[test]
fn the_grace_and_the_retry_follow_the_deadline_unless_given() {
    let s = settings(5_000_000, None, None);
    assert_eq!(
        (s.buffer_ns, s.nack_grace_ns, s.nack_retry_ns, s.idle_ns),
        (5_000_000, 500_000, 1_250_000, 1_000_000_000)
    );
    let s = settings(5_000_000, Some(700_000), Some(900_000));
    assert_eq!((s.nack_grace_ns, s.nack_retry_ns), (700_000, 900_000));
    // The retry is at least 0.1 ms: 0.4 ms gives exactly it, 0.2 ms too,
    // 0.404 ms its quarter.
    assert_eq!(settings(400_000, None, None).nack_retry_ns, 100_000);
    assert_eq!(settings(200_000, None, None).nack_retry_ns, 100_000);
    assert_eq!(settings(404_000, None, None).nack_retry_ns, 101_000);
}

#[test]
fn every_nth_new_datagram_drops_never_the_last() {
    let drops = |every, total| {
        let mut d = Dropper::new(every, total);
        let which: Vec<u64> = (1..=total).filter(|_| d.drop_next()).collect();
        (which, d.dropped())
    };
    assert_eq!(drops(3, 10), (vec![3, 6, 9], 3));
    // The 10th is the last: sent, or its loss would never be seen.
    assert_eq!(drops(5, 10), (vec![5], 1));
    assert_eq!(drops(0, 10), (vec![], 0));
    assert_eq!(drops(2, 5), (vec![2, 4], 2));
}

#[test]
fn the_rank_is_the_nearest_one_from_one() {
    assert_eq!(rank(100, 50), 50);
    assert_eq!(rank(101, 50), 51);
    assert_eq!(rank(101, 99), 100);
    assert_eq!(rank(3, 99), 3);
    assert_eq!(rank(1, 50), 1);
    assert_eq!(rank(0, 50), 1);
}

#[test]
fn a_summary_reads_min_quantiles_and_max() {
    let s = summary(&mut [500, 100, 300, 200, 400]);
    assert_eq!(
        s,
        Summary {
            count: 5,
            min: Some(100),
            p50: Some(300),
            p99: Some(500),
            max: Some(500),
        }
    );
    assert_eq!(summary(&mut []), Summary::default());
    assert_eq!(
        Summary::default().json(),
        serde_json::json!({"count": 0, "min": null, "p50": null, "p99": null, "max": null})
    );
    assert_eq!(
        s.json(),
        serde_json::json!({"count": 5, "min": 100, "p50": 300, "p99": 500, "max": 500})
    );
}

#[test]
fn the_run_s_histogram_reads_1_us_steps_and_exact_ends() {
    assert_eq!(Histogram::default().summary(), Summary::default());
    let mut h = Histogram::default();
    h.add(1_500);
    // One time: its bucket's edge (2 us) is past it, the max holds.
    assert_eq!(h.summary().p50, Some(1_500));
    h.add(2_500);
    // A time past the histogram counts in its top bucket; its max is exact.
    h.add(250_000_000);
    assert_eq!(
        h.summary(),
        Summary {
            count: 3,
            min: Some(1_500),
            p50: Some(3_000),
            p99: Some(100_000_000),
            max: Some(250_000_000),
        }
    );
}

#[test]
fn a_reply_is_timed_from_its_first_ask() {
    let mut r = Replies::default();
    r.asked(T0, &[Range { first: 5, count: 2 }]);
    // Asked again later: still timed from the first ask.
    r.asked(T0 + 2 * MS, &[Range { first: 6, count: 1 }]);
    r.asked(
        T0 + 2 * MS,
        &[Range {
            first: u32::MAX,
            count: 2,
        }],
    );
    assert_eq!(r.waiting(), 4);
    assert_eq!(r.replied(T0 + 700_000, 5), Some(700_000));
    assert_eq!(r.replied(T0 + 3 * MS, 6), Some(3_000_000));
    // Only an asked sequence, once.
    assert_eq!(r.replied(T0 + 3 * MS, 6), None);
    assert_eq!(r.replied(T0 + 3 * MS, 7), None);
    // The range wraps past u32::MAX to 0.
    assert_eq!(r.replied(T0 + 3 * MS, 0), Some(MS as u64));
    assert_eq!(r.take_second().count, 3);
    assert_eq!(r.take_second(), Summary::default());
    assert_eq!(r.run().count, 3);
    assert_eq!(r.run().max, Some(3_000_000));
    // u32::MAX, asked at T0 + 2 ms, is forgotten once older than the age.
    r.forget(T0 + 12 * MS, 10 * MS);
    assert_eq!(r.waiting(), 1);
    r.forget(T0 + 12 * MS + 1, 10 * MS);
    assert_eq!(r.waiting(), 0);
}

#[test]
fn the_counts_grown_are_each_count_s_own() {
    let a = Counts {
        received: 1,
        lost: 2,
        asked: 3,
        recovered: 4,
        too_late: 5,
        concealed: 6,
        duplicates: 7,
        refused: 8,
        restarts: 9,
        idles: 10,
    };
    let b = Counts {
        received: 11,
        lost: 22,
        asked: 33,
        recovered: 44,
        too_late: 55,
        concealed: 66,
        duplicates: 77,
        refused: 88,
        restarts: 99,
        idles: 110,
    };
    let g = grew(&a, &b);
    assert_eq!(
        counts_json(&g),
        serde_json::json!({
            "received": 10, "lost": 20, "asked": 30, "recovered": 40,
            "too_late": 50, "concealed": 60, "duplicates": 70, "refused": 80,
            "restarts": 90, "idles": 100,
        })
    );
}

/// Feeds datagrams 0, 1 and 3 (2 lost) at their times; the gap is seen
/// at 3's arrival.
fn lose_two(t: &mut Trial, d: &[Vec<u8>]) {
    for k in [0usize, 1, 3] {
        let at = T0 + k as i64 * PERIOD;
        assert!(matches!(
            t.on_datagram(at, &d[k], sender()),
            Taken::Audio(Arrival::Started | Arrival::Stored)
        ));
    }
}

#[test]
fn a_resend_before_the_deadline_is_recovered_and_its_reply_timed() {
    let d = datagrams(8);
    let mut t = trial();
    let mut out = Vec::new();
    // Nothing to ask before the sender is known.
    assert_eq!(t.tick(T0 - MS, &mut out), None);
    lose_two(&mut t, &d);
    let seen = T0 + 3 * PERIOD;
    // The first ask waits the grace (0.5 ms) after the gap was seen.
    assert_eq!(t.tick(seen + 499_999, &mut out), None);
    let ask = seen + 500_000;
    assert_eq!(t.tick(ask, &mut out), Some(sender()));
    assert_eq!(t.nacks, 1);
    let Ok(Packet::Nack { stream, ranges }) = wire::parse(&out) else {
        panic!("not a NACK")
    };
    assert_eq!(stream, 9);
    assert_eq!(
        wire::ranges(ranges).collect::<Vec<_>>(),
        [Range { first: 2, count: 1 }]
    );
    assert_eq!(t.waiting(), 1);
    // The resend comes 0.7 ms after the ask: in time (seq 2's first sample
    // is released 5 ms + 64 samples after the stream's first datagram).
    assert_eq!(
        t.on_datagram(ask + 700_000, &resend_of(&d[2]), sender()),
        Taken::Audio(Arrival::Recovered)
    );
    assert_eq!(t.waiting(), 0);
    let c = t.counts();
    assert_eq!((c.lost, c.asked, c.recovered, c.too_late), (1, 1, 1, 0));
    let line = t.second(1);
    assert_eq!(line["second"], 1);
    assert_eq!(line["counts"]["received"], 4);
    assert_eq!(line["counts"]["recovered"], 1);
    assert_eq!(
        line["reply_ns"],
        serde_json::json!({"count": 1, "min": 700000, "p50": 700000, "p99": 700000, "max": 700000})
    );
    // The next second starts from there.
    let line = t.second(2);
    assert_eq!(line["counts"]["received"], 0);
    assert_eq!(line["reply_ns"]["count"], 0);
}

#[test]
fn a_resend_after_the_deadline_is_too_late_and_still_timed() {
    let d = datagrams(8);
    let mut t = trial();
    let mut out = Vec::new();
    lose_two(&mut t, &d);
    let ask = T0 + 3 * PERIOD + 500_000;
    assert_eq!(t.tick(ask, &mut out), Some(sender()));
    // Past seq 2's release (5 ms + 64 samples after T0): it is given up.
    let late = T0 + 6 * MS;
    t.tick(late, &mut out);
    assert_eq!(
        t.on_datagram(late + 100_000, &resend_of(&d[2]), sender()),
        Taken::Audio(Arrival::TooLate)
    );
    let c = t.counts();
    assert_eq!((c.lost, c.recovered, c.too_late), (1, 0, 1));
    assert_eq!(c.concealed, 32);
    let reply = (late + 100_000 - ask) as u64;
    assert_eq!(t.second(1)["reply_ns"]["max"], reply);
}

#[test]
fn only_the_sender_s_audio_counts() {
    let d = datagrams(2);
    let mut t = trial();
    let stranger: SocketAddr = "10.0.0.3:5004".parse().unwrap();
    assert_eq!(t.on_datagram(T0, &d[0], stranger), Taken::Other);
    assert_eq!(t.on_datagram(T0, b"junk", sender()), Taken::Malformed);
    assert_eq!(t.other, 1);
    assert_eq!(t.malformed, 1);
    assert_eq!(t.counts().received, 0);
    // An IPv4-mapped IPv6 source is the sender too (a dual-stack socket).
    let mapped = SocketAddr::new(Ipv4Addr::new(10, 0, 0, 2).to_ipv6_mapped().into(), 5004);
    assert_eq!(
        t.on_datagram(T0, &d[0], mapped),
        Taken::Audio(Arrival::Started)
    );
    let totals = t.totals(3);
    assert_eq!(totals["other_senders"], 1);
    assert_eq!(totals["malformed"], 1);
    assert_eq!(totals["seconds"], 3);
    assert_eq!(totals["totals"], true);
}

#[test]
fn the_totals_end_with_the_stream_and_show_the_tail_apart() {
    let d = datagrams(6);
    let mut t = trial();
    let mut out = Vec::new();
    for (k, b) in d.iter().enumerate() {
        t.on_datagram(T0 + k as i64 * PERIOD, b, sender());
    }
    let last = T0 + 5 * PERIOD;
    // At the deadline past the newest first send its first sample plays:
    // the counts so far are the stream's.
    t.tick(last + 5 * MS, &mut out);
    assert_eq!(t.settled().received, 6);
    // The stream stopped: the release runs on as silence until idle, and
    // that tail stays out of the settled counts.
    t.tick(last + 25 * MS, &mut out);
    assert!(t.counts().concealed > 1800, "{:?}", t.counts());
    assert_eq!(t.settled().concealed, 0);
    let totals = t.totals(1);
    assert_eq!(totals["counts"]["concealed"], 0);
    assert_eq!(totals["counts"]["received"], 6);
    assert_eq!(totals["concealed_after_end"], t.counts().concealed);
    // A resend is no new send: it never moves the stream's end.
    t.on_datagram(last + 26 * MS, &resend_of(&d[5]), sender());
    t.tick(last + 27 * MS, &mut out);
    assert_eq!(t.settled().concealed, 0);
}

#[test]
fn a_long_release_is_taken_in_chunks_to_the_line() {
    let d = datagrams(1);
    let mut t = trial();
    let mut out = Vec::new();
    t.on_datagram(T0, &d[0], sender());
    // 100 ms past the start's deadline: 9600 frames due at once.
    t.tick(T0 + 105 * MS, &mut out);
    assert_eq!(t.far.next_frame(), Some(9600));
    assert_eq!(t.counts().concealed, 9600 - 32);
}

#[test]
fn an_unanswered_ask_is_forgotten_a_second_past_the_deadline() {
    let d = datagrams(8);
    let mut t = trial();
    let mut out = Vec::new();
    lose_two(&mut t, &d);
    let ask = T0 + 3 * PERIOD + 500_000;
    t.tick(ask, &mut out);
    assert_eq!(t.waiting(), 1);
    let age = 5 * MS + 1_000_000_000;
    t.tick(ask + age, &mut out);
    assert_eq!(t.waiting(), 1);
    t.tick(ask + age + 1, &mut out);
    assert_eq!(t.waiting(), 0);
    assert_eq!(t.totals(1)["unanswered"], 0);
}
