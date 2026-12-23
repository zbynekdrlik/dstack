// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The hub's query relay (dstack #612): a linked device's lookups (the
//! direct instance queries of `subscribe::instance`, discovery's sweeps,
//! `dstack-far`'s name check) leave from the hub's process, never from the
//! app's, so the Dante-leg group can allow UDP 5353 on the leg to `dmdns`
//! alone.
//!
//! - **What it sends** ([`check_query`]): a standard DNS query of at most
//!   [`MAX_QUERY`] bytes and [`MAX_QUESTIONS`] questions, class IN, no
//!   QU bit, no record in any section, each question one the stack asks
//!   today: PTR of one of our four `_netaudio-*` service types (the
//!   sweep), SRV or TXT of an instance under one of them (the direct
//!   queries), A of a host under `.local` (the SRV target's address) that
//!   an SRV the hub saw lately names ([`Targets`]: in an answer it routed,
//!   or in a datagram its daemon heard, within [`TARGET_KEEP`]). Any other
//!   datagram is refused ([`Refusal`]), so the relay is no way out for
//!   another program's mDNS (NDI's, the bypass the firewall rule closes),
//!   nor a way to ask the network any `.local` name.
//! - **How much** ([`Rate`]): at most [`QUERY_RATE`] queries a second a
//!   link, [`QUERY_BURST`] at once (at most 100 x 540 bytes a second a
//!   link: one app cannot turn the hub into a flood). One query thread
//!   sends at most one query per `subscribe::instance::PACE` (20 ms, 50 a
//!   second); a process can run more than two (its channels', its ARC
//!   directory's, a discovery's records', a name check), but only at a
//!   start or a burst of new names do they run at full pace, and after it
//!   each re-asks a name once a minute. A refusal only delays a lookup:
//!   it counts as a failed send and the table asks again on its own
//!   schedule (1, 2, 4, then 10 s).
//! - **DNS ids** ([`Ids`]): each query leaves with an id of the hub's own
//!   (never 0), unique among the address's pending queries, so two links
//!   (two apps) asking with the same id never take each other's answers.
//!   An answer is routed back by that id when its content fits the query
//!   (every question it repeats is one the query asked, RFC 6762 §6.7 has
//!   a legacy unicast answer repeat them and echo the id, as the vendored
//!   daemon does; an answer that repeats none names one of the query's
//!   names in its records), with the asker's own id written back. An
//!   answer whose id routes nowhere (a responder that answers with id 0,
//!   as our own `announce::responder` builds them, or echoes no id) goes
//!   to every link with a pending query that asked a name its records
//!   carry: a device's own socket took any answer that came to it, so a
//!   responder that ignores the id is still read. A query stays pending
//!   for [`ANSWER_WINDOW`]: several devices answer a sweep, each within
//!   half a second.
//! - **The answers**: a query leaves from the address's query socket
//!   (bound to `<address>:0`, ephemeral: a legacy unicast query), so the
//!   responders answer it by unicast to that socket, and the relay hands
//!   each answer to the asking link only ([`super::wire::ToDevice::Answer`],
//!   through the link's own bounded outbox and thread, so a device that
//!   reads nothing holds no other link's answers). A multicast answer
//!   (a responder that also multicasts, an announcement) is heard on the
//!   daemon's 5353 socket and reaches the devices as before, through the
//!   heard datagrams every listening link gets ([`super::wire::ToHub::Listen`]);
//!   the relay does not route those: a device's own query socket, bound
//!   to its address and joined to no group, never heard them either.
//!
//! Logs carry counts and reasons, never a name or an address.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use simple_dns::{CLASS, OPCODE, Packet, PacketFlag, QCLASS, QTYPE, TYPE};
use tracing::{info, warn};

use super::super::mdns::Listener;
use super::wire::ToDevice;
use crate::info::sendwatch::SendWatch;
use crate::membership::{Lister, SEND_IF, send_on};
use crate::winsock::ClonePrivate as _;

