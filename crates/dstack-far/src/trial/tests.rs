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
        holds: 12,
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
        holds: 132,
    };
    let g = grew(&a, &b);
    assert_eq!(g.holds, 120);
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
    // The last datagram comes 1 ms late (over 3 periods): the release line
    // follows the fastest arrival, so the stream's end is released before
    // the late arrival's deadline. The end is the datagram's last frame,
    // never a time.
    for (k, b) in d.iter().enumerate() {
        let late = if k == 5 { MS } else { 0 };
        t.on_datagram(T0 + k as i64 * PERIOD + late, b, sender());
    }
    t.tick(T0 + 5 * PERIOD + 5 * MS, &mut out);
    assert_eq!(t.after_end(), 0);
    // The stream stopped: the release runs on as silence until idle, and
    // that tail stays out of the settled counts.
    t.tick(T0 + 30 * MS, &mut out);
    let tail = t.after_end();
    assert_eq!(t.counts().concealed, tail);
    assert!(tail > 2000, "{tail}");
    assert_eq!(t.settled().concealed, 0);
    assert_eq!(t.settled().received, 6);
    let totals = t.totals(1);
    assert_eq!(totals["counts"]["concealed"], 0);
    assert_eq!(totals["counts"]["received"], 6);
    assert_eq!(totals["concealed_after_end"], tail);
    // A resend is no new send: it never moves the stream's end.
    t.on_datagram(T0 + 31 * MS, &resend_of(&d[5]), sender());
    t.tick(T0 + 32 * MS, &mut out);
    assert_eq!(t.settled().concealed, 0);
}

#[test]
fn a_loss_before_the_end_stays_in_the_totals_and_the_tail_apart() {
    let d = datagrams(8);
    let mut t = trial();
    let mut out = Vec::new();
    // Datagram 6 never comes, 7 is the last; nothing answers the asks.
    for k in [0usize, 1, 2, 3, 4, 5, 7] {
        t.on_datagram(T0 + k as i64 * PERIOD, &d[k], sender());
    }
    t.tick(T0 + 40 * MS, &mut out);
    let c = t.counts();
    let tail = t.after_end();
    assert_eq!(c.concealed, 32 + tail);
    assert_eq!(t.settled().concealed, 32);
    assert_eq!(t.totals(1)["concealed_after_end"], tail);
    assert_eq!(t.totals(1)["counts"]["concealed"], 32);
}

#[test]
fn a_tail_becomes_a_loss_once_a_newer_datagram_comes() {
    let d = datagrams(200);
    let mut t = trial();
    let mut out = Vec::new();
    t.on_datagram(T0, &d[0], sender());
    // 20 ms of nothing past the deadline: provisionally the stream's end.
    t.tick(T0 + 25 * MS, &mut out);
    let silent = t.after_end();
    assert_eq!(silent, 1920 - 32);
    assert_eq!(t.settled().concealed, 0);
    // The stream goes on (datagram 150, new): the silence was a loss.
    t.on_datagram(T0 + 25 * MS + 1, &d[150], sender());
    assert_eq!(t.after_end(), 0);
    assert_eq!(t.settled().concealed, t.counts().concealed);
    assert!(t.settled().concealed >= silent);
}

#[test]
fn a_late_original_is_no_reply() {
    let d = datagrams(8);
    let mut t = trial();
    let mut out = Vec::new();
    lose_two(&mut t, &d);
    let ask = T0 + 3 * PERIOD + 500_000;
    t.tick(ask, &mut out);
    // Datagram 2's ORIGINAL comes after the ask: recovered, not timed.
    assert_eq!(
        t.on_datagram(ask + 100_000, &d[2], sender()),
        Taken::Audio(Arrival::Recovered)
    );
    assert_eq!(t.late_originals, 1);
    assert_eq!(t.waiting(), 0);
    let totals = t.totals(1);
    assert_eq!(totals["reply_ns"]["count"], 0);
    assert_eq!(totals["late_originals"], 1);
    assert_eq!(totals["counts"]["recovered"], 1);
}

