// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::send::Packets;
use crate::wire::{Packet, from_i16};

mod lossy;
#[path = "../../tests/sim/harness.rs"]
mod sim;

/// What the simulation harness takes from the crate (the integration
/// test names the same from `dstack_far`).
mod lib {
    pub use crate::receive::{Counts, Due, FarBuffer, Settings};
    pub use crate::send::Packets;
    pub use crate::wire;
}

const MS: i64 = 1_000_000;
const RATE: u32 = 48_000;
const FRAMES: u16 = 240;

fn head(seq: u32) -> Audio {
    Audio {
        stream: 7,
        seq,
        first: 1000 + u64::from(seq) * u64::from(FRAMES),
        rate: RATE,
        frames: FRAMES,
        resend: false,
    }
}

/// The PCM of packet `seq`: every sample its frame's index (mod 2^15) on L
/// and its negation on R.
fn pcm(seq: u32) -> Vec<u8> {
    let h = head(seq);
    let mut out = Vec::new();
    for f in 0..u64::from(FRAMES) {
        let v = ((h.first + f) % 32768) as i16;
        out.extend_from_slice(&v.to_le_bytes());
        out.extend_from_slice(&(-v).to_le_bytes());
    }
    out
}

fn give(b: &mut FarBuffer, t: i64, seq: u32) -> Arrival {
    b.on_packet(t, &head(seq), &pcm(seq))
}

/// Releases what is due at `t`: the frames released and the values of L.
fn release(b: &mut FarBuffer, t: i64) -> Vec<f64> {
    match b.due(t) {
        Due::Silence => vec![],
        Due::Stream(n) => {
            let mut out = vec![9.0; n * CHANNELS];
            b.take(n, &mut out);
            out.chunks(CHANNELS).map(|f| f[0]).collect()
        }
    }
}

#[test]
fn the_first_packet_plays_the_buffer_after_it_came() {
    let mut b = FarBuffer::new(Settings::default());
    assert_eq!(b.due(0), Due::Silence);
    assert_eq!(give(&mut b, 10 * MS, 0), Arrival::Started);
    assert_eq!(b.rate(), Some(RATE));
    assert_eq!(b.due(10 * MS), Due::Silence);
    assert_eq!(b.due(310 * MS - 1), Due::Silence);
    assert!(!b.status(310 * MS - 1).playing);
    assert_eq!(b.due(310 * MS), Due::Stream(0));
    assert!(b.status(310 * MS).playing);
    // 1 ms later: 48 frames, the packet's own samples.
    let l = release(&mut b, 311 * MS);
    assert_eq!(l.len(), 48);
    for (k, x) in l.iter().enumerate() {
        assert_eq!(*x, from_i16((1000 + k) as i16), "frame {k}");
    }
    assert_eq!(b.counters().read().concealed, 0);
    assert_eq!(b.counters().read().received, 1);
}

#[test]
fn a_frame_never_received_plays_as_concealed_silence() {
    let mut b = FarBuffer::new(Settings::default());
    give(&mut b, 0, 0);
    // 10 ms past the start: frames 0..480, of which only 240 came.
    let l = release(&mut b, 310 * MS);
    assert_eq!(l.len(), 480);
    assert!(l[239] != 0.0);
    assert!(l[240..].iter().all(|&x| x == 0.0));
    assert_eq!(b.counters().read().concealed, 240);
    // Taken frames leave the ring: a lap of the ring later they are not
    // read again.
    let s = b.status(310 * MS);
    assert_eq!(s.counts.concealed, 240);
}

