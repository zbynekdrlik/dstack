// SPDX-License-Identifier: MIT OR Apache-2.0

//! A lossy, jittery network between a [`Packets`] sender and a
//! [`FarBuffer`] on fake clocks (dstack #543): each datagram either way is
//! dropped at random, delayed by a base, a random jitter and, inside a
//! burst, an extra delay (which reorders it behind later ones). The sender
//! runs on its own clock (`drift_ppm` off the receiver's). Every released
//! frame that is not concealed must be the sender's sample for its index.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::lib::wire::{self, CHANNELS, Packet};
use super::lib::{Counts, Due, FarBuffer, Packets, Settings};

/// The far buffer the plans' bounds are written for: 300 ms, idle after
/// 1 s (the default before dstack #543 moved it to 1.5 s); the runs test
/// loss, jitter and drift, not the default's value.
const T300: Settings = Settings {
    buffer_ns: 300_000_000,
    max_buffer_ns: 300_000_000,
    nack_grace_ns: 10_000_000,
    nack_retry_ns: 15_000_000,
    idle_ns: 1_000_000_000,
};

pub const MS: i64 = 1_000_000;

/// One direction of the network.
#[derive(Debug, Clone, Copy)]
pub struct Path {
    /// The share of datagrams lost, 0..1.
    pub loss: f64,
    pub base_ns: i64,
    /// Uniform 0..jitter_ns on top.
    pub jitter_ns: i64,
    /// Every `burst_every_ns`, for `burst_len_ns`, `burst_extra_ns` more.
    pub burst_every_ns: i64,
    pub burst_len_ns: i64,
    pub burst_extra_ns: i64,
}

impl Path {
    pub fn clean() -> Path {
        Path {
            loss: 0.0,
            base_ns: 3 * MS,
            jitter_ns: 0,
            burst_every_ns: i64::MAX,
            burst_len_ns: 0,
            burst_extra_ns: 0,
        }
    }
}

/// A run.
#[derive(Debug, Clone, Copy)]
pub struct Plan {
    pub rate: u32,
    pub frames: usize,
    pub drift_ppm: f64,
    pub seconds: i64,
    /// The receiver's clock step, ns (the NACK pass runs every step, the
    /// release every 10 ms).
    pub step_ns: i64,
    pub forward: Path,
    pub back: Path,
    /// The fill is judged from here on, ns.
    pub settle_ns: i64,
    pub seed: u64,
}

/// What a run gave.
#[derive(Debug, Clone, Copy)]
pub struct Outcome {
    pub counts: Counts,
    /// Frames released that were not concealed and not the sender's.
    pub wrong: u64,
    pub released: u64,
    pub fill_min_ms: f64,
    pub fill_max_ms: f64,
    /// The line's mean rate move from the settling on, ppm.
    pub ppm: f64,
    /// Lost packets still asked at the end (their release not due yet).
    pub pending: usize,
}

/// A datagram on the way: (arrival, order, to the sender, bytes).
type Event = (i64, u64, bool, Vec<u8>);

struct Rng(u64);

