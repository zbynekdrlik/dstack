// SPDX-License-Identifier: MIT OR Apache-2.0

//! The bridge (dstack #543): a far sender's audio played into a dlink TX
//! device on the Dante leg. dcontroller hosts one per far sender
//! (dcontroller#190).
//!
//! - **Two binds** (dcontroller#190's review): the Dante device binds the
//!   Dante leg's address ([`Bridge::start`]'s `dante`); the far stream's
//!   UDP listener binds a separate routed address (`stream`, LAN or
//!   tailscale). Nothing but Dante goes on the leg. Datagrams from any
//!   address but the configured sender's are dropped and counted, before
//!   the far buffer is touched.
//! - **Threads** (`run.rs`, thin glue): `dstack-far-rx` reads the stream
//!   ([`dstack::recv`], a 5 ms wait) into the [`FarBuffer`] and sends its
//!   NACKs back to the address the sender's datagrams come from;
//!   `dstack-far-play` releases the buffer every [`RELEASE_NS`] on the
//!   app's clock ([`next_release`]) into the app-clock bridge's FIFO
//!   (dsend's capture shape). The device's TX thread pulls it through the
//!   [`Player`] (`dlink::bridge`, [`TxPull`](dlink::bridge::TxPull)): the converter, steered on
//!   the FIFO's depth at [`APP_BUFFER_NS`], follows the release line (and
//!   so the sender's clock) into the Dante clock. The TX thread takes no
//!   lock: only the release and the reader share the far buffer's mutex.
//! - **The rate:** the player starts for [`Options::far_rate`]; a stream at
//!   another rate gets a new FIFO and player for its rate, handed to the TX
//!   thread through the pull's [`Switch`]. While the rates differ (the
//!   switch not taken yet) the stream's frames are released as silence,
//!   never played at the wrong speed.
//! - **Its Dante name to the sender** (dstack #543): the reader sends a
//!   NAME datagram ([`crate::wire::KIND_NAME`]) with the device's current
//!   name (a Dante Controller rename too) to where the audio comes from,
//!   once a second ([`name_due`]); dsend's far status carries it and dtray
//!   shows it.
//! - **Its Dante name renamed from the sender** (dstack #543,
//!   dcontroller#217 shape v3, [`crate::rename`]): a PLAN or RENAME from
//!   the sender is decided by [`crate::rename::Renames`] on the reader
//!   thread; a job goes to a `dstack-far-rename` thread of its own (the
//!   name's checks, the device's own ARC rename and the host
//!   ([`Options::host`]) may take seconds; the reader keeps the far buffer
//!   fed), which answers to the address the request came from. The bridge
//!   renames itself (it works with no host); the host only plans and
//!   re-routes what the user confirmed.
//! - **Status:** [`Bridge::status`] (buffer fill and the counters) for
//!   dcontroller, the same as JSON in the device's status (`app`, for
//!   dtray), and a log line every minute.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use dlink::bridge::{AppBuffer, Fifo, Player, Stats, Switch, fifo_for};
use dlink::{Config, Ports};

use crate::receive::{Counts, Due, FarBuffer, Settings, Status};
use crate::rename::{Ask, PlanRequest, RenameHost, RenameRequest};
use crate::wire::{self, CHANNELS, Packet, Range};

mod run;
pub use run::Bridge;

/// How often the release writes the FIFO: 10 ms (the producer's chunk).
pub const RELEASE_NS: u64 = 10_000_000;
/// The app-clock bridge's FIFO target: 40 ms, not the 10 ms + block a
/// low-latency app keeps. This path's latency does not matter (the far
/// buffer is 1.5 s), so the release thread may be held up to ~35 ms by a
/// busy PC before the FIFO runs dry.
pub const APP_BUFFER_NS: u64 = 40_000_000;
/// The release schedule starts again from now when it is this far behind.
pub const RESCHEDULE_NS: i64 = 10 * RELEASE_NS as i64;
/// The device's TX channels.
pub const TX_NAMES: [&str; CHANNELS] = ["L", "R"];
/// The bridge's Dante name goes to its sender this often (dstack #543).
pub const NAME_EVERY_NS: i64 = 1_000_000_000;
/// A warning that could repeat comes at most this often.
pub const WARN_EVERY_NS: i64 = 60_000_000_000;

/// The bridge's Dante side by default, Hz: the network's rate, the one a
/// Dante-mode dsend sends at (`dsend::cli::RATE`; a dsend test keeps them
/// equal). Dante subscribes only between devices at one rate, so a 48 kHz
/// bridge could not feed the site's 96 kHz receivers (dstack #543).
pub const DANTE_RATE: u32 = 96_000;

