// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A device process's link to the PC's mDNS hub (dstack #612): one per
//! process and address ([`Link::shared`], as [`super::super::mdns::Mdns::shared`]),
//! shared by the devices there, each withdrawing only its own records
//! through its own [`super::super::Announcer`] over the link.
//!
//! - [`Link::shared`] connects and is welcomed on the caller's thread
//!   (at most [`super::CONNECT_WAIT`] + [`super::WELCOME_WAIT`]): no hub, a
//!   refused Hello, or another protocol is its error, and the device then
//!   runs its own daemon (`host`).
//! - The link keeps the records its devices registered: a record goes to
//!   the hub at once while connected, and the whole set again after a
//!   reconnect.
//! - Its thread (`dstack-mdns-link`) reads the hub's frames (the heard
//!   datagrams fed to the link's own [`Taps`], so the address's mDNS meter
//!   and `traffic::neighbours` read them as from a daemon; a Sync's
//!   answer; a refusal, counted and warned), pings every
//!   [`super::PING_EVERY`] (the hub's lease), and, once the hub is gone,
//!   connects again every [`super::RECONNECT_EVERY`] (a WARN at the loss,
//!   an INFO when back). It never opens a daemon of its own.
//! - Its drop stops the thread and closes the link (the hub withdraws
//!   whatever is still registered).
//! - Its lookups ([`Querier`], [`Link::querier`]): each asker in the
//!   process (a query thread, a discovery's sweeper) has a tag of its own;
//!   its queries go to the hub as [`ToHub::Query`] and the answers the hub
//!   routes back with its tag come to it alone. While the link is down a
//!   query is not sent (an error at once, never a wait): the asker's table
//!   asks again on its own schedule.

use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{info, warn};

use super::super::mdns::{Heard, Listener, Taps, warn_at};
use super::super::names::Names;
use super::super::{Announcer, Registry, ServiceRecord};
use super::wire::{Frames, MIN_PROTO, PROTO, ToDevice, ToHub, read_within, write_frame};

mod querier;
use super::{CONNECT_WAIT, PING_EVERY, READ_WAIT, RECONNECT_EVERY, WELCOME_WAIT, WRITE_WAIT};
use crate::discover::senders::{MINUTE_NS, Meter, browsers::Browsers};
use crate::winsock::ClonePrivate as _;
pub use querier::Querier;
use querier::Queriers;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the device side keeps of a link.
#[derive(Default)]
struct Inner {
    /// The records registered through the link, by lower-case full name.
    records: BTreeMap<String, ServiceRecord>,
    /// The stream's writing side while connected.
    writer: Option<TcpStream>,
    /// The last Sync id sent.
    sent_sync: u32,
}

impl Inner {
    /// `msg` to the hub when connected; a failed write closes the link
    /// ([`super::send_or_close`]): the read side sees the end at once and
    /// connects again. A message too long to encode is not sent (warned),
    /// the link kept.
    fn send(&mut self, msg: &ToHub) -> bool {
        let Some(w) = self.writer.as_mut() else {
            return false;
        };
        let frame = match msg.encode() {
            Ok(f) => f,
            Err(e) => {
                warn!(error = %e, "a frame to the mDNS hub not encoded");
                return false;
            }
        };
        if super::send_or_close(w, &frame) {
            return true;
        }
        self.writer = None;
        false
    }
}

/// Why [`Link::settle`] was not confirmed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Settle {
    /// The link is down: no hub holds this process's records now.
    #[error("the mDNS hub is not linked")]
    NotLinked,
    /// The hub did not answer within the wait (ms).
    #[error("the mDNS hub did not confirm within {0} ms")]
    Late(u128),
}

/// What a read of the hub's stream means for the link: `None` it goes on
/// (bytes came, or the read's wait ended with nothing), `Some(why)` it
/// ended (the hub closed it, or the read failed).
pub fn read_ended(read: &io::Result<usize>) -> Option<String> {
    match read {
        Ok(0) => Some("the hub closed it".into()),
        Ok(_) => None,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            None
        }
        Err(e) => Some(e.to_string()),
    }
}

