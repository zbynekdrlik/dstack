// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The PC's mDNS hub (dstack #612, `dmdns`): the one process that holds
//! dstack's 5353 sockets. It accepts device links on a loopback TCP port
//! ([`Hub::start`]) and, per link:
//!
//! - takes its Hello ([`admit`]: our protocol, an address a local
//!   interface holds) and opens, or shares, the address's daemon
//!   ([`Mdns::shared`]: one socket an address, bound to it on Windows, with
//!   its reopen watch; the same daemon a device process ran before);
//! - registers and withdraws the link's records on it ([`check_record`]: a
//!   record of the Hello's address only, at most [`MAX_RECORDS`] a link;
//!   [`Owners`]: a name another app's link holds is refused, so one app's
//!   goodbye never takes another's record, while a newer link of the same
//!   app takes its names over);
//! - hands every datagram the daemon's socket hears to a listening link
//!   ([`ToDevice::Heard`]), so the device's mDNS meter and its neighbours'
//!   discovery read as before;
//! - answers a Sync once the daemon ran every command before it (the
//!   device's goodbyes confirmed);
//! - sends the link's lookups from the address's query socket and routes
//!   their answers back to it alone ([`super::relay`]: only the questions
//!   the stack asks, at most [`super::relay::QUERY_RATE`] a second, DNS ids
//!   of the hub's own);
//! - withdraws every record the link holds when it ends ([`ended`]: closed,
//!   failed, or no frame within [`LEASE`]): a crashed app's records get
//!   their goodbyes at once (before, they lingered in the peers' caches to
//!   their TTL: 120 s for SRV and A, 75 min for PTR and TXT).
//!
//! The hub's own end sends no goodbyes when its process is killed (the
//! records stay in the peers' caches for their TTL while the service
//! manager starts it again and the devices register again);
//! [`Hub`]'s drop (tests) closes every link, which withdraws.

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{info, warn};

use super::super::mdns::deaf::Hearing;
use super::super::mdns::warn_at;
use super::super::mdns::{GOODBYE_WAIT, Heard, Mdns};
use super::super::names::{Names, Renamed};
use super::super::{AGAIN_TRIES, ServiceRecord, retried};
use super::client::counted;
use super::relay::{self, Counts, QueryCounts, Rate, Refusal, Relay, Retry, Route};
use super::status::{Facts, Tally};
use super::wire::{
    Frames, MIN_PROTO, PROTO, RENAMED_MOST, ToDevice, ToHub, read_into, takes_renamed,
};
use super::{LEASE, MAX_LINKS, MAX_RECORDS, WRITE_WAIT};
use crate::winsock::ClonePrivate as _;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Which link holds each record name (lower case, as mDNS compares), and
/// whose link it is (its app and address, [`Admitted::who`]).
#[derive(Debug, Default)]
pub struct Owners {
    names: HashMap<String, (u64, String)>,
}

/// What a claim of a name gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    /// The name was free, or already this link's.
    Taken,
    /// An OLDER link of the same app and address held it and this newer one
    /// takes it over: the old link's end withdraws it no more. A device
    /// whose link ended registers its records again on a new link at once,
    /// maybe before the hub's thread of the old one closed it.
    TakenOver,
    /// Another app's (or address's) link holds it, or a newer link of the
    /// same app (a late frame of an old link never takes a name back).
    Refused,
}

impl Owners {
    /// `name` for link `link` of `who` (link ids grow with each link the
    /// hub accepts: a larger id is a newer link).
    pub fn claim(&mut self, name: &str, link: u64, who: &str) -> Claim {
        let held = self
            .names
            .entry(name.to_lowercase())
            .or_insert_with(|| (link, who.to_string()));
        match link.cmp(&held.0) {
            std::cmp::Ordering::Equal => Claim::Taken,
            std::cmp::Ordering::Greater if held.1 == who => {
                held.0 = link;
                Claim::TakenOver
            }
            _ => Claim::Refused,
        }
    }

    /// `name` given up by `link`: true when it was this link's (then it is
    /// free); another link's name is kept.
    pub fn release(&mut self, name: &str, link: u64) -> bool {
        let name = name.to_lowercase();
        if self.names.get(&name).map(|h| h.0) != Some(link) {
            return false;
        }
        self.names.remove(&name);
        true
    }

    /// Whether `link` holds `name`.
    pub fn holds(&self, name: &str, link: u64) -> bool {
        self.names.get(&name.to_lowercase()).map(|h| h.0) == Some(link)
    }

