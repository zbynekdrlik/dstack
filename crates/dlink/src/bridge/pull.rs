// SPDX-License-Identifier: MIT OR Apache-2.0

//! The RX bridge pulled by the thread that has the deadline (dstack #307,
//! the owner's ROZHODNUTÉ of 16.11.2026: a principled fix, no latency
//! term).
//!
//! Up to v0.6.152 the pump wrote dlisten's bridge FIFO block by block and
//! the output callback only read it: a pump that woke late (2 to 8 ms on a
//! loaded PC, a whole-PC stall) let the FIFO run dry before it caught up,
//! though the audio already sat in the RX rings or the flow sockets.
//! Covering that lateness would have cost the bridge's target the pump's
//! lateness (+2 ms; the owner's no).
//!
//! Now the consumer pulls. At each call ([`RxPull::pull`], the top of the
//! output callback) it:
//!
//! - reads the media clock (the device's PTP clock, as the pump reads it)
//!   and drains the flow sockets into the RX rings itself
//!   ([`Intake::drain_into_rings`]: the device's one ring writer, claimed
//!   for the app at its start, dstack #326's single-writer rule;
//!   [`crate::Link::start_pulling`]), every packet that waited, however
//!   long the consumer was held up (dstack #660; at most a ring of them);
//! - reads the rings from where it stopped up to media now less the
//!   device's latency P, the pump's own playout point (a block that covers
//!   [kB, kB + B) runs once now >= kB + B + P), each channel later by its
//!   flow's delay ([`RxShared::delay`]) and silent while it is not routed,
//!   as the pump reads them. A position no packet filled reads as 0 and is
//!   counted a hole by its ring, as for the pump;
//! - writes those frames into the bridge FIFO, which the [`super::Player`]
//!   then reads through the converter at the same target as before.
//!
//! So the pump is no longer in the bridge's path: its lateness changes
//! nothing there, and the latency stays the same (the same P, the same
//! target). The FIFO's producer is the callback itself, one write a call
//! (the whole read in one push, so the player sees the producer's real
//! cycle): its chunk is the output's period ([`super::AppBuffer::chunk_ns`]).
//! The drain judges a packet late past P plus the time since its last
//! drain, exactly how far this reader may have read (dstack's
//! `media::rx::intake`), not P plus the pump's block.
//!
//! The first call reads nothing (no catch-up, as the pump's bootstrap) and
//! the player primes from there. A gap past [`reach`] (the callback
//! stopped, a clock step) starts again at now (counted,
//! [`PullStats::restarts`]). So does a clock further back than
//! [`back_room`] (dstack #440, ROZHODNUTÉ 19.11): a read leaves the
//! position at the playout point, so only a clock gone back or a raised P
//! puts it behind, and a wait for the clock to come back would leave the
//! FIFO unfed for the whole step (a raised P restarts too, as the pump
//! re-bootstraps at a new P); a step within the room (a clock handover's)
//! is waited out. While the media clock is not
//! ready the sockets are drained (the packets counted unplaced) and the
//! next ready call starts afresh.
//!
//! Nothing else drains the sockets: while nothing pulls (no output open, a
//! stream that stopped calling back) the packets wait unread, no keepalive
//! goes out, and the device closes the flow as silent and asks for it
//! again ([`crate::Link::start_pulling`]). So pull from the device's start,
//! and when the consumer may stop for a while, call [`RxPull::drain_idle`]
//! from another thread (about once a second) while it does not pull
//! ([`PullStats::pulls`] standing still): it drains and forgets the read
//! position, so the flow stays alive and the next pull starts afresh.
//!
//! [`RxPull::pull`] allocates nothing and takes no lock; its system calls
//! are the clock read and the sockets' non-blocking reads (the drain); the
//! ring read and the FIFO write after them carry the rtsan attribute.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dstack::clock::linked::HANDOVER_NS;
use dstack::clock::{PtpClock, to_samples};
use dstack::media::ring::SLOTS;
use dstack::media::rx::{Intake, RxShared};
use dstack::media::tx::ns_of;
use dstack::stream::to_f64;

use super::Fifo;

mod shared;
pub use shared::SharedPull;

/// The most frames one pull reads (and its scratch holds a channel) for a
/// FIFO of `capacity` frames: the FIFO's capacity, and at most half a
/// ring ([`SLOTS`]), so a read never reaches positions the ring's writer
/// has already lapped (a FIFO of 0.5 s at 192 kHz holds 96 000 frames, a
/// ring 65 536).
pub fn reach(capacity: usize) -> usize {
    capacity.min(SLOTS / 2)
}