/// Why the link ends after a read (`read`: [`read_ended`]'s word): also
/// when a frame could not be sent (`writes` false: the stream is shut then,
/// which a wait on Windows does not see, [`crate::recv::stream_within`]).
pub fn link_ended(read: Option<String>, writes: bool) -> Option<String> {
    read.or_else(|| (!writes).then(|| "a frame to the hub could not be sent".into()))
}

/// One more on `counter`: the count now when it is to be warned about (the
/// 1st, 2nd, 4th, ... [`warn_at`]), else `None`.
pub fn counted(counter: &AtomicU64) -> Option<u64> {
    let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
    warn_at(n).then_some(n)
}

/// Whether a hub that welcomed a link in protocol `proto` relays lookups.
pub fn relays(proto: u16) -> bool {
    proto >= 2
}

/// Whether a ping is due `since` the last.
pub fn ping_due(since: Duration) -> bool {
    since >= PING_EVERY
}

/// The last reason a reconnect failed, so each new one is told once.
#[derive(Debug, Default)]
pub struct Told {
    last: Option<String>,
}

impl Told {
    /// Whether `why` is new (another than the last told): then it is told.
    pub fn new_reason(&mut self, why: &str) -> bool {
        if self.last.as_deref() == Some(why) {
            return false;
        }
        self.last = Some(why.to_string());
        true
    }

    /// The link is back: the next failure is told again.
    pub fn clear(&mut self) {
        self.last = None;
    }
}

/// The state the link's thread and its devices share.
struct Shared {
    inner: Mutex<Inner>,
    /// The last Sync id the hub answered, and its waiters.
    synced: Mutex<u32>,
    synced_cv: Condvar,
    /// Connected to the hub now (the status's `mdns_via`).
    up: Arc<AtomicBool>,
    taps: Arc<Taps>,
    refusals: AtomicU64,
    reconnects: AtomicU64,
    /// The process's askers of lookups, by tag.
    queriers: Queriers,
    /// The protocol the hub welcomed the link with (1: an older `dmdns`
    /// that relays no query).
    proto: AtomicU16,
    /// Its records the hub announces under another name (dstack #680).
    names: Arc<Names>,
}

impl Shared {
    /// One frame from the hub.
    fn on_frame(&self, msg: ToDevice) {
        match msg {
            ToDevice::Heard(d) => self.taps.feed(&d.bytes, SocketAddr::V4(d.from)),
            ToDevice::Synced { id } => {
                let mut synced = lock(&self.synced);
                *synced = (*synced).max(id);
                self.synced_cv.notify_all();
            }
            ToDevice::Refused { why } => self.refused(&why),
            ToDevice::QueryRefused { tag, why } => {
                self.refused(&why);
                self.queriers.refuse(tag, why);
            }
            ToDevice::Answer { tag, from, dns } => self.queriers.deliver(tag, from, dns),
            ToDevice::Renamed(all) => self.names.replace(all),
            ToDevice::Welcome { .. } => {}
        }
    }

    /// A refusal of a frame of this process: counted, warned at each power
    /// of two.
    fn refused(&self, why: &str) {
        if let Some(n) = counted(&self.refusals) {
            warn!(
                refusals = n,
                why, "the mDNS hub refused a frame of this process"
            );
        }
    }

    /// The link is back on `writer`: the heard datagrams asked again and
    /// every record registered again.
    fn restore(&self, writer: TcpStream) -> usize {
        let mut inner = lock(&self.inner);
        inner.writer = Some(writer);
        inner.send(&ToHub::Listen);
        let recs: Vec<ServiceRecord> = inner.records.values().cloned().collect();
        for rec in &recs {
            inner.send(&ToHub::Register(rec.clone()));
        }
        self.up.store(true, Ordering::Relaxed);
        recs.len()
    }

    fn lost(&self) {
        self.up.store(false, Ordering::Relaxed);
        lock(&self.inner).writer = None;
        // No hub announces them now; the next registration asks anew.
        self.names.replace(Vec::new());
    }
}

