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
//!   record of the Hello's address only; [`Owners`]: a name another link
//!   holds is refused, so one app's goodbye never takes another's record);
//! - hands every datagram the daemon's socket hears to a listening link
//!   ([`ToDevice::Heard`]), so the device's mDNS meter and its neighbours'
//!   discovery read as before;
//! - answers a Sync once the daemon ran every command before it (the
//!   device's goodbyes confirmed);
//! - withdraws every record the link holds when it ends ([`ended`]: closed,
//!   failed, or no frame within [`LEASE`]): a crashed app's records get
//!   their goodbyes at once (they lingered to the TTL, 120 s, before).
//!
//! The hub's own end sends no goodbyes when its process is killed (the
//! records stay in the peers' caches for their TTL while the service
//! manager starts it again and the devices register again);
//! [`Hub`]'s drop (tests) closes every link, which withdraws.

use std::collections::{BTreeSet, HashMap};
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{info, warn};

use super::super::mdns::{GOODBYE_WAIT, Heard, Mdns};
use super::super::{AGAIN_TRIES, ServiceRecord, retried};
use super::wire::{Frames, PROTO, ToDevice, ToHub, read_into, write_frame};
use super::{LEASE, MAX_LINKS, WRITE_WAIT};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Which link holds each record name (lower case, as mDNS compares).
#[derive(Debug, Default)]
pub struct Owners {
    names: HashMap<String, u64>,
}

impl Owners {
    /// `name` for link `link`: true when it is free or already this
    /// link's; false when another link holds it.
    pub fn claim(&mut self, name: &str, link: u64) -> bool {
        *self.names.entry(name.to_lowercase()).or_insert(link) == link
    }

    /// `name` given up by `link`: true when it was this link's (then it is
    /// free); another link's name is kept.
    pub fn release(&mut self, name: &str, link: u64) -> bool {
        let name = name.to_lowercase();
        if self.names.get(&name) != Some(&link) {
            return false;
        }
        self.names.remove(&name);
        true
    }