    /// Every name `link` holds, sorted (a name another link took over is
    /// not among them).
    pub fn held_by(&self, link: u64) -> Vec<String> {
        let mut held: Vec<String> = self
            .names
            .iter()
            .filter(|(_, h)| h.0 == link)
            .map(|(n, _)| n.clone())
            .collect();
        held.sort();
        held
    }

    /// Every name `link` held, now free, sorted (a name another link took
    /// over is not among them).
    pub fn release_all(&mut self, link: u64) -> Vec<String> {
        let mut gone: Vec<String> = self
            .names
            .iter()
            .filter(|(_, h)| h.0 == link)
            .map(|(n, _)| n.clone())
            .collect();
        gone.sort();
        for n in &gone {
            self.names.remove(n);
        }
        gone
    }
}

/// A Hello's device: its address and app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted {
    pub ip: Ipv4Addr,
    pub app: String,
    pub version: String,
    /// The link's protocol: the device's (the hub's Welcome says it back).
    pub proto: u16,
}

impl Admitted {
    /// Whose link it is, for [`Owners`]: its app and address.
    pub fn who(&self) -> String {
        format!("{}@{}", self.app, self.ip)
    }
}

/// The link's first frame `first` taken, or why not: it must be a Hello of
/// a protocol from [`MIN_PROTO`] to our [`PROTO`] whose address `held` says
/// a local interface holds (the hub serves this PC's own devices only).
pub fn admit(first: &ToHub, held: impl Fn(Ipv4Addr) -> bool) -> Result<Admitted, String> {
    let ToHub::Hello {
        proto,
        version,
        app,
        ip,
    } = first
    else {
        return Err("the link's first frame is no Hello".into());
    };
    if !(MIN_PROTO..=PROTO).contains(proto) {
        return Err(format!(
            "the link's protocol {proto} is not one the hub speaks ({MIN_PROTO} to {PROTO}): \
             update dstack or dmdns"
        ));
    }
    if !held(*ip) {
        return Err("no interface of this PC holds the device's address".into());
    }
    Ok(Admitted {
        ip: *ip,
        app: app.clone(),
        version: version.clone(),
        proto: *proto,
    })
}

/// Whether `rec` may be announced for a device on `ip`: its address is the
/// device's and its host is an mDNS one (`.local.`). Its service type was
/// checked when it was read ([`super::wire::service_of`]).
pub fn check_record(rec: &ServiceRecord, ip: Ipv4Addr) -> Result<(), String> {
    if rec.ip != ip {
        return Err("a record whose address is not the link's".into());
    }
    if !rec.host.to_ascii_lowercase().ends_with(".local.") {
        return Err("a record whose host is not under .local.".into());
    }
    Ok(())
}

/// Why a link's reads ended, from the read's result: `Ok(0)` (closed), a
/// read timeout (the lease: no frame within [`LEASE`]) or another error.
pub fn ended(read: &io::Result<usize>) -> String {
    match read {
        Ok(_) => "the device closed the link".into(),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            format!("no frame within the lease ({} s)", LEASE.as_secs())
        }
        Err(e) => format!("the link failed: {e}"),
    }
}

/// Whether `ip` is an address of one of this PC's interfaces.
pub fn held_locally(ip: Ipv4Addr) -> bool {
    if_addrs::get_if_addrs().is_ok_and(|all| all.iter().any(|i| i.ip() == IpAddr::V4(ip)))
}

/// Whether a link that holds `held` names may register `name` (lower
/// case): a name it holds already (a change), or one more while under
/// [`MAX_RECORDS`].
pub fn room_for(held: &BTreeSet<String>, name: &str) -> bool {
    held.contains(name) || held.len() < MAX_RECORDS
}