/// Who a link's Hello says it is: its address and app.
#[derive(Debug, Clone)]
struct Greeting {
    ip: Ipv4Addr,
    app: String,
}

impl Greeting {
    /// Its Hello in protocol `proto`.
    fn hello(&self, proto: u16) -> ToHub {
        ToHub::Hello {
            proto,
            version: env!("CARGO_PKG_VERSION").into(),
            app: self.app.clone(),
            ip: self.ip,
        }
    }
}

/// The hub's answer to a Hello: the protocol it welcomed the link with
/// ([`MIN_PROTO`] to our [`PROTO`]), or why not.
pub fn welcomed(answer: &ToDevice) -> Result<u16, String> {
    match answer {
        ToDevice::Welcome { proto, .. } if (MIN_PROTO..=PROTO).contains(proto) => Ok(*proto),
        ToDevice::Welcome { proto, version } => Err(format!(
            "the mDNS hub (dmdns {version}) speaks protocol {proto}, this dstack {MIN_PROTO} to \
             {PROTO}"
        )),
        ToDevice::Refused { why } => Err(format!("the mDNS hub refused the link: {why}")),
        other => Err(format!("the mDNS hub answered the Hello with {other:?}")),
    }
}

/// Whether a refused Hello (`why`, [`welcomed`]'s error) is the hub's
/// refusal of our protocol: an older `dmdns` (0.6.298 to 0.6.300 refuse
/// any protocol but 1, `the link's protocol 2 is not the hub's 1`), which
/// is then greeted again in [`MIN_PROTO`].
pub fn older_hub(why: &str) -> bool {
    why.starts_with("the mDNS hub refused the link: the link's protocol ")
}

/// Connects to the hub at `to` and greets it in our [`PROTO`], again in
/// [`MIN_PROTO`] when an older hub refused it ([`older_hub`]: its records
/// go through the hub, its lookups stay the process's own): the stream
/// once welcomed, any frame after the Welcome, and the protocol taken.
fn handshake(to: SocketAddr, greeting: &Greeting) -> Result<(TcpStream, Frames, u16), String> {
    match handshake_as(to, &greeting.hello(PROTO)) {
        Err(why) if older_hub(&why) => handshake_as(to, &greeting.hello(MIN_PROTO)),
        other => other,
    }
}

/// Connects to the hub at `to` and sends `hello`; the stream once
/// welcomed, with any frame after the Welcome kept in the returned [`Frames`], and the Welcome's protocol.
fn handshake_as(to: SocketAddr, hello: &ToHub) -> Result<(TcpStream, Frames, u16), String> {
    let mut stream = TcpStream::connect_timeout(&to, CONNECT_WAIT)
        .map_err(|e| format!("no mDNS hub at {to}: {e}"))?;
    let setup = |s: &TcpStream| -> io::Result<()> {
        s.set_nodelay(true)?;
        s.set_write_timeout(Some(WRITE_WAIT))
    };
    setup(&stream).map_err(|e| format!("the mDNS hub link's socket: {e}"))?;
    let frame = hello.encode().map_err(|e| e.to_string())?;
    write_frame(&mut stream, &frame).map_err(|e| format!("the Hello not sent: {e}"))?;
    let deadline = Instant::now() + WELCOME_WAIT;
    let mut frames = Frames::default();
    loop {
        if let Some(f) = frames.take().map_err(|e| e.to_string())? {
            let answer = ToDevice::decode(&f).map_err(|e| e.to_string())?;
            let proto = welcomed(&answer)?;
            return Ok((stream, frames, proto));
        }
        if deadline.saturating_duration_since(Instant::now()).is_zero() {
            return Err(format!(
                "the mDNS hub did not answer the Hello within {} ms",
                WELCOME_WAIT.as_millis()
            ));
        }
        if let Some(why) = read_ended(&read_within(&stream, &mut frames, READ_WAIT)) {
            return Err(format!("the mDNS hub link ended at the Hello: {why}"));
        }
    }
}

