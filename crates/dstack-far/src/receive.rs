// SPDX-License-Identifier: MIT OR Apache-2.0

//! The far buffer (dstack #543): the bridge's receive side, pure. It takes
//! the datagrams with the time they came, asks again for what is missing
//! ([`FarBuffer::due_nacks`]) and releases the audio on a line of its own
//! ([`FarBuffer::due`], [`FarBuffer::take`]). Every time is the caller's
//! (ns on one monotonic clock), so tests drive it on fake clocks.
//!
//! - **A variable buffer** (dstack #543, owner 10.12.2026): a stream
//!   plays [`Settings::buffer_ns`] (300 ms by default, also the floor)
//!   after its fastest arrival before the first frame is released (a
//!   faster datagram moves the start earlier), or after the buffer the
//!   last stream learned when that one ended within [`GAP_MINUTES`]. The release line then follows the sender's
//!   clock: once a [`WINDOW_NS`] the most-ahead lead of the window (the
//!   fastest arrival: the network's least delay, steady on Wi-Fi where the
//!   mean is not) is compared with the target lead, and a bounded PI moves
//!   the line's rate ([`KP_PPM_PER_MS`], [`KI_PPM_PER_MS_S`], at most
//!   [`MAX_STEP_PPM`] a window and [`MAX_PPM`] in all). So the fill
//!   neither grows nor drains whatever the sender's sound card runs at;
//!   the bridge's own app-clock converter follows the line into the Dante
//!   clock. The target grows on a **stall** (the release reached past
//!   everything received: the line waits, nothing is dropped or counted
//!   concealed) and on a **resend after its release** (the round trip
//!   outran the buffer: the line waits by how late it came), each counted
//!   in `holds` (a stall once the sender is back: when `idle` comes first
//!   it was an END, the buffer goes back to what it was and the silence
//!   after the last datagram is not counted concealed), up to [`Settings::max_buffer_ns`] (1.5 s by default; past
//!   it the release goes on and the missing frames play as silence). Out of
//!   a hold it shrinks toward the worst gap between arrivals (or a grow's
//!   need) of the last [`GAP_MINUTES`] minutes and [`GAP_MARGIN_NS`], never
//!   under the floor, at most [`SHRINK_PPM`] faster: a stall or a grow
//!   keeps its buffer for those minutes. `max_buffer_ns <= buffer_ns` is a fixed buffer.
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
//!   So does a path whose delay stays past the ceiling: once new
//!   datagrams come after their release for [`LATE_NS`], the next one
//!   starts the stream again with the buffer learned (a restart).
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

/// The default buffer's start and floor: 300 ms (dstack #543, the
/// variable buffer, owner 10.12.2026: as low as a calm path allows).
pub const BUFFER_NS: u64 = 300_000_000;
/// The default buffer's ceiling: 1.5 s, the owner's fixed delay for the
/// Wi-Fi senders before the variable buffer (the SNV choir Wi-Fi held
/// datagrams up to ~1 s). A far sender's history (2 s) stays above it.
pub const MAX_BUFFER_NS: u64 = 1_500_000_000;
/// The shrink's pace: the release this much faster, at most.
pub const SHRINK_PPM: f64 = 500.0;
/// The shrink's goal: the worst gap between two arrivals of the last
/// [`GAP_MINUTES`] minutes and this margin (never under the floor).
pub const GAP_MARGIN_NS: i64 = 100_000_000;
/// The minutes the worst gap is kept for.
pub const GAP_MINUTES: usize = 10;
/// New datagrams that come after their release for this long, none
/// [`GAP_MARGIN_NS`] ahead of it, start the stream again.
pub const LATE_NS: i64 = 1_000_000_000;
/// The default idle: nothing for 3 s. Past the buffer, so a stall the
/// buffer rides never restarts the stream (and drops what it holds).
pub const IDLE_NS: u64 = 3_000_000_000;