/// The longest query relayed. simple-dns 0.12 compresses no name, so the
/// stack's longest query, an instance's SRV and TXT of a 253-byte name (255
/// bytes on the wire, DNS's most), is 12 + 2 x (255 + 4) = 530 bytes (pinned by a
/// test).
pub const MAX_QUERY: usize = 540;
/// Questions a query holds at most (the sweep asks three).
pub const MAX_QUESTIONS: usize = 4;
/// Queries a link may send a second, sustained (see the module).
pub const QUERY_RATE: u64 = 100;
/// Queries a link may send at once.
pub const QUERY_BURST: u64 = 200;
/// How long a relayed query's answers are routed back.
pub const ANSWER_WINDOW: Duration = Duration::from_secs(2);
/// Queries pending on one address at most. A link has at most
/// [`QUERY_BURST`] + [`QUERY_RATE`] x 2 s = 400 pending in an
/// [`ANSWER_WINDOW`], so all [`super::MAX_LINKS`] (32) have at most 12800:
/// it is never reached by links within their rate, and the 16-bit id
/// space is never run through.
pub const MAX_PENDING: usize = 16_384;
/// How long an SRV's target stays one whose A may be asked
/// ([`Targets`]): past a record's 120 s use and its re-asks.
pub const TARGET_KEEP: Duration = Duration::from_secs(600);
/// SRV targets kept at most (the oldest go first).
pub const MAX_TARGETS: usize = 4096;
/// The first wait after the address's query socket could not be opened,
/// doubled after each failure up to [`RELAY_RETRY_MAX`] ([`Retry`]).
pub const RELAY_RETRY: Duration = Duration::from_secs(1);
/// The longest wait between two tries to open the query socket.
pub const RELAY_RETRY_MAX: Duration = Duration::from_secs(60);
/// Answers waiting for one link's thread at most; more are dropped and
/// counted (the device reads nothing).
pub const OUTBOX: usize = 256;
/// The relay socket's read wait (its thread looks at its watch this often).
const READ_WAIT: Duration = Duration::from_millis(100);

/// Our four service types as compared (lower case, no dot at the end).
const SERVICES: [&str; 4] = [
    "_netaudio-arc._udp.local",
    "_netaudio-cmc._udp.local",
    "_netaudio-chan._udp.local",
    "_netaudio-dbc._udp.local",
];

/// Why a query was not relayed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Refusal {
    /// Longer than [`MAX_QUERY`].
    Size,
    /// No DNS datagram.
    Malformed,
    /// A response, or an opcode other than a standard query.
    NotQuery,
    /// A record in the answer, authority or additional section.
    Records,
    /// No question, or more than [`MAX_QUESTIONS`].
    Questions,
    /// A question the stack never asks (another type, name, class, or the
    /// QU bit).
    Question,
    /// An A question for a host no SRV the hub saw lately names
    /// ([`Targets`]).
    Host,
    /// Past the link's rate ([`Rate`]).
    Rate,
    /// [`MAX_PENDING`] queries pending on the address.
    Busy,
    /// The hub's query socket could not send it (or not be opened).
    Unsent,
}

impl Refusal {
    /// Every reason, in the counters' order.
    pub const ALL: [Refusal; 10] = [
        Refusal::Size,
        Refusal::Malformed,
        Refusal::NotQuery,
        Refusal::Records,
        Refusal::Questions,
        Refusal::Question,
        Refusal::Host,
        Refusal::Rate,
        Refusal::Busy,
        Refusal::Unsent,
    ];

    /// Its word in the logs and counters.
    pub fn word(self) -> &'static str {
        match self {
            Refusal::Size => "size",
            Refusal::Malformed => "malformed",
            Refusal::NotQuery => "not_query",
            Refusal::Records => "records",
            Refusal::Questions => "questions",
            Refusal::Question => "question",
            Refusal::Host => "host",
            Refusal::Rate => "rate",
            Refusal::Busy => "busy",
            Refusal::Unsent => "unsent",
        }
    }

    fn index(self) -> usize {
        Refusal::ALL.iter().position(|r| *r == self).unwrap_or(0)
    }
}