/// How far behind its position a pull at `rate` waits for the clock
/// (dstack #440): a clock handover's step ([`HANDOVER_NS`], 30 µs: the
/// clock's only move back that comes with no new epoch) in samples,
/// rounded up (two reads that far apart differ by at most that many
/// samples). Further back is a clock gone back: the pull starts again.
pub fn back_room(rate: u32) -> u64 {
    let room = u128::from(HANDOVER_NS.unsigned_abs()) * u128::from(rate);
    u64::try_from(room.div_ceil(1_000_000_000)).unwrap_or(u64::MAX)
}

/// The most looks at the two clocks one [`RxPull::heard_at`] makes.
pub const PAIR_TRIES: usize = 8;
/// Two reads of a clock this close, ns, are close enough around a third:
/// their middle is then at most 2 us off, a fifth of a sample at 96 kHz.
/// The reads take well under 1 us, a preemption far more.
pub const PAIR_NEAR_NS: i64 = 4_000;

/// The media clock's time and `wall`'s at one moment: the media clock read
/// between two reads of `wall`, their middle its moment. A thread preempted
/// in between makes a wide pair, so of at most [`PAIR_TRIES`] the narrowest
/// counts, and one within [`PAIR_NEAR_NS`] ends it. `None` when the media
/// clock has no time, or `wall` went back in every one.
fn pair(
    mut media: impl FnMut() -> Option<u64>,
    mut wall: impl FnMut() -> i64,
) -> Option<(u64, i64)> {
    let mut best: Option<(i64, u64, i64)> = None;
    for _ in 0..PAIR_TRIES {
        let before = wall();
        let ns = media()?;
        let wide = wall().saturating_sub(before);
        if wide >= 0 && best.is_none_or(|(least, ..)| wide < least) {
            best = Some((wide, ns, before.saturating_add(wide / 2)));
        }
        if best.is_some_and(|(least, ..)| least <= PAIR_NEAR_NS) {
            break;
        }
    }
    best.map(|(_, ns, at)| (ns, at))
}

/// The most drains one [`RxPull::drain_idle`] makes to empty the sockets
/// (each reads up to dstack's `PUMP_DRAIN`, 512 datagrams a slot: 32 768
/// in all, 2.7 s of a 48 kHz flow at 4 frames a packet, ten looks of
/// 250 ms).
pub const IDLE_PASSES: usize = 64;

/// What the thread that watches a pull sees at a look ([`IdleWatch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    /// No pull since the look before: drain for the consumer
    /// ([`RxPull::drain_idle`]).
    pub idle: bool,
    /// `idle` differs from the look before (log it).
    pub changed: bool,
    /// The restarts since the look before ([`PullStats::restarts`]).
    pub restarts_rose: u64,
}

/// The watch a thread other than the consumer's keeps over a pull, looked
/// at on a steady period (dlisten's main thread, every 250 ms): whether
/// the consumer still pulls, and the restarts' rise.
#[derive(Debug, Default)]
pub struct IdleWatch {
    pulls: u64,
    restarts: u64,
    idle: bool,
}

impl IdleWatch {
    /// The look at `pulls` and `restarts` ([`PullStats`]) now. The first
    /// look sees the consumer pulling as soon as it pulled once.
    pub fn look(&mut self, pulls: u64, restarts: u64) -> Look {
        let idle = pulls == self.pulls;
        let changed = idle != self.idle;
        let restarts_rose = restarts.wrapping_sub(self.restarts);
        *self = IdleWatch {
            pulls,
            restarts,
            idle,
        };
        Look {
            idle,
            changed,
            restarts_rose,
        }
    }
}

/// What a pull does ([`due`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// The first read: nothing yet, the next reads start at `at`.
    Start(u64),
    /// Read positions `from` to `to` (`to` excluded).
    Read { from: u64, to: u64 },
    /// The clock is behind where the last read ended, within the back
    /// room: nothing to read.
    Wait,
    /// Too far from the last read either way: start again at `at`.
    Restart(u64),
}

/// What a pull reads when the last one ended at `next` (`None`: none yet)
/// and the positions due end at `end` (media now less P), reading at most
/// `max` frames at once ([`reach`]) and waiting at most `back` frames
/// ([`back_room`]): the gap up to `max` is read, a gap past it starts
/// again at `end`; an `end` up to `back` behind waits, further behind (a
/// clock gone back, a raised P) starts again at `end` (dstack #440).
pub fn due(next: Option<u64>, end: u64, max: u64, back: u64) -> Due {
    match next {
        None => Due::Start(end),
        Some(n) if end >= n => {
            if end - n > max {
                Due::Restart(end)
            } else {
                Due::Read { from: n, to: end }
            }
        }
        Some(n) => {
            if n - end > back {
                Due::Restart(end)
            } else {
                Due::Wait
            }
        }
    }
}