/// Asks `done` until it says so or `within` passed (a look every 5 ms):
/// whether it did.
pub fn wait_for(mut done: impl FnMut() -> bool, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if done() {
            return true;
        }
        if deadline.saturating_duration_since(Instant::now()).is_zero() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A linked link's app, address and relay counters.
type LinkCounts = (String, Ipv4Addr, Arc<Counts>);

/// The hub's state shared by its links.
struct State {
    /// Held only for a claim or a release, never across a daemon call.
    owners: Mutex<Owners>,
    /// One lock an address (its daemon's): a link's claim and registration,
    /// and its withdrawal and release, each run under its address's lock
    /// (never a write to a device), so a newer link's claim comes before or
    /// after an older link's withdrawal, never between; a slow daemon on
    /// one address never holds another address's links. A name is released
    /// only after its withdrawal, so no link announces it before its
    /// goodbye went.
    serial: Mutex<HashMap<Ipv4Addr, Arc<Mutex<()>>>>,
    /// Each live link's stream (a clone), so the hub's drop can close it.
    links: Mutex<HashMap<u64, TcpStream>>,
    /// Where relayed queries go (mDNS's group; a test's responder).
    query_to: SocketAddrV4,
    /// Each address's query relay, while a link of it holds it.
    relays: Mutex<HashMap<Ipv4Addr, Weak<Relay>>>,
    /// Each admitted link's app, address and relay counters.
    counts: Mutex<HashMap<u64, LinkCounts>>,
    /// Each address's daemon's renamed records (dstack #680), kept with the
    /// daemon.
    names: Mutex<HashMap<Ipv4Addr, Weak<Names>>>,
    /// Whether each address's daemon hears others (dstack #703).
    hearing: Mutex<HashMap<Ipv4Addr, Weak<Hearing>>>,
    next: AtomicU64,
    stop: AtomicBool,
    /// The hub's failures since its start, for its status ([`Watch`]).
    totals: Totals,
}

/// One failure kind's count and last time, as [`Tally`] reads it.
#[derive(Debug, Default)]
struct Kept {
    count: AtomicU64,
    /// ns since the hub's start + 1; 0: never.
    last: AtomicU64,
}

impl Kept {
    fn hit(&self, origin: Instant) {
        let at = u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX - 1);
        self.count.fetch_add(1, Ordering::Relaxed);
        self.last.store(at + 1, Ordering::Relaxed);
    }

    fn read(&self) -> Tally {
        let last = self.last.load(Ordering::Relaxed);
        Tally {
            count: self.count.load(Ordering::Relaxed),
            last_ns: last.checked_sub(1),
        }
    }
}

/// The hub's failures since its start and its relayed queries (its
/// status, dstack #612: [`super::status`]).
#[derive(Debug)]
struct Totals {
    origin: Instant,
    relayed: AtomicU64,
    no_daemon: Kept,
    no_query_socket: Kept,
    queries_refused: Kept,
    links_refused: Kept,
    accept_failed: Kept,
}

impl Totals {
    fn new() -> Totals {
        Totals {
            origin: Instant::now(),
            relayed: AtomicU64::new(0),
            no_daemon: Kept::default(),
            no_query_socket: Kept::default(),
            queries_refused: Kept::default(),
            links_refused: Kept::default(),
            accept_failed: Kept::default(),
        }
    }

    fn hit(&self, kind: &Kept) {
        kind.hit(self.origin);
    }
}

/// A read-only view of a running hub's facts for its status (dstack #612):
/// kept by the status server, it never holds the hub up (the hub's drop
/// stops it as before; its facts then read no link).
#[derive(Clone)]
pub struct Watch {
    addr: SocketAddr,
    state: Arc<State>,
}

impl Watch {
    /// The hub's facts now.
    pub fn facts(&self) -> Facts {
        let t = &self.state.totals;
        let (apps, addresses) = {
            let counts = lock(&self.state.counts);
            let mut ids: Vec<&u64> = counts.keys().collect();
            ids.sort();
            let apps = ids.iter().map(|id| counts[*id].0.clone()).collect();
            let mut addresses: Vec<Ipv4Addr> = counts.values().map(|(_, ip, _)| *ip).collect();
            addresses.sort();
            addresses.dedup();
            (apps, addresses)
        };
        let names: Vec<Arc<Names>> = lock(&self.state.names)
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        let mut deaf: Vec<(Ipv4Addr, u64)> = lock(&self.state.hearing)
            .iter()
            .filter_map(|(ip, h)| Some((*ip, h.upgrade()?.deaf_s()?)))
            .collect();
        deaf.sort_unstable();
        Facts {
            deaf,
            renamed: names.iter().flat_map(|n| n.all()).collect(),
            listening: self.addr,
            up_ns: u64::try_from(t.origin.elapsed().as_nanos()).unwrap_or(u64::MAX),
            links: lock(&self.state.links).len(),
            apps,
            addresses,
            relayed: t.relayed.load(Ordering::Relaxed),
            no_daemon: t.no_daemon.read(),
            no_query_socket: t.no_query_socket.read(),
            queries_refused: t.queries_refused.read(),
            links_refused: t.links_refused.read(),
            accept_failed: t.accept_failed.read(),
        }
    }
}