/// A link running in this process.
struct Entry {
    ip: Ipv4Addr,
    to: SocketAddr,
    link: Weak<Link>,
    taps: Weak<Taps>,
}

/// The links running in this process.
static LINKS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

/// The live entry of `ip` (and `to`, when given) in `all` (dead ones
/// dropped).
fn live(all: &mut Vec<Entry>, ip: Ipv4Addr, to: Option<SocketAddr>) -> Option<&Entry> {
    all.retain(|e| e.link.strong_count() > 0);
    all.iter()
        .find(|e| e.ip == ip && to.is_none_or(|to| e.to == to))
}

/// A device process's link to the hub (see the module).
pub struct Link {
    ip: Ipv4Addr,
    shared: Arc<Shared>,
    meter: Option<Arc<Meter>>,
    /// Never sent on: its drop stops the thread.
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Link {
    /// The link of address `ip` to the hub at `to`: the one already running
    /// in this process, or a new one, connected and welcomed now (`app`
    /// names the process in the hub's log). Its error says why there is no
    /// hub to use.
    pub fn shared(ip: Ipv4Addr, to: SocketAddr, app: &str) -> Result<Arc<Link>, String> {
        if let Some(l) = live(&mut lock(&LINKS), ip, Some(to)).and_then(|e| e.link.upgrade()) {
            return Ok(l);
        }
        let greeting = Greeting {
            ip,
            app: app.into(),
        };
        let (stream, frames, proto) = handshake(to, &greeting)?;
        let link = Arc::new(Link::start(to, greeting, stream, frames, proto)?);
        let mut all = lock(&LINKS);
        if let Some(first) = live(&mut all, ip, Some(to)).and_then(|e| e.link.upgrade()) {
            return Ok(first);
        }
        all.push(Entry {
            ip,
            to,
            link: Arc::downgrade(&link),
            taps: Arc::downgrade(&link.shared.taps),
        });
        Ok(link)
    }

    /// The link on its welcomed `stream`: the heard datagrams asked, its
    /// meter, its thread.
    fn start(
        to: SocketAddr,
        greeting: Greeting,
        stream: TcpStream,
        frames: Frames,
        proto: u16,
    ) -> Result<Link, String> {
        let ip = greeting.ip;
        let writer = stream
            .clone_private()
            .map_err(|e| format!("the mDNS hub link's socket: {e}"))?;
        let taps = Arc::new(Taps::default());
        let shared = Arc::new(Shared {
            inner: Mutex::default(),
            synced: Mutex::new(0),
            synced_cv: Condvar::new(),
            up: Arc::new(AtomicBool::new(false)),
            taps: Arc::clone(&taps),
            refusals: AtomicU64::new(0),
            reconnects: AtomicU64::new(0),
            queriers: Queriers::default(),
            proto: AtomicU16::new(proto),
            names: Arc::default(),
        });
        shared.restore(writer);
        let meter = match Meter::start(taps.listen(Heard::All), MINUTE_NS, Browsers::default()) {
            Ok(m) => Some(Arc::new(m)),
            Err(e) => {
                warn!(%e, "the mDNS meter is not started: no mDNS senders in the status");
                None
            }
        };
        let (stop, stopped) = channel::<()>();
        let theirs = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("dstack-mdns-link".into())
            .spawn(move || run(&theirs, Some((stream, frames)), &stopped, to, &greeting))
            .map_err(|e| format!("the mDNS hub link's thread: {e}"))?;
        info!(
            meter = meter.is_some(),
            "mDNS: the device's records and group reads go through the PC's mDNS hub (dmdns)"
        );
        Ok(Link {
            ip,
            shared,
            meter,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    /// The address it serves.
    pub fn ip(&self) -> Ipv4Addr {
        self.ip
    }

    /// The protocol the hub welcomed the link with (the last connection's).
    pub fn proto(&self) -> u16 {
        self.shared.proto.load(Ordering::Relaxed)
    }

    /// Whether the hub relays this process's lookups (protocol 2 and up;
    /// an older `dmdns` takes the records only).
    pub fn relays(&self) -> bool {
        relays(self.proto())
    }

    /// Connected to the hub now.
    pub fn up(&self) -> bool {
        self.shared.up.load(Ordering::Relaxed)
    }

    /// Its records the hub announces under another name (dstack #680).
    pub fn names(&self) -> Arc<Names> {
        Arc::clone(&self.shared.names)
    }

    /// The flag [`Link::up`] reads (the status reads it, holding no link).
    pub fn up_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shared.up)
    }

    /// The hub's refusals of this link's frames so far.
    pub fn refusals(&self) -> u64 {
        self.shared.refusals.load(Ordering::Relaxed)
    }

    /// How often the link connected again after a loss.
    pub fn reconnects(&self) -> u64 {
        self.shared.reconnects.load(Ordering::Relaxed)
    }

    /// The address's mDNS meter (fed by the hub's heard datagrams), when it
    /// started.
    pub fn meter(&self) -> Option<Arc<Meter>> {
        self.meter.clone()
    }

    /// A new listener on the datagrams the hub hands on.
    pub fn listen(&self, heard: Heard) -> Listener {
        self.shared.taps.listen(heard)
    }

    /// The datagrams the hub hands on also go to the listeners of `taps`
    /// from now on: those of the daemon a device of this process moved
    /// from (dstack #612).
    pub fn feed_also(&self, taps: Arc<Taps>) {
        self.shared.taps.feed_also(taps);
    }

    /// This process's running link on `ip`, if one runs there (none is
    /// opened): a device of this process on `ip` chose the PC's hub.
    pub fn running(ip: Ipv4Addr) -> Option<Arc<Link>> {
        live(&mut lock(&LINKS), ip, None)?.link.upgrade()
    }

    /// A new listener on this process's running link on `ip`, if one runs
    /// there; none is opened, none kept.
    pub fn listen_on(ip: Ipv4Addr, heard: Heard) -> Option<Listener> {
        let taps = live(&mut lock(&LINKS), ip, None)?.taps.upgrade()?;
        Some(taps.listen(heard))
    }

    /// `rec` (full name `fullname`) registered: kept for a reconnect and
    /// sent now when connected. Never an error: a record not sent now is
    /// sent at the reconnect.
    pub fn register(&self, rec: &ServiceRecord, fullname: &str) {
        let mut inner = lock(&self.shared.inner);
        inner.records.insert(fullname.to_lowercase(), rec.clone());
        inner.send(&ToHub::Register(rec.clone()));
    }

    /// The record `fullname` withdrawn: forgotten and, when connected, its
    /// withdrawal sent (the hub sends the goodbye).
    pub fn unregister(&self, fullname: &str) {
        let mut inner = lock(&self.shared.inner);
        inner.records.remove(&fullname.to_lowercase());
        inner.send(&ToHub::Unregister {
            fullname: fullname.into(),
        });
    }

    /// The records the link holds now.
    pub fn records(&self) -> usize {
        lock(&self.shared.inner).records.len()
    }

    /// Waits until the hub ran every frame sent before this call (a
    /// withdrawal's goodbyes sent), at most `wait`.
    pub fn settle(&self, wait: Duration) -> Result<(), Settle> {
        let id = {
            let mut inner = lock(&self.shared.inner);
            let id = inner.sent_sync.wrapping_add(1);
            inner.sent_sync = id;
            if !inner.send(&ToHub::Sync { id }) {
                return Err(Settle::NotLinked);
            }
            id
        };
        let synced = lock(&self.shared.synced);
        let (synced, _timeout) = self
            .shared
            .synced_cv
            .wait_timeout_while(synced, wait, |s| *s < id)
            .unwrap_or_else(PoisonError::into_inner);
        if *synced < id {
            return Err(Settle::Late(wait.as_millis()));
        }
        Ok(())
    }

    /// A device's goodbye: the records `announcer` registered withdrawn
    /// (every other device's on the link kept), waited for until the hub
    /// sent them, at most `wait`. While the link is down there is nothing
    /// to withdraw (no hub holds the device's records; the link forgets
    /// them for its return): a warning, not an error.
    pub fn withdraw<R: Registry>(
        &self,
        announcer: &mut Announcer<R>,
        wait: Duration,
    ) -> Result<(), String> {
        announcer
            .announce(&[])
            .map_err(|e| format!("the mDNS withdrawal: {e}"))?;
        goodbye_of(self.settle(wait))
    }
}

/// A goodbye's end from its Sync's: confirmed, or [`Settle::NotLinked`] (a
/// warning: no hub holds the device's records, the link forgot them), else
/// an error.
pub fn goodbye_of(settled: Result<(), Settle>) -> Result<(), String> {
    match settled {
        Ok(()) => Ok(()),
        Err(Settle::NotLinked) => {
            warn!(
                "no mDNS goodbyes: the PC's mDNS service (dmdns) is not linked, so it holds \
                 none of this device's records"
            );
            Ok(())
        }
        Err(e) => Err(format!("the mDNS goodbyes were not confirmed: {e}")),
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ended = t.join();
        }
        if let Some(w) = lock(&self.shared.inner).writer.take() {
            let _closed = w.shutdown(Shutdown::Both);
        }
        self.shared.up.store(false, Ordering::Relaxed);
    }
}

/// Whether the link's thread is asked to stop (its sender dropped).
fn stopping(stopped: &Receiver<()>) -> bool {
    stopped.try_recv() != Err(TryRecvError::Empty)
}

/// The link's thread: reads and pings while connected, connects again every
/// [`RECONNECT_EVERY`] while not, until `stopped`.
fn run(
    shared: &Shared,
    mut conn: Option<(TcpStream, Frames)>,
    stopped: &Receiver<()>,
    to: SocketAddr,
    greeting: &Greeting,
) {
    let mut pinged = Instant::now();
    let mut told = Told::default();
    loop {
        if stopping(stopped) {
            return;
        }
        let Some((stream, frames)) = conn.as_mut() else {
            match stopped.recv_timeout(RECONNECT_EVERY) {
                Err(RecvTimeoutError::Timeout) => {}
                _ => return,
            }
            let linked = handshake(to, greeting).and_then(|(stream, frames, proto)| {
                let writer = stream
                    .clone_private()
                    .map_err(|e| format!("the mDNS hub link's socket: {e}"))?;
                shared.proto.store(proto, Ordering::Relaxed);
                Ok((stream, frames, writer))
            });
            match linked {
                Err(why) => {
                    if told.new_reason(&why) {
                        warn!(
                            why,
                            "the mDNS hub's link is not back yet (trying every second)"
                        );
                    }
                }
                Ok((stream, frames, writer)) => {
                    told.clear();
                    let n = shared.restore(writer);
                    shared.reconnects.fetch_add(1, Ordering::Relaxed);
                    info!(
                        records = n,
                        "the mDNS hub's link is back: the records registered again"
                    );
                    conn = Some((stream, frames));
                    pinged = Instant::now();
                }
            }
            continue;
        };
        if ping_due(pinged.elapsed()) {
            lock(&shared.inner).send(&ToHub::Ping);
            pinged = Instant::now();
        }
        let why = loop {
            match frames.take() {
                Ok(Some(f)) => match ToDevice::decode(&f) {
                    Ok(msg) => shared.on_frame(msg),
                    Err(e) => break Some(format!("a frame not read: {e}")),
                },
                Ok(None) => break None,
                Err(e) => break Some(format!("a frame not read: {e}")),
            }
        };
        let why = why.or_else(|| {
            let read = read_ended(&read_within(stream, frames, READ_WAIT));
            link_ended(read, lock(&shared.inner).writer.is_some())
        });
        if let Some(why) = why {
            shared.lost();
            let _closed = stream.shutdown(Shutdown::Both);
            conn = None;
            warn!(
                why,
                "the mDNS hub's link ended: this process's Dante records are off the network \
                 until it is back (connecting again every second)"
            );
        }
    }
}