#[test]
fn a_new_run_forgets_the_old_run_s_asks() {
    let d = datagrams(8);
    let mut t = trial();
    let mut out = Vec::new();
    lose_two(&mut t, &d);
    t.tick(T0 + 3 * PERIOD + 500_000, &mut out);
    assert_eq!(t.waiting(), 1);
    // Another run (stream 10) starts from sequence 0.
    let mut p = Packets::new(10, RATE, FRAMES);
    let mut other = Vec::new();
    p.push(&vec![0.0; FRAMES * CHANNELS], |b| other.push(b.to_vec()));
    assert_eq!(
        t.on_datagram(T0 + 4 * MS, &other[0], sender()),
        Taken::Audio(Arrival::Started)
    );
    assert_eq!(t.waiting(), 0);
    assert_eq!(t.after_end(), 0);
}

#[test]
fn a_replaced_run_s_tail_stays_out_of_the_totals() {
    let d = datagrams(2);
    let mut t = trial();
    let mut out = Vec::new();
    t.on_datagram(T0, &d[0], sender());
    t.on_datagram(T0 + PERIOD, &d[1], sender());
    // The first run stops; 20 ms of its tail are released.
    t.tick(T0 + PERIOD + 25 * MS, &mut out);
    let first_tail = t.after_end();
    assert_eq!(first_tail, 1920 + 32 - 64);
    // A second run (stream 10) starts: the first run's tail stays a tail.
    let mut p = Packets::new(10, RATE, FRAMES);
    let mut other = Vec::new();
    p.push(&vec![0.0; 2 * FRAMES * CHANNELS], |b| {
        other.push(b.to_vec())
    });
    t.on_datagram(T0 + 30 * MS, &other[0], sender());
    t.on_datagram(T0 + 30 * MS + PERIOD, &other[1], sender());
    t.tick(T0 + 30 * MS + PERIOD + 15 * MS + 1, &mut out);
    let second_tail = t.after_end();
    assert_eq!(second_tail, 960 + 32 - 64);
    assert_eq!(t.tails(), first_tail + second_tail);
    assert_eq!(t.counts().concealed, first_tail + second_tail);
    assert_eq!(t.settled().concealed, 0);
    assert_eq!(t.totals(1)["concealed_after_end"], first_tail + second_tail);
}

#[test]
fn the_sender_s_schedule_is_3000_datagrams_a_second_from_the_start() {
    assert_eq!(due_packets(0, 6000), 1);
    assert_eq!(due_packets(333_333, 6000), 1);
    assert_eq!(due_packets(333_334, 6000), 2);
    assert_eq!(due_packets(999_999_999, 6000), 3000);
    assert_eq!(due_packets(1_000_000_000, 6000), 3001);
    assert_eq!(due_packets(10_000_000_000, 6000), 6000);
    assert_eq!(due_ns(0), 0);
    assert_eq!(due_ns(1), 333_334);
    assert_eq!(due_packets(due_ns(1), 6000), 2);
    assert_eq!(due_packets(due_ns(1) - 1, 6000), 1);
    assert_eq!(due_ns(3000), 1_000_000_000);
    assert_eq!(due_ns(4), 1_333_334);
}