/// The hub serving links (see the module); its drop stops accepting and
/// closes every link (each withdraws its records).
pub struct Hub {
    addr: SocketAddr,
    state: Arc<State>,
    accept: Option<JoinHandle<()>>,
}

impl Hub {
    /// Serves links on `listener` (127.0.0.1 and [`super::PORT`] in
    /// production), each device address checked by [`held_locally`], the
    /// links' queries relayed to mDNS's group.
    pub fn start(listener: TcpListener) -> io::Result<Hub> {
        Hub::start_to(listener, crate::subscribe::instance::MDNS)
    }

    /// [`Hub::start`] with the links' queries relayed to `query_to` (a
    /// test's responder).
    pub fn start_to(listener: TcpListener, query_to: SocketAddrV4) -> io::Result<Hub> {
        let addr = listener.local_addr()?;
        let state = Arc::new(State {
            owners: Mutex::default(),
            serial: Mutex::default(),
            links: Mutex::default(),
            query_to,
            relays: Mutex::default(),
            counts: Mutex::default(),
            names: Mutex::default(),
            hearing: Mutex::default(),
            next: AtomicU64::new(1),
            stop: AtomicBool::new(false),
            totals: Totals::new(),
        });
        let theirs = Arc::clone(&state);
        let accept = std::thread::Builder::new()
            .name("dmdns-accept".into())
            .spawn(move || accept_links(&listener, &theirs))?;
        info!(%addr, "mDNS hub: serving device links");
        Ok(Hub {
            addr,
            state,
            accept: Some(accept),
        })
    }

    /// Where it listens.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// A view of its facts for its status ([`Watch::facts`]).
    pub fn watch(&self) -> Watch {
        Watch {
            addr: self.addr,
            state: Arc::clone(&self.state),
        }
    }

    /// The links now.
    pub fn links(&self) -> usize {
        lock(&self.state.links).len()
    }

    /// Each admitted link's relay counters now (by link, oldest first).
    pub fn queries(&self) -> Vec<QueryCounts> {
        let counts = lock(&self.state.counts);
        let mut ids: Vec<&u64> = counts.keys().collect();
        ids.sort();
        ids.iter()
            .map(|id| {
                let (app, _, c) = &counts[*id];
                c.read(app)
            })
            .collect()
    }
}

/// The relay of `ip` for `state`'s links: the running one, or a new one
/// (its SRV targets also learnt from `mdns`, the address's daemon).
fn relay_for(state: &State, ip: Ipv4Addr, mdns: &Mdns) -> io::Result<Arc<Relay>> {
    let mut relays = lock(&state.relays);
    if let Some(r) = relays.get(&ip).and_then(Weak::upgrade) {
        return Ok(r);
    }
    let r = Relay::open(ip, state.query_to, Some(mdns.listen(Heard::All)))?;
    relays.insert(ip, Arc::downgrade(&r));
    Ok(r)
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::SeqCst);
        // The accept thread waits in `accept`: a connection wakes it.
        let _woken = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        if let Some(accept) = self.accept.take() {
            let _ended = accept.join();
        }
        for s in lock(&self.state.links).values() {
            let _closed = s.shutdown(Shutdown::Both);
        }
        // Each link's thread withdraws its records and leaves the list.
        let state = &self.state;
        let ended = wait_for(|| lock(&state.links).is_empty(), Duration::from_secs(5));
        info!(
            links_ended = ended,
            "mDNS hub stopped (links_ended: every link's thread ended within 5 s)"
        );
    }
}