    /// Every name `link` held, now free, sorted.
    pub fn release_all(&mut self, link: u64) -> Vec<String> {
        let mut gone: Vec<String> = self
            .names
            .iter()
            .filter(|(_, l)| **l == link)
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
}

/// The link's first frame `first` taken, or why not: it must be a Hello of
/// our [`PROTO`] whose address `held` says a local interface holds (the hub
/// serves this PC's own devices only).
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
    if *proto != PROTO {
        return Err(format!(
            "the link's protocol {proto} is not the hub's {PROTO}: update dstack or dmdns"
        ));
    }
    if !held(*ip) {
        return Err("no interface of this PC holds the device's address".into());
    }
    Ok(Admitted {
        ip: *ip,
        app: app.clone(),
        version: version.clone(),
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

/// The hub's state shared by its links.
struct State {
    owners: Mutex<Owners>,
    /// Each live link's stream (a clone), so the hub's drop can close it.
    links: Mutex<HashMap<u64, TcpStream>>,
    next: AtomicU64,
    held: fn(Ipv4Addr) -> bool,
    stop: AtomicBool,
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
    /// production), each device address checked by [`held_locally`].
    pub fn start(listener: TcpListener) -> io::Result<Hub> {
        Hub::start_held(listener, held_locally)
    }

    /// [`Hub::start`] with the local-address check `held` (tests).
    pub fn start_held(listener: TcpListener, held: fn(Ipv4Addr) -> bool) -> io::Result<Hub> {
        let addr = listener.local_addr()?;
        let state = Arc::new(State {
            owners: Mutex::default(),
            links: Mutex::default(),
            next: AtomicU64::new(1),
            held,
            stop: AtomicBool::new(false),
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

    /// The links now.
    pub fn links(&self) -> usize {
        lock(&self.state.links).len()
    }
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
        let deadline = Instant::now() + Duration::from_secs(5);
        while !lock(&self.state.links).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The accept loop: a thread per link, at most [`MAX_LINKS`] (past it the
/// connection is refused with a reason).
fn accept_links(listener: &TcpListener, state: &Arc<State>) {
    for stream in listener.incoming() {
        if state.stop.load(Ordering::SeqCst) {
            return;
        }
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                warn!(error = %e, "mDNS hub: a link not accepted");
                continue;
            }
        };
        if lock(&state.links).len() >= MAX_LINKS {
            refuse(
                &stream,
                &format!("the hub serves at most {MAX_LINKS} links"),
            );
            continue;
        }
        let id = state.next.fetch_add(1, Ordering::Relaxed);
        let Ok(clone) = stream.try_clone() else {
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

/// Sends `why` as the link's refusal and closes it.
fn refuse(stream: &TcpStream, why: &str) {
    let mut s = stream;
    let _sent = send(&mut s, &ToDevice::Refused { why: why.into() });
    let _closed = stream.shutdown(Shutdown::Both);
}

/// One frame to the device.
fn send(w: &mut impl Write, msg: &ToDevice) -> io::Result<()> {
    let frame = msg
        .encode()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    write_frame(w, &frame)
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
    forward: Option<Forward>,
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
        .and_then(|()| stream.try_clone());
    let writer = match set {
        Ok(w) => Arc::new(Mutex::new(w)),
        Err(e) => {
            warn!(error = %e, "mDNS hub: a link's socket not set up");
            return;
        }
    };
    let mut frames = Frames::default();
    let device = match next_frame(&mut stream, &mut frames).and_then(|f| admit(&f, state.held)) {
        Ok(d) => d,
        Err(why) => {
            warn!(why, "mDNS hub: a link refused");
            refuse(&stream, &why);
            return;
        }
    };
    let mdns = match Mdns::shared(device.ip) {
        Ok(m) => m,
        Err(e) => {
            warn!(error = %e, app = device.app, "mDNS hub: no daemon for a link");
            refuse(&stream, &format!("the hub's mDNS daemon: {e}"));
            return;
        }
    };
    let welcome = ToDevice::Welcome {
        proto: PROTO,
        version: env!("CARGO_PKG_VERSION").into(),
    };
    if send(&mut *lock(&writer), &welcome).is_err() {
        return;
    }
    info!(
        app = device.app,
        version = device.version,
        "mDNS hub: a device linked"
    );
    let mut link = Link {
        state,
        id,
        device,
        mdns,
        writer,
        owned: BTreeSet::new(),
        forward: None,
    };
    let why = loop {
        match next_frame(&mut stream, &mut frames) {
            Ok(msg) => link.handle(msg),
            Err(why) => break why,
        }
    };
    link.close(&why);
}

impl Link<'_> {
    fn reply(&self, msg: &ToDevice) {
        if let Err(e) = send(&mut *lock(&self.writer), msg) {
            // The read side ends the link on the same socket's failure.
            warn!(error = %e, app = self.device.app, "mDNS hub: a reply not sent");
        }
    }

    fn refused(&self, why: String) {
        warn!(
            app = self.device.app,
            why, "mDNS hub: a link's frame refused"
        );
        self.reply(&ToDevice::Refused { why });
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
        if !lock(&self.state.owners).claim(&name, self.id) {
            return self.refused("a record another link announces".into());
        }
        let daemon = self.mdns.daemon();
        match retried(AGAIN_TRIES, || daemon.register(info.clone())).0 {
            Ok(()) => {
                self.owned.insert(name);
            }
            Err(e) => {
                if !self.owned.contains(&name) {
                    lock(&self.state.owners).release(&name, self.id);
                }
                self.refused(format!("the daemon refused a record: {e}"));
            }
        }
    }

    fn unregister(&mut self, fullname: &str) {
        let name = fullname.to_lowercase();
        if !self.owned.remove(&name) {
            return self.refused("a withdrawal of a record this link does not hold".into());
        }
        lock(&self.state.owners).release(&name, self.id);
        let daemon = self.mdns.daemon();
        if let Err(e) = retried(AGAIN_TRIES, || daemon.unregister(&name)).0 {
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
                    let mut w = lock(&writer);
                    if send(&mut *w, &ToDevice::Heard(d)).is_err() {
                        // A device that reads nothing for the write's wait:
                        // its link ends (a frame may be cut, so never go on).
                        let _closed = w.shutdown(Shutdown::Both);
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
        let names = lock(&self.state.owners).release_all(self.id);
        let daemon = self.mdns.daemon();
        let failed = names
            .iter()
            .filter(|n| retried(AGAIN_TRIES, || daemon.unregister(n)).0.is_err())
            .count();
        let _closed = lock(&self.writer).shutdown(Shutdown::Both);
        info!(
            app = self.device.app,
            why,
            withdrawn = names.len() - failed,
            failed,
            "mDNS hub: a device link ended; its records withdrawn"
        );
    }
}