#[test]
fn a_run_of_failed_reads_warns_once_and_ends_at_its_bound() {
    assert_eq!(read_failure(1), ReadFailure::Warn);
    assert_eq!(read_failure(2), ReadFailure::Quiet);
    assert_eq!(read_failure(MAX_READ_ERRORS - 1), ReadFailure::Quiet);
    assert_eq!(read_failure(MAX_READ_ERRORS), ReadFailure::End);
    assert_eq!(read_failure(MAX_READ_ERRORS + 1), ReadFailure::End);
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

#[test]
fn a_second_keeps_at_most_its_bound_of_times_and_the_run_all() {
    let mut r = Replies::default();
    let n = MAX_SECOND_REPLIES as u32 + 1;
    for seq in 0..n {
        r.asked(
            T0,
            &[Range {
                first: seq,
                count: 1,
            }],
        );
        r.replied(T0 + 1_000, seq);
    }
    assert_eq!(r.take_second().count, MAX_SECOND_REPLIES as u64);
    assert_eq!(r.run().count, u64::from(n));
}

#[test]
fn the_nack_reader_is_woken_at_its_own_address_loopback_for_an_unspecified_bind() {
    let at = |a: &str| wake_to(a.parse().unwrap()).to_string();
    assert_eq!(at("0.0.0.0:4100"), "127.0.0.1:4100");
    assert_eq!(at("[::]:4100"), "[::1]:4100");
    assert_eq!(at("10.0.0.5:4100"), "10.0.0.5:4100");
    assert_eq!(at("[fe80::1]:4100"), "[fe80::1]:4100");
    assert_eq!(at("127.0.0.1:9"), "127.0.0.1:9");
}

#[test]
fn the_schedule_sends_each_datagram_when_due_and_counts_no_gap() {
    let mut s = Schedule::new(4, 3000);
    let w = |send| Wake {
        skip: 0,
        send,
        gap_ns: None,
    };
    assert_eq!(s.wake(0), w(1));
    assert_eq!(s.next_due_ns(), Some(due_ns(1)));
    // Early: nothing due yet.
    assert_eq!(s.wake(due_ns(1) - 1), w(0));
    assert_eq!(s.wake(due_ns(1)), w(1));
    // Two due at one wake: both sent, in one go.
    assert_eq!(s.wake(due_ns(3)), w(2));
    assert_eq!(s.next_due_ns(), None);
    assert_eq!(s.wake(due_ns(9)), w(0));
    assert_eq!((s.made(), s.skipped(), s.gaps()), (4, 0, (0, 0)));
}

#[test]
fn a_gap_above_the_bound_is_counted_and_reported_once() {
    let bound = GAP_WARN_NS;
    let mut s = Schedule::new(PACKETS_PER_S * 10, 3000);
    assert_eq!(s.wake(0).gap_ns, None);
    // Exactly the bound since the last send: no gap.
    assert_eq!(s.wake(bound).gap_ns, None);
    // A wake that sends nothing neither ends nor starts a gap.
    assert_eq!(s.wake(bound + 1).send, 0);
    // Past the bound: counted, with its length.
    let t = 2 * bound + 1;
    assert_eq!(s.wake(t).gap_ns, Some(bound + 1));
    assert_eq!(s.wake(t + 3 * bound).gap_ns, Some(3 * bound));
    assert_eq!(s.gaps(), (2, 3 * bound));
    assert_eq!(s.skipped(), 0);
}

#[test]
fn after_a_stall_the_backlog_past_the_history_is_skipped_never_sent() {
    // The dsg trial (#524): sends to 0.2 s, held to 6.4 s.
    let keep = 3000;
    let mut s = Schedule::new(PACKETS_PER_S * 60, keep);
    let mut t = 0;
    while t <= 200 * MS as u64 {
        s.wake(t);
        t += PERIOD as u64;
    }
    let before = s.made();
    let at = 6_400 * MS as u64;
    let w = s.wake(at);
    let due = due_packets(at, PACKETS_PER_S * 60);
    assert_eq!(w.send, keep);
    assert_eq!(w.skip, due - before - keep);
    assert!(w.gap_ns.unwrap() > 6_000 * MS as u64);
    assert_eq!((s.made(), s.skipped()), (due, w.skip));
    // A backlog within the history is all sent.
    let mut s = Schedule::new(PACKETS_PER_S * 60, keep);
    s.wake(0);
    let w = s.wake(due_ns(keep));
    assert_eq!((w.skip, w.send), (0, keep));
}

#[test]
fn a_schedule_keeping_nothing_still_sends_the_newest_datagram() {
    // `keep` 0 is taken as 1: the newest owed datagram always goes out.
    let mut s = Schedule::new(10, 0);
    s.wake(0);
    assert_eq!(
        s.wake(due_ns(5)),
        Wake {
            skip: 4,
            send: 1,
            gap_ns: None
        }
    );
}

#[test]
fn a_skip_counts_as_seen_so_the_last_datagram_is_still_sent() {
    let mut d = Dropper::new(5, 10);
    d.skip(4);
    assert!(d.drop_next());
    d.skip(4);
    // The 10th: the last, never dropped.
    assert!(!d.drop_next());
    assert_eq!(d.dropped(), 1);
}

/// The dsg trial's run on the fake clock (#524): the tx held from 0.2 s
/// to 6.4 s, then its catch-up, the rx at D = 10 ms, 12 s. `keep` is the
/// most of a backlog the tx sends (the history's 3000; the run's total
/// stands for v0.6.259's tx, which sent all of it). Returns the catch-up
/// burst's size, the whole run's counts and those of 9 s to 11.5 s (past
/// the stall, before the stream's end), and what the tx skipped.
fn held_run(keep: u64) -> (usize, Counts, Counts, u64) {
    let secs = 12;
    let total = PACKETS_PER_S * secs;
    let mut sched = Schedule::new(total, keep);
    let mut p = Packets::new(9, RATE, FRAMES);
    let silence = vec![0.0f32; FRAMES * CHANNELS];
    // (arrival, datagram) as the tx sends them; the link takes 0.3 ms.
    let mut arrivals: Vec<(i64, Vec<u8>)> = Vec::new();
    let mut t: u64 = 0;
    while let Some(due) = sched.next_due_ns() {
        let w = sched.wake(t);
        p.skip(w.skip);
        for _ in 0..w.send {
            p.push(&silence, |b| {
                arrivals.push((T0 + t as i64 + 300_000, b.to_vec()))
            });
        }
        t = if (200 * MS as u64..6_400 * MS as u64).contains(&due) {
            6_400 * MS as u64
        } else {
            due.max(t)
        };
    }
    let burst = arrivals
        .iter()
        .filter(|(at, _)| *at == T0 + 6_400 * MS + 300_000)
        .count();
    let mut trial = Trial::new(settings(10 * MS as u64, None, None), sender().ip());
    let mut nack = Vec::new();
    let (mut i, mut now) = (0, T0);
    let (mut from, mut to) = (Counts::default(), Counts::default());
    while now < T0 + (secs as i64 + 1) * 1_000_000_000 {
        while i < arrivals.len() && arrivals[i].0 <= now {
            trial.on_datagram(arrivals[i].0, &arrivals[i].1, sender());
            i += 1;
        }
        trial.tick(now, &mut nack);
        if now == T0 + 9_000 * MS {
            from = trial.counts();
        }
        if now == T0 + 11_500 * MS {
            to = trial.counts();
        }
        now += 100_000;
    }
    (burst, trial.counts(), grew(&from, &to), sched.skipped())
}

/// The dsg trial (#524) with v0.6.260's tx: before, the rx restarted on
/// the burst's 6 s old first datagram and refused every later one until
/// the end (received 3598, refused 152533 in the field). The tx now sends
/// only its history's worth of the backlog, so the rx anchors at most
/// 1 s back and plays the live audio from then on.
#[test]
fn a_held_sender_costs_the_stall_and_not_the_rest_of_the_run() {
    let (burst, run, tail, skipped) = held_run(history_len(RATE, FRAMES) as u64);
    // 600 sent before the hold (0..200 ms), 19201 due at 6.4 s: 3000 of
    // the 18601 owed sent in one burst, 15601 skipped.
    assert_eq!((burst, skipped), (3000, 15_601));
    // 9 s to 11.5 s: every datagram taken and played, nothing refused.
    assert_eq!(
        (tail.refused, tail.concealed),
        (0, 0),
        "{}",
        counts_json(&tail)
    );
    assert_eq!(tail.received, 7500, "{}", counts_json(&tail));
    // One idle (the stall) and one restart (on the burst).
    assert_eq!((run.idles, run.restarts), (1, 1), "{}", counts_json(&run));
}

/// v0.6.259's tx (its whole backlog at once) into v0.6.260's rx: the
/// refused burst keeps the stream alive no more, so it goes idle once more
/// and starts again on the live audio (the receiver half of #524 on the
/// trial's whole path; the far buffer's own test is
/// `a_stream_refused_as_too_far_ahead_goes_idle_and_starts_again`).
#[test]
fn the_receiver_recovers_from_a_whole_backlog_burst_too() {
    let (burst, run, tail, skipped) = held_run(PACKETS_PER_S * 12);
    assert_eq!((burst, skipped), (18_601, 0));
    assert_eq!(
        (tail.refused, tail.concealed),
        (0, 0),
        "{}",
        counts_json(&tail)
    );
    assert_eq!(tail.received, 7500, "{}", counts_json(&tail));
    // The stall's idle, then the refusals' idle, each followed by a
    // restart: on the burst's 6 s old first datagram, then on live audio.
    assert_eq!((run.idles, run.restarts), (2, 2), "{}", counts_json(&run));
}