/// A question as compared: its name (lower case, no dot at the end) and
/// its type's number.
pub type Asked = (String, u16);

/// A name as compared.
fn key(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// Whether `name` (as compared) ends with `.<suffix>` and has a label
/// before it.
fn under(name: &str, suffix: &str) -> bool {
    name.strip_suffix(suffix)
        .and_then(|head| head.strip_suffix('.'))
        .is_some_and(|head| !head.is_empty())
}

/// Whether a question of type `ty` for `name` (as compared) is one the
/// stack asks: PTR of our service types, SRV or TXT of an instance under
/// one, A of a host under `.local` (no label of it a service's `_`).
pub fn allowed(name: &str, ty: TYPE) -> bool {
    match ty {
        TYPE::PTR => SERVICES.contains(&name),
        TYPE::SRV | TYPE::TXT => SERVICES.iter().any(|s| under(name, s)),
        TYPE::A => under(name, "local") && !name.split('.').any(|l| l.starts_with('_')),
        _ => false,
    }
}

/// The questions of query `dns` when the relay may send it, else why not
/// (see the module).
pub fn check_query(dns: &[u8]) -> Result<Vec<Asked>, Refusal> {
    if dns.len() > MAX_QUERY {
        return Err(Refusal::Size);
    }
    let p = Packet::parse(dns).map_err(|_| Refusal::Malformed)?;
    if p.has_flags(PacketFlag::RESPONSE) || p.opcode() != OPCODE::StandardQuery {
        return Err(Refusal::NotQuery);
    }
    if !p.answers.is_empty()
        || !p.name_servers.is_empty()
        || !p.additional_records.is_empty()
        || p.opt().is_some()
    {
        return Err(Refusal::Records);
    }
    if p.questions.is_empty() || p.questions.len() > MAX_QUESTIONS {
        return Err(Refusal::Questions);
    }
    p.questions
        .iter()
        .map(|q| {
            let name = key(&q.qname.to_string());
            let QTYPE::TYPE(ty) = q.qtype else {
                return Err(Refusal::Question);
            };
            let ours =
                q.qclass == QCLASS::CLASS(CLASS::IN) && !q.unicast_response && allowed(&name, ty);
            if ours {
                Ok((name, u16::from(ty)))
            } else {
                Err(Refusal::Question)
            }
        })
        .collect()
}

/// What routes an answer: its DNS id, the questions it repeats and the
/// names its records carry (as compared).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answered {
    pub id: u16,
    pub asked: Vec<Asked>,
    pub names: Vec<String>,
}

/// What routes the answer `dns`; `None` for a datagram that is no DNS
/// response.
pub fn answer_of(dns: &[u8]) -> Option<Answered> {
    let p = Packet::parse(dns).ok()?;
    if !p.has_flags(PacketFlag::RESPONSE) {
        return None;
    }
    let asked = p
        .questions
        .iter()
        .map(|q| {
            let ty = match q.qtype {
                QTYPE::TYPE(t) => u16::from(t),
                _ => 0,
            };
            (key(&q.qname.to_string()), ty)
        })
        .collect();
    let mut names: Vec<String> = p
        .answers
        .iter()
        .chain(&p.additional_records)
        .map(|rr| key(&rr.name.to_string()))
        .collect();
    names.sort();
    names.dedup();
    Some(Answered {
        id: p.id(),
        asked,
        names,
    })
}

/// `dns` with the DNS id `id` (its first two bytes).
pub fn with_id(dns: &[u8], id: u16) -> Vec<u8> {
    let mut out = dns.to_vec();
    if let Some(head) = out.get_mut(..2) {
        head.copy_from_slice(&id.to_be_bytes());
    }
    out
}