/// The accept loop: a thread per link, at most [`MAX_LINKS`] (past it the
/// connection is refused with a reason). A failed accept (no descriptor
/// left) is warned about at each power of two and waited 100 ms after.
fn accept_links(listener: &TcpListener, state: &Arc<State>) {
    let failed = AtomicU64::new(0);
    for stream in listener.incoming() {
        if state.stop.load(Ordering::SeqCst) {
            return;
        }
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                state.totals.hit(&state.totals.accept_failed);
                if let Some(failed) = counted(&failed) {
                    warn!(error = %e, failed, "mDNS hub: a link not accepted");
                }
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        // Held by a program this one started, a link would not end for its
        // device (dstack #664).
        if let Err(e) = crate::winsock::not_inherited(&stream) {
            warn!(error = %e, "mDNS hub: a program started here inherits a link");
        }
        if lock(&state.links).len() >= MAX_LINKS {
            refuse(
                &stream,
                &format!("the hub serves at most {MAX_LINKS} links"),
            );
            continue;
        }
        let id = state.next.fetch_add(1, Ordering::Relaxed);
        let Ok(clone) = stream.clone_private() else {
            continue;
        };
        lock(&state.links).insert(id, clone);
        let theirs = Arc::clone(state);
        let spawned = std::thread::Builder::new()
            .name("dmdns-link".into())
            .spawn(move || {
                serve_link(&theirs, id, stream);
                lock(&theirs.links).remove(&id);
            });
        if let Err(e) = spawned {
            warn!(error = %e, "mDNS hub: a link's thread not started");
            lock(&state.links).remove(&id);
        }
    }
}

/// How long a refusal reads what the device sent before the close, in all.
pub const REFUSE_DRAIN: Duration = Duration::from_millis(100);

/// Sends `why` as the link's refusal and closes it: its writing side first,
/// then what the device sent is read for at most [`REFUSE_DRAIN`] in all (a
/// socket closed with unread bytes resets, and the device would read the
/// reset instead of the reason; a device that keeps sending never holds the
/// accept thread longer).
pub(crate) fn refuse(stream: &TcpStream, why: &str) {
    let mut s = stream;
    let _sent = send(&mut s, &ToDevice::Refused { why: why.into() });
    let _shut = stream.shutdown(Shutdown::Write);
    let deadline = Instant::now() + REFUSE_DRAIN;
    let mut sink = Frames::default();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
            break;
        }
        if !matches!(read_into(&mut s, &mut sink), Ok(n) if n > 0) {
            break;
        }
        sink = Frames::default();
    }
    let _closed = stream.shutdown(Shutdown::Both);
}

/// One frame to the device; a failed write closes the stream
/// ([`super::send_or_close`]). Whether it was sent.
fn send<S: super::Stream>(w: &mut S, msg: &ToDevice) -> bool {
    match msg.encode() {
        Ok(frame) => super::send_or_close(w, &frame),
        Err(e) => {
            warn!(error = %e, "mDNS hub: a frame not encoded");
            false
        }
    }
}

/// The device's frames read from `stream` until a whole one or the read's
/// end; `Err` carries why the link ends.
fn next_frame(stream: &mut TcpStream, frames: &mut Frames) -> Result<ToHub, String> {
    loop {
        match frames.take() {
            Ok(Some(frame)) => {
                return ToHub::decode(&frame).map_err(|e| format!("a frame not read: {e}"));
            }
            Ok(None) => {}
            Err(e) => return Err(format!("a frame not read: {e}")),
        }
        match read_into(stream, frames) {
            Ok(n) if n > 0 => {}
            other => return Err(ended(&other)),
        }
    }
}

/// One admitted link: its device, the daemon and what it registered.
struct Link<'a> {
    state: &'a State,
    id: u64,
    device: Admitted,
    mdns: Arc<Mdns>,
    writer: Arc<Mutex<TcpStream>>,
    /// The names it registered (lower case).
    owned: BTreeSet<String>,
    /// The host each of its records names, by the record's name (both lower
    /// case).
    hosts: HashMap<String, String>,
    /// Its device reads the renamed records' frame.
    takes_renamed: bool,
    /// The daemon's renamed records (dstack #680).
    names: Arc<Names>,
    /// Those of this link its device was last told.
    renamed: Vec<Renamed>,
    forward: Option<Forward>,
    /// Its frames refused so far (warned at each power of two).
    refusals: AtomicU64,
    /// Its queries' rate (ns since `origin`).
    rate: Rate,
    origin: Instant,
    /// Its relay counters.
    counts: Arc<Counts>,
    /// Its relay and the thread writing the relay's answers, from its
    /// first query on.
    queries: Option<(Arc<Relay>, JoinHandle<()>)>,
    /// Its tries to open the relay (backed off after a failure).
    relay_tries: Retry,
}

