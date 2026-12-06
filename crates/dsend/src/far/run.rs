// SPDX-License-Identifier: MIT OR Apache-2.0

//! The far thread (thin glue: its decisions are `far.rs`'s, each
//! unit-tested; this file is proven by `tests/far_path.rs` and left out
//! of the mutation gate, which runs no whole-path test).

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender as Tx};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use dstack_endpoint::fifo::Fifo;
use dstack_far::send::{SendStats, Sender};
use dstack_far::wire::CHANNELS;

use super::{CHUNK, Counts, WAKE, next_pop, pack};

/// A capture the far thread sends: its FIFO (the endpoint's channels) and
/// rate.
#[derive(Debug, Clone)]
pub struct Feed {
    pub fifo: Arc<Fifo>,
    pub in_rate: u32,
}

/// What the status reads of the thread.
#[derive(Debug, Default)]
struct Sending {
    /// The counts of the streams before the current one.
    before: Counts,
    current: Option<Arc<SendStats>>,
    stream: u32,
    streams: u64,
    from: Option<SocketAddr>,
}

/// A reading of the far thread ([`Far::reading`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    /// The counts over the run's streams.
    pub counts: Counts,
    pub stream: u32,
    pub streams: u64,
    pub from: Option<SocketAddr>,
}

/// The far thread (the module doc of `far`). Dropping it stops the
/// thread as [`Far::stop`] does.
pub struct Far {
    feeds: Tx<Feed>,
    sending: Arc<Mutex<Sending>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The far bridge `host:port` found: its first IPv4 address (the stream is
/// sent from an IPv4 address).
pub fn resolve(host: &str, port: u16) -> Result<SocketAddr, String> {
    let found = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("the far bridge {host}:{port}: {e}"))?;
    super::first_v4(found).ok_or_else(|| format!("the far bridge {host}:{port}: no IPv4 address"))
}

/// A new stream to `bridge` from `bind` at `feed`'s rate, recorded in
/// `sending`.
fn new_sender(
    bind: IpAddr,
    bridge: SocketAddr,
    in_rate: u32,
    sending: &Mutex<Sending>,
) -> Result<Sender, String> {
    let s = Sender::new(SocketAddr::new(bind, 0), bridge, in_rate)
        .map_err(|e| format!("the far stream's socket on {bind}: {e}"))?;
    let mut g = lock(sending);
    if let Some(old) = g.current.take() {
        g.before = g.before.plus(Counts::of(&old));
    }
    g.current = Some(s.stats());
    g.stream = s.stream();
    g.streams += 1;
    g.from = s.local_addr().ok();
    Ok(s)
}

impl Far {
    /// Starts sending `first` from `bind` (port: any) to `bridge`. A socket
    /// that cannot be bound fails at once.
    pub fn start(bind: IpAddr, bridge: SocketAddr, first: Feed) -> Result<Far, String> {
        let sending = Arc::new(Mutex::new(Sending::default()));
        let sender = new_sender(bind, bridge, first.in_rate, &sending)?;
        let (feeds, inbox) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (sending, stop) = (Arc::clone(&sending), Arc::clone(&stop));
            std::thread::Builder::new()
                .name("dsend-far".into())
                .spawn(move || run(bind, bridge, sender, first, &inbox, &sending, &stop))
                .map_err(|e| format!("the far thread: {e}"))?
        };
        tracing::info!(%bind, %bridge, "dsend: far mode, sending the capture to the far bridge");
        Ok(Far {
            feeds,
            sending,
            stop,
            thread: Some(thread),
        })
    }

    /// Hands a new capture to the thread: it starts a new stream at its
    /// next wake.
    pub fn feed(&self, feed: Feed) -> Result<(), String> {
        self.feeds
            .send(feed)
            .map_err(|_| "the far thread ended".to_string())
    }

    /// The counts, the stream and its address now.
    pub fn reading(&self) -> Reading {
        let g = lock(&self.sending);
        let now = g.current.as_deref().map(Counts::of).unwrap_or_default();
        Reading {
            counts: g.before.plus(now),
            stream: g.stream,
            streams: g.streams,
            from: g.from,
        }
    }

    /// Whether the thread ended by itself (a panic).
    pub fn ended(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Stops the thread and waits for it.
    pub fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Far {
    fn drop(&mut self) {
        self.halt();
    }
}

/// The thread: every [`WAKE`] the newest capture handed over (a new
/// stream), then everything its FIFO holds sent, then the NACKs answered.
fn run(
    bind: IpAddr,
    bridge: SocketAddr,
    mut sender: Sender,
    first: Feed,
    inbox: &Receiver<Feed>,
    sending: &Mutex<Sending>,
    stop: &AtomicBool,
) {
    let mut feed = first;
    let mut pending: Option<Feed> = None;
    let mut warned = false;
    let mut block = vec![0.0f64; CHUNK * feed.fifo.channels()];
    let mut out: Vec<f32> = Vec::with_capacity(CHUNK * CHANNELS);
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(WAKE);
        // The newest capture handed over wins.
        while let Ok(f) = inbox.try_recv() {
            pending = Some(f);
        }
        if let Some(f) = pending.take() {
            match new_sender(bind, bridge, f.in_rate, sending) {
                Ok(s) => {
                    tracing::info!(
                        stream = s.stream(),
                        in_rate = f.in_rate,
                        "dsend: a new far stream"
                    );
                    sender = s;
                    block.resize(CHUNK * f.fifo.channels(), 0.0);
                    feed = f;
                    warned = false;
                }
                Err(e) => {
                    // Tried again at the next wake; the old stream goes on.
                    if !std::mem::replace(&mut warned, true) {
                        tracing::warn!("dsend: {e}");
                    }
                    pending = Some(f);
                }
            }
        }
        let channels = feed.fifo.channels();
        loop {
            let n = next_pop(feed.fifo.len());
            if n == 0 || !feed.fifo.pop_planar(&mut block[..n * channels], n) {
                break;
            }
            out.clear();
            pack(&block[..n * channels], channels, n, &mut out);
            sender.send(&out);
        }
        sender.serve_nacks();
    }
}