/// The SRV targets the hub saw lately (see the module), on times in ns:
/// the hosts whose A a link may ask.
#[derive(Debug, Default)]
pub struct Targets {
    seen: HashMap<String, u64>,
}

impl Targets {
    /// Every SRV target datagram `dns` carries (answers and additional
    /// records), seen at `now`; at most [`MAX_TARGETS`] kept, the oldest
    /// dropped first.
    pub fn learn(&mut self, dns: &[u8], now: u64) {
        let Ok(p) = Packet::parse(dns) else {
            return;
        };
        let mut added = false;
        for rr in p.answers.iter().chain(&p.additional_records) {
            if let simple_dns::rdata::RData::SRV(srv) = &rr.rdata {
                self.seen.insert(key(&srv.target.to_string()), now);
                added = true;
            }
        }
        if !added || self.seen.len() <= MAX_TARGETS {
            return;
        }
        let keep = ns(TARGET_KEEP);
        self.seen.retain(|_, at| now.saturating_sub(*at) < keep);
        while self.seen.len() > MAX_TARGETS {
            let Some(oldest) = self
                .seen
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(n, _)| n.clone())
            else {
                return;
            };
            self.seen.remove(&oldest);
        }
    }

    /// Whether `host` (as compared) was an SRV's target within
    /// [`TARGET_KEEP`] of `now`.
    pub fn knows(&self, host: &str, now: u64) -> bool {
        self.seen
            .get(host)
            .is_some_and(|at| now.saturating_sub(*at) < ns(TARGET_KEEP))
    }

    /// Whether every A question of `asked` is for a known target at `now`.
    pub fn allow(&self, asked: &[Asked], now: u64) -> bool {
        let a = u16::from(TYPE::A);
        asked
            .iter()
            .filter(|(_, ty)| *ty == a)
            .all(|(host, _)| self.knows(host, now))
    }
}

/// A link's tries to open its address's query socket, on times in ns: after
/// a failure the next try waits [`RELAY_RETRY`], doubled each failure up to
/// [`RELAY_RETRY_MAX`] (a socket that cannot be bound is not bound again
/// for every query).
#[derive(Debug, Default)]
pub struct Retry {
    failures: u32,
    next: u64,
}

impl Retry {
    /// Whether a try may be made at `now`.
    pub fn due(&self, now: u64) -> bool {
        now >= self.next
    }

    /// A try failed at `now`: the failures so far.
    pub fn failed(&mut self, now: u64) -> u32 {
        self.failures = self.failures.saturating_add(1);
        self.next = now.saturating_add(ns(retry_wait(self.failures)));
        self.failures
    }

    /// A try worked: the next failure waits the first wait again.
    pub fn worked(&mut self) {
        *self = Retry::default();
    }
}

/// The wait after `failures` failed tries in a row (at least 1).
pub fn retry_wait(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    RELAY_RETRY
        .saturating_mul(1 << doublings)
        .min(RELAY_RETRY_MAX)
}

/// A link's query rate (a generic cell rate: [`QUERY_RATE`] a second,
/// [`QUERY_BURST`] at once), on times in ns.
#[derive(Debug, Default)]
pub struct Rate {
    /// When the next query would find the bucket full again.
    due: u64,
}

impl Rate {
    const STEP: u64 = 1_000_000_000 / QUERY_RATE;

    /// Whether a query at `now` may go (then it is counted).
    pub fn allow(&mut self, now: u64) -> bool {
        let due = self.due.max(now);
        if due - now > Self::STEP * (QUERY_BURST - 1) {
            return false;
        }
        self.due = due + Self::STEP;
        true
    }
}

/// Where an answer goes: the link, its asker's tag and the asker's own DNS
/// id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    pub link: u64,
    pub tag: u32,
    pub id: u16,
}

#[derive(Debug)]
struct Pending {
    route: Route,
    asked: Vec<Asked>,
    until: u64,
}

