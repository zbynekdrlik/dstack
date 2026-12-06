// SPDX-License-Identifier: MIT OR Apache-2.0

//! The bridge (dstack #543): a far sender's audio played into a dlink TX
//! device on the Dante leg. dcontroller hosts one per far sender
//! (dcontroller#190).
//!
//! - **Two binds** (dcontroller#190's review): the Dante device binds the
//!   Dante leg's address ([`Bridge::start`]'s `dante`); the far stream's
//!   UDP listener binds a separate routed address (`stream`, LAN or
//!   tailscale). Nothing but Dante goes on the leg. Datagrams from any
//!   address but the configured sender's are dropped and counted.
//! - **Threads:** `dstack-far-rx` reads the stream ([`dstack::recv`], a
//!   5 ms wait) into the [`FarBuffer`] and sends its NACKs back to the
//!   address the sender's datagrams come from; `dstack-far-play` releases
//!   the buffer every [`RELEASE_NS`] on the app's clock into the app-clock
//!   bridge's FIFO (dsend's capture shape). The device's TX thread pulls it
//!   through the [`Player`] (`dlink::bridge`, [`TxPull`]): the converter,
//!   steered on the FIFO's depth, follows the release line (and so the
//!   sender's clock) into the Dante clock.
//! - **The rate:** the player starts for [`Options::far_rate`]; a stream at
//!   another rate gets a new FIFO and player for its rate, handed to the TX
//!   thread through the pull's [`Switch`].
//! - **Status:** [`Bridge::status`] (buffer fill and the counters) for
//!   dcontroller, the same as JSON in the device's status (`app`, for
//!   dtray), and a log line every minute.

use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use dlink::bridge::{AppBuffer, Fifo, Idle, Player, Stats, Switch, TxPull, fifo_for};
use dlink::{Clock, Config, Link, Map, Place, Ports, Stopped};

use crate::receive::{Counts, Due, FarBuffer, Settings, Status};
use crate::wire::{self, CHANNELS, Packet};

/// How often the release writes the FIFO: 10 ms (the producer's chunk).
pub const RELEASE_NS: u64 = 10_000_000;
/// The app-clock bridge's FIFO target: 40 ms, not the 10 ms + block a
/// low-latency app keeps. This path's latency does not matter (the far
/// buffer is 300 ms), so the release thread may be held up to ~35 ms by a
/// busy PC before the FIFO runs dry.
pub const APP_BUFFER_NS: u64 = 40_000_000;
/// The device's TX channels.
pub const TX_NAMES: [&str; CHANNELS] = ["L", "R"];
/// The stream reader's wait for a datagram.
const READ_WAIT: Duration = Duration::from_millis(5);
/// The status log's period, in releases (1 min).
const LOG_EVERY: u64 = 6000;

/// How a bridge runs (besides its binds and name).
#[derive(Debug, Clone)]
pub struct Options {
    /// The device's state file (Dante Controller's settings).
    pub state: PathBuf,
    /// The Dante device's rate, Hz.
    pub dante_rate: u32,
    /// The far stream's rate the player starts for, Hz.
    pub far_rate: u32,
    /// The far buffer's settings (300 ms by default).
    pub far: Settings,
    /// The device's control ports and process id, when another device on
    /// the leg's address holds Dante's defaults.
    pub ports: Option<Ports>,
    pub process_id: Option<u16>,
}

impl Options {
    /// The defaults: 48 kHz both sides, the default far buffer.
    pub fn new(state: impl Into<PathBuf>) -> Options {
        Options {
            state: state.into(),
            dante_rate: 48_000,
            far_rate: 48_000,
            far: Settings::default(),
            ports: None,
            process_id: None,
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

/// What the bridge's status carries: the far buffer's, the sender filter's
/// and the player's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BridgeStatus {
    pub far: Status,
    /// Datagrams from another address than the sender's, dropped.
    pub other_senders: u64,
    /// Datagrams that were not the protocol's, dropped.
    pub malformed: u64,
    /// NACK datagrams sent.
    pub nacks_sent: u64,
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
            },
            "other_senders": self.other_senders,
            "malformed": self.malformed,
            "nacks_sent": self.nacks_sent,
            "underruns": self.underruns,
            "player_ppm": round1(self.player_ppm),
        })
    }

    /// The minute log's line.
    pub fn line(&self) -> String {
        let f = &self.far;
        let c = &f.counts;
        format!(
            "playing={} fill_ms={:.1} ppm={:.1} received={} lost={} asked={} recovered={} too_late={} concealed={} restarts={} other_senders={} underruns={}",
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
            self.underruns
        )
    }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// What the threads share.