/// The thread handing the daemon's datagrams to a listening link.
struct Forward {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

/// A link's life: Hello, frames until it ends, its records withdrawn.
fn serve_link(state: &State, id: u64, mut stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let set = stream
        .set_read_timeout(Some(LEASE))
        .and_then(|()| stream.set_write_timeout(Some(WRITE_WAIT)))
        .and_then(|()| stream.clone_private());
    let writer = match set {
        Ok(w) => Arc::new(Mutex::new(w)),
        Err(e) => {
            warn!(error = %e, "mDNS hub: a link's socket not set up");
            return;
        }
    };
    let mut frames = Frames::default();
    let device = match next_frame(&mut stream, &mut frames).and_then(|f| admit(&f, held_locally)) {
        Ok(d) => d,
        Err(why) => {
            state.totals.hit(&state.totals.links_refused);
            warn!(why, "mDNS hub: a link refused");
            refuse(&stream, &why);
            return;
        }
    };
    let mdns = match Mdns::shared(device.ip) {
        Ok(m) => m,
        Err(e) => {
            state.totals.hit(&state.totals.no_daemon);
            warn!(error = %e, app = device.app, "mDNS hub: no daemon for a link");
            refuse(&stream, &format!("the hub's mDNS daemon: {e}"));
            return;
        }
    };
    let welcome = ToDevice::Welcome {
        proto: device.proto,
        version: env!("CARGO_PKG_VERSION").into(),
    };
    if !send(&mut *lock(&writer), &welcome) {
        return;
    }
    info!(
        app = device.app,
        version = device.version,
        "mDNS hub: a device linked"
    );
    let names = mdns.names();
    lock(&state.names).insert(device.ip, Arc::downgrade(&names));
    lock(&state.hearing).insert(device.ip, Arc::downgrade(&mdns.hearing()));
    let counts = Arc::new(Counts::default());
    lock(&state.counts).insert(id, (device.app.clone(), device.ip, Arc::clone(&counts)));
    let takes_renamed = takes_renamed(&device.version);
    let mut link = Link {
        state,
        id,
        device,
        mdns,
        writer,
        owned: BTreeSet::new(),
        hosts: HashMap::new(),
        takes_renamed,
        names,
        renamed: Vec::new(),
        forward: None,
        refusals: AtomicU64::new(0),
        rate: Rate::default(),
        origin: Instant::now(),
        counts,
        queries: None,
        relay_tries: Retry::default(),
    };
    let why = loop {
        match next_frame(&mut stream, &mut frames) {
            Ok(msg) => {
                link.handle(msg);
                link.tell_renamed();
            }
            Err(why) => break why,
        }
    };
    link.close(&why);
}

impl Link<'_> {
    /// One frame to the device; a failed write ends the link (the frame
    /// may be cut, so the stream cannot go on), as the listener's does.
    fn reply(&self, msg: &ToDevice) {
        if !send(&mut *lock(&self.writer), msg) {
            warn!(
                app = self.device.app,
                "mDNS hub: a reply not sent (a write that failed ends the link)"
            );
        }
    }

    fn refused(&mut self, why: String) {
        if let Some(refusals) = counted(&self.refusals) {
            warn!(
                app = self.device.app,
                refusals, why, "mDNS hub: a link's frame refused"
            );
        }
        self.reply(&ToDevice::Refused { why });
    }

    /// The link's records announced under another name told to its device
    /// when they changed (dstack #680): looked at after each of its frames,
    /// so at the latest at its next ping.
    fn tell_renamed(&mut self) {
        if !self.takes_renamed {
            return;
        }
        let mut now = self
            .names
            .among(|n| self.owned.contains(n) || self.hosts.values().any(|h| h == n));
        now.truncate(RENAMED_MOST);
        if now != self.renamed {
            self.reply(&ToDevice::Renamed(now.clone()));
            self.renamed = now;
        }
    }

    fn handle(&mut self, msg: ToHub) {
        match msg {
            ToHub::Register(rec) => self.register(&rec),
            ToHub::Unregister { fullname } => self.unregister(&fullname),
            ToHub::Listen => self.listen(),
            ToHub::Ping => {}
            ToHub::Sync { id } => match self.mdns.settle(GOODBYE_WAIT) {
                Ok(_) => self.reply(&ToDevice::Synced { id }),
                Err(e) => self.refused(format!("the daemon's round trip: {e}")),
            },
            ToHub::Hello { .. } => self.refused("a second Hello".into()),
            ToHub::Query { tag, dns } => self.query(tag, &dns),
        }
    }

