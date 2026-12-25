// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A transmitter's channel record read by a direct query of its instance
//! (dstack #1): a wireless mic receiver answered no browse (PTR) query for
//! `_netaudio-chan` or `_netaudio-arc` in any form, but answered a query
//! for its instance `<channel>@<device>._netaudio-chan._udp.local.` at
//! once (dev1, 31.10.2026). Without its record the stack read it through
//! ARC: no latency, the config's fpp.
//!
//! It is also the only way a device reads mDNS (dstack #141): no browse of
//! a whole service. A browse's PTR query makes every Dante device answer
//! with all its records at once, and mdns-sd refreshes each record it
//! learned at 80 % of its TTL, on every host that heard the multicast
//! answer, in the same second (the channel records' TTL is 120 s: a burst
//! every 96 s, which an UltimoX2 receiver read as late packets). A direct
//! query here is a legacy unicast one: the answer comes back to us alone.
//! Audinate devices query this way too. A device's `_netaudio-arc` and
//! `_netaudio-dbc` records are asked the same way ([`Instances::record`]):
//! SRV and the target's A, no TXT needed.
//!
//! - The packets ([`query`], [`host_query`], [`read`]) are built and parsed
//!   with simple-dns: SRV and TXT of the instance, then A of the SRV's
//!   target when the answer carries none. A legacy unicast query (sent
//!   from a port of our own to 224.0.0.251:5353): the answer comes to that
//!   port only, so mdns-sd's own sockets are not involved.
//! - [`Table`] (pure, times in ns): the instances lookups asked for (at
//!   most [`MAX_INSTANCES`]), what each answered, and which to ask now: a
//!   name not answered is asked every [`REQUERY_NS`]; an answer is used for
//!   [`MAX_AGE_NS`] and asked again from half of it while it is looked up.
//! - [`Instances`]: the [`Resolver`] the network resolver asks after the
//!   records and before ARC; its thread ([`Instances::start`]) sends the
//!   queries and reads the answers, on one socket bound to our address, or
//!   through the PC's mDNS hub when a device of the process is linked to
//!   it ([`port::Port`], dstack #612: the hub sends them from its own
//!   query socket, so the app sends no mDNS). A source may multicast its
//!   answer instead, late, or announce itself unasked: queries to mDNS's
//!   group also read the answers the process's mDNS daemon on our address
//!   (or its hub link) hears there (dstack #637).
//!   For queries to mDNS's group it watches our address on the interface
//!   list and names its interface again as the socket's multicast send
//!   interface after a change (dstack #409: Linux keeps the interface
//!   index, and a NIC re-created under a new one failed every query until
//!   the app restarted).
//!
//! Logs carry counts only, never a name or an address.

use std::collections::{BTreeMap, HashMap};
use std::io;
#[cfg(test)]
use std::net::UdpSocket;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use simple_dns::rdata::RData;
use simple_dns::{CLASS, Name, Packet, QCLASS, QTYPE, Question, TYPE};
use tracing::{debug, info, trace, warn};

use super::resolve::{Advertised, Resolver, instance, parse};
use crate::announce::mdns::{self, Listener, Mdns};
use crate::info::sendwatch::{Report, SendWatch};
use crate::membership::{Lister, Membership, SEND_IF, send_on};
#[cfg(test)]
use crate::winsock::ClonePrivate as _;

pub mod port;
use port::{Port, Recv};

/// A name not answered is asked again after this long, once the quick
/// tries ([`QUICK_NS`]) are spent.
pub const REQUERY_NS: u64 = 10_000_000_000;
/// The waits before the second, third and fourth query of a name not
/// answered: a first query at a device's start can be lost among its own
/// announcements (iemmixer's box, 31.10.2026).
pub const QUICK_NS: [u64; 3] = [1_000_000_000, 2_000_000_000, 4_000_000_000];
/// How long after a name is first wanted the network resolver keeps it
/// from ARC while the direct query has no answer yet.
pub const GRACE_NS: u64 = 8_000_000_000;