/// A pull reader's counts, for the app's status thread.
#[derive(Debug, Default)]
pub struct PullStats {
    pulls: AtomicU64,
    restarts: AtomicU64,
    frames: AtomicU64,
    idle_drains: AtomicU64,
}

impl PullStats {
    /// Calls of [`RxPull::pull`]: standing still, nothing pulls.
    pub fn pulls(&self) -> u64 {
        self.pulls.load(Ordering::Relaxed)
    }

    /// Calls of [`RxPull::drain_idle`].
    pub fn idle_drains(&self) -> u64 {
        self.idle_drains.load(Ordering::Relaxed)
    }

    /// Reads started again at now after a gap or a clock step ([`due`]).
    pub fn restarts(&self) -> u64 {
        self.restarts.load(Ordering::Relaxed)
    }

    /// Frames read from the rings into the FIFO.
    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }
}

/// The RX side of a bridge pulled by its consumer (module doc). Made by
/// [`crate::Link::start_pulling`]; moved to the thread with the deadline,
/// which calls [`RxPull::pull`] before each read of the FIFO.
pub struct RxPull {
    intake: Intake,
    clock: Arc<dyn PtpClock>,
    rx: Arc<RxShared>,
    /// FIFO channel `i` is RX channel `channels[i]`.
    channels: Vec<usize>,
    fifo: Arc<Fifo>,
    /// [`reach`] frames of each channel's samples, channel by channel.
    scratch: Vec<i32>,
    /// [`reach`] of the FIFO: the most frames a pull reads.
    span: usize,
    /// [`back_room`] at the rate: the most frames a pull waits behind.
    back: u64,
    /// Where the last read ended (`None`: none yet, or the clock was not
    /// ready).
    next: Option<u64>,
    /// P as the last pull read it, samples.
    latency: u64,
    /// P at the start, samples, while the device has no published one.
    playout: u64,
    rate: u32,
    stats: Arc<PullStats>,
}

impl std::fmt::Debug for RxPull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RxPull")
            .field("channels", &self.channels)
            .field("next", &self.next)
            .field("playout", &self.playout)
            .field("rate", &self.rate)
            .finish_non_exhaustive()
    }
}

/// Whether a pull of RX channels `channels` fits a device of `rx` RX
/// channels and a FIFO of `fifo` channels: the reason when not.
pub fn check(channels: &[usize], rx: usize, fifo: usize) -> Result<(), String> {
    if channels.len() != fifo {
        return Err(format!(
            "the bridge FIFO has {fifo} channels for {} RX channels",
            channels.len()
        ));
    }
    match channels.iter().find(|&&c| c >= rx) {
        Some(c) => Err(format!(
            "the app's RX channel {} is past the device's {rx} RX channels",
            c + 1
        )),
        None => Ok(()),
    }
}

impl RxPull {
    /// A reader of `rx`'s rings `channels` into `fifo` on `clock` at
    /// `rate`, writing them through `intake` (the rings' one writer), P
    /// `playout` samples until the device publishes its own. Allocates its
    /// scratch here. An app gets one from [`crate::Link::start_pulling`];
    /// this builds one over an RX side the caller runs itself (dasio's
    /// bridge, the allocation test `tests/alloc/rx_pull_alloc.rs`). Refused
    /// ([`check`]) when the FIFO has not one channel per entry of
    /// `channels` (the read would index past its scratch on the consumer's
    /// thread) or an entry is past the device's RX channels.
    pub fn new(
        intake: Intake,
        clock: Arc<dyn PtpClock>,
        rx: Arc<RxShared>,
        channels: Vec<usize>,
        fifo: Arc<Fifo>,
        playout: u64,
        rate: u32,
    ) -> Result<Self, String> {
        check(&channels, rx.rings().len(), fifo.channels())?;
        let span = reach(fifo.capacity());
        Ok(RxPull {
            scratch: vec![0; channels.len() * span],
            span,
            back: back_room(rate),
            intake,
            clock,
            rx,
            channels,
            fifo,
            next: None,
            latency: playout,
            playout,
            rate,
            stats: Arc::default(),
        })
    }

    /// The counts, for a status thread.
    pub fn stats(&self) -> Arc<PullStats> {
        Arc::clone(&self.stats)
    }

    /// The bridge FIFO it writes (an owner of the FIFO checks it is its
    /// own: dstack-asio's `Bridge::pull_to_asio`).
    pub fn fifo(&self) -> &Arc<Fifo> {
        &self.fifo
    }

    /// The RX channels it reads, FIFO channel `i` from RX channel
    /// `channels()[i]` (as many as the FIFO's channels: [`RxPull::new`]).
    pub fn channels(&self) -> &[usize] {
        &self.channels
    }

