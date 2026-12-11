// SPDX-License-Identifier: MIT OR Apache-2.0

//! The far buffer (dstack #543): the bridge's receive side, pure. It takes
//! the datagrams with the time they came, asks again for what is missing
//! ([`FarBuffer::due_nacks`]) and releases the audio on a line of its own
//! ([`FarBuffer::due`], [`FarBuffer::take`]). Every time is the caller's
//! (ns on one monotonic clock), so tests drive it on fake clocks.
//!
//! - **A fixed buffer** ([`Settings::buffer_ns`], 1.5 s by default, set at
//!   the start and never changed while running): the first datagram of a
//!   stream plays that long after it came. The release line then follows
//!   the sender's clock: once a [`WINDOW_NS`] the most-ahead lead of the
//!   window (the fastest arrival: the network's least delay, steady on
//!   Wi-Fi where the mean is not) is compared with the start's, and a
//!   bounded PI moves the line's rate ([`KP_PPM_PER_MS`], [`KI_PPM_PER_MS_S`],
//!   at most [`MAX_STEP_PPM`] a window and [`MAX_PPM`] in all). So the
//!   fill neither grows nor drains over a service whatever the sender's
//!   sound card runs at; the bridge's own app-clock converter follows the
//!   line into the Dante clock.
//! - **NACK:** a sequence gap puts every missing packet on the list, asked
//!   [`Settings::nack_grace_ns`] after the gap was seen (a reordered packet
//!   comes within it) and again until its first sample is released, each
//!   wait twice the one before from [`Settings::nack_retry_ns`] up to the
//!   buffer / 16 ([`ask_wait_ns`]); then it is given up and plays as
//!   silence.
//! - **Counters** ([`Counters`]): packets received, lost (still missing
//!   after the grace: asked; a packet that comes within it was only
//!   reordered), asked again (each ask of each packet), recovered in time
//!   (a lost packet that came before its first sample was released), too
//!   late (a lost packet that came after),
//!   concealed (FRAMES released as silence inside a playing stream),
//!   duplicates, refused (another sender's run or format, too far ahead,
//!   or a sample index that does not follow the sequence) and restarts.
//! - **A stream** is one sender run (its id). Another id, or a datagram
//!   after [`Settings::idle_ns`] of nothing, starts the buffer again.
//!   While nothing plays (before the first datagram's time, or idle) the
//!   caller releases silence of its own ([`Due::Silence`]), not counted.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::wire::{self, Audio, CHANNELS, Range};

/// The steering window, ns.
pub const WINDOW_NS: i64 = 1_000_000_000;
/// The line's rate per ms of lead over the start's, ppm.
pub const KP_PPM_PER_MS: f64 = 20.0;
/// The integral's ppm per ms of lead a second.
pub const KI_PPM_PER_MS_S: f64 = 0.1;
/// The line's rate is within this of the nominal, ppm.
pub const MAX_PPM: f64 = 1000.0;
/// The line's rate moves at most this a window, ppm.
pub const MAX_STEP_PPM: f64 = 20.0;
/// The most missing packets on the list.
pub const MAX_PENDING: usize = 4096;
/// The given-up packets remembered, so one that still comes counts too
/// late.
pub const GIVEN_UP: usize = 1024;
/// A stream's first sample index must be under this (2^52: exact in the
/// release line's f64, and far from u64's wrap).
pub const MAX_FIRST: u64 = 1 << 52;

// A NACK range of the whole list fits its u16 count.
const _: () = assert!(MAX_PENDING <= u16::MAX as usize);
/// The highest sender rate taken, Hz (the ring is sized by it).
pub const MAX_RATE: u32 = 384_000;
/// What the ring holds past the buffer, ns.
pub const RING_SPARE_NS: u64 = 1_000_000_000;

/// The receive side's settings, fixed at the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// The buffer a stream starts with, and its floor.
    pub buffer_ns: u64,
    /// The buffer's ceiling: a stall grows it up to here (module doc);
    /// equal to `buffer_ns` (or under it), the buffer is fixed.
    pub max_buffer_ns: u64,
    /// The first ask of a missing packet comes this long after its gap.
    pub nack_grace_ns: u64,
    /// The wait before the second ask; each later wait doubles, up to the
    /// buffer / 16 ([`ask_wait_ns`]).
    pub nack_retry_ns: u64,
    /// Nothing for this long: the stream is idle.
    pub idle_ns: u64,
}