#[test]
fn a_gap_is_asked_after_the_grace_and_again_every_retry_until_its_release() {
    let mut b = FarBuffer::new(Settings::default());
    let mut nack = Vec::new();
    for seq in 0..3 {
        give(&mut b, i64::from(seq) * 5 * MS, seq);
    }
    // 3 missing, 4 comes at 20 ms: lost once still missing at its first
    // ask, 10 ms later.
    assert_eq!(give(&mut b, 20 * MS, 4), Arrival::Stored);
    assert_eq!(b.due_nacks(30 * MS - 1, &mut nack), None);
    assert!(nack.is_empty());
    assert_eq!(b.counters().read().lost, 0);
    assert_eq!(b.due_nacks(30 * MS, &mut nack), Some(7));
    assert_eq!(nack, [Range { first: 3, count: 1 }]);
    assert_eq!(b.counters().read().lost, 1);
    assert_eq!(b.due_nacks(30 * MS, &mut nack), None);
    assert_eq!(b.due_nacks(45 * MS - 1, &mut nack), None);
    assert_eq!(b.due_nacks(45 * MS, &mut nack), Some(7));
    // Lost once, however often asked.
    assert_eq!(b.counters().read().lost, 1);
    // Asked every ms from here: once a retry while its first sample
    // (1720, released at 300 + 15 ms) is not.
    let mut asks = 2;
    let mut t = 46 * MS;
    while t < 400 * MS {
        if t % (5 * MS) == 0 {
            release(&mut b, t);
        }
        if b.due_nacks(t, &mut nack).is_some() {
            asks += 1;
            assert_eq!(nack, [Range { first: 3, count: 1 }]);
        }
        t += MS;
    }
    // Asks at 30, 45, ..., 315 ms (20: at 315 the release reached 1720,
    // not past it), and none once 1720 was released (at 320 ms).
    assert_eq!(asks, 20);
    assert_eq!(b.counters().read().asked, 20);
    assert_eq!(b.status(t).pending, 0);
    // Released up to 1000 + 95 ms x 48 = 5560: 4560 frames, of which
    // packets 0, 1, 2 and 4 came (960): 3 and everything past 4 is
    // silence.
    assert_eq!(b.counters().read().concealed, 3600);
}

#[test]
fn a_resend_in_time_is_recovered_and_one_after_its_release_too_late() {
    let mut b = FarBuffer::new(Settings::default());
    let mut nack = Vec::new();
    give(&mut b, 0, 0);
    give(&mut b, 15 * MS, 3);
    assert_eq!(b.due_nacks(25 * MS, &mut nack), Some(7));
    assert_eq!(b.counters().read().lost, 2);
    assert_eq!(nack, [Range { first: 1, count: 2 }]);
    assert_eq!(give(&mut b, 30 * MS, 1), Arrival::Recovered);
    assert_eq!(give(&mut b, 31 * MS, 1), Arrival::Duplicate);
    // 2 is released (its first sample 1480 plays at 310 ms) before it comes.
    let l = release(&mut b, 311 * MS);
    assert_eq!(l.len(), 528);
    assert_eq!(l[240], from_i16(1240));
    assert!(l[480..].iter().all(|&x| x == 0.0));
    assert_eq!(give(&mut b, 312 * MS, 2), Arrival::TooLate);
    // A copy of a packet long released and never missing: a duplicate.
    assert_eq!(give(&mut b, 313 * MS, 0), Arrival::Duplicate);
    let c = b.counters().read();
    assert_eq!(
        (c.received, c.recovered, c.too_late, c.duplicates),
        (3, 1, 1, 2)
    );
    assert_eq!(b.status(313 * MS).pending, 0);
}

#[test]
fn a_packet_reordered_within_the_grace_is_neither_lost_nor_recovered() {
    let mut b = FarBuffer::new(Settings::default());
    let mut nack = Vec::new();
    give(&mut b, 0, 0);
    give(&mut b, 5 * MS, 2);
    assert_eq!(give(&mut b, 14 * MS, 1), Arrival::Stored);
    assert_eq!(b.due_nacks(20 * MS, &mut nack), None);
    // One never asked that comes after its release: a stale copy.
    give(&mut b, 20 * MS, 5);
    release(&mut b, 316 * MS);
    assert_eq!(give(&mut b, 317 * MS, 3), Arrival::Duplicate);
    let c = b.counters().read();
    assert_eq!(
        (c.received, c.lost, c.recovered, c.too_late, c.asked),
        (4, 0, 0, 0, 0)
    );
    assert_eq!(b.status(317 * MS).pending, 1);
}

