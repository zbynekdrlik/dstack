// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::send::Packets;
use crate::wire::{Packet, from_i16};

mod lossy;
#[path = "../../tests/it/sim/harness.rs"]
mod sim;
mod standing;
mod variable;
mod wifi_stall;

/// What the simulation harness takes from the crate (the integration
/// test names the same from `dstack_far`).
mod lib {
    pub use crate::receive::{Counts, Due, FarBuffer, Settings};
    pub use crate::send::Packets;
    pub use crate::wire;
}

const MS: i64 = 1_000_000;

/// The far buffer these tests' times are written for: 300 ms, idle after
/// 1 s (the default before dstack #543's Wi-Fi stalls moved it), so they
/// test the mechanics, not the default's value.
const T300: Settings = Settings {
    buffer_ns: 300_000_000,
    max_buffer_ns: 300_000_000,
    nack_grace_ns: 10_000_000,
    nack_retry_ns: 15_000_000,
    idle_ns: 1_000_000_000,
};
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
    let mut b = FarBuffer::new(T300);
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
    let mut b = FarBuffer::new(T300);
    give(&mut b, 0, 0);
    // 10 ms past the start: frames 0..480, of which only 240 came.
    let l = release(&mut b, 310 * MS);
    assert_eq!(l.len(), 480);
    assert!(l[239] != 0.0);
    assert!(l[240..].iter().all(|&x| x == 0.0));
    assert_eq!(b.counters().read().concealed, 240);
}

#[test]
fn a_gap_is_asked_after_the_grace_then_ever_less_often_until_its_release() {
    let mut b = FarBuffer::new(T300);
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
    // The next ask waits longer than the retry: twice it, at most the
    // buffer / 16 (18.75 ms here): a slow path is not asked faster than
    // an answer can come back (dstack #543, zbynek-nb's resend flood).
    assert_eq!(b.due_nacks(63_750_000 - 1, &mut nack), None);
    let mut at = vec![30 * MS, 45 * MS];
    let mut t = 46 * MS;
    while t < 400 * MS {
        if t % (5 * MS) == 0 {
            release(&mut b, t);
        }
        if b.due_nacks(t, &mut nack).is_some() {
            at.push(t);
            assert_eq!(nack, [Range { first: 3, count: 1 }]);
        }
        t += MS;
    }
    // Asks at 30, 45, then every 18.75 ms (on this 1 ms walk: 64, 83,
    // ..., 311), and none once 1720 was released (320 ms): 16, not the
    // fixed retry's 20.
    let ms: Vec<i64> = at.iter().map(|t| t / MS).collect();
    let want: Vec<i64> = [30, 45].into_iter().chain((64..=311).step_by(19)).collect();
    assert_eq!(ms, want);
    assert_eq!(b.counters().read().asked, 16);
    assert_eq!(b.status(t).pending, 0);
    // Released up to 1000 + 95 ms x 48 = 5560: 4560 frames, of which
    // packets 0, 1, 2 and 4 came (960): 3 and everything past 4 is
    // silence.
    assert_eq!(b.counters().read().concealed, 3600);
}

#[test]
fn a_packet_missing_for_the_whole_default_buffer_is_asked_under_a_fifth_as_often() {
    // dstack #543 (zbynek-nb, 10./11.12.2026): with the 1.5 s default and
    // a fixed 15 ms retry a missing packet was asked ~100 times, and the
    // sender sent it again each time: up to ~6800 resends a second for a
    // 204 a second stream on a slow Wi-Fi path.
    // v0.6.281's fixed 1.5 s buffer, named (the default is variable now).
    let mut b = FarBuffer::new(Settings {
        buffer_ns: 1_500_000_000,
        max_buffer_ns: 1_500_000_000,
        ..Settings::default()
    });
    let mut nack = Vec::new();
    give(&mut b, 0, 0);
    give(&mut b, 5 * MS, 2);
    let mut t = 6 * MS;
    while t < 2_000 * MS {
        if t % (5 * MS) == 0 {
            release(&mut b, t);
        }
        b.due_nacks(t, &mut nack);
        t += MS;
    }
    let c = b.counters().read();
    assert_eq!(c.lost, 1);
    // 15, 30, 60, 120 ms after its gap, then every 93.75 ms (the buffer /
    // 16) until its release at 1505 ms: 18 asks, not 100.
    assert_eq!(c.asked, 18, "asked {} times in the buffer", c.asked);
    assert_eq!(b.status(t).pending, 0);
}