/// The wait before the next query of a name asked `tries` times without
/// an answer.
pub fn requery_after(tries: u32) -> u64 {
    usize::try_from(tries)
        .ok()
        .and_then(|t| t.checked_sub(1))
        .and_then(|i| QUICK_NS.get(i).copied())
        .unwrap_or(REQUERY_NS)
}
/// An answer is used this long; it is asked again from half of it.
pub const MAX_AGE_NS: u64 = 120_000_000_000;
/// Instances kept at most; a lookup of a further one is not asked.
pub const MAX_INSTANCES: usize = 64;
/// A records an unfinished answer keeps at most.
const MAX_HOSTS: usize = 8;
/// A name no lookup wanted for this long is wanted anew: its queries start
/// again at once (dstack #637).
pub const PAUSE_NS: u64 = 2_000_000_000;
/// The gap between two queries the thread sends: a wireless mic receiver
/// answered no query of a burst of 29 at once (one per subscribed name),
/// and answered when they came spaced (dev1, 31.10.2026).
pub const PACE: Duration = Duration::from_millis(20);
/// The thread's round: queries due are sent, answers read.
pub const ROUND: Duration = Duration::from_millis(250);
/// mDNS's group and port.
pub const MDNS: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);

/// `name` as a DNS name, `None` past DNS's sizes (a label of 63 bytes, a
/// name of 255). Dante names hold spaces and an instance an `@`, which
/// simple-dns's host-name check refuses, so only the sizes are checked.
fn dns_name(name: &str) -> Option<Name<'_>> {
    let name = name.trim_end_matches('.');
    let fits = name.len() < 255 && name.split('.').all(|l| (1..=63).contains(&l.len()));
    fits.then(|| Name::new_unchecked(name))
}

/// A query for `instance`'s SRV and TXT records (a full name, `.local.`
/// at its end), `None` for a name DNS cannot carry.
pub fn query(id: u16, instance: &str) -> Option<Vec<u8>> {
    let name = dns_name(instance)?;
    let mut p = Packet::new_query(id);
    for t in [TYPE::SRV, TYPE::TXT] {
        p.questions.push(Question::new(
            name.clone(),
            QTYPE::TYPE(t),
            QCLASS::CLASS(CLASS::IN),
            false,
        ));
    }
    p.build_bytes_vec().ok()
}

/// A query for `host`'s A record.
pub fn host_query(id: u16, host: &str) -> Option<Vec<u8>> {
    let name = dns_name(host)?;
    let mut p = Packet::new_query(id);
    p.questions.push(Question::new(
        name,
        QTYPE::TYPE(TYPE::A),
        QCLASS::CLASS(CLASS::IN),
        false,
    ));
    p.build_bytes_vec().ok()
}

/// What an answer says about one instance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// The SRV's port and target host (lower case, no dot at the end).
    pub srv: Option<(u16, String)>,
    /// The TXT's `key=value` strings.
    pub txt: Option<HashMap<String, String>>,
    /// Each A record of the datagram: host (lower case) and address.
    pub hosts: Vec<(String, Ipv4Addr)>,
}

/// A name as compared: lower case, no dot at the end.
fn key(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// What datagram `bytes` says about `instance` (and every A record in it);
/// `None` for a datagram that is no DNS answer. A query is none either: its
/// answer section holds the asker's known answers, which may be partial or
/// old (dstack #141).
pub fn read(bytes: &[u8], instance: &str) -> Option<Found> {
    Some(said(&answer_packet(bytes)?, instance))
}

/// Datagram `bytes` as a DNS answer.
fn answer_packet(bytes: &[u8]) -> Option<Packet<'_>> {
    let packet = Packet::parse(bytes).ok()?;
    if !packet.has_flags(simple_dns::PacketFlag::RESPONSE) {
        return None;
    }
    Some(packet)
}

/// What the answer `packet` says about `instance`. A record of TTL 0 is a
/// goodbye and says nothing (dstack #637: the group's traffic is read too,
/// and a renamed channel's old name is withdrawn there).
fn said(packet: &Packet<'_>, instance: &str) -> Found {
    let want = key(instance);
    let mut found = Found::default();
    let records = packet.answers.iter().chain(&packet.additional_records);
    for rr in records.filter(|rr| rr.ttl > 0) {
        let name = key(&rr.name.to_string());
        match &rr.rdata {
            RData::SRV(srv) if name == want => {
                found.srv = Some((srv.port, key(&srv.target.to_string())));
            }
            RData::TXT(txt) if name == want => {
                found.txt = Some(
                    txt.attributes()
                        .into_iter()
                        .map(|(k, v)| (k, v.unwrap_or_default()))
                        .collect(),
                );
            }
            RData::A(a) => found.hosts.push((name, Ipv4Addr::from(a.address))),
            _ => {}
        }
    }
    found
}