const _: () = assert!(IDLE_NS > MAX_BUFFER_NS && MAX_BUFFER_NS >= BUFFER_NS);
// The shrink fits the line's steering with a sender's drift beside it.
const _: () = assert!(SHRINK_PPM < MAX_PPM);

impl Default for Settings {
    fn default() -> Self {
        Settings {
            buffer_ns: BUFFER_NS,
            max_buffer_ns: MAX_BUFFER_NS,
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

/// A stream's last datagram `last_ns` is recent enough at `now_ns` for a
/// new stream to start with what it learned: within [`GAP_MINUTES`].
pub fn learned_recent(now_ns: i64, last_ns: i64) -> bool {
    now_ns - last_ns < GAP_MINUTES as i64 * 60_000_000_000
}

/// The shrink of one window at `rate` Hz, `window_s` long: [`SHRINK_PPM`]
/// of it, samples.
pub fn shrink_step(rate: f64, window_s: f64) -> f64 {
    SHRINK_PPM * 1e-6 * rate * window_s
}

/// A target lead `target` moved toward `wanted` by at most `step`, never
/// past it and never up.
pub fn shrunk(target: f64, wanted: f64, step: f64) -> f64 {
    target - (target - wanted).max(0.0).min(step)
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
    /// The buffer now (the target lead less a datagram), ms.
    fn buffer_ms(&self) -> f64 {
        (self.target_lead - self.frames as f64) * 1e3 / f64::from(self.rate)
    }

    /// The buffer without a hold still open (one that may be an end), ms.
    fn settled_buffer_ms(&self) -> f64 {
        let lead = if self.holding {
            self.before_hold
        } else {
            self.target_lead
        };
        (lead - self.frames as f64) * 1e3 / f64::from(self.rate)
    }

    /// Keeps the gap between two arrivals in its minute's worst; minutes
    /// with no arrival read 0.
    fn note_gap(&mut self, now_ns: i64, gap_ns: i64) {
        self.roll(now_ns);
        let slot = &mut self.gaps[self.gap_minute.rem_euclid(GAP_MINUTES as i64) as usize];
        *slot = (*slot).max(gap_ns);
    }

    /// Moves the minutes on to `now_ns`'s, clearing those passed.
    fn roll(&mut self, now_ns: i64) {
        let minute = now_ns.div_euclid(60_000_000_000);
        let passed = (minute - self.gap_minute).clamp(0, GAP_MINUTES as i64);
        for k in 1..=passed {
            self.gaps[(self.gap_minute + k).rem_euclid(GAP_MINUTES as i64) as usize] = 0;
        }
        self.gap_minute = self.gap_minute.max(minute);
    }

    /// Grows the buffer by `by` frames (at most to the ceiling), the line
    /// waiting as long, and keeps the buffer then as a need of this
    /// minute (the shrink's goal). True when it grew.
    fn grow(&mut self, now_ns: i64, by: f64) -> bool {
        let by = by.min(self.ceil_lead - self.target_lead);
        if by <= 0.0 {
            return false;
        }
        self.line.shift(-by);
        self.target_lead += by;
        let need_ns = (self.buffer_ms() * 1e6) as i64 - GAP_MARGIN_NS;
        self.note_gap(now_ns, need_ns);
        true
    }

    /// One window of calm: the target lead toward the worst recent gap and
    /// the margin (within the floor and the ceiling), at most
    /// [`SHRINK_PPM`] of the window. The line's steering then releases
    /// that much faster.
    fn shrink(&mut self, now_ns: i64, window_s: f64) {
        self.roll(now_ns);
        let worst = self.gaps.iter().copied().max().unwrap_or(0);
        let rate = f64::from(self.rate);
        let wanted = (self.frames as f64 + (worst + GAP_MARGIN_NS) as f64 * rate / 1e9)
            .clamp(self.floor_lead, self.ceil_lead);
        self.target_lead = shrunk(self.target_lead, wanted, shrink_step(rate, window_s));
    }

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
    /// The lead the line is steered to, samples: the start's, grown by
    /// each hold, shrunk when calm (module doc).
    target_lead: f64,
    /// The floor's and the ceiling's leads, samples.
    floor_lead: f64,
    ceil_lead: f64,
    /// The release holds for a stall now (a stall once the sender is
    /// back, an end if `idle` comes first).
    holding: bool,
    /// The target lead before this hold (an end goes back to it).
    before_hold: f64,
    /// Frames released as silence past the newest frame received: a
    /// stall's (counted concealed when the sender is back) or an end's
    /// (not counted).
    tail: u64,
    /// The stream's first frame: while `play` is still it, nothing was
    /// released (the start's shift may move the line).
    first_frame: u64,
    /// The worst gap between two arrivals in each of the last
    /// [`GAP_MINUTES`] minutes (by minute modulo), and the newest minute.
    gaps: [i64; GAP_MINUTES],
    gap_minute: i64,
    window_ns: i64,
    window_lead: Option<f64>,
    integral: f64,
    last_arrival_ns: i64,
    /// Since when new datagrams come after their release, none
    /// [`GAP_MARGIN_NS`] ahead of it.
    late_since: Option<i64>,
    idle: bool,
}

impl Stream {
    /// Notes how a datagram that follows the stream comes to its release;
    /// true when the stream must start again on it ([`LATE_NS`]).
    fn stays_late(&mut self, now_ns: i64, head: &Audio) -> bool {
        let new = head.seq.wrapping_sub(self.highest) as i32 > 0;
        if new && head.first < self.play {
            return now_ns - *self.late_since.get_or_insert(now_ns) >= LATE_NS;
        }
        let margin = GAP_MARGIN_NS as f64 * f64::from(self.rate) / 1e9;
        if head.first as f64 - self.line.pos(now_ns) >= margin {
            self.late_since = None;
        }
        false
    }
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
        (self.settings.max_buffer_ns.max(self.settings.buffer_ns) + RING_SPARE_NS) * u64::from(rate)
            / 1_000_000_000
    }

    fn start(&mut self, now_ns: i64, head: &Audio) {
        // What the path taught the last stream, when it is recent (its
        // last datagram within the gaps' memory): the buffer, the gaps and
        // the last hold. A restart after an idle (a stall past the idle)
        // then starts where the last stream was, not at the floor.
        let learned = self.stream.as_ref().and_then(|old| {
            learned_recent(now_ns, old.last_arrival_ns).then(|| {
                (
                    (old.settled_buffer_ms() * 1e6) as u64,
                    old.gaps,
                    old.gap_minute,
                )
            })
        });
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
        let floor_ns = self.settings.buffer_ns;
        let ceil_ns = self.settings.max_buffer_ns.max(floor_ns);
        let buffer_ns = learned.map_or(floor_ns, |l| l.0.clamp(floor_ns, ceil_ns));
        let at = now_ns + buffer_ns as i64;
        tracing::info!(
            stream = head.stream,
            rate = head.rate,
            frames,
            buffer_ms = buffer_ns as f64 / 1e6,
            learned = learned.is_some(),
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
            target_lead: frames as f64 + buffer_ns as f64 * rate / 1e9,
            floor_lead: frames as f64 + floor_ns as f64 * rate / 1e9,
            ceil_lead: frames as f64 + ceil_ns as f64 * rate / 1e9,
            holding: false,
            before_hold: 0.0,
            tail: 0,
            first_frame: head.first,
            gaps: learned.map_or([0; GAP_MINUTES], |l| l.1),
            gap_minute: learned.map_or(now_ns.div_euclid(60_000_000_000), |l| l.2),
            window_ns: now_ns,
            window_lead: None,
            integral: 0.0,
            last_arrival_ns: now_ns,
            late_since: None,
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
        let mut started = restart && (1..=MAX_RATE).contains(&head.rate) && head.first < MAX_FIRST;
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
        s.note_gap(now_ns, now_ns - s.last_arrival_ns);
        s.last_arrival_ns = now_ns;
        s.idle = false;
        if s.stays_late(now_ns, head) {
            tracing::warn!(
                stream = s.id,
                buffer_ms = s.buffer_ms(),
                "far: the sender's datagrams come after their release: the stream starts again"
            );
            Counters::add(&self.counters.concealed, s.tail);
            self.start(now_ns, head);
            started = true;
        }
        // `start` left a stream.
        let Some(s) = self.stream.as_mut() else {
            return Arrival::Refused;
        };
        if end > s.newest_end {
            Counters::add(&self.counters.concealed, s.tail);
            s.tail = 0;
        }
        if s.holding && end > s.newest_end {
            s.holding = false;
            Counters::add(&self.counters.holds, 1);
            tracing::info!(
                stream = s.id,
                buffer_ms = s.buffer_ms(),
                "far: the sender is back after a stall: nothing dropped, the buffer is longer"
            );
        }
        let was_missing = self.pending.iter().position(|m| m.seq == head.seq);
        // A missing packet never asked was only reordered.
        let was_lost = was_missing.is_some_and(|i| self.pending[i].asked);
        if head.first < s.play {
            let too_late = if let Some(i) = was_missing {
                self.pending.remove(i);
                was_lost
            } else if let Some(g) = self.given_up.iter().position(|&q| q == head.seq) {
                self.given_up.remove(g);
                true
            } else {
                false
            };
            if too_late {
                Counters::add(&self.counters.too_late, 1);
                // The round trip outran the buffer: it grows by how late
                // this came, the line waiting that long (module doc).
                if s.grow(now_ns, (s.play - head.first) as f64) {
                    Counters::add(&self.counters.holds, 1);
                    tracing::warn!(
                        stream = s.id,
                        buffer_ms = s.buffer_ms(),
                        "far: a resend came after its release: the buffer grows"
                    );
                }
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
        if s.play == s.first_frame && s.line.pos(now_ns) < s.play as f64 {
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
        let buffer_ns = (s.buffer_ms() * 1e6) as u64;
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
            m.next_ask_ns = now_ns + ask_wait_ns(settings.nack_retry_ns, buffer_ns, m.asks);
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
                // An end, not a stall: what came after the last datagram
                // (the hold's growth, the silence released) is not the
                // path's (module doc).
                if s.holding {
                    s.holding = false;
                    s.target_lead = s.before_hold;
                }
                tracing::warn!(
                    stream = s.id,
                    idle_ms = idle_ns / 1_000_000,
                    uncounted_silence_frames = s.tail,
                    "far: nothing from the sender: idle, playing silence (an end: what came after its last datagram is not counted)"
                );
                s.tail = 0;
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
            if !s.holding {
                s.shrink(now_ns, (now_ns - s.window_ns) as f64 / 1e9);
            }
            s.window_ns = now_ns;
        }
        let mut pos = s.line.pos(now_ns).floor();
        if pos < s.play as f64 {
            return Due::Silence;
        }
        // A stall: the release reached past everything received. Below the
        // ceiling the line waits instead (nothing dropped, nothing
        // concealed) and the buffer grows by the wait; at it the release
        // goes on and the frames missing play as silence.
        let over = pos - s.newest_end.max(s.play) as f64;
        if over > 0.0 && s.ceil_lead > s.floor_lead {
            let held = over.min(s.ceil_lead - s.target_lead);
            if !s.holding {
                s.holding = true;
                s.before_hold = s.target_lead;
                tracing::info!(
                    stream = s.id,
                    buffer_ms = s.buffer_ms(),
                    "far: nothing new: the release waits, the buffer grows (up to its ceiling)"
                );
            }
            s.line.shift(-held);
            s.target_lead += held;
            pos = s.line.pos(now_ns).floor();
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
                if s.holding && idx >= s.newest_end {
                    s.tail += 1;
                } else {
                    concealed += 1;
                }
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
            buffer_ms: s.map_or(self.settings.buffer_ns as f64 / 1e6, Stream::buffer_ms),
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