#[test]
fn consecutive_missing_packets_go_in_one_range_and_a_nack_holds_the_most_ranges() {
    let mut b = FarBuffer::new(Settings {
        buffer_ns: 3_000_000_000,
        ..Settings::default()
    });
    let mut nack = Vec::new();
    give(&mut b, 0, 0);
    // Every second packet missing: 300 single ranges.
    let mut seq = 0;
    for k in 1..=300 {
        seq += 2;
        give(&mut b, k * MS, seq);
    }
    assert_eq!(b.due_nacks(400 * MS, &mut nack), Some(7));
    assert_eq!(nack.len(), wire::MAX_RANGES);
    assert!(nack.iter().all(|r| r.count == 1 && r.first % 2 == 1));
    assert_eq!(nack[0].first, 1);
    // The rest the next call; those asked wait their retry.
    assert_eq!(b.due_nacks(400 * MS, &mut nack), Some(7));
    assert_eq!(nack.len(), 300 - wire::MAX_RANGES);
    assert_eq!(nack[0].first, 1 + 2 * wire::MAX_RANGES as u32);
    assert_eq!(b.counters().read().asked, 300);
    // A run of 5 missing is one range.
    let mut b = FarBuffer::new(Settings::default());
    give(&mut b, 0, 0);
    give(&mut b, MS, 6);
    assert_eq!(b.due_nacks(11 * MS, &mut nack), Some(7));
    assert_eq!(nack, [Range { first: 1, count: 5 }]);
}

#[test]
fn a_packet_that_does_not_follow_the_stream_is_refused() {
    let mut b = FarBuffer::new(Settings::default());
    give(&mut b, 0, 0);
    let bad_first = Audio {
        first: head(1).first + 1,
        ..head(1)
    };
    assert_eq!(b.on_packet(MS, &bad_first, &pcm(1)), Arrival::Refused);
    let bad_rate = Audio {
        rate: 44_100,
        ..head(1)
    };
    assert_eq!(b.on_packet(MS, &bad_rate, &pcm(1)), Arrival::Refused);
    let mut short = head(1);
    short.frames = 120;
    assert_eq!(b.on_packet(MS, &short, &pcm(1)[..480]), Arrival::Refused);
    // Too far ahead of the release: past the ring (buffer + 1 s).
    let ring_packets = (b.ring_frames(RATE) / u64::from(FRAMES)) as u32;
    assert_eq!(give(&mut b, MS, ring_packets), Arrival::Refused);
    assert_eq!(give(&mut b, MS, ring_packets - 1), Arrival::Stored);
    assert_eq!(b.counters().read().refused, 4);
    // A rate past the bound never starts a stream.
    let mut b = FarBuffer::new(Settings::default());
    let huge = Audio {
        rate: MAX_RATE + 1,
        ..head(0)
    };
    assert_eq!(b.on_packet(0, &huge, &pcm(0)), Arrival::Refused);
    let zero = Audio { rate: 0, ..head(0) };
    assert_eq!(b.on_packet(0, &zero, &pcm(0)), Arrival::Refused);
    assert_eq!(b.rate(), None);
    let top = Audio {
        rate: MAX_RATE,
        ..head(0)
    };
    assert_eq!(b.on_packet(0, &top, &pcm(0)), Arrival::Started);
    assert_eq!(b.ring_frames(MAX_RATE), 499_200);
}

#[test]
fn another_run_or_a_packet_after_idle_starts_the_stream_again() {
    let mut b = FarBuffer::new(Settings::default());
    give(&mut b, 0, 0);
    give(&mut b, 5 * MS, 1);
    let other = Audio {
        stream: 8,
        ..head(5)
    };
    assert_eq!(b.on_packet(6 * MS, &other, &pcm(5)), Arrival::Started);
    assert_eq!(b.status(6 * MS).stream, Some(8));
    assert_eq!(b.counters().read().restarts, 1);
    // Plays 300 ms after the new start, from packet 5.
    assert_eq!(b.due(306 * MS - 1), Due::Silence);
    let l = release(&mut b, 307 * MS);
    assert_eq!(l[0], from_i16(head(5).first as i16));
    // Exactly idle_ns of nothing is not idle; past it, silence.
    let idle = Settings::default().idle_ns as i64;
    assert!(matches!(b.due(6 * MS + idle), Due::Stream(_)));
    assert_eq!(b.due(6 * MS + idle + 1), Due::Silence);
    assert!(!b.status(6 * MS + idle + 1).playing);
    let s = Audio {
        stream: 8,
        ..head(6)
    };
    // The same run after idle: started again, its fill from the new start.
    assert_eq!(b.on_packet(7 * MS + idle, &s, &pcm(6)), Arrival::Started);
    assert_eq!(b.counters().read().restarts, 2);
    assert_eq!(b.due(7 * MS + idle), Due::Silence);
    // Within idle_ns the same run goes on.
    let next = Audio {
        stream: 8,
        ..head(7)
    };
    assert_eq!(
        b.on_packet(7 * MS + 2 * idle, &next, &pcm(7)),
        Arrival::Stored
    );
}