/// A device's record of a service other than the channels' (its
/// `_netaudio-arc`, `_netaudio-dbc` or `_netaudio-cmc`): the SRV's port,
/// every address the answer gave the SRV's target, and the TXT strings
/// when the answer had them (empty otherwise).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Srv {
    pub port: u16,
    pub ips: Vec<Ipv4Addr>,
    pub txt: HashMap<String, String>,
}

/// The suffix of a channel record's instance name (lower case, no dot at
/// the end); any other name is a plain record ([`Srv`]).
const CHAN_SUFFIX: &str = "._netaudio-chan._udp.local";

/// Whether `name` (as compared, [`key`]) is a channel record's instance.
fn is_channel(name: &str) -> bool {
    name.ends_with(CHAN_SUFFIX)
}

/// One instance's state.
#[derive(Debug, Clone, Default)]
struct Entry {
    /// What it answered so far (SRV, TXT, its host's address).
    found: Found,
    /// The channel record, once complete, and when.
    advert: Option<(Advertised, u64)>,
    /// A plain record, once complete, and when.
    srv: Option<(Srv, u64)>,
    /// A plain record's addresses and when each was last answered: one
    /// answered within [`MAX_AGE_NS`] stays among its addresses (dstack
    /// #141: a datagram that carries only some of them changes nothing).
    ips_seen: BTreeMap<Ipv4Addr, u64>,
    /// A plain record's TXT as last answered: an answer without TXT keeps
    /// it.
    txt_kept: HashMap<String, String>,
    /// When its last query went out.
    asked: Option<u64>,
    /// Queries since its last answer.
    tries: u32,
    /// When a lookup first wanted it.
    first: u64,
    /// When a lookup last wanted it.
    wanted: u64,
}

impl Entry {
    /// When it was last answered in full.
    fn done(&self) -> Option<u64> {
        let advert = self.advert.as_ref().map(|&(_, at)| at);
        advert.or(self.srv.as_ref().map(|&(_, at)| at))
    }

    /// Whether its record may be used at `now`.
    fn fresh(&self, now: u64) -> bool {
        self.done()
            .is_some_and(|at| now.saturating_sub(at) < MAX_AGE_NS)
    }
}

/// What a channel's direct query knows at one moment ([`Table::direct`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direct {
    /// Its record, fresh.
    Found(Advertised),
    /// No record yet, and its query may still answer: within [`GRACE_NS`]
    /// of its first lookup, while the queries run.
    Waiting,
    /// No record, and none is awaited: past its grace, or not queried.
    Missing,
}

/// What the thread is to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// SRV and TXT of the instance.
    Instance(String),
    /// A of the instance's target host.
    Host(String, String),
}

/// The instances and their answers (see the module).
#[derive(Debug)]
pub struct Table {
    entries: BTreeMap<String, Entry>,
    /// Instances kept at most.
    max: usize,
}

impl Default for Table {
    fn default() -> Self {
        Self::with_max(MAX_INSTANCES)
    }
}

impl Table {
    /// A table of at most `max` instances.
    pub fn with_max(max: usize) -> Self {
        Table {
            entries: BTreeMap::new(),
            max,
        }
    }

    /// Forgets `name` (a full instance name) and what it answered: a
    /// device's goodbye.
    pub fn forget(&mut self, name: &str) {
        self.entries.remove(&key(name));
    }

    /// The record of `tx_channel` on `tx_device` if one is fresh at `now`;
    /// otherwise the instance is wanted (and asked when due).
    pub fn lookup(&mut self, tx_device: &str, tx_channel: &str, now: u64) -> Option<Advertised> {
        self.want(&instance(tx_device, tx_channel), now)?
            .advert
            .filter(|&(_, at)| now.saturating_sub(at) < MAX_AGE_NS)
            .map(|(a, _)| a)
    }

    /// The plain record `name` (a full instance name, such as
    /// `<device>._netaudio-arc._udp.local.`) if one is fresh at `now`;
    /// otherwise it is wanted (and asked when due).
    pub fn record(&mut self, name: &str, now: u64) -> Option<Srv> {
        self.want(name, now)?
            .srv
            .as_ref()
            .filter(|(_, at)| now.saturating_sub(*at) < MAX_AGE_NS)
            .map(|(r, _)| r.clone())
    }