/// How a bridge runs (besides its binds and name).
#[derive(Debug, Clone)]
pub struct Options {
    /// The device's state file (Dante Controller's settings).
    pub state: PathBuf,
    /// The Dante device's rate, Hz.
    pub dante_rate: u32,
    /// The far stream's rate the player starts for, Hz.
    pub far_rate: u32,
    /// The far buffer's settings ([`crate::receive::BUFFER_NS`] by default).
    pub far: Settings,
    /// The device's control ports and process id, when another device on
    /// the leg's address holds Dante's defaults.
    pub ports: Option<Ports>,
    pub process_id: Option<u16>,
    /// The host that plans and re-routes the receivers of a rename the
    /// sender asks (dstack #543, dcontroller#217; [`crate::rename::Host`]):
    /// called on the bridge's rename thread. `None`: a plan says
    /// [`crate::rename::NO_HOST`], a rename is made without a re-route.
    pub host: Option<RenameHost>,
}

impl Options {
    /// The defaults: the Dante side at [`DANTE_RATE`], the far stream's
    /// player for 48 kHz (a far dsend's usual capture), the default far
    /// buffer.
    pub fn new(state: impl Into<PathBuf>) -> Options {
        Options {
            state: state.into(),
            dante_rate: DANTE_RATE,
            far_rate: 48_000,
            far: Settings::default(),
            ports: None,
            process_id: None,
            host: None,
        }
    }

    /// The dlink device's config: TX L and R named `name`, the release's
    /// 10 ms chunk and the [`APP_BUFFER_NS`] target as its app buffer.
    pub fn link_config(&self, name: &str) -> Config {
        let mut c = Config::new(name, self.state.clone())
            .tx(TX_NAMES)
            .sample_rate(self.dante_rate)
            .product("dstack", "dstack-far")
            .app_buffer(RELEASE_NS, Some(APP_BUFFER_NS));
        if let Some(p) = self.ports {
            c = c.ports(p);
        }
        if let Some(id) = self.process_id {
            c = c.process_id(id);
        }
        c
    }
}

/// What the bridge's status carries: the far buffer's, the sender filter's,
/// the threads' and the player's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BridgeStatus {
    pub far: Status,
    /// Datagrams from another address than the sender's, dropped.
    pub other_senders: u64,
    /// Datagrams that were not the protocol's, dropped.
    pub malformed: u64,
    /// The stream's reads that failed.
    pub read_errors: u64,
    /// NACK datagrams sent.
    pub nacks_sent: u64,
    /// The release thread's latest wake past its due time since the start,
    /// ms (past [`APP_BUFFER_NS`] the FIFO can run dry).
    pub release_late_max_ms: f64,
    /// The player's dropouts (the FIFO ran dry) and its rate, ppm.
    pub underruns: u64,
    pub player_ppm: f64,
}

impl BridgeStatus {
    /// As JSON (the device status's `app` part, dcontroller).
    pub fn json(&self) -> serde_json::Value {
        let f = &self.far;
        let c: &Counts = &f.counts;
        serde_json::json!({
            "far": {
                "playing": f.playing,
                "stream": f.stream,
                "rate": f.rate,
                "buffer_ms": f.buffer_ms,
                "fill_ms": round1(f.fill_ms),
                "ppm": round1(f.ppm),
                "pending": f.pending,
                "received": c.received,
                "lost": c.lost,
                "asked": c.asked,
                "recovered": c.recovered,
                "too_late": c.too_late,
                "concealed": c.concealed,
                "duplicates": c.duplicates,
                "refused": c.refused,
                "restarts": c.restarts,
                "idles": c.idles,
                "holds": c.holds,
            },
            "other_senders": self.other_senders,
            "malformed": self.malformed,
            "read_errors": self.read_errors,
            "nacks_sent": self.nacks_sent,
            "release_late_max_ms": round1(self.release_late_max_ms),
            "underruns": self.underruns,
            "player_ppm": round1(self.player_ppm),
        })
    }