/// The default buffer: 1.5 s, the owner's fixed delay for the Wi-Fi
/// senders (dstack #543, 10.12.2026: the SNV choir Wi-Fi held datagrams up
/// to ~1 s; the first default, 300 ms, played those stalls as silence).
pub const BUFFER_NS: u64 = 1_500_000_000;
/// The default idle: nothing for 3 s. Past the buffer, so a stall the
/// buffer rides never restarts the stream (and drops what it holds).
pub const IDLE_NS: u64 = 3_000_000_000;

const _: () = assert!(IDLE_NS > BUFFER_NS);

impl Default for Settings {
    fn default() -> Self {
        Settings {
            buffer_ns: BUFFER_NS,
            max_buffer_ns: BUFFER_NS,
            nack_grace_ns: 10_000_000,
            nack_retry_ns: 15_000_000,
            idle_ns: IDLE_NS,
        }
    }
}

/// How long after its `asks`-th ask (1 for the first) a packet still
/// missing is asked again: the retry, doubled with each ask, at most the
/// buffer / 16 (never under the retry). A path slow enough to hold a resend
/// longer than the retry is not asked faster than an answer can come
/// back: with a fixed 15 ms retry a 1.5 s buffer asked a missing packet
/// ~100 times and the sender sent it again each time (dstack #543,
/// zbynek-nb: up to ~6800 resends a second for a 204 a second stream).
pub fn ask_wait_ns(retry_ns: u64, buffer_ns: u64, asks: u32) -> i64 {
    let retry = retry_ns;
    let cap = (buffer_ns / 16).max(retry);
    let doubled = retry.saturating_mul(1u64 << asks.saturating_sub(1).min(32));
    doubled.min(cap) as i64
}

/// The far buffer's counts (module doc), shared with a status reader.
#[derive(Debug, Default)]
pub struct Counters {
    pub received: AtomicU64,
    pub lost: AtomicU64,
    pub asked: AtomicU64,
    pub recovered: AtomicU64,
    pub too_late: AtomicU64,
    pub concealed: AtomicU64,
    pub duplicates: AtomicU64,
    pub refused: AtomicU64,
    pub restarts: AtomicU64,
    /// Times the stream went idle (nothing for `idle_ns`).
    pub idles: AtomicU64,
    /// Stalls the release held for (the buffer grew by each).
    pub holds: AtomicU64,
}

/// A copy of [`Counters`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub received: u64,
    pub lost: u64,
    pub asked: u64,
    pub recovered: u64,
    pub too_late: u64,
    pub concealed: u64,
    pub duplicates: u64,
    pub refused: u64,
    pub restarts: u64,
    pub idles: u64,
    pub holds: u64,
}

impl Counters {
    fn add(c: &AtomicU64, n: u64) {
        c.fetch_add(n, Ordering::Relaxed);
    }

    /// The counts now.
    pub fn read(&self) -> Counts {
        let r = |c: &AtomicU64| c.load(Ordering::Relaxed);
        Counts {
            received: r(&self.received),
            lost: r(&self.lost),
            asked: r(&self.asked),
            recovered: r(&self.recovered),
            too_late: r(&self.too_late),
            concealed: r(&self.concealed),
            duplicates: r(&self.duplicates),
            refused: r(&self.refused),
            restarts: r(&self.restarts),
            idles: r(&self.idles),
            holds: r(&self.holds),
        }
    }
}

/// The release line: sample position at a time, at the stream's rate
/// moved by `ppm`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Line {
    base_ns: i64,
    base_pos: f64,
    rate: f64,
    ppm: f64,
}

impl Line {
    /// Position `pos` at `at_ns`, `rate` Hz, nominal.
    pub fn new(at_ns: i64, pos: f64, rate: u32) -> Line {
        Line {
            base_ns: at_ns,
            base_pos: pos,
            rate: f64::from(rate),
            ppm: 0.0,
        }
    }