#[derive(Debug)]
struct Shared {
    far: Mutex<FarBuffer>,
    stop: AtomicBool,
    other_senders: AtomicU64,
    malformed: AtomicU64,
    nacks_sent: AtomicU64,
    stats: Arc<Stats>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn status(&self, now_ns: i64) -> BridgeStatus {
        BridgeStatus {
            far: lock(&self.far).status(now_ns),
            other_senders: self.other_senders.load(Ordering::Relaxed),
            malformed: self.malformed.load(Ordering::Relaxed),
            nacks_sent: self.nacks_sent.load(Ordering::Relaxed),
            underruns: self.stats.underruns(),
            player_ppm: self.stats.ppm(),
        }
    }
}

/// A running bridge (module doc).
pub struct Bridge {
    link: Link,
    shared: Arc<Shared>,
    stream: SocketAddr,
    threads: Vec<JoinHandle<()>>,
}

/// What the stream reader does with a datagram from `from`, the bridge
/// taking only `sender`'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// From another address: dropped.
    Other,
    /// Not the protocol's (or a NACK, which only a sender reads).
    Malformed,
    /// Audio, given to the far buffer.
    Audio,
}

/// Takes one datagram `bytes` from `from` into `far` at `now_ns` (only
/// `sender`'s; module doc).
pub fn take_datagram(
    far: &mut FarBuffer,
    now_ns: i64,
    bytes: &[u8],
    from: SocketAddr,
    sender: IpAddr,
) -> Taken {
    if from.ip() != sender {
        return Taken::Other;
    }
    match wire::parse(bytes) {
        Ok(Packet::Audio(head, pcm)) => {
            far.on_packet(now_ns, &head, pcm);
            Taken::Audio
        }
        _ => Taken::Malformed,
    }
}