    /// The minute log's line.
    pub fn line(&self) -> String {
        let f = &self.far;
        let c = &f.counts;
        format!(
            "playing={} fill_ms={:.1} ppm={:.1} received={} lost={} asked={} recovered={} too_late={} concealed={} restarts={} other_senders={} release_late_max_ms={:.1} underruns={}",
            f.playing,
            f.fill_ms,
            f.ppm,
            c.received,
            c.lost,
            c.asked,
            c.recovered,
            c.too_late,
            c.concealed,
            c.restarts,
            self.other_senders,
            self.release_late_max_ms,
            self.underruns
        )
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// What the stream reader did with a datagram, the bridge taking only its
/// sender's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Taken {
    /// From another address: dropped.
    Other,
    /// Not the protocol's (or a NACK, which only a sender reads).
    Malformed,
    /// Audio, given to the far buffer.
    Audio,
    /// A plan or rename request (dstack #543), for the reader's
    /// [`crate::rename::Renames`].
    Ask(Ask),
}

/// Whether `from` is `sender`'s address (an IPv4 sender also as an
/// IPv4-mapped IPv6 source, on a dual-stack listener).
pub fn is_sender(from: SocketAddr, sender: IpAddr) -> bool {
    from.ip().to_canonical() == sender.to_canonical()
}

/// Frames of silence for `ns` at `rate`, with the fraction carried in
/// `carry` (frames), so silence keeps the nominal rate across calls.
pub fn silence_frames(ns: i64, rate: u32, carry: &mut f64) -> usize {
    let exact = ns.max(0) as f64 * f64::from(rate) / 1e9 + *carry;
    let n = exact.floor();
    *carry = exact - n;
    n as usize
}

/// The release schedule's next step from the last due time `next_ns` at
/// `now_ns`: the next due time and how long to sleep, ns. A schedule more
/// than [`RESCHEDULE_NS`] behind (a suspended PC) starts again from now:
/// the release takes what is due anyway.
pub fn next_release(next_ns: i64, now_ns: i64) -> (i64, u64) {
    let next = next_ns + RELEASE_NS as i64;
    if now_ns - next > RESCHEDULE_NS {
        (now_ns, 0)
    } else {
        (next, (next - now_ns).max(0) as u64)
    }
}

/// Whether a warning last given at `last_ns` may come again at `now_ns`
/// (then `last_ns` is now).
pub fn warn_due(last_ns: &mut Option<i64>, now_ns: i64) -> bool {
    let due = last_ns.is_none_or(|l| now_ns - l >= WARN_EVERY_NS);
    if due {
        *last_ns = Some(now_ns);
    }
    due
}

/// Where the bridge's NAME datagram goes at `now_ns` ([`NAME_EVERY_NS`],
/// dstack #543): to the address the sender's audio last came from
/// (`reply`), once a second, and at once when that address moved; `last`
/// is the last one sent (then now's). `None` when not due or no audio
/// came yet.
pub fn name_due(
    last: &mut Option<(i64, SocketAddr)>,
    now_ns: i64,
    reply: Option<SocketAddr>,
) -> Option<SocketAddr> {
    let to = reply?;
    let due = last.is_none_or(|(at, sent_to)| sent_to != to || now_ns - at >= NAME_EVERY_NS);
    if due {
        *last = Some((now_ns, to));
        return Some(to);
    }
    None
}

/// What the threads share.
#[derive(Debug)]
struct Shared {
    far: Mutex<FarBuffer>,
    stop: AtomicBool,
    other_senders: AtomicU64,
    malformed: AtomicU64,
    read_errors: AtomicU64,
    nacks_sent: AtomicU64,
    release_late_max_us: AtomicU64,
    stats: Arc<Stats>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn new(far: Settings, stats: Arc<Stats>) -> Shared {
        Shared {
            far: Mutex::new(FarBuffer::new(far)),
            stop: AtomicBool::new(false),
            other_senders: AtomicU64::new(0),
            malformed: AtomicU64::new(0),
            read_errors: AtomicU64::new(0),
            nacks_sent: AtomicU64::new(0),
            release_late_max_us: AtomicU64::new(0),
            stats,
        }
    }

    fn status(&self, now_ns: i64) -> BridgeStatus {
        BridgeStatus {
            far: lock(&self.far).status(now_ns),
            other_senders: self.other_senders.load(Ordering::Relaxed),
            malformed: self.malformed.load(Ordering::Relaxed),
            read_errors: self.read_errors.load(Ordering::Relaxed),
            nacks_sent: self.nacks_sent.load(Ordering::Relaxed),
            release_late_max_ms: self.release_late_max_us.load(Ordering::Relaxed) as f64 / 1e3,
            underruns: self.stats.underruns(),
            player_ppm: self.stats.ppm(),
        }
    }

    /// Takes one datagram `bytes` from `from` at `now_ns` (only `sender`'s,
    /// checked before the far buffer's lock), counting what it drops.
    fn on_datagram(&self, now_ns: i64, bytes: &[u8], from: SocketAddr, sender: IpAddr) -> Taken {
        if !is_sender(from, sender) {
            self.other_senders.fetch_add(1, Ordering::Relaxed);
            return Taken::Other;
        }
        match wire::parse(bytes) {
            Ok(Packet::Audio(head, pcm)) => {
                lock(&self.far).on_packet(now_ns, &head, pcm);
                Taken::Audio
            }
            Ok(Packet::Plan { id, name }) => Taken::Ask(Ask::Plan(PlanRequest {
                id,
                name: name.to_string(),
            })),
            Ok(Packet::Rename { id, name, reroute }) => Taken::Ask(Ask::Rename(RenameRequest {
                id,
                name: name.to_string(),
                reroute,
            })),
            _ => {
                self.malformed.fetch_add(1, Ordering::Relaxed);
                Taken::Malformed
            }
        }
    }