    /// The position at `t_ns`.
    pub fn pos(&self, t_ns: i64) -> f64 {
        self.base_pos + (t_ns - self.base_ns) as f64 * self.rate * (1.0 + self.ppm * 1e-6) / 1e9
    }

    /// From `t_ns` on, the rate moved by `ppm`.
    pub fn set_ppm(&mut self, t_ns: i64, ppm: f64) {
        self.base_pos = self.pos(t_ns);
        self.base_ns = t_ns;
        self.ppm = ppm;
    }

    /// The whole line moved `by` samples ahead.
    pub fn shift(&mut self, by: f64) {
        self.base_pos += by;
    }

    /// The rate's move, ppm.
    pub fn ppm(&self) -> f64 {
        self.ppm
    }
}

/// The steering of one window (module doc): the line's next ppm and the
/// integral, from the window's error `err_ms` (the most-ahead lead less
/// the start's, ms) over `window_s`.
pub fn steer(ppm: f64, integral: f64, err_ms: f64, window_s: f64) -> (f64, f64) {
    let integral = (integral + KI_PPM_PER_MS_S * err_ms * window_s).clamp(-MAX_PPM, MAX_PPM);
    let wanted = (KP_PPM_PER_MS * err_ms + integral).clamp(-MAX_PPM, MAX_PPM);
    let next = ppm + (wanted - ppm).clamp(-MAX_STEP_PPM, MAX_STEP_PPM);
    (next, integral)
}

/// A missing packet on the NACK list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Missing {
    seq: u32,
    first: u64,
    next_ask_ns: i64,
    /// Asked at least once (then it counts lost).
    asked: bool,
    /// The asks so far: each next one waits longer ([`ask_wait_ns`]).
    asks: u32,
}

impl Stream {
    /// The first sample of packet `seq`, from the newest sequence (one
    /// before it is earlier: signed).
    fn first_of(&self, seq: u32) -> u64 {
        let d = i64::from(seq.wrapping_sub(self.highest) as i32);
        self.highest_first
            .wrapping_add_signed(d * self.frames as i64)
    }
}

/// One sender run.
#[derive(Debug)]
struct Stream {
    id: u32,
    rate: u32,
    frames: u64,
    /// The newest sequence received and its first sample.
    highest: u32,
    highest_first: u64,
    line: Line,
    /// The next sample to release.
    play: u64,
    /// The newest sample's end received.
    newest_end: u64,
    /// The start's lead, samples (module doc).
    target_lead: f64,
    window_ns: i64,
    window_lead: Option<f64>,
    integral: f64,
    last_arrival_ns: i64,
    idle: bool,
}

/// What the caller releases now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// `n` frames of the stream ([`FarBuffer::take`]).
    Stream(usize),
    /// No stream plays: silence of the caller's own.
    Silence,
}

/// What a datagram did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrival {
    /// A stream started (the first, another run, or after idle).
    Started,
    Stored,
    Recovered,
    TooLate,
    Duplicate,
    Refused,
}

/// The status of the far buffer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Status {
    /// A stream plays (not idle, past its start).
    pub playing: bool,
    pub stream: Option<u32>,
    pub rate: Option<u32>,
    /// The buffer now, ms (the playing stream's; else the start's).
    pub buffer_ms: f64,
    /// The newest received end less the release position, ms.
    pub fill_ms: f64,
    /// The release line's rate move, ppm.
    pub ppm: f64,
    /// Missing packets still asked.
    pub pending: usize,
    pub counts: Counts,
}

/// The far buffer (module doc).
#[derive(Debug)]
pub struct FarBuffer {
    settings: Settings,
    counters: Arc<Counters>,
    stream: Option<Stream>,
    /// Interleaved samples by sample index modulo `cap`, each frame tagged
    /// with its index (`u64::MAX`: none).
    ring: Vec<i16>,
    tags: Vec<u64>,
    cap: u64,
    pending: Vec<Missing>,
    /// Asked packets given up at their release, newest last.
    given_up: VecDeque<u32>,
    /// The run a new one replaced, and when: its late datagrams are
    /// refused for [`Settings::idle_ns`], never a restart back to it.
    retired: Option<(u32, i64)>,
}