/// Frames of silence for `ns` at `rate`, with the fraction carried in
/// `carry` (frames), so silence keeps the nominal rate across calls.
pub fn silence_frames(ns: i64, rate: u32, carry: &mut f64) -> usize {
    let exact = ns.max(0) as f64 * f64::from(rate) / 1e9 + *carry;
    let n = exact.floor();
    *carry = exact - n;
    n as usize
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

impl Release {
    /// A new FIFO and player for a stream at `rate`, handed to the TX
    /// thread; on a refusal (the last one not taken yet) the old goes on
    /// and the next release tries again.
    fn follow_rate(&mut self, rate: u32) {
        self.switch.collect();
        let fifo = Arc::new(fifo_for(CHANNELS, rate));
        let player = match player_for(
            &fifo,
            rate,
            self.dante_rate,
            self.buffer,
            &self.shared.stats,
        ) {
            Ok(p) => p,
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
        let n = {
            let mut far = lock(&self.shared.far);
            let rate = far.rate();
            let due = far.due(now_ns);
            if let (Due::Stream(_), Some(r)) = (due, rate)
                && r != self.fifo_rate
            {
                drop(far);
                self.follow_rate(r);
                far = lock(&self.shared.far);
            }
            match due {
                Due::Stream(n) => {
                    if self.scratch.len() < n * CHANNELS {
                        self.scratch.resize(n * CHANNELS, 0.0);
                    }
                    far.take(n, &mut self.scratch);
                    self.carry = 0.0;
                    n
                }
                Due::Silence => {
                    let n = silence_frames(now_ns - self.last_ns, self.fifo_rate, &mut self.carry);
                    if self.scratch.len() < n * CHANNELS {
                        self.scratch.resize(n * CHANNELS, 0.0);
                    }
                    self.scratch[..n * CHANNELS].fill(0.0);
                    n
                }
            }
        };
        self.last_ns = now_ns;
        let s = &self.scratch;
        self.fifo.push_with(n, |f, c| s[f * CHANNELS + c]);
    }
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

impl Bridge {
    /// Starts a bridge named `name` (its Dante name): the dlink TX device on
    /// `dante` (the Dante leg's address), the far stream's listener on
    /// `stream` (a routed address, port 0: any free), taking only
    /// `sender`'s datagrams. The device follows the Dante clock (dsync, as
    /// every dlink device). Fails at once when `dante` is not there.
    pub fn start(
        dante: &Place,
        stream: SocketAddr,
        sender: IpAddr,
        name: &str,
        options: &Options,
    ) -> Result<Bridge, String> {
        let clock = options.link_config(name).clock(Clock::Linked);
        Self::start_on(dante, stream, sender, name, options, clock)
    }

    /// [`Bridge::start`] on the clock `clock` (tests: `Clock::System`).
    pub fn start_on(
        dante: &Place,
        stream: SocketAddr,
        sender: IpAddr,
        name: &str,
        options: &Options,
        clock: Clock,
    ) -> Result<Bridge, String> {
        let config = options.link_config(name);
        let buffer = config
            .bridge_buffer()
            .ok_or_else(|| "far bridge: the device config states no app buffer".to_string())?;
        let socket = UdpSocket::bind(stream)
            .map_err(|e| format!("far bridge: the stream's listener on {stream}: {e}"))?;
        let stream = socket
            .local_addr()
            .map_err(|e| format!("far bridge: the stream's listener: {e}"))?;
        let stats: Arc<Stats> = Arc::default();
        let fifo = Arc::new(fifo_for(CHANNELS, options.far_rate));
        let player = player_for(&fifo, options.far_rate, options.dante_rate, buffer, &stats)?;
        let (pull, switch) = TxPull::switched(player, CHANNELS);
        let link = Link::start_tx_pulling_on(
            &config,
            dante,
            Map {
                rx: vec![],
                tx: (0..CHANNELS).collect(),
            },
            Idle,
            pull,
            clock,
        )
        .map_err(|e| format!("far bridge: the Dante device {name} did not start: {e}"))?;
        let shared = Arc::new(Shared {
            far: Mutex::new(FarBuffer::new(options.far)),
            stop: AtomicBool::new(false),
            other_senders: AtomicU64::new(0),
            malformed: AtomicU64::new(0),
            nacks_sent: AtomicU64::new(0),
            stats,
        });
        let release = Release {
            shared: Arc::clone(&shared),
            switch,
            fifo,
            fifo_rate: options.far_rate,
            dante_rate: options.dante_rate,
            buffer,
            scratch: vec![0.0; 2 * options.far_rate as usize / 100 * CHANNELS],
            last_ns: dstack::clock::app_monotonic_ns(),
            carry: 0.0,
        };
        let threads = vec![
            spawn("dstack-far-rx", {
                let shared = Arc::clone(&shared);
                move || read_stream(&shared, &socket, sender)
            })?,
            spawn("dstack-far-play", move || play(release))?,
        ];
        {
            let shared = Arc::clone(&shared);
            link.set_app_status(move || {
                shared
                    .status(dstack::clock::app_monotonic_ns())
                    .json()
                    .to_string()
            });
        }
        tracing::info!(
            name,
            stream = %stream,
            sender = %sender,
            dante_rate = options.dante_rate,
            far_rate = options.far_rate,
            buffer_ms = options.far.buffer_ns as f64 / 1e6,
            "far bridge: running (the Dante device on the leg, the stream on its own address)"
        );
        Ok(Bridge {
            link,
            shared,
            stream,
            threads,
        })
    }

    /// The stream listener's address (the port taken, for port 0).
    pub fn stream_addr(&self) -> SocketAddr {
        self.stream
    }

    /// The status now (module doc).
    pub fn status(&self) -> BridgeStatus {
        self.shared.status(dstack::clock::app_monotonic_ns())
    }

    /// The dlink device.
    pub fn link(&self) -> &Link {
        &self.link
    }

    /// Why the device ended by itself, if it did.
    pub fn ended(&self) -> Option<String> {
        self.link.ended()
    }

    /// Stops the threads, then the device (its goodbyes sent).
    pub fn stop(self) -> Stopped {
        self.shared.stop.store(true, Ordering::Relaxed);
        for t in self.threads {
            let _ = t.join();
        }
        tracing::info!(
            status = %self.shared.status(dstack::clock::app_monotonic_ns()).line(),
            "far bridge: stopped"
        );
        self.link.stop()
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>, String> {
    std::thread::Builder::new()
        .name(name.to_string())
        .spawn(f)
        .map_err(|e| format!("far bridge: the thread {name}: {e}"))
}

/// The stream reader (module doc).
fn read_stream(shared: &Shared, socket: &UdpSocket, sender: IpAddr) {
    let mut buf = vec![0u8; 2048];
    let mut ranges = Vec::with_capacity(wire::MAX_RANGES);
    let mut nack = Vec::with_capacity(wire::MAX_DATAGRAM);
    let mut reply: Option<SocketAddr> = None;
    let mut warned_ns = i64::MIN;
    while !shared.stop.load(Ordering::Relaxed) {
        match dstack::recv::recv_from_within(socket, &mut buf, READ_WAIT) {
            Ok(Some((n, from))) => {
                let now = dstack::clock::app_monotonic_ns();
                let taken = take_datagram(&mut lock(&shared.far), now, &buf[..n], from, sender);
                match taken {
                    Taken::Audio => reply = Some(from),
                    Taken::Other => {
                        shared.other_senders.fetch_add(1, Ordering::Relaxed);
                        if now - warned_ns >= 60_000_000_000 {
                            warned_ns = now;
                            tracing::warn!(
                                from = %from.ip(),
                                sender = %sender,
                                "far bridge: datagrams from another address than the sender's: dropped (once a minute)"
                            );
                        }
                    }
                    Taken::Malformed => {
                        shared.malformed.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!("far bridge: the stream's read: {e}");
                std::thread::sleep(READ_WAIT);
            }
        }
        let now = dstack::clock::app_monotonic_ns();
        let stream = lock(&shared.far).due_nacks(now, &mut ranges);
        if let (Some(stream), Some(to)) = (stream, reply) {
            wire::write_nack(&mut nack, stream, &ranges);
            match send_nack(socket, &nack, to) {
                Ok(()) => {
                    shared.nacks_sent.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => tracing::debug!("far bridge: a NACK not sent: {e}"),
            }
        }
    }
}

fn send_nack(socket: &UdpSocket, bytes: &[u8], to: SocketAddr) -> io::Result<()> {
    socket.send_to(bytes, to).map(|_| ())
}

/// The release thread (module doc): every [`RELEASE_NS`] on an absolute
/// schedule of the app's clock.
fn play(mut r: Release) {
    let mut next = dstack::clock::app_monotonic_ns();
    let mut releases: u64 = 0;
    while !r.shared.stop.load(Ordering::Relaxed) {
        next += RELEASE_NS as i64;
        let now = dstack::clock::app_monotonic_ns();
        if next > now {
            std::thread::sleep(Duration::from_nanos((next - now) as u64));
        } else if now - next > 10 * RELEASE_NS as i64 {
            // Held far past the schedule (a suspended box): start the
            // schedule from now; the release takes what is due anyway.
            next = now;
        }
        r.tick(dstack::clock::app_monotonic_ns());
        releases += 1;
        if releases.is_multiple_of(LOG_EVERY) {
            tracing::info!(
                "far bridge: {}",
                r.shared.status(dstack::clock::app_monotonic_ns()).line()
            );
        }
    }
    r.switch.collect();
}

#[cfg(test)]
mod tests;