    /// `name`'s entry, made if there is room, marked wanted at `now`.
    fn want(&mut self, name: &str, now: u64) -> Option<&Entry> {
        let name = key(name);
        if self.entries.len() >= self.max && !self.entries.contains_key(&name) {
            // One no lookup wants any more is never asked: its place is free.
            self.entries
                .retain(|_, e| now.saturating_sub(e.wanted) < MAX_AGE_NS);
            if self.entries.len() >= self.max {
                return None;
            }
        }
        let channel = is_channel(&name);
        let entry = self.entries.entry(name).or_insert_with(|| Entry {
            first: now,
            ..Entry::default()
        });
        // Wanted anew: the quick tries again, never the rest of the last
        // spell's long wait (dstack #637). Its grace is not begun again, so a
        // source that never answers goes straight to ARC. A channel's only:
        // the driver looks one up every tick, so a pause is a real one, while
        // a plain record has readers that come every 30 s.
        if channel && now.saturating_sub(entry.wanted) >= PAUSE_NS && !entry.fresh(now) {
            entry.asked = None;
            entry.tries = 0;
        }
        entry.wanted = now;
        Some(entry)
    }

    /// Whether the instance of `tx_channel` on `tx_device` is still being
    /// asked for at `now` with no answer yet, within [`GRACE_NS`] of its
    /// first lookup (the network resolver keeps it from ARC meanwhile).
    pub fn young(&self, tx_device: &str, tx_channel: &str, now: u64) -> bool {
        self.entries
            .get(&key(&instance(tx_device, tx_channel)))
            .is_some_and(|e| e.advert.is_none() && now.saturating_sub(e.first) < GRACE_NS)
    }

    /// What the direct query of `tx_channel` on `tx_device` knows at `now`,
    /// read once: its fresh record ([`Table::lookup`], the instance wanted
    /// as there), else whether it is still [`Table::young`]. Never two
    /// reads: an answer between them would leave a channel neither found
    /// nor waiting (dstack #269).
    pub fn direct(&mut self, tx_device: &str, tx_channel: &str, now: u64) -> Direct {
        match self.lookup(tx_device, tx_channel, now) {
            Some(a) => Direct::Found(a),
            None if self.young(tx_device, tx_channel, now) => Direct::Waiting,
            None => Direct::Missing,
        }
    }

    /// The queries due at `now` (each counted as asked): an instance wanted
    /// within [`MAX_AGE_NS`] and not answered for [`REQUERY_NS`], or
    /// answered more than half of [`MAX_AGE_NS`] ago; the A of a target an
    /// answer left without an address.
    pub fn due(&mut self, now: u64) -> Vec<Ask> {
        let mut out = Vec::new();
        for (name, e) in &mut self.entries {
            if now.saturating_sub(e.wanted) >= MAX_AGE_NS {
                continue;
            }
            let stale = e
                .done()
                .is_none_or(|at| now.saturating_sub(at) >= MAX_AGE_NS / 2);
            let wait = if e.fresh(now) {
                REQUERY_NS
            } else {
                requery_after(e.tries)
            };
            let waited = e.asked.is_none_or(|t| now.saturating_sub(t) >= wait);
            if !(stale && waited) {
                continue;
            }
            e.asked = Some(now);
            e.tries = e.tries.saturating_add(1);
            let answered = e.found.txt.is_some() || !is_channel(name);
            match &e.found.srv {
                // SRV (and TXT) in hand, not the target's address: ask for
                // it, a refresh too (dstack #141: asking the instance again
                // let the record age out). Every fourth try asks the
                // instance all the same: a hub passes an address query only
                // for a host whose SRV it heard, and one that came up after
                // our SRV did not (dstack #612).
                Some((_, host))
                    if answered
                        && e.tries % 4 != 0
                        && !e.found.hosts.iter().any(|(h, _)| h == host) =>
                {
                    out.push(Ask::Host(name.clone(), host.clone()));
                }
                _ => out.push(Ask::Instance(name.clone())),
            }
        }
        out
    }