impl FarBuffer {
    pub fn new(settings: Settings) -> FarBuffer {
        FarBuffer {
            settings,
            counters: Arc::default(),
            stream: None,
            ring: Vec::new(),
            tags: Vec::new(),
            cap: 0,
            pending: Vec::new(),
            given_up: VecDeque::with_capacity(GIVEN_UP),
            retired: None,
        }
    }

    /// The counts, shared.
    pub fn counters(&self) -> Arc<Counters> {
        Arc::clone(&self.counters)
    }

    /// The playing stream's rate, if a stream started.
    pub fn rate(&self) -> Option<u32> {
        self.stream.as_ref().map(|s| s.rate)
    }

    /// The next frame [`FarBuffer::take`] releases, once a stream started.
    pub fn next_frame(&self) -> Option<u64> {
        self.stream.as_ref().map(|s| s.play)
    }

    /// The ring's frames for `rate`: the buffer and [`RING_SPARE_NS`].
    pub fn ring_frames(&self, rate: u32) -> u64 {
        (self.settings.buffer_ns + RING_SPARE_NS) * u64::from(rate) / 1_000_000_000
    }

    fn start(&mut self, now_ns: i64, head: &Audio) {
        if let Some(old) = &self.stream {
            Counters::add(&self.counters.restarts, 1);
            if old.id != head.stream {
                self.retired = Some((old.id, now_ns));
            }
        }
        self.given_up.clear();
        let cap = self.ring_frames(head.rate);
        if cap != self.cap {
            self.cap = cap;
            self.ring = vec![0; cap as usize * CHANNELS];
            self.tags = vec![u64::MAX; cap as usize];
        } else {
            self.tags.fill(u64::MAX);
        }
        self.pending.clear();
        let frames = u64::from(head.frames);
        let rate = f64::from(head.rate);
        let at = now_ns + self.settings.buffer_ns as i64;
        tracing::info!(
            stream = head.stream,
            rate = head.rate,
            frames,
            buffer_ms = self.settings.buffer_ns as f64 / 1e6,
            "far: a stream starts"
        );
        self.stream = Some(Stream {
            id: head.stream,
            rate: head.rate,
            frames,
            highest: head.seq,
            highest_first: head.first,
            line: Line::new(at, head.first as f64, head.rate),
            play: head.first,
            newest_end: head.first,
            target_lead: frames as f64 + self.settings.buffer_ns as f64 * rate / 1e9,
            window_ns: now_ns,
            window_lead: None,
            integral: 0.0,
            last_arrival_ns: now_ns,
            idle: false,
        });
    }