impl Rng {
    fn unit(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// The sender's sample of frame `idx`, channel `c`, as the receiver reads
/// it.
fn sent(idx: u64, c: usize) -> f64 {
    let v = (idx % 20_000) as f32 / 40_000.0;
    wire::from_i16(wire::to_i16(if c == 0 { v } else { -v }))
}

fn delay(rng: &mut Rng, p: &Path, at: i64) -> Option<i64> {
    if rng.unit() < p.loss {
        return None;
    }
    let mut d = p.base_ns + (rng.unit() * p.jitter_ns as f64) as i64;
    if at % p.burst_every_ns < p.burst_len_ns {
        d += p.burst_extra_ns;
    }
    Some(at + d)
}

pub fn run(plan: Plan) -> Outcome {
    run_with(plan, T300)
}

/// [`run`] with a far buffer of other settings (the default's own runs).
pub fn run_with(plan: Plan, settings: Settings) -> Outcome {
    let mut rng = Rng(plan.seed);
    let mut sender = Packets::new(99, plan.rate, plan.frames);
    let mut far = FarBuffer::new(settings);
    // (time, order, to the sender, bytes)
    let mut net: BinaryHeap<Reverse<Event>> = BinaryHeap::new();
    let mut order = 0u64;
    let mut produced = 0u64;
    let mut audio = Vec::new();
    let mut nack = Vec::new();
    let mut nack_bytes = Vec::new();
    let mut out = Vec::new();
    let mut o = Outcome {
        counts: Counts::default(),
        wrong: 0,
        released: 0,
        fill_min_ms: f64::MAX,
        fill_max_ms: f64::MIN,
        ppm: 0.0,
        pending: 0,
    };
    let sender_rate = f64::from(plan.rate) * (1.0 + plan.drift_ppm * 1e-6);
    let end = plan.seconds * 1_000_000_000;
    let (mut ppm_sum, mut ppm_n) = (0.0, 0u64);
    let mut t = 0;
    while t < end {
        // The sender's audio up to now on its clock.
        let due = (t as f64 * sender_rate / 1e9) as u64;
        audio.clear();
        for idx in produced..due {
            audio.push(((idx % 20_000) as f32) / 40_000.0);
            audio.push(-((idx % 20_000) as f32) / 40_000.0);
        }
        produced = due;
        sender.push(&audio, |d| {
            if let Some(at) = delay(&mut rng, &plan.forward, t) {
                order += 1;
                net.push(Reverse((at, order, false, d.to_vec())));
            }
        });
        // The network's deliveries up to now.
        while net.peek().is_some_and(|Reverse(e)| e.0 <= t) {
            let Reverse((at, _, to_sender, bytes)) = net.pop().expect("peeked");
            if to_sender {
                if let Ok(Packet::Nack { ranges, .. }) = wire::parse(&bytes) {
                    sender.resend(wire::ranges(ranges), |d| {
                        if let Some(when) = delay(&mut rng, &plan.forward, at) {
                            order += 1;
                            net.push(Reverse((when, order, false, d.to_vec())));
                        }
                    });
                }
            } else if let Ok(Packet::Audio(h, pcm)) = wire::parse(&bytes) {
                far.on_packet(at, &h, pcm);
            }
        }
        if let Some(stream) = far.due_nacks(t, &mut nack) {
            wire::write_nack(&mut nack_bytes, stream, &nack);
            if let Some(at) = delay(&mut rng, &plan.back, t) {
                order += 1;
                net.push(Reverse((at, order, true, nack_bytes.clone())));
            }
        }
        if t % (10 * MS) == 0
            && let Due::Stream(n) = far.due(t)
        {
            let start = far.next_frame().unwrap_or(0);
            out.resize(n * CHANNELS, 0.0);
            let before = far.counters().read().concealed;
            far.take(n, &mut out);
            let concealed = far.counters().read().concealed - before;
            let mut wrong = 0;
            for f in 0..n {
                let idx = start + f as u64;
                let frame = &out[f * CHANNELS..(f + 1) * CHANNELS];
                if frame != [sent(idx, 0), sent(idx, 1)] && frame != [0.0, 0.0] {
                    wrong += 1;
                }
            }
            // A silent frame that was no concealment (index 0 is silent).
            let silent = (0..n)
                .filter(|&f| out[f * CHANNELS..(f + 1) * CHANNELS] == [0.0, 0.0])
                .filter(|&f| !(start + f as u64).is_multiple_of(20_000))
                .count() as u64;
            o.wrong += wrong + silent.saturating_sub(concealed);
            o.released += n as u64;
            if t >= plan.settle_ns {
                let s = far.status(t);
                o.fill_min_ms = o.fill_min_ms.min(s.fill_ms);
                o.fill_max_ms = o.fill_max_ms.max(s.fill_ms);
                ppm_sum += s.ppm;
                ppm_n += 1;
            }
        }
        t += plan.step_ns;
    }
    o.counts = far.counters().read();
    o.ppm = ppm_sum / ppm_n.max(1) as f64;
    o.pending = far.status(t).pending;
    o
}

/// A Wi-Fi-like path: 5 % lost, 3 ms + 0-30 ms, a 100 ms delay burst of
/// 200 ms every 5 s.
pub fn wifi() -> Path {
    Path {
        loss: 0.05,
        base_ns: 3 * MS,
        jitter_ns: 30 * MS,
        burst_every_ns: 5_000 * MS,
        burst_len_ns: 200 * MS,
        burst_extra_ns: 100 * MS,
    }
}