    /// A query relayed ([`super::relay`]) or refused: counted either way,
    /// a refusal warned at each power of two and told to the device.
    fn query(&mut self, tag: u32, dns: &[u8]) {
        let now = self.now();
        let sent = relay::check_query(dns)
            .and_then(|asked| {
                if self.rate.allow(now) {
                    Ok(asked)
                } else {
                    Err(Refusal::Rate)
                }
            })
            .and_then(|asked| {
                let relay = self.relay(now).ok_or(Refusal::Unsent)?;
                // A checked query holds its 12-byte header.
                let route = Route {
                    link: self.id,
                    tag,
                    id: u16::from_be_bytes([dns[0], dns[1]]),
                };
                relay.send(route, dns, asked)
            });
        let totals = &self.state.totals;
        match sent {
            Ok(()) => {
                self.counts.relayed();
                totals.relayed.fetch_add(1, Ordering::Relaxed);
            }
            Err(why) => {
                totals.hit(&totals.queries_refused);
                if let Some(refusals) = self.counts.refused(why) {
                    warn!(
                        app = self.device.app,
                        refusals,
                        why = why.word(),
                        "mDNS hub: a link's query refused (counted; warned at each power of two)"
                    );
                }
                self.reply(&ToDevice::QueryRefused {
                    tag,
                    why: format!("a query refused: {}", why.word()),
                });
            }
        }
    }