    /// Takes one audio datagram (`head`, its PCM bytes) that came at
    /// `now_ns`.
    pub fn on_packet(&mut self, now_ns: i64, head: &Audio, pcm: &[u8]) -> Arrival {
        let idle_ns = self.settings.idle_ns as i64;
        if self
            .retired
            .is_some_and(|(id, at)| id == head.stream && now_ns - at <= idle_ns)
        {
            Counters::add(&self.counters.refused, 1);
            return Arrival::Refused;
        }
        let restart = match &self.stream {
            None => true,
            Some(s) => s.id != head.stream || now_ns - s.last_arrival_ns > idle_ns,
        };
        let started = restart && (1..=MAX_RATE).contains(&head.rate) && head.first < MAX_FIRST;
        if started {
            self.start(now_ns, head);
        }
        let Some(s) = self.stream.as_mut() else {
            Counters::add(&self.counters.refused, 1);
            return Arrival::Refused;
        };
        let expected = s.first_of(head.seq);
        if head.rate != s.rate
            || u64::from(head.frames) != s.frames
            || head.first != expected
            || pcm.len() != usize::from(head.frames) * CHANNELS * 2
        {
            Counters::add(&self.counters.refused, 1);
            return Arrival::Refused;
        }
        let end = head.first.saturating_add(s.frames);
        // Too far ahead of the release (past the ring): refused, and it
        // keeps nothing alive (#524). A sender that stalled and then sends
        // more than the ring ahead is refused until the stream goes idle
        // (`idle_ns` with nothing taken), and its next datagram starts the
        // stream again on its own audio. Refreshing the last arrival first
        // refused such a sender for the rest of its run.
        if end > s.play.saturating_add(self.cap) {
            Counters::add(&self.counters.refused, 1);
            return Arrival::Refused;
        }
        s.last_arrival_ns = now_ns;
        s.idle = false;
        let was_missing = self.pending.iter().position(|m| m.seq == head.seq);
        // A missing packet never asked was only reordered.
        let was_lost = was_missing.is_some_and(|i| self.pending[i].asked);
        if head.first < s.play {
            if let Some(i) = was_missing {
                self.pending.remove(i);
                if was_lost {
                    Counters::add(&self.counters.too_late, 1);
                    return Arrival::TooLate;
                }
            } else if let Some(g) = self.given_up.iter().position(|&q| q == head.seq) {
                self.given_up.remove(g);
                Counters::add(&self.counters.too_late, 1);
                return Arrival::TooLate;
            }
            Counters::add(&self.counters.duplicates, 1);
            return Arrival::Duplicate;
        }
        let ahead = head.seq.wrapping_sub(s.highest) as i32;
        if ahead > 0 {
            for k in 1..ahead as u32 {
                let seq = s.highest.wrapping_add(k);
                if self.pending.len() < MAX_PENDING {
                    self.pending.push(Missing {
                        seq,
                        first: s.first_of(seq),
                        next_ask_ns: now_ns + self.settings.nack_grace_ns as i64,
                        asked: false,
                        asks: 0,
                    });
                } else {
                    break;
                }
            }
            s.highest = head.seq;
            s.highest_first = head.first;
        } else if self.tags[(head.first % self.cap) as usize] == head.first {
            Counters::add(&self.counters.duplicates, 1);
            return Arrival::Duplicate;
        }
        // The steering's lead: how far this arrival is ahead of the line.
        let mut lead = end as f64 - s.line.pos(now_ns);
        // Before anything plays, a faster arrival than the first moves the
        // start earlier (free: nothing was released), so a slow first
        // datagram never leaves the buffer long.
        if s.line.pos(now_ns) < s.play as f64 {
            s.line.shift((lead - s.target_lead).max(0.0));
            lead = lead.min(s.target_lead);
        }
        s.window_lead = Some(s.window_lead.map_or(lead, |w| w.max(lead)));
        for f in 0..s.frames {
            let idx = head.first + f;
            let slot = (idx % self.cap) as usize;
            self.tags[slot] = idx;
            for c in 0..CHANNELS {
                self.ring[slot * CHANNELS + c] = wire::sample(pcm, f as usize * CHANNELS + c);
            }
        }
        s.newest_end = s.newest_end.max(end);
        Counters::add(&self.counters.received, 1);
        if let Some(i) = was_missing {
            self.pending.remove(i);
            if was_lost {
                Counters::add(&self.counters.recovered, 1);
                return Arrival::Recovered;
            }
        }
        if started {
            Arrival::Started
        } else {
            Arrival::Stored
        }
    }

    /// The NACK ranges due at `now_ns` into `out` (cleared first; at most
    /// [`wire::MAX_RANGES`], the rest the next call), each packet's next ask
    /// set; a packet whose first sample was released is given up. The
    /// stream's id, when one plays and anything is asked.
    pub fn due_nacks(&mut self, now_ns: i64, out: &mut Vec<Range>) -> Option<u32> {
        out.clear();
        let s = self.stream.as_ref()?;
        // An idle stream's release stopped: nothing it misses can come in
        // time any more (its sender is gone), so all is given up.
        let idle = now_ns - s.last_arrival_ns > self.settings.idle_ns as i64;
        let play = if idle { u64::MAX } else { s.play };
        let given_up = &mut self.given_up;
        self.pending.retain(|m| {
            let keep = m.first >= play;
            if !keep && m.asked {
                if given_up.len() == GIVEN_UP {
                    given_up.pop_front();
                }
                given_up.push_back(m.seq);
            }
            keep
        });
        let settings = self.settings;
        let (mut asked, mut lost) = (0, 0);
        for m in &mut self.pending {
            if m.next_ask_ns > now_ns {
                continue;
            }
            let full = out.len() == wire::MAX_RANGES;
            match out.last_mut() {
                Some(r) if r.first.wrapping_add(u32::from(r.count)) == m.seq => {
                    r.count += 1;
                }
                _ if full => break,
                _ => out.push(Range {
                    first: m.seq,
                    count: 1,
                }),
            }
            m.asks = m.asks.saturating_add(1);
            m.next_ask_ns =
                now_ns + ask_wait_ns(settings.nack_retry_ns, settings.buffer_ns, m.asks);
            if !m.asked {
                m.asked = true;
                lost += 1;
            }
            asked += 1;
        }
        Counters::add(&self.counters.asked, asked);
        Counters::add(&self.counters.lost, lost);
        (asked > 0).then_some(s.id)
    }