    /// Takes datagram `bytes` at `now`: every wanted instance it answers is
    /// updated, and complete once SRV, TXT and its host's address are known
    /// and the TXT reads as a channel record (a plain record: once SRV and
    /// its host's addresses are). The number completed.
    pub fn answer(&mut self, bytes: &[u8], now: u64) -> usize {
        let mut completed = 0;
        let Some(packet) = answer_packet(bytes) else {
            return 0;
        };
        for (name, e) in &mut self.entries {
            let found = said(&packet, name);
            if found.srv.is_some() {
                e.found.srv = found.srv;
            }
            if found.txt.is_some() {
                e.found.txt = found.txt;
            }
            // Once the target is known only its addresses count (the group's
            // traffic holds every host's, dstack #637), and this answer's own
            // replace those heard before it, which carry no time.
            if let Some((_, host)) = &e.found.srv {
                if found.hosts.iter().any(|(h, _)| h == host) {
                    e.found.hosts.clear();
                }
                e.found.hosts.extend(found.hosts);
                e.found.hosts.retain(|(h, _)| h == host);
            } else {
                e.found.hosts.extend(found.hosts);
            }
            // The latest few addresses only (an answer's own A records).
            let extra = e.found.hosts.len().saturating_sub(MAX_HOSTS);
            e.found.hosts.drain(..extra);
            if !is_channel(name) {
                let Some((port, host)) = &e.found.srv else {
                    continue;
                };
                let fresh: Vec<Ipv4Addr> = e
                    .found
                    .hosts
                    .iter()
                    .filter(|(h, _)| h == host)
                    .map(|&(_, ip)| ip)
                    .collect();
                if fresh.is_empty() {
                    continue;
                }
                for ip in fresh {
                    e.ips_seen.insert(ip, now);
                }
                e.ips_seen
                    .retain(|_, seen| now.saturating_sub(*seen) < MAX_AGE_NS);
                if let Some(txt) = e.found.txt.take() {
                    e.txt_kept = txt;
                }
                debug!("a device's record read by a direct instance query");
                e.srv = Some((
                    Srv {
                        port: *port,
                        ips: e.ips_seen.keys().copied().collect(),
                        txt: e.txt_kept.clone(),
                    },
                    now,
                ));
                e.found = Found::default();
                e.tries = 0;
                completed += 1;
                continue;
            }
            let (Some((port, host)), Some(txt)) = (&e.found.srv, &e.found.txt) else {
                continue;
            };
            let Some(&(_, ip)) = e.found.hosts.iter().rev().find(|(h, _)| h == host) else {
                continue;
            };
            match parse(
                |k| txt.get(k).map(String::as_str),
                SocketAddrV4::new(ip, *port),
            ) {
                Ok(a) => {
                    info!("a channel record read by a direct instance query");
                    e.advert = Some((a, now));
                    e.found = Found::default();
                    e.tries = 0;
                    completed += 1;
                }
                Err(err) => debug!(%err, "instance answer: not a channel record"),
            }
        }
        completed
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The resolver's and its thread's time, ns: since its start, or a test's.
#[derive(Debug, Clone)]
enum Clock {
    Real(Instant),
    #[cfg(test)]
    Fake(Arc<std::sync::atomic::AtomicU64>),
}

impl Clock {
    fn now(&self) -> u64 {
        match self {
            Clock::Real(base) => u64::try_from(base.elapsed().as_nanos()).unwrap_or(u64::MAX),
            #[cfg(test)]
            Clock::Fake(t) => t.load(Ordering::Relaxed),
        }
    }
}

/// The direct instance queries of a device (see the module).
#[derive(Debug)]
pub struct Instances {
    table: Arc<Mutex<Table>>,
    stop: Arc<AtomicBool>,
    asked: AtomicBool,
    /// Its start was tried (once, whatever came of it).
    tried: bool,
    thread: Option<JoinHandle<()>>,
    clock: Clock,
    /// The thread's failed sends ([`Instances::send_errors`]).
    send_errors: Arc<AtomicU64>,
    /// Its queries go through the PC's mDNS hub ([`Instances::via_hub`]).
    via_hub: bool,
    /// The thread's socket, for a test to read its options.
    #[cfg(test)]
    sock: Option<UdpSocket>,
}

impl Instances {
    pub fn new() -> Self {
        Self::with_max(MAX_INSTANCES)
    }

    /// A resolver that keeps at most `max` instances (a network listing
    /// asks three records of every device, [`crate::discover`]).
    pub fn with_max(max: usize) -> Self {
        Self {
            table: Arc::new(Mutex::new(Table::with_max(max))),
            stop: Arc::default(),
            asked: AtomicBool::new(false),
            tried: false,
            thread: None,
            clock: Clock::Real(Instant::now()),
            send_errors: Arc::default(),
            via_hub: false,
            #[cfg(test)]
            sock: None,
        }
    }

    /// A resolver on a test's clock (ns).
    #[cfg(test)]
    pub(crate) fn with_clock(t: Arc<std::sync::atomic::AtomicU64>) -> Self {
        let mut i = Self::new();
        i.clock = Clock::Fake(t);
        i
    }

    /// A lookup reached it (the thread is then due).
    pub fn asked(&self) -> bool {
        self.asked.load(Ordering::Relaxed)
    }

    pub fn started(&self) -> bool {
        self.thread.is_some()
    }

    /// Its start was tried: a start that failed is not tried again (the
    /// records and ARC still resolve).
    pub fn tried(&self) -> bool {
        self.tried
    }

    /// Starts the thread on a socket bound to our address `ip` (or, when a
    /// device of this process on `ip` is linked to the PC's mDNS hub,
    /// through the hub: [`port::Port`]), once: `true` when it started now.
    pub fn start(&mut self, ip: Ipv4Addr) -> io::Result<bool> {
        self.start_to(ip, MDNS)
    }

    /// [`Instances::start`] with the queries sent to `to` (mDNS's group, or
    /// a test's responder).
    pub fn start_to(&mut self, ip: Ipv4Addr, to: SocketAddrV4) -> io::Result<bool> {
        self.start_watched(ip, to, Lister::default())
    }

    /// [`Instances::start_to`] with the interface list `lister` (dstack
    /// #409): for queries to a multicast group, the thread watches our
    /// address on it and names its interface again as the socket's
    /// multicast send interface after a change (a NIC re-created under a
    /// new index).
    pub(crate) fn start_watched(
        &mut self,
        ip: Ipv4Addr,
        to: SocketAddrV4,
        lister: Lister,
    ) -> io::Result<bool> {
        // A source may multicast its answer, late or unasked (dstack #637):
        // the address's mDNS daemon (or the hub's link) hears it, our own
        // port does not.
        let tap = (to == MDNS)
            .then(|| Mdns::listen_on(ip, mdns::Heard::Answers))
            .flatten();
        self.start_with(ip, to, lister, None, tap)
    }

    /// [`Instances::start_to`] with the group's answers read from `tap`.
    #[cfg(test)]
    fn start_tapped(
        &mut self,
        ip: Ipv4Addr,
        to: SocketAddrV4,
        tap: Option<Listener>,
    ) -> io::Result<bool> {
        self.start_with(ip, to, Lister::default(), None, tap)
    }

    /// [`Instances::start_to`] that also hands each answer the thread
    /// receives to `heard`, with its source, after the table took it
    /// (dstack #527: discovery keeps each device's answers apart by
    /// source). The group's answers are the caller's to hand on
    /// ([`Instances::answer`]).
    pub fn start_heard(
        &mut self,
        ip: Ipv4Addr,
        to: SocketAddrV4,
        heard: HeardFn,
    ) -> io::Result<bool> {
        self.start_with(ip, to, Lister::default(), Some(heard), None)
    }

    /// The start: [`Instances::start_watched`] with the reader `heard` and
    /// the group's answers from `tap`.
    fn start_with(
        &mut self,
        ip: Ipv4Addr,
        to: SocketAddrV4,
        lister: Lister,
        heard: Option<HeardFn>,
        tap: Option<Listener>,
    ) -> io::Result<bool> {
        if self.started() {
            return Ok(false);
        }
        self.tried = true;
        let port = Port::open(ip, to)?;
        // A socket of our own keeps its multicast send interface (#409;
        // `Out::keep` acts on a socket only); the hub's relay keeps its own.
        let watch = to.ip().is_multicast().then(|| (lister.watch(ip), lister));
        self.via_hub = port.via_hub();
        if self.via_hub {
            info!("mDNS: the direct instance queries go through the PC's mDNS hub (dmdns)");
        }
        #[cfg(test)]
        {
            self.sock = port.socket().map(UdpSocket::clone_private).transpose()?;
        }
        let out = Out {
            ip,
            to,
            watch,
            sends: SendWatch::default(),
            errors: Arc::clone(&self.send_errors),
        };
        let (table, stop) = (Arc::clone(&self.table), Arc::clone(&self.stop));
        let clock = self.clock.clone();
        self.thread = Some(
            std::thread::Builder::new()
                .name("dstack-mdns-instance".to_string())
                .spawn(move || {
                    let answers = Sink {
                        table: &table,
                        clock: &clock,
                        heard: heard.as_deref(),
                        tap,
                    };
                    run(&port, &stop, out, &answers);
                })?,
        );
        Ok(true)
    }

    /// The queries whose send failed so far (dstack #409: they were logged
    /// at debug only, so a socket that could send nothing went unseen).
    pub fn send_errors(&self) -> u64 {
        self.send_errors.load(Ordering::Relaxed)
    }

    /// Whether its queries go through the PC's mDNS hub (set at its start;
    /// `false` before it).
    pub fn via_hub(&self) -> bool {
        self.via_hub
    }
}

impl Default for Instances {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
impl Instances {
    /// The stop flag its thread reads.
    fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    /// Whether the running thread has a socket of its own (none through
    /// the PC's mDNS hub).
    pub(crate) fn has_socket(&self) -> bool {
        self.sock.is_some()
    }

    /// The running thread's socket (the same socket, another handle).
    fn socket(&self) -> &UdpSocket {
        self.sock.as_ref().expect("the thread started")
    }
}

impl Drop for Instances {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Instances {
    /// [`Table::direct`] at this resolver's time, under one lock: a channel
    /// is [`Direct::Waiting`] only while the thread runs (a resolver that
    /// does not query keeps nothing from ARC).
    pub fn direct(&self, tx_device: &str, tx_channel: &str) -> Direct {
        self.asked.store(true, Ordering::Relaxed);
        let now = self.clock.now();
        match lock(&self.table).direct(tx_device, tx_channel, now) {
            Direct::Waiting if !self.started() => Direct::Missing,
            d => d,
        }
    }

    /// `device`'s record of `service` (`_netaudio-arc._udp.local.` or
    /// `_netaudio-dbc._udp.local.`), when one is fresh ([`Table::record`]).
    pub fn record(&self, device: &str, service: &str) -> Option<Srv> {
        self.asked.store(true, Ordering::Relaxed);
        let now = self.clock.now();
        lock(&self.table).record(&format!("{device}.{service}"), now)
    }

    /// Takes a datagram heard elsewhere (the mDNS group, a sweep's
    /// answers): every wanted instance it answers is updated, as the
    /// thread's own answers are.
    pub fn answer(&self, bytes: &[u8]) {
        let now = self.clock.now();
        lock(&self.table).answer(bytes, now);
    }

    /// Forgets `device`'s record of `service` ([`Table::forget`]).
    pub fn forget(&self, device: &str, service: &str) {
        lock(&self.table).forget(&format!("{device}.{service}"));
    }
}

impl Resolver for Instances {
    fn lookup(&self, tx_device: &str, tx_channel: &str) -> Option<Advertised> {
        self.asked.store(true, Ordering::Relaxed);
        let now = self.clock.now();
        lock(&self.table).lookup(tx_device, tx_channel, now)
    }
}

/// A reader of each answer the instance thread receives: its bytes and
/// source ([`Instances::start_heard`]).
pub type HeardFn = Arc<Heard>;

/// The reader itself ([`HeardFn`]).
pub type Heard = dyn Fn(&[u8], SocketAddrV4) + Send + Sync;

/// Where the thread's answers go: the table, and [`Instances::start_heard`]'s
/// reader when there is one.
struct Sink<'a> {
    table: &'a Mutex<Table>,
    clock: &'a Clock,
    heard: Option<&'a Heard>,
    /// The answers heard on mDNS's group.
    tap: Option<Listener>,
}

impl Sink<'_> {
    /// One answer from `from`: the table's first, then the reader's.
    fn take(&self, bytes: &[u8], from: SocketAddr) {
        lock(self.table).answer(bytes, self.clock.now());
        if let (Some(heard), SocketAddr::V4(from)) = (self.heard, from) {
            heard(bytes, from);
        }
    }

    /// The group's answers that came so far.
    fn hear(&self) {
        let Some(tap) = &self.tap else { return };
        while let Ok(d) = tap.recv_timeout(Duration::ZERO) {
            lock(self.table).answer(&d.bytes, self.clock.now());
        }
    }
}

/// What the INFO line after an interface change names.
const QUERIES: &str = "the directory's mDNS queries";

/// The queries' way out (dstack #409):
///
/// - for queries to a multicast group, the watch of our address on the
///   interface list: on a change (back after it was gone, or on a new
///   index) its interface named again as the socket's multicast send
///   interface ([`Membership::keep_as`] logs it once; a failure is warned
///   and tried at the next look);
/// - each send's result to a [`SendWatch`] (`.claude/rules/multicast.md`,
///   #340): a failure counted ([`Instances::send_errors`]), reported at
///   most once a minute, and after failures in a row the interface named
///   again (a reopen too: a new socket would change the query port and
///   drop the answers on their way).
struct Out {
    ip: Ipv4Addr,
    to: SocketAddrV4,
    watch: Option<(Membership, Lister)>,
    sends: SendWatch,
    errors: Arc<AtomicU64>,
}

impl Out {
    /// A look when due (the interface named again after a change), and the
    /// failures not reported yet once a report is due.
    fn keep(&mut self, port: &Port) {
        let ip = self.ip;
        if let (Some((membership, lister)), Some(sock)) = (self.watch.as_mut(), port.socket()) {
            membership.keep_as(Instant::now(), &mut lister.read, SEND_IF, QUERIES, || {
                send_on(sock, ip)
            });
        }
        // The hub's refusals of our queries (dstack #612) are failed sends:
        // counted, reported as one (`dstack-far`'s name check must never
        // read a query the hub did not send as a name nobody holds).
        if let Some((n, why)) = port.take_refusals() {
            self.errors.fetch_add(n, Ordering::Relaxed);
            let failed = self.sends.failed(Instant::now(), &io::Error::other(why));
            if let Some(r) = &failed.report {
                report(r);
            }
        }
        if let Some(r) = self.sends.flush(Instant::now()) {
            report(&r);
        }
    }

    /// One query sent to its target, the result watched (through the hub,
    /// or from a socket of our own while its link is down).
    fn send(&mut self, port: &Port, bytes: &[u8]) {
        let e = match port.send_to(bytes, self.to) {
            Ok(()) => {
                if let Some(failures) = self.sends.sent() {
                    info!(failures, "mDNS queries go out again");
                }
                return;
            }
            Err(e) => e,
        };
        self.errors.fetch_add(1, Ordering::Relaxed);
        let failed = self.sends.failed(Instant::now(), &e);
        if let Some(r) = &failed.report {
            report(r);
        }
        if let (Some(_), Some(sock)) = (failed.recover, port.socket()) {
            match send_on(sock, self.ip) {
                Ok(()) => info!("mDNS queries' multicast interface named again after failed sends"),
                Err(e) => {
                    warn!(error = %e, "mDNS queries' multicast interface not named again");
                }
            }
        }
    }
}

/// Failed query sends, one line a minute at most.
fn report(r: &Report) {
    warn!(
        failures = r.failures,
        error = %r.error,
        "mDNS queries could not be sent (counted; one line a minute at most)"
    );
}

/// The thread: the due queries every [`ROUND`], the answers in between;
/// the way out kept first ([`Out`]).
fn run(port: &Port, stop: &AtomicBool, mut out: Out, answers: &Sink<'_>) {
    let mut id: u16 = 0;
    let mut buf = vec![0u8; 9000];
    while !stop.load(Ordering::Relaxed) {
        out.keep(port);
        let asks = lock(answers.table).due(answers.clock.now());
        for ask in asks {
            id = id.wrapping_add(1);
            let bytes = match &ask {
                Ask::Instance(name) => query(id, name),
                Ask::Host(_, host) => host_query(id, host),
            };
            if let Some(b) = bytes {
                out.send(port, &b);
            }
            // Spaced, never a burst; answers to earlier ones are read on.
            read_answers(port, &mut buf, answers, PACE);
        }
        read_answers(port, &mut buf, answers, ROUND);
    }
}

/// Answers read into `answers` for `wait` (each read waits at most the
/// rest, [`crate::recv`]: no read timeout on Windows, dstack #454).
fn read_answers(port: &Port, buf: &mut [u8], answers: &Sink<'_>, wait: Duration) {
    answers.hear();
    let until = Instant::now() + wait;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match port.recv_within(buf, left) {
            Ok(Some((n, from))) => answers.take(&buf[..n], from),
            // The wait's end (a zero wait reads nothing).
            Ok(None) => return,
            Err(e) => {
                trace!(kind = ?e.kind(), "an instance answer read failed");
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests;
