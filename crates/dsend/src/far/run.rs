// SPDX-License-Identifier: MIT OR Apache-2.0

//! The far thread (thin glue: its decisions are `far.rs`'s, each
//! unit-tested; this file is proven by `tests/it/far_path.rs` and left out
//! of the mutation gate, which runs no whole-path test).

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender as Tx};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use dstack_endpoint::fifo::Fifo;
use dstack_far::rename::{PlanResult, RenameResult};
use dstack_far::send::{SendStats, Sender};
use dstack_far::wire::CHANNELS;

use super::{CHUNK, Counts, Next, WAKE, next_pop, pack};

/// A capture the far thread sends: its FIFO (the endpoint's channels) and
/// rate.
#[derive(Debug, Clone)]
pub struct Feed {
    pub fifo: Arc<Fifo>,
    pub in_rate: u32,
}

/// A change handed to the thread: a new capture, or a new address to send
/// from. Either starts a new stream.
#[derive(Debug)]
enum Change {
    Feed(Feed),
    Bind(IpAddr),
    /// A rename plan or rename to send (dstack #543): no new stream.
    Plan(u32, String),
    Rename(u32, String, bool),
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
    /// The bridge's Dante name as the streams before the current one last
    /// heard it (dstack #543).
    named_before: Option<String>,
    /// The bridge's last answer to a rename request as the streams before
    /// the current one heard it (dstack #543).
    renamed_before: Option<RenameResult>,
    /// The bridge's last answer to a rename plan, as `renamed_before`.
    planned_before: Option<PlanResult>,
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
    changes: Tx<Change>,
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
        if let Some(name) = old.dante_name() {
            g.named_before = Some(name);
        }
        if let Some(r) = old.rename_result() {
            g.renamed_before = Some(r);
        }
        if let Some(p) = old.plan_result() {
            g.planned_before = Some(p);
        }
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
        let (changes, inbox) = mpsc::channel();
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
            changes,
            sending,
            stop,
            thread: Some(thread),
        })
    }

    /// Hands a new capture to the thread: it starts a new stream at its
    /// next wake.
    pub fn feed(&self, feed: Feed) -> Result<(), String> {
        self.change(Change::Feed(feed))
    }

    /// Sends from `bind` from now on (the address moved): a new stream at
    /// the thread's next wake.
    pub fn rebind(&self, bind: IpAddr) -> Result<(), String> {
        self.change(Change::Bind(bind))
    }

    fn change(&self, c: Change) -> Result<(), String> {
        self.changes
            .send(c)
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

    /// The Dante name the bridge gives this sender, the last one it sent
    /// over the run's streams (dstack #543); `None` before the first (an
    /// older bridge sends none).
    pub fn dante_name(&self) -> Option<String> {
        let g = lock(&self.sending);
        g.current
            .as_deref()
            .and_then(SendStats::dante_name)
            .or_else(|| g.named_before.clone())
    }

    /// Asks the bridge what renaming its Dante device `name` would do
    /// (request `id`, dstack #543): the thread sends the request at its
    /// next wake (no new stream); the caller asks again until the answer
    /// comes ([`dstack_far::rename::Asking`]).
    pub fn plan(&self, id: u32, name: String) -> Result<(), String> {
        self.change(Change::Plan(id, name))
    }

    /// Asks the bridge to rename its Dante device `name`, the receivers of
    /// plan `id` re-routed when `reroute`, as [`Far::plan`].
    pub fn rename(&self, id: u32, name: String, reroute: bool) -> Result<(), String> {
        self.change(Change::Rename(id, name, reroute))
    }

    /// The bridge's last answer to a rename plan over the run's streams
    /// (dstack #543); `None` before the first.
    pub fn plan_result(&self) -> Option<PlanResult> {
        let g = lock(&self.sending);
        g.current
            .as_deref()
            .and_then(SendStats::plan_result)
            .or_else(|| g.planned_before.clone())
    }

    /// The bridge's last answer to a rename request over the run's
    /// streams (dstack #543); `None` before the first.
    pub fn rename_result(&self) -> Option<RenameResult> {
        let g = lock(&self.sending);
        g.current
            .as_deref()
            .and_then(SendStats::rename_result)
            .or_else(|| g.renamed_before.clone())
    }

    /// Forgets the bridge's last answers to a plan and a rename over the
    /// run's streams (a new request starts, [`super::Took::Asked`]).
    pub fn forget_rename(&self) {
        let mut g = lock(&self.sending);
        g.renamed_before = None;
        g.planned_before = None;
        if let Some(s) = g.current.as_deref() {
            s.forget_rename();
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
        if let Some(t) = self.thread.take()
            && let Err(panic) = t.join()
        {
            let why = panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "no message".to_string());
            tracing::error!("dsend: the far thread panicked: {why}");
        }
    }
}

impl Drop for Far {
    fn drop(&mut self) {
        self.halt();
    }
}

/// The thread: every [`WAKE`] the changes handed over (a new stream, of
/// the newest capture and address), then everything the FIFO holds sent,
/// then the NACKs answered.
fn run(
    mut bind: IpAddr,
    bridge: SocketAddr,
    mut sender: Sender,
    first: Feed,
    inbox: &Receiver<Change>,
    sending: &Mutex<Sending>,
    stop: &AtomicBool,
) {
    let mut feed = first;
    let mut next: Next<Feed> = Next::default();
    let mut block = vec![0.0f64; CHUNK * feed.fifo.channels()];
    let mut out: Vec<f32> = Vec::with_capacity(CHUNK * CHANNELS);
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(WAKE);
        while let Ok(c) = inbox.try_recv() {
            match c {
                Change::Feed(f) => next.feed(f),
                Change::Bind(ip) => next.bind(ip),
                Change::Plan(id, name) => sender.plan(id, &name),
                Change::Rename(id, name, reroute) => sender.rename(id, &name, reroute),
            }
        }
        if next.due() {
            let (f, b) = next.waiting();
            let (to_bind, rate) = (b.unwrap_or(bind), f.unwrap_or(&feed).in_rate);
            match new_sender(to_bind, bridge, rate, sending) {
                Ok(s) => {
                    tracing::info!(stream = s.stream(), in_rate = rate, bind = %to_bind, "dsend: a new far stream");
                    sender = s;
                    bind = to_bind;
                    if let (Some(f), _) = next.made() {
                        block.resize(CHUNK * f.fifo.channels(), 0.0);
                        feed = f;
                    }
                }
                // Tried again at the next wake; the old stream goes on.
                Err(e) => {
                    if next.refused() {
                        tracing::warn!("dsend: {e}");
                    }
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