/// The address's pending queries by the hub's DNS id (see the module), on
/// times in ns.
#[derive(Debug, Default)]
pub struct Ids {
    pending: HashMap<u16, Pending>,
    /// Ids in the order they end (each pending query's end is its send
    /// plus [`ANSWER_WINDOW`]: the order they were given).
    ends: VecDeque<(u64, u16)>,
    next: u16,
}

fn ns(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

impl Ids {
    /// A hub id for the query `route` names (its questions `asked`) at
    /// `now`, unique among those pending and never 0 (the id of an answer
    /// that echoes none); `None` past [`MAX_PENDING`].
    pub fn assign(&mut self, route: Route, asked: Vec<Asked>, now: u64) -> Option<u16> {
        self.expire(now);
        if self.pending.len() >= MAX_PENDING {
            return None;
        }
        let mut id = self.next;
        while id == 0 || self.pending.contains_key(&id) {
            id = id.wrapping_add(1);
        }
        self.next = id.wrapping_add(1);
        let until = now.saturating_add(ns(ANSWER_WINDOW));
        self.pending.insert(
            id,
            Pending {
                route,
                asked,
                until,
            },
        );
        self.ends.push_back((until, id));
        Some(id)
    }

    /// Where the answer `a` goes at `now` (see the module): the pending
    /// query of its id when its content fits that query, else every pending
    /// query (one a link's asker) that asked a name its records carry. The
    /// queries stay pending for further answers.
    pub fn route(&mut self, a: &Answered, now: u64) -> Vec<Route> {
        self.expire(now);
        let names_one = |p: &Pending| p.asked.iter().any(|(n, _)| a.names.contains(n));
        if let Some(p) = self.pending.get(&a.id) {
            let fits = if a.asked.is_empty() {
                names_one(p)
            } else {
                a.asked.iter().all(|q| p.asked.contains(q))
            };
            if fits {
                return vec![p.route];
            }
        }
        let mut out: Vec<Route> = Vec::new();
        let mut by_id: Vec<(&u16, &Pending)> = self.pending.iter().collect();
        by_id.sort_by_key(|(id, _)| **id);
        for (_, p) in by_id {
            let asker_has_one = out
                .iter()
                .any(|r| r.link == p.route.link && r.tag == p.route.tag);
            if !asker_has_one && names_one(p) {
                out.push(p.route);
            }
        }
        out
    }

    /// Every query of `link` forgotten (its end).
    pub fn forget_link(&mut self, link: u64) {
        self.pending.retain(|_, p| p.route.link != link);
    }

    /// The queries pending now.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    fn expire(&mut self, now: u64) {
        while let Some(&(until, id)) = self.ends.front() {
            if until > now {
                return;
            }
            self.ends.pop_front();
            if self.pending.get(&id).is_some_and(|p| p.until == until) {
                self.pending.remove(&id);
            }
        }
    }
}

/// One link's relay counters (the hub's status per link, and its end line).
#[derive(Debug, Default)]
pub struct Counts {
    relayed: AtomicU64,
    answers: AtomicU64,
    dropped: AtomicU64,
    refused: [AtomicU64; Refusal::ALL.len()],
    /// Every refusal (warned at each power of two).
    refusals: AtomicU64,
}

/// A link's relay counters at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryCounts {
    /// The link's app.
    pub app: String,
    /// Queries sent.
    pub relayed: u64,
    /// Answers handed to the link.
    pub answers: u64,
    /// Answers dropped (the link's outbox full).
    pub dropped: u64,
    /// Queries refused, by [`Refusal::word`] (every reason, 0 included).
    pub refused: Vec<(&'static str, u64)>,
}

impl Counts {
    /// One query sent.
    pub fn relayed(&self) {
        self.relayed.fetch_add(1, Ordering::Relaxed);
    }

    /// One query refused for `why`: the count of all refusals when it is to
    /// be warned about (the 1st, 2nd, 4th, ...).
    pub fn refused(&self, why: Refusal) -> Option<u64> {
        self.refused[why.index()].fetch_add(1, Ordering::Relaxed);
        super::client::counted(&self.refusals)
    }

