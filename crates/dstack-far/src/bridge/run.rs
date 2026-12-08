// SPDX-License-Identifier: MIT OR Apache-2.0

//! A running bridge: the device, the socket and the two threads (thin glue:
//! its decisions are `bridge.rs`'s, each unit-tested; this file is proven
//! by `tests/whole_path.rs` and left out of the mutation gate, which runs
//! no whole-device test).

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::Duration;

use dlink::bridge::{Idle, Stats, TxPull, fifo_for};
use dlink::{Clock, Link, Map, Place, Stopped};

use super::{
    BridgeStatus, Options, Release, Shared, Taken, name_due, next_release, player_for, warn_due,
};
use crate::wire::{self, CHANNELS};

/// The stream reader's wait for a datagram.
const READ_WAIT: Duration = Duration::from_millis(5);
/// The reader's pause after a failed read (never a busy loop).
const ERROR_PAUSE: Duration = Duration::from_millis(1);
/// The status log's period, in releases (1 min).
const LOG_EVERY: u64 = 6000;

fn now() -> i64 {
    dstack::clock::app_monotonic_ns()
}

/// A running bridge (the module doc of `bridge`). Dropping it stops it as
/// [`Bridge::stop`] does.
pub struct Bridge {
    link: Option<Link>,
    shared: Arc<Shared>,
    stream: SocketAddr,
    threads: Vec<JoinHandle<()>>,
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
        // A NACK to a sender that went away must not end the reads in a
        // connection reset (Windows).
        dstack::winsock::no_connreset(&socket)
            .map_err(|e| format!("far bridge: the stream's listener: {e}"))?;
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
        let shared = Arc::new(Shared::new(options.far, stats));
        let release = Release::new(Arc::clone(&shared), switch, fifo, options, buffer, now());
        let mut bridge = Bridge {
            link: Some(link),
            shared,
            stream,
            threads: Vec::new(),
        };
        let reader = Arc::clone(&bridge.shared);
        // The device's current name (a Dante Controller rename too), for
        // the sender (dstack #543).
        let media = bridge.link.as_ref().map(|l| Arc::clone(l.media()));
        let device_name = move || {
            media.as_ref().map(|m| {
                m.manager
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .host()
                    .to_string()
            })
        };
        bridge.spawn("dstack-far-rx", move || {
            read_stream(&reader, &socket, sender, device_name)
        })?;
        bridge.spawn("dstack-far-play", move || play(release))?;
        let shown = Arc::clone(&bridge.shared);
        if let Some(link) = &bridge.link {
            link.set_app_status(move || shown.status(now()).json().to_string());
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
        Ok(bridge)
    }

    /// A thread of the bridge; on a failure the bridge stops (it drops).
    fn spawn(&mut self, name: &str, f: impl FnOnce() + Send + 'static) -> Result<(), String> {
        let t = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(f)
            .map_err(|e| format!("far bridge: the thread {name}: {e}"))?;
        self.threads.push(t);
        Ok(())
    }

    /// The stream listener's address (the port taken, for port 0).
    pub fn stream_addr(&self) -> SocketAddr {
        self.stream
    }

    /// The status now (the module doc of `bridge`).
    pub fn status(&self) -> BridgeStatus {
        self.shared.status(now())
    }

    /// The dlink device.
    pub fn link(&self) -> Option<&Link> {
        self.link.as_ref()
    }

    /// Why the bridge ended by itself, if it did: one of its threads (a
    /// panic), or its device.
    pub fn ended(&self) -> Option<String> {
        if let Some(t) = self.threads.iter().find(|t| t.is_finished()) {
            return Some(format!(
                "the thread {} ended",
                t.thread().name().unwrap_or("?")
            ));
        }
        self.link.as_ref().and_then(Link::ended)
    }

    fn halt(&mut self) -> Option<Stopped> {
        self.shared.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        let link = self.link.take()?;
        tracing::info!(
            status = %self.shared.status(now()).line(),
            "far bridge: stopped"
        );
        Some(link.stop())
    }

    /// Stops the threads, then the device (its goodbyes sent).
    pub fn stop(mut self) -> Stopped {
        self.halt().unwrap_or(Stopped::Done)
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.halt();
    }
}

/// The stream reader (the module doc of `bridge`): the audio into the far
/// buffer, the NACKs and the device's name (`device_name`) back.
fn read_stream(
    shared: &Shared,
    socket: &UdpSocket,
    sender: IpAddr,
    device_name: impl Fn() -> Option<String>,
) {
    // A whole UDP datagram, so no size is an error on Windows.
    let mut buf = vec![0u8; 65_536];
    let mut ranges = Vec::with_capacity(wire::MAX_RANGES);
    let mut nack = Vec::with_capacity(wire::MAX_DATAGRAM);
    let mut named = Vec::with_capacity(wire::NAME_HEAD + wire::MAX_NAME);
    let mut name_sent: Option<(i64, SocketAddr)> = None;
    let mut reply: Option<SocketAddr> = None;
    let (mut warned_other, mut warned_error) = (None, None);
    while !shared.stop.load(Ordering::Relaxed) {
        match dstack::recv::recv_from_within(socket, &mut buf, READ_WAIT) {
            Ok(Some((n, from))) => match shared.on_datagram(now(), &buf[..n], from, sender) {
                Taken::Audio => reply = Some(from),
                Taken::Other if warn_due(&mut warned_other, now()) => tracing::warn!(
                    from = %from.ip(),
                    sender = %sender,
                    "far bridge: datagrams from another address than the sender's: dropped (warned once a minute)"
                ),
                _ => {}
            },
            Ok(None) => {}
            Err(e) => {
                shared.read_errors.fetch_add(1, Ordering::Relaxed);
                if warn_due(&mut warned_error, now()) {
                    tracing::warn!(
                        "far bridge: the stream's read failed (warned once a minute): {e}"
                    );
                }
                std::thread::sleep(ERROR_PAUSE);
            }
        }
        if let Some(to) = shared.nack(now(), reply, &mut ranges, &mut nack) {
            match socket.send_to(&nack, to) {
                Ok(_) => {
                    shared.nacks_sent.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => tracing::debug!("far bridge: a NACK not sent: {e}"),
            }
        }
        if let Some(to) = name_due(&mut name_sent, now(), reply)
            && shared.streaming()
            && let Some(name) = device_name()
        {
            wire::write_name(&mut named, &name);
            if let Err(e) = socket.send_to(&named, to) {
                tracing::debug!("far bridge: the name not sent: {e}");
            }
        }
    }
}

/// The release thread: every `RELEASE_NS` on an absolute schedule of the
/// app's clock.
fn play(mut r: Release) {
    let mut next = now();
    let mut releases: u64 = 0;
    while !r.shared.stop.load(Ordering::Relaxed) {
        let (due, sleep) = next_release(next, now());
        next = due;
        std::thread::sleep(Duration::from_nanos(sleep));
        let woke = now();
        r.shared.released(woke - next);
        r.tick(woke);
        releases += 1;
        if releases.is_multiple_of(LOG_EVERY) {
            tracing::info!("far bridge: {}", r.shared.status(now()).line());
        }
    }
    r.switch.collect();
}