    /// ns since the link's start.
    fn now(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// The address's relay, attached at the link's first query (its
    /// answers' thread started); `None` when it cannot be. A socket that
    /// could not be opened is tried again only after a wait that doubles
    /// per failure ([`Retry`]), warned at each power of two.
    fn relay(&mut self, now: u64) -> Option<Arc<Relay>> {
        if let Some((r, _)) = &self.queries {
            return Some(Arc::clone(r));
        }
        if !self.relay_tries.due(now) {
            return None;
        }
        let r = match relay_for(self.state, self.device.ip, &self.mdns) {
            Ok(r) => {
                self.relay_tries.worked();
                r
            }
            Err(e) => {
                let totals = &self.state.totals;
                totals.hit(&totals.no_query_socket);
                let failures = self.relay_tries.failed(now);
                if warn_at(u64::from(failures)) {
                    warn!(
                        error = %e,
                        app = self.device.app,
                        failures,
                        "mDNS hub: no query socket for a link (tried again after a wait)"
                    );
                }
                return None;
            }
        };
        let answers = r.attach(self.id, Arc::clone(&self.counts));
        let writer = Arc::clone(&self.writer);
        let spawned = std::thread::Builder::new()
            .name("dmdns-answers".into())
            .spawn(move || {
                // Ends when the relay closes the outbox (the link's end),
                // or at a write that failed (the link is closed then).
                while let Ok(answer) = answers.recv() {
                    let Ok(frame) = answer.encode() else {
                        continue;
                    };
                    if !super::send_or_close(&mut *lock(&writer), &frame) {
                        return;
                    }
                }
            });
        match spawned {
            Ok(thread) => {
                self.queries = Some((Arc::clone(&r), thread));
                Some(r)
            }
            Err(e) => {
                r.detach(self.id);
                warn!(error = %e, "mDNS hub: a link's answers thread not started");
                None
            }
        }
    }

    fn register(&mut self, rec: &ServiceRecord) {
        if let Err(why) = check_record(rec, self.device.ip) {
            return self.refused(why);
        }
        let info = match rec.info() {
            Ok(i) => i,
            Err(e) => return self.refused(format!("a record mdns-sd refuses: {e}")),
        };
        let name = info.get_fullname().to_lowercase();
        if !room_for(&self.owned, &name) {
            return self.refused(format!("a link announces at most {MAX_RECORDS} records"));
        }
        // Claimed and registered under the address's lock: an older link's
        // withdrawal of the name comes before or after, never between. The
        // answer to the device is written after the lock (a device that
        // reads nothing holds no other link).
        let done = {
            let serial = self.serial();
            let _serial = lock(&serial);
            let claim = lock(&self.state.owners).claim(&name, self.id, &self.device.who());
            if claim == Claim::Refused {
                Err("a record another link announces".to_string())
            } else {
                let daemon = self.mdns.daemon();
                let registered = retried(AGAIN_TRIES, || daemon.register(info.clone())).0;
                // Held either way: a name the daemon refused stays the
                // link's (counted, withdrawn by its end or its withdrawal,
                // a no-op for a name the daemon never took).
                self.hosts.insert(name.clone(), rec.host.to_lowercase());
                self.owned.insert(name);
                registered
                    .map(|()| claim)
                    .map_err(|e| format!("the daemon refused a record: {e}"))
            }
        };
        match done {
            Err(why) => self.refused(why),
            Ok(Claim::TakenOver) => info!(
                app = self.device.app,
                "mDNS hub: a record taken over from an older link of the same app"
            ),
            Ok(_) => {}
        }
    }

    /// This link's address's lock (see [`State`]'s `serial`).
    fn serial(&self) -> Arc<Mutex<()>> {
        Arc::clone(lock(&self.state.serial).entry(self.device.ip).or_default())
    }

    fn unregister(&mut self, fullname: &str) {
        let name = fullname.to_lowercase();
        if !self.owned.remove(&name) {
            return self.refused("a withdrawal of a record this link does not hold".into());
        }
        self.hosts.remove(&name);
        // Withdrawn, then released, under the address's lock: the name is
        // nobody else's until its goodbye went (another address's link
        // cannot announce it first); a name a newer link of the app took
        // over is its own now (nothing withdrawn). The refusal is written
        // after the lock.
        let failed = {
            let serial = self.serial();
            let _serial = lock(&serial);
            if lock(&self.state.owners).holds(&name, self.id) {
                let daemon = self.mdns.daemon();
                let withdrawn = retried(AGAIN_TRIES, || daemon.unregister(&name)).0;
                lock(&self.state.owners).release(&name, self.id);
                withdrawn.err()
            } else {
                None
            }
        };
        if let Some(e) = failed {
            self.refused(format!("the daemon refused a withdrawal: {e}"));
        }
    }

    fn listen(&mut self) {
        if self.forward.is_some() {
            return;
        }
        let heard = self.mdns.listen(Heard::All);
        let writer = Arc::clone(&self.writer);
        let stop = Arc::new(AtomicBool::new(false));
        let theirs = Arc::clone(&stop);
        let spawned = std::thread::Builder::new()
            .name("dmdns-heard".into())
            .spawn(move || {
                while !theirs.load(Ordering::Relaxed) {
                    let Ok(d) = heard.recv_timeout(Duration::from_millis(100)) else {
                        continue;
                    };
                    // A datagram past a frame is skipped (a UDP datagram
                    // always fits: 1 + 6 + 65507 bytes); a device that reads
                    // nothing for the write's wait ends its link (closed: a
                    // frame may be cut).
                    let Ok(frame) = ToDevice::Heard(d).encode() else {
                        continue;
                    };
                    if !super::send_or_close(&mut *lock(&writer), &frame) {
                        return;
                    }
                }
            });
        match spawned {
            Ok(thread) => self.forward = Some(Forward { stop, thread }),
            Err(e) => self.refused(format!("the hub's listener thread: {e}")),
        }
    }

    /// The link's end: its listener stopped, every record it holds
    /// withdrawn (goodbyes), logged with `why`.
    fn close(mut self, why: &str) {
        if let Some(f) = self.forward.take() {
            f.stop.store(true, Ordering::Relaxed);
            let _ended = f.thread.join();
        }
        if let Some((relay, thread)) = self.queries.take() {
            relay.detach(self.id);
            let _ended = thread.join();
        }
        let queries = self.counts.read(&self.device.app);
        lock(&self.state.counts).remove(&self.id);
        // Released and withdrawn under the address's lock: a newer link's
        // claim of a name comes before both or after both, never between
        // (its record then withdrawn by this end).
        let daemon = self.mdns.daemon();
        let (names, failed) = {
            let serial = self.serial();
            let _serial = lock(&serial);
            // Withdrawn, then released (see `unregister`).
            let names = lock(&self.state.owners).held_by(self.id);
            let failed = names
                .iter()
                .filter(|n| retried(AGAIN_TRIES, || daemon.unregister(n)).0.is_err())
                .count();
            lock(&self.state.owners).release_all(self.id);
            (names, failed)
        };
        let _closed = lock(&self.writer).shutdown(Shutdown::Both);
        let refused: u64 = queries.refused.iter().map(|(_, n)| n).sum();
        info!(
            app = self.device.app,
            why,
            withdrawn = names.len() - failed,
            failed,
            relayed = queries.relayed,
            answers = queries.answers,
            answers_dropped = queries.dropped,
            refused,
            "mDNS hub: a device link ended; its records withdrawn"
        );
    }
}