    /// The NACK due at `now_ns` written into `out`, and where it goes: the
    /// address the sender's audio last came from (`reply`); `None` when
    /// nothing is due or no audio came yet.
    fn nack(
        &self,
        now_ns: i64,
        reply: Option<SocketAddr>,
        ranges: &mut Vec<Range>,
        out: &mut Vec<u8>,
    ) -> Option<SocketAddr> {
        let to = reply?;
        let stream = lock(&self.far).due_nacks(now_ns, ranges)?;
        wire::write_nack(out, stream, ranges);
        Some(to)
    }

    /// Whether a far stream is there (started and not idle): the bridge's
    /// name goes to its sender only then (dstack #543).
    fn streaming(&self) -> bool {
        lock(&self.far).rate().is_some()
    }

    /// A release woke `late_ns` past its due time.
    fn released(&self, late_ns: i64) {
        let us = (late_ns.max(0) / 1_000) as u64;
        self.release_late_max_us.fetch_max(us, Ordering::Relaxed);
    }
}

/// The release thread's own state.
struct Release {
    shared: Arc<Shared>,
    switch: Switch<Player>,
    fifo: Arc<Fifo>,
    fifo_rate: u32,
    dante_rate: u32,
    buffer: AppBuffer,
    scratch: Vec<f64>,
    last_ns: i64,
    carry: f64,
}

fn player_for(
    fifo: &Arc<Fifo>,
    rate: u32,
    dante_rate: u32,
    buffer: AppBuffer,
    stats: &Arc<Stats>,
) -> Result<Player, String> {
    Player::new(
        Arc::clone(fifo),
        rate,
        dante_rate,
        buffer,
        RELEASE_NS,
        Arc::clone(stats),
    )
    .map_err(|e| format!("the rate conversion {rate} to {dante_rate} Hz: {e}"))
}

impl Release {
    fn new(
        shared: Arc<Shared>,
        switch: Switch<Player>,
        fifo: Arc<Fifo>,
        options: &Options,
        buffer: AppBuffer,
        now_ns: i64,
    ) -> Release {
        Release {
            shared,
            switch,
            fifo,
            fifo_rate: options.far_rate,
            dante_rate: options.dante_rate,
            buffer,
            scratch: Vec::new(),
            last_ns: now_ns,
            carry: 0.0,
        }
    }

    /// A new FIFO and player for a stream at `rate`, handed to the TX
    /// thread; while the last one handed is not taken yet nothing is built
    /// (the next release tries again).
    fn follow_rate(&mut self, rate: u32) {
        if self.switch.pending() > 0 {
            return;
        }
        let fifo = Arc::new(fifo_for(CHANNELS, rate));
        let player = match player_for(
            &fifo,
            rate,
            self.dante_rate,
            self.buffer,
            &self.shared.stats,
        ) {
            Ok(p) => p,
            // The converter refuses only a zero rate, which the far buffer
            // never starts a stream at.
            Err(e) => {
                tracing::warn!(rate, "far bridge: no player for the stream's rate: {e}");
                return;
            }
        };
        match self.switch.send(player) {
            Ok(()) => {
                tracing::info!(
                    from = self.fifo_rate,
                    to = rate,
                    "far bridge: the stream's rate is another: a new player"
                );
                self.fifo = fifo;
                self.fifo_rate = rate;
            }
            Err(e) => tracing::debug!("far bridge: the player switch waits: {e}"),
        }
    }

    /// One release at `now_ns` (module doc).
    fn tick(&mut self, now_ns: i64) {
        self.switch.collect();
        let rate = lock(&self.shared.far).rate();
        if let Some(r) = rate
            && r != self.fifo_rate
        {
            self.follow_rate(r);
        }
        let n = {
            let mut far = lock(&self.shared.far);
            let due = far.due(now_ns);
            if let Due::Stream(n) = due {
                self.scratch.resize(n * CHANNELS, 0.0);
                far.take(n, &mut self.scratch);
            }
            match due {
                // The stream at the FIFO's rate: its frames.
                Due::Stream(n) if far.rate() == Some(self.fifo_rate) => {
                    self.carry = 0.0;
                    n
                }
                // No stream, or one whose player is not taken yet: silence
                // at the FIFO's own rate (its frames released, unheard).
                _ => {
                    let n = silence_frames(now_ns - self.last_ns, self.fifo_rate, &mut self.carry);
                    self.scratch.clear();
                    self.scratch.resize(n * CHANNELS, 0.0);
                    n
                }
            }
        };
        self.last_ns = now_ns;
        let s = &self.scratch;
        self.fifo.push_with(n, |f, c| s[f * CHANNELS + c]);
    }
}

#[cfg(test)]
mod tests;