#[test]
fn a_resend_in_time_is_recovered_and_one_after_its_release_too_late() {
    let mut b = FarBuffer::new(T300);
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
    let mut b = FarBuffer::new(T300);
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
        ..T300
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
    let mut b = FarBuffer::new(T300);
    give(&mut b, 0, 0);
    give(&mut b, MS, 6);
    assert_eq!(b.due_nacks(11 * MS, &mut nack), Some(7));
    assert_eq!(nack, [Range { first: 1, count: 5 }]);
}

#[test]
fn a_packet_that_does_not_follow_the_stream_is_refused() {
    let mut b = FarBuffer::new(T300);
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
    let mut b = FarBuffer::new(T300);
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

/// A sender that stalled and then sends audio more than the ring ahead of
/// the release (#524: the trial tx on dsg stopped ~6 s, then sent its
/// backlog at once): the refusals must not keep the stream alive, so it
/// goes idle and starts again on the new audio. Before v0.6.260 a refused
/// datagram refreshed the stream's last arrival and every later one was
/// refused until the run ended.
#[test]
fn a_stream_refused_as_too_far_ahead_goes_idle_and_starts_again() {
    let mut b = FarBuffer::new(T300);
    let idle = T300.idle_ns as i64;
    // 5 ms a packet (240 frames at 48 kHz).
    let step = 5 * MS;
    assert_eq!(give(&mut b, 0, 0), Arrival::Started);
    assert_eq!(give(&mut b, step, 1), Arrival::Stored);
    // The sender jumps 2 s ahead (400 packets) and goes on in real time.
    let jump = 400u32;
    let ring_packets = (b.ring_frames(RATE) / u64::from(FRAMES)) as u32;
    assert!(jump > ring_packets);
    let mut t = 2 * step;
    let mut seq = 2 + jump;
    // Refused while the stream lives: until idle_ns after the last datagram
    // it took (packet 1, at `step`).
    while t <= step + idle {
        assert_eq!(give(&mut b, t, seq), Arrival::Refused, "t {t}");
        release(&mut b, t);
        t += step;
        seq += 1;
    }
    // Idle once, counted, then the next datagram starts the stream again.
    assert_eq!(b.due(t), Due::Silence);
    assert_eq!(b.counters().read().idles, 1);
    assert_eq!(give(&mut b, t, seq), Arrival::Started);
    assert_eq!(b.counters().read().restarts, 1);
    assert_eq!(give(&mut b, t + step, seq + 1), Arrival::Stored);
    // It plays the new audio the buffer after its start.
    let buffer = T300.buffer_ns as i64;
    let l = release(&mut b, t + buffer + MS);
    assert_eq!(l[0], from_i16((head(seq).first % 32768) as i16));
    let c = b.counters().read();
    assert_eq!((c.received, c.refused), (4, u64::from(seq - 2 - jump)));
}

#[test]
fn another_run_or_a_packet_after_idle_starts_the_stream_again() {
    let mut b = FarBuffer::new(T300);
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
    let idle = T300.idle_ns as i64;
    assert!(b.status(6 * MS + idle).playing);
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
    let mut b = FarBuffer::new(T300);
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
    // Taking with no stream gives silence, the frames asked only.
    let mut none = FarBuffer::new(T300);
    let mut out = [5.0; 8];
    none.take(3, &mut out);
    assert_eq!(out, [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 5.0, 5.0]);
    assert_eq!(none.counters().read().concealed, 0);
}

#[test]
fn a_sender_s_datagrams_play_back_exactly() {
    let mut p = Packets::new(42, RATE, 240);
    let mut b = FarBuffer::new(T300);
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

/// Packet `seq` of a stream of `frames` frames a packet (first sample
/// `seq` x `frames`), its PCM zeros.
fn small(seq: u32, frames: u16) -> (Audio, Vec<u8>) {
    (
        Audio {
            stream: 7,
            seq,
            first: u64::from(seq) * u64::from(frames),
            rate: RATE,
            frames,
            resend: false,
        },
        vec![0; usize::from(frames) * 4],
    )
}

#[test]
fn an_asked_packet_given_up_at_its_release_that_still_comes_is_too_late() {
    let mut b = FarBuffer::new(T300);
    let mut nack = Vec::new();
    give(&mut b, 0, 0);
    give(&mut b, 10 * MS, 2);
    // 1 asked (lost), then given up once its first sample is released.
    assert!(b.due_nacks(20 * MS, &mut nack).is_some());
    release(&mut b, 320 * MS);
    assert_eq!(b.due_nacks(321 * MS, &mut nack), None);
    assert_eq!(b.status(321 * MS).pending, 0);
    assert_eq!(give(&mut b, 322 * MS, 1), Arrival::TooLate);
    // Once only: a second copy is a duplicate.
    assert_eq!(give(&mut b, 323 * MS, 1), Arrival::Duplicate);
    let c = b.counters().read();
    assert_eq!((c.lost, c.too_late, c.duplicates), (1, 1, 1));
}

#[test]
fn the_given_up_packets_remembered_are_the_newest() {
    let mut b = FarBuffer::new(T300);
    let mut nack = Vec::new();
    let n = GIVEN_UP as u32 + 1;
    let (h, p) = small(0, 1);
    b.on_packet(0, &h, &p);
    let (h, p) = small(n + 1, 1);
    b.on_packet(MS, &h, &p);
    while b.due_nacks(20 * MS, &mut nack).is_some() {}
    assert_eq!(b.counters().read().lost, u64::from(n));
    // Released past every one of them: 1 to n given up, 1 forgotten.
    release(&mut b, 300 * MS + 1_000_000 * 2);
    b.due_nacks(400 * MS, &mut nack);
    let (h, p) = small(1, 1);
    assert_eq!(b.on_packet(401 * MS, &h, &p), Arrival::Duplicate);
    let (h, p) = small(2, 1);
    assert_eq!(b.on_packet(401 * MS, &h, &p), Arrival::TooLate);
    let (h, p) = small(n, 1);
    assert_eq!(b.on_packet(401 * MS, &h, &p), Arrival::TooLate);
}

#[test]
fn the_nack_list_holds_at_most_max_pending() {
    let mut b = FarBuffer::new(T300);
    let (h, p) = small(0, 1);
    b.on_packet(0, &h, &p);
    let (h, p) = small(MAX_PENDING as u32 + 10, 1);
    assert_eq!(b.on_packet(MS, &h, &p), Arrival::Stored);
    assert_eq!(b.status(MS).pending, MAX_PENDING);
}

#[test]
fn the_newest_packet_twice_is_a_duplicate() {
    let mut b = FarBuffer::new(T300);
    give(&mut b, 0, 0);
    assert_eq!(give(&mut b, 5 * MS, 1), Arrival::Stored);
    assert_eq!(give(&mut b, 6 * MS, 1), Arrival::Duplicate);
    let c = b.counters().read();
    assert_eq!((c.received, c.duplicates, c.lost), (2, 1, 0));
    assert_eq!(b.status(6 * MS).pending, 0);
}

#[test]
fn a_faster_arrival_before_the_start_moves_it_earlier_and_only_then() {
    let mut b = FarBuffer::new(T300);
    // 0 came slow (at 50 ms): it plays at 350 ms.
    give(&mut b, 50 * MS, 0);
    // 1, sent 5 ms later, comes at 52 ms: 3 ms faster, the start moves to
    // 347 ms.
    give(&mut b, 52 * MS, 1);
    assert_eq!(b.due(347 * MS - 1), Due::Silence);
    assert_eq!(b.due(347 * MS), Due::Stream(0));
    // A slower one moves nothing.
    give(&mut b, 70 * MS, 2);
    assert_eq!(b.due(347 * MS - 1), Due::Silence);
    // At the start itself (playing) a datagram far ahead moves nothing.
    let mut b = FarBuffer::new(T300);
    give(&mut b, 0, 0);
    assert_eq!(give(&mut b, 300 * MS, 70), Arrival::Stored);
    assert_eq!(b.due(300 * MS), Due::Stream(0));
    assert_eq!(b.due(301 * MS), Due::Stream(48));
    // Nor while playing.
    let mut b = FarBuffer::new(T300);
    give(&mut b, 0, 0);
    assert_eq!(b.due(305 * MS), Due::Stream(240));
    give(&mut b, 306 * MS, 90);
    assert_eq!(b.due(306 * MS), Due::Stream(288));
}

#[test]
fn the_line_is_steered_exactly_at_each_window_s_end() {
    let mut b = FarBuffer::new(T300);
    give(&mut b, 0, 0);
    // At 500 ms (playing since 300) packet 102 is 10 ms ahead of the
    // start's lead: a window error of +10 ms.
    assert_eq!(give(&mut b, 500 * MS, 102), Arrival::Stored);
    b.due(WINDOW_NS - 1);
    assert_eq!(b.status(WINDOW_NS - 1).ppm, 0.0);
    b.due(WINDOW_NS);
    assert_eq!(b.status(WINDOW_NS).ppm, MAX_STEP_PPM);
    // A window with no datagram moves nothing.
    b.due(2 * WINDOW_NS);
    assert_eq!(b.status(2 * WINDOW_NS).ppm, MAX_STEP_PPM);
}

#[test]
fn a_replaced_run_s_late_datagrams_never_start_it_again() {
    let mut b = FarBuffer::new(T300);
    give(&mut b, 0, 0);
    let new = Audio {
        stream: 8,
        ..head(3)
    };
    assert_eq!(b.on_packet(MS, &new, &pcm(3)), Arrival::Started);
    // The old run's datagram in flight: refused, the new run plays on.
    assert_eq!(give(&mut b, 2 * MS, 1), Arrival::Refused);
    assert_eq!(b.status(2 * MS).stream, Some(8));
    let idle = T300.idle_ns as i64;
    assert_eq!(give(&mut b, MS + idle, 2), Arrival::Refused);
    // Past idle_ns the old id is a run again (a restart, counted).
    assert_eq!(give(&mut b, 2 * MS + idle, 4), Arrival::Started);
    let c = b.counters().read();
    assert_eq!((c.refused, c.restarts), (2, 2));
}

#[test]
fn a_start_too_close_to_the_index_s_end_is_refused() {
    let mut b = FarBuffer::new(T300);
    let late = Audio {
        first: MAX_FIRST,
        ..head(0)
    };
    assert_eq!(b.on_packet(0, &late, &pcm(0)), Arrival::Refused);
    let just = Audio {
        first: MAX_FIRST - 240,
        ..head(0)
    };
    assert_eq!(b.on_packet(0, &just, &pcm(0)), Arrival::Started);
}

#[test]
fn a_release_held_past_the_ring_takes_at_most_the_ring() {
    let mut b = FarBuffer::new(T300);
    give(&mut b, 0, 0);
    let ring = b.ring_frames(RATE);
    // The release came 10 s late, while datagrams the stream takes kept it
    // from idling (a resend of packet 1, a duplicate after its first time:
    // a datagram refused as past the ring keeps nothing alive, #524).
    for k in 1..=20 {
        give(&mut b, i64::from(k) * 500 * MS, 1);
    }
    assert_eq!(b.counters().read().duplicates, 19);
    assert_eq!(b.due(10_300 * MS), Due::Stream(ring as usize));
    assert_eq!(b.status(10_300 * MS).fill_ms, 0.0);
}

/// The release held (the bridge's Dante side stalled) while the sender
/// keeps sending in real time (#524): past the ring its datagrams are
/// refused and keep nothing alive, so idle_ns after the last one taken
/// the stream goes idle and the next datagram starts it again on the live
/// audio. Before v0.6.260 the refusals kept it alive and it was refused
/// for the rest of the run.
#[test]
fn a_release_held_past_the_ring_starts_again_on_the_live_audio() {
    let mut b = FarBuffer::new(T300);
    let idle = T300.idle_ns as i64;
    let step = 5 * MS;
    let ring_packets = (b.ring_frames(RATE) / u64::from(FRAMES)) as u32;
    // Datagrams every 5 ms, no release meanwhile: the ring's worth taken,
    // the rest refused, until idle_ns after the last one taken.
    let last_taken = i64::from(ring_packets - 1) * step;
    let back = (ring_packets..)
        .find(|&k| i64::from(k) * step > last_taken + idle)
        .unwrap();
    for k in 0..back {
        let want = match k {
            0 => Arrival::Started,
            k if k < ring_packets => Arrival::Stored,
            _ => Arrival::Refused,
        };
        assert_eq!(give(&mut b, i64::from(k) * step, k), want, "packet {k}");
    }
    let at = i64::from(back) * step;
    assert_eq!(b.due(at), Due::Silence);
    assert_eq!(b.counters().read().idles, 1);
    assert_eq!(give(&mut b, at, back), Arrival::Started);
    assert_eq!(b.counters().read().restarts, 1);
    assert_eq!(give(&mut b, at + step, back + 1), Arrival::Stored);
    let buffer = T300.buffer_ns as i64;
    let l = release(&mut b, at + buffer + MS);
    assert_eq!(l[0], from_i16((head(back).first % 32768) as i16));
}

/// A release held less than the ring catches up with no restart: every
/// datagram is taken meanwhile.
#[test]
fn a_release_held_within_the_ring_catches_up_with_no_restart() {
    let mut b = FarBuffer::new(T300);
    let step = 5 * MS;
    // 1 s of datagrams (200), within the ring (buffer + 1 s), no release.
    for k in 0..200u32 {
        assert_ne!(give(&mut b, i64::from(k) * step, k), Arrival::Refused);
    }
    // The release comes back: 1.3 s after the start it owes 1 s of audio.
    let Due::Stream(n) = b.due(1_300 * MS) else {
        panic!("not playing")
    };
    assert_eq!(n, 48_000);
    let c = b.counters().read();
    assert_eq!((c.refused, c.restarts, c.idles), (0, 0, 0));
}

#[test]
fn an_idle_stream_gives_up_what_it_misses_and_counts_going_idle_once() {
    let mut b = FarBuffer::new(T300);
    let mut nack = Vec::new();
    give(&mut b, 0, 0);
    give(&mut b, 10 * MS, 3);
    assert!(b.due_nacks(20 * MS, &mut nack).is_some());
    let idle = T300.idle_ns as i64;
    // Exactly idle_ns after the last datagram: still asked.
    assert!(b.due_nacks(10 * MS + idle, &mut nack).is_some());
    assert_eq!(b.status(10 * MS + idle).pending, 2);
    // Past it: everything given up, nothing asked again.
    assert_eq!(b.due_nacks(10 * MS + idle + 1, &mut nack), None);
    assert_eq!(b.status(10 * MS + idle + 1).pending, 0);
    assert_eq!(b.due_nacks(10 * MS + idle + 50 * MS, &mut nack), None);
    for k in 1..=3 {
        assert_eq!(b.due(10 * MS + idle + k * MS), Due::Silence);
    }
    assert_eq!(b.counters().read().idles, 1);
}

#[test]
fn a_lost_packet_that_comes_just_as_its_first_sample_is_due_is_recovered() {
    let mut b = FarBuffer::new(T300);
    let mut nack = Vec::new();
    give(&mut b, 0, 0);
    give(&mut b, 10 * MS, 2);
    assert!(b.due_nacks(20 * MS, &mut nack).is_some());
    // The release reaches 1240 exactly: packet 1's first sample is next.
    let l = release(&mut b, 305 * MS);
    assert_eq!(l.len(), 240);
    assert_eq!(b.next_frame(), Some(1240));
    assert_eq!(give(&mut b, 305 * MS, 1), Arrival::Recovered);
    release(&mut b, 310 * MS);
    assert_eq!(b.counters().read().concealed, 0);
}

#[test]
fn a_datagram_whose_pcm_is_not_its_frames_is_refused() {
    let mut b = FarBuffer::new(T300);
    give(&mut b, 0, 0);
    let p = pcm(1);
    assert_eq!(
        b.on_packet(MS, &head(1), &p[..p.len() - 4]),
        Arrival::Refused
    );
    assert_eq!(b.counters().read().refused, 1);
}

#[test]
fn the_wait_between_asks_doubles_from_the_retry_up_to_the_buffer_over_16() {
    let w = |buffer_ms: u64, k| ask_wait_ns(15_000_000, buffer_ms * 1_000_000, k);
    let waits: Vec<i64> = (1..=5).map(|k| w(1500, k)).collect();
    assert_eq!(waits, [15 * MS, 30 * MS, 60 * MS, 93_750_000, 93_750_000]);
    // Never past the cap, however many asks (no overflow at u32::MAX).
    assert_eq!(w(1500, 40), 93_750_000);
    assert_eq!(w(1500, u32::MAX), 93_750_000);
    // A buffer whose sixteenth is under the retry still waits the retry.
    assert_eq!(w(100, 1), 15 * MS);
    assert_eq!(w(100, 3), 15 * MS);
}