    /// Drains the flow sockets into the rings and brings the FIFO up to
    /// media now less P (module doc); returns the frames written.
    pub fn pull(&mut self) -> usize {
        self.stats.pulls.fetch_add(1, Ordering::Relaxed);
        let Some(ns) = self.clock.now_ns() else {
            self.intake.drain_into_rings(None);
            self.next = None;
            return 0;
        };
        self.intake.drain_into_rings(Some(ns));
        let playout = self.rx.playout().unwrap_or(self.playout);
        let end = to_samples(ns, self.rate).saturating_sub(playout);
        self.latency = playout;
        match due(self.next, end, self.span as u64, self.back) {
            Due::Start(at) => {
                self.next = Some(at);
                0
            }
            Due::Restart(at) => {
                self.stats.restarts.fetch_add(1, Ordering::Relaxed);
                self.next = Some(at);
                0
            }
            Due::Wait => 0,
            Due::Read { from, to } => {
                self.next = Some(to);
                self.read(from, to)
            }
        }
    }

    /// When what was pulled so far ends: the time the sample after its last
    /// frame is to be heard (its position plus P), on the app's clock `wall`, ns (the system's time, a monotonic
    /// clock): what an app needs to lay sound down by its time (dstack
    /// #720, `dlink::tape`). It is the same for the same frame however late
    /// the caller comes, and to within microseconds also when the thread is
    /// held up in here (`pair`). It keeps no state: a `wall` that was set
    /// is followed at once.
    ///
    /// `None` before the first pull and after one without a media clock.
    /// What is still in the FIFO is the caller's to take off.
    pub fn heard_at(&self, wall: impl FnMut() -> i64) -> Option<i64> {
        let heard = ns_of(self.next?.saturating_add(self.latency), self.rate);
        let (now, at) = self.clocks(wall)?;
        Some(at.saturating_add(heard as i64 - now as i64))
    }

    /// The media clock's time and `wall`'s at one moment, ns (`pair`).
    pub(crate) fn clocks(&self, wall: impl FnMut() -> i64) -> Option<(u64, i64)> {
        pair(|| self.clock.now_ns(), wall)
    }

    /// The device's latency P as the last pull read it, samples: it moves
    /// when somebody sets it over the network, and with it the time at which
    /// the same sound is to be heard ([`RxPull::heard_at`]).
    pub fn latency(&self) -> u64 {
        self.latency
    }

    /// For a thread other than the consumer's while the consumer does not
    /// pull (module doc): drains the flow sockets into the rings, so the
    /// flow is heard and kept alive, and forgets the read position, so the
    /// next [`RxPull::pull`] starts afresh at now (no restart counted).
    /// Reads nothing into the FIFO.
    ///
    /// What waited is read until the sockets are empty (at most
    /// [`IDLE_PASSES`] drains) and counted `unplaced`, never written: no
    /// reader is there, and a backlog of up to a look's period is stale.
    /// One last drain at now then marks the time, so the next pull judges
    /// its packets against the time since this drain.
    pub fn drain_idle(&mut self) {
        self.stats.idle_drains.fetch_add(1, Ordering::Relaxed);
        for _ in 0..IDLE_PASSES {
            if self.intake.drain_into_rings(None) {
                break;
            }
        }
        self.intake.drain_into_rings(self.clock.now_ns());
        self.next = None;
    }

    /// Reads positions `from` to `to` (at most [`reach`] apart, [`due`]) of
    /// each channel's ring (later by its flow's delay; an unrouted channel
    /// is silence and reads nothing) and writes them into the FIFO in one
    /// push; returns the frames written. No allocation, lock or system
    /// call but the FIFO's stamp (a clock read).
    #[cfg_attr(iem_rtsan, sanitize(realtime = "nonblocking"))]
    fn read(&mut self, from: u64, to: u64) -> usize {
        let rings = self.rx.rings();
        let span = self.span;
        let n = usize::try_from(to - from).map_or(span, |n| n.min(span));
        for (k, &rx) in self.channels.iter().enumerate() {
            let piece = &mut self.scratch[k * span..k * span + n];
            match rings.get(rx).filter(|_| self.rx.routed(rx)) {
                Some(ring) => {
                    ring.read_at(from.saturating_sub(self.rx.delay(rx)), piece);
                }
                None => piece.fill(0),
            }
        }
        let scratch = &self.scratch;
        let written = self.fifo.push_with(n, |f, c| to_f64(scratch[c * span + f]));
        self.stats
            .frames
            .fetch_add(written as u64, Ordering::Relaxed);
        written
    }
}

#[cfg(test)]
mod tests;