#[test]
fn the_line_moves_continuously_with_its_rate() {
    let mut l = Line::new(1_000_000_000, 100.0, 48_000);
    assert_eq!(l.pos(1_000_000_000), 100.0);
    assert_eq!(l.pos(2_000_000_000), 48_100.0);
    assert_eq!(l.pos(0), -47_900.0);
    l.set_ppm(2_000_000_000, 1000.0);
    assert_eq!(l.ppm(), 1000.0);
    assert_eq!(l.pos(2_000_000_000), 48_100.0);
    assert!((l.pos(3_000_000_000) - (48_100.0 + 48_048.0)).abs() < 1e-6);
}

#[test]
fn the_steering_is_a_bounded_pi() {
    // 0.5 ms over for 1 s: integral 0.05, wanted 10.05, one step.
    let (p, i) = steer(0.0, 0.0, 0.5, 1.0);
    assert!((i - 0.05).abs() < 1e-12);
    assert!((p - 10.05).abs() < 1e-12);
    // 2 ms: wanted 40.2, one step of at most 20.
    assert_eq!(steer(0.0, 0.0, 2.0, 1.0).0, MAX_STEP_PPM);
    // A step is at most MAX_STEP_PPM either way.
    assert_eq!(steer(0.0, 0.0, 100.0, 1.0).0, MAX_STEP_PPM);
    assert_eq!(steer(0.0, 0.0, -100.0, 1.0).0, -MAX_STEP_PPM);
    assert_eq!(steer(990.0, 0.0, 1e6, 1.0).0, MAX_PPM);
    assert_eq!(steer(-990.0, 0.0, -1e6, 1.0).0, -MAX_PPM);
    // The integral is bounded too.
    assert_eq!(steer(0.0, 999.0, 1e6, 1.0).1, MAX_PPM);
    assert_eq!(steer(0.0, -999.0, -1e6, 1.0).1, -MAX_PPM);
    // On the target it holds the integral's rate.
    let (p, i) = steer(40.0, 50.0, 0.0, 1.0);
    assert_eq!((p, i), (50.0, 50.0));
    // The window's length scales the integral only.
    let (_, i) = steer(0.0, 0.0, 4.0, 2.0);
    assert!((i - 0.8).abs() < 1e-12);
}

#[test]
fn the_status_names_the_fill_and_the_stream() {
    let mut b = FarBuffer::new(Settings::default());
    let s = b.status(0);
    assert_eq!(
        (s.playing, s.stream, s.rate, s.fill_ms, s.ppm),
        (false, None, None, 0.0, 0.0)
    );
    assert_eq!(s.buffer_ms, 300.0);
    give(&mut b, 0, 0);
    let s = b.status(0);
    // 240 frames ahead of a line 300 ms away: 305 ms.
    assert!((s.fill_ms - 305.0).abs() < 1e-9, "{s:?}");
    assert_eq!((s.stream, s.rate), (Some(7), Some(RATE)));
    // Taking with no stream gives silence.
    let mut none = FarBuffer::new(Settings::default());
    let mut out = [5.0; 4];
    none.take(2, &mut out);
    assert_eq!(out, [0.0; 4]);
    assert_eq!(none.counters().read().concealed, 0);
}

#[test]
fn a_sender_s_datagrams_play_back_exactly() {
    let mut p = Packets::new(42, RATE, 240);
    let mut b = FarBuffer::new(Settings::default());
    let mut t = 0;
    let samples: Vec<f32> = (0..48_000 * 2)
        .map(|i| ((i / 2) % 1000) as f32 / 2000.0 * if i % 2 == 0 { 1.0 } else { -1.0 })
        .collect();
    for chunk in samples.chunks(240 * 2) {
        p.push(chunk, |d| {
            if let Ok(Packet::Audio(h, pcm)) = wire::parse(d) {
                b.on_packet(t, &h, pcm);
            }
        });
        t += 5 * MS;
    }
    let l = release(&mut b, 300 * MS + 1_000 * MS);
    assert_eq!(l.len(), 48_000);
    for (k, x) in l.iter().enumerate() {
        let want = wire::from_i16(wire::to_i16((k % 1000) as f32 / 2000.0));
        assert_eq!(*x, want, "frame {k}");
    }
    assert_eq!(b.counters().read().concealed, 0);
}