    /// The counters now, for `app`.
    pub fn read(&self, app: &str) -> QueryCounts {
        let n = |c: &AtomicU64| c.load(Ordering::Relaxed);
        QueryCounts {
            app: app.to_string(),
            relayed: n(&self.relayed),
            answers: n(&self.answers),
            dropped: n(&self.dropped),
            refused: Refusal::ALL
                .iter()
                .map(|r| (r.word(), n(&self.refused[r.index()])))
                .collect(),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A link's place on the relay: its outbox and counters.
struct Outbox {
    tx: SyncSender<ToDevice>,
    counts: Arc<Counts>,
}

/// One address's relay (see the module): its query socket, the pending
/// ids, the links' outboxes. Shared by the address's links; its thread
/// ends once the last of them dropped it.
pub struct Relay {
    to: SocketAddrV4,
    ip: Ipv4Addr,
    sock: UdpSocket,
    origin: Instant,
    ids: Mutex<Ids>,
    /// The SRV targets seen lately (the A questions a link may ask).
    targets: Mutex<Targets>,
    outboxes: Mutex<HashMap<u64, Outbox>>,
    sends: Mutex<SendWatch>,
    /// Datagrams on the query socket routed to no link (no pending id, a
    /// question not asked, no DNS response).
    unrouted: AtomicU64,
}

impl Relay {
    /// The relay of address `ip`, its queries sent to `to` (mDNS's group,
    /// or a test's responder): its socket bound to `<ip>:0` (multicast
    /// sent on `ip`'s interface), its reading thread started; the SRV
    /// targets learnt from its routed answers and from `heard`, the
    /// address's daemon's datagrams.
    pub fn open(ip: Ipv4Addr, to: SocketAddrV4, heard: Option<Listener>) -> io::Result<Arc<Relay>> {
        let sock = UdpSocket::bind(SocketAddrV4::new(ip, 0))?;
        if to.ip().is_multicast() {
            send_on(&sock, ip)?;
        }
        let reader = sock.clone_private()?;
        let relay = Arc::new(Relay {
            to,
            ip,
            sock,
            origin: Instant::now(),
            ids: Mutex::default(),
            targets: Mutex::default(),
            outboxes: Mutex::default(),
            sends: Mutex::default(),
            unrouted: AtomicU64::new(0),
        });
        let weak = Arc::downgrade(&relay);
        std::thread::Builder::new()
            .name("dmdns-relay".into())
            .spawn(move || read_answers(&reader, &weak, heard.as_ref()))?;
        info!("mDNS hub: the query relay's socket opened for an address");
        Ok(relay)
    }

    fn now(&self) -> u64 {
        ns(self.origin.elapsed())
    }

    /// Link `link`'s outbox (its counters `counts`): the answers routed to
    /// it come on the returned receiver.
    pub fn attach(&self, link: u64, counts: Arc<Counts>) -> Receiver<ToDevice> {
        let (tx, rx) = sync_channel(OUTBOX);
        lock(&self.outboxes).insert(link, Outbox { tx, counts });
        rx
    }

    /// Link `link` gone: its outbox closed (its thread ends) and its
    /// pending queries forgotten.
    pub fn detach(&self, link: u64) {
        lock(&self.outboxes).remove(&link);
        lock(&self.ids).forget_link(link);
    }

    /// The queries pending now.
    pub fn pending(&self) -> usize {
        lock(&self.ids).pending()
    }

    /// The datagrams routed to no link so far.
    pub fn unrouted(&self) -> u64 {
        self.unrouted.load(Ordering::Relaxed)
    }

    /// The checked query `dns` (questions `asked`) of `route`'s asker sent
    /// with an id of the hub's own.
    pub fn send(&self, route: Route, dns: &[u8], asked: Vec<Asked>) -> Result<(), Refusal> {
        if !lock(&self.targets).allow(&asked, self.now()) {
            return Err(Refusal::Host);
        }
        let id = lock(&self.ids)
            .assign(route, asked, self.now())
            .ok_or(Refusal::Busy)?;
        let e = match self.sock.send_to(&with_id(dns, id), self.to) {
            Ok(_) => {
                if let Some(failures) = lock(&self.sends).sent() {
                    info!(failures, "mDNS hub: relayed queries go out again");
                }
                return Ok(());
            }
            Err(e) => e,
        };
        let failed = lock(&self.sends).failed(Instant::now(), &e);
        if let Some(r) = &failed.report {
            report(r);
        }
        if failed.recover.is_some() {
            match send_on(&self.sock, self.ip) {
                Ok(()) => info!("mDNS hub: the relay's multicast interface named again"),
                Err(e) => {
                    warn!(error = %e, "mDNS hub: the relay's multicast interface not named again")
                }
            }
        }
        Err(Refusal::Unsent)
    }

    /// One datagram from `from` on the query socket, to its askers.
    fn route(&self, dns: &[u8], from: SocketAddrV4) {
        let routes = answer_of(dns)
            .map(|a| lock(&self.ids).route(&a, self.now()))
            .unwrap_or_default();
        if routes.is_empty() {
            self.unrouted.fetch_add(1, Ordering::Relaxed);
            return;
        }
        lock(&self.targets).learn(dns, self.now());
        for route in routes {
            let outbox = lock(&self.outboxes)
                .get(&route.link)
                .map(|o| (o.tx.clone(), Arc::clone(&o.counts)));
            let Some((tx, counts)) = outbox else {
                continue;
            };
            let answer = ToDevice::Answer {
                tag: route.tag,
                from,
                dns: with_id(dns, route.id),
            };
            match tx.try_send(answer) {
                Ok(()) => counts.answers.fetch_add(1, Ordering::Relaxed),
                Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                    counts.dropped.fetch_add(1, Ordering::Relaxed)
                }
            };
        }
    }
}

/// Failed relay sends, one line a minute at most.
fn report(r: &crate::info::sendwatch::Report) {
    warn!(
        failures = r.failures,
        error = %r.error,
        "mDNS hub: relayed queries could not be sent (counted; one line a minute at most)"
    );
}

/// What the INFO line after an interface change names.
const RELAY_QUERIES: &str = "the mDNS hub's relayed queries";

/// The relay's thread: the answers on its socket routed, its multicast
/// send interface named again after an interface change (dstack #409),
/// until the relay is dropped.
fn read_answers(sock: &UdpSocket, relay: &Weak<Relay>, heard: Option<&Listener>) {
    let mut buf = vec![0u8; 9000];
    let mut lister = Lister::default();
    let Some((ip, multicast)) = relay.upgrade().map(|r| (r.ip, r.to.ip().is_multicast())) else {
        return;
    };
    let mut membership = lister.watch(ip);
    loop {
        let Some(r) = relay.upgrade() else {
            return;
        };
        if multicast {
            membership.keep_as(
                Instant::now(),
                &mut lister.read,
                SEND_IF,
                RELAY_QUERIES,
                || send_on(sock, ip),
            );
        }
        if let Some(rep) = lock(&r.sends).flush(Instant::now()) {
            report(&rep);
        }
        // The SRV targets the daemon heard (announcements, multicast
        // answers, others' answers) since the last look.
        while let Some(d) = heard.and_then(|h| h.recv_timeout(Duration::ZERO).ok()) {
            lock(&r.targets).learn(&d.bytes, r.now());
        }
        match crate::recv::recv_from_within(sock, &mut buf, READ_WAIT) {
            Ok(Some((n, SocketAddr::V4(from)))) => r.route(&buf[..n], from),
            Ok(_) => {}
            // A failed read (Windows reports an ICMP refusal of an earlier
            // send on the next read): never a busy loop.
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}