    /// What is due at `now_ns`: the frames of the playing stream up to the
    /// line (at most the ring's: a caller held past it takes the rest at its
    /// next calls), or silence while none plays (module doc). Steers the
    /// line at each window's end.
    pub fn due(&mut self, now_ns: i64) -> Due {
        let idle_ns = self.settings.idle_ns as i64;
        let Some(s) = self.stream.as_mut() else {
            return Due::Silence;
        };
        if now_ns - s.last_arrival_ns > idle_ns {
            if !s.idle {
                s.idle = true;
                Counters::add(&self.counters.idles, 1);
                tracing::warn!(
                    stream = s.id,
                    idle_ms = idle_ns / 1_000_000,
                    "far: nothing from the sender: idle, playing silence"
                );
            }
            return Due::Silence;
        }
        if now_ns - s.window_ns >= WINDOW_NS {
            if let Some(lead) = s.window_lead.take() {
                let err_ms = (lead - s.target_lead) * 1e3 / f64::from(s.rate);
                let window_s = (now_ns - s.window_ns) as f64 / 1e9;
                let (ppm, integral) = steer(s.line.ppm(), s.integral, err_ms, window_s);
                s.integral = integral;
                s.line.set_ppm(now_ns, ppm);
            }
            s.window_ns = now_ns;
        }
        let pos = s.line.pos(now_ns).floor();
        if pos < s.play as f64 {
            return Due::Silence;
        }
        Due::Stream((pos as u64).saturating_sub(s.play).min(self.cap) as usize)
    }

    /// Releases the next `n` frames of the stream into `out` (interleaved,
    /// at least `n` x [`CHANNELS`]); a frame not received is silence,
    /// counted concealed.
    pub fn take(&mut self, n: usize, out: &mut [f64]) {
        let Some(s) = self.stream.as_mut() else {
            out[..n * CHANNELS].fill(0.0);
            return;
        };
        let mut concealed = 0;
        for f in 0..n {
            let idx = s.play + f as u64;
            let slot = (idx % self.cap) as usize;
            let o = &mut out[f * CHANNELS..(f + 1) * CHANNELS];
            if self.tags[slot] == idx {
                for (c, x) in o.iter_mut().enumerate() {
                    *x = wire::from_i16(self.ring[slot * CHANNELS + c]);
                }
                self.tags[slot] = u64::MAX;
            } else {
                o.fill(0.0);
                concealed += 1;
            }
        }
        s.play += n as u64;
        Counters::add(&self.counters.concealed, concealed);
    }

    /// The status at `now_ns`.
    pub fn status(&self, now_ns: i64) -> Status {
        let s = self.stream.as_ref();
        let playing = s.is_some_and(|s| {
            !s.idle
                && now_ns - s.last_arrival_ns <= self.settings.idle_ns as i64
                && s.line.pos(now_ns) >= s.play as f64
        });
        Status {
            playing,
            stream: s.map(|s| s.id),
            rate: s.map(|s| s.rate),
            buffer_ms: self.settings.buffer_ns as f64 / 1e6,
            fill_ms: s.map_or(0.0, |s| {
                ((s.newest_end as f64 - s.line.pos(now_ns)) * 1e3 / f64::from(s.rate)).max(0.0)
            }),
            ppm: s.map_or(0.0, |s| s.line.ppm()),
            pending: self.pending.len(),
            counts: self.counters.read(),
        }
    }
}

#[cfg(test)]
mod tests;
