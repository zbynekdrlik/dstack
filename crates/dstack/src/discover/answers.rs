// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Each device's own answers, by name and by the address they came from
//! (dstack #527, dcontroller#169): what a controller reads to see two
//! devices with the same name.
//!
//! [`super::Devices`] keeps ONE entry per name (case aside), filled from
//! whichever record of that name came last: two devices called `X` are one
//! entry there, its ARC from one and its CMC id from the other. This table
//! keeps every answer apart by its datagram's SOURCE address and its mDNS
//! instance name instead. Each record holds what that source said of that
//! instance: the ARC, flow control and CMC addresses (an SRV's port and the
//! address of its target, from the same source), every CMC `id` it gave,
//! and when it was first and last heard.
//!
//! - **The name** is the mDNS instance's with an mDNS conflict's ` (N)` taken
//!   off ([`device_name`]): a Dante device name holds no space and no
//!   parenthesis, so `X (2)` is always a second device that lost the name
//!   `X` in mDNS while its ARC still says `X`. The answer keeps the
//!   instance (`X (2)`) too. Discovery sends nothing to a device, so the
//!   ARC name itself is not read: a controller that wants it asks the
//!   answer's `arc` ([`crate::arc::control::device_name`]).
//! - **One answer per device** ([`Answers::answers`]): the records of one
//!   name with the same device id are one device (several addresses of one
//!   device, an address change while both are fresh), listed with all its
//!   source addresses. A record without an id yet (its CMC record not heard
//!   from that source) is an answer of its own until the id comes. One
//!   source that gives one instance under two ids (two processes on one PC
//!   with the same name) is two answers, one per id; their addresses are
//!   that instance's as last answered, since its SRV records cannot be told
//!   apart.
//! - **The same-name warning** ([`Answers::same_names`]): two answers of one
//!   name count as two devices only when both ids are known and differ,
//!   both are fresh (heard within [`MAX_AGE_NS`]) and they answered side
//!   by side for at least [`SIDE_BY_SIDE_NS`] (each was heard that long
//!   after the other's first answer). So one device with several addresses
//!   (one id), an address change (a dstack device's id carries its address,
//!   [`crate::cmc::device_id`], but the old address stops answering when
//!   the new one starts) and several devices in one process (several names
//!   from one source) give no warning. The address change assumes the old
//!   address stops answering: a device that keeps answering on both for
//!   [`SIDE_BY_SIDE_NS`] with two ids is named, as two devices would be.
//!
//! **What it cannot see:** a device that is off, unreachable from this
//! interface (another subnet or VLAN, port 5353 blocked) or that answers no
//! mDNS is never an answer; a device whose records come only from another
//! host is not seen as itself; two devices with the same instance name AND
//! the same id on one host (the same address and process id) are one. A
//! second device with the name shows in the warning only once both answered
//! side by side for [`SIDE_BY_SIDE_NS`] (the sweeps come every 30 to 60 s:
//! from 30 s to about 2 minutes after it appears), and it leaves
//! [`MAX_AGE_NS`] after one of them stops answering. The table holds at most
//! [`MAX_ANSWERS`] records: past that, a new name or source is not kept
//! until an old one ages out.
//!
//! Only answers (the DNS header's QR bit set) are read: a query's known
//! answers may be another host's cache. Nothing is asked for this table:
//! it reads the datagrams discovery already reads (the sweeps' answers, the
//! group's traffic and the records' queries' answers); no browse is added.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, SystemTime};

use simple_dns::Packet;
use simple_dns::rdata::RData;

use super::{MAX_DEVICES, Service, parse_device_id, record_of};
use crate::subscribe::instance::MAX_AGE_NS;

/// Records kept at most (an instance from a source): four for each of
/// [`MAX_DEVICES`]; a record of a further instance or source is ignored.
pub const MAX_ANSWERS: usize = 4 * MAX_DEVICES;
/// The addresses kept of one record at most (the latest).
pub const MAX_HOSTS: usize = 8;
/// The device ids kept of one record at most (the latest).
pub const MAX_IDS: usize = 4;
/// How long two devices of one name must have answered side by side before
/// they are named in the warning: one sweep's least wait ([`super::SWEEP`]).
pub const SIDE_BY_SIDE_NS: u64 = 30_000_000_000;
const _: () = assert!(SIDE_BY_SIDE_NS == super::SWEEP.as_nanos() as u64);

/// The device name of an mDNS instance name: `X (2)` (an mDNS conflict's
/// rename) is `X`; any other name is itself.
pub fn device_name(instance: &str) -> &str {
    let Some((base, n)) = instance.rsplit_once(" (") else {
        return instance;
    };
    let digits = n.strip_suffix(')').unwrap_or_default();
    let renamed =
        !base.is_empty() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    if renamed { base } else { instance }
}

/// One device's answers under one name (see the module).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The device's name: its mDNS instance's, a conflict's ` (N)` taken
    /// off ([`device_name`]).
    pub name: String,
    /// Its instance name as mDNS has it (`X (2)` after a conflict): its
    /// `_netaudio-arc` record's when heard.
    pub instance: String,
    /// The addresses its answers came from, lowest first.
    pub sources: Vec<Ipv4Addr>,
    /// Its ARC: the `_netaudio-arc` SRV's port at its target's lowest
    /// address.
    pub arc: Option<SocketAddrV4>,
    /// Its flow control (`_netaudio-dbc`).
    pub dbc: Option<SocketAddrV4>,
    /// Its CMC (`_netaudio-cmc`).
    pub cmc: Option<SocketAddrV4>,
    /// Its device id, the `_netaudio-cmc` record's `id`.
    pub device_id: Option<[u8; 8]>,
    /// When it was first heard (wall clock).
    pub first_seen: SystemTime,
    /// When it was last heard (wall clock).
    pub last_seen: SystemTime,
}

/// Two or more devices answering under one name at once (see the module):
/// the controller's duplicate warning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SameName {
    /// The name, case aside (as the first answer has it).
    pub name: String,
    /// Each device's answer, by device id.
    pub answers: Vec<Answer>,
}

/// An SRV's port and target (lower case, no dot at the end).
type Target = (u16, String);

/// What one datagram says of the three services' instances.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Said {
    /// An instance named or answered: its service, instance name, and its
    /// SRV's port and target when given.
    records: Vec<(Service, String, Option<Target>)>,
    /// A CMC instance's `id` (its TXT).
    ids: Vec<(String, [u8; 8])>,
    /// An instance withdrawn (a PTR or SRV of TTL 0).
    gone: Vec<(Service, String)>,
    /// Each A record: host (lower case, no dot at the end) and address.
    hosts: Vec<(String, Ipv4Addr)>,
    /// Each A record of TTL 0 (an address withdrawn).
    hosts_gone: Vec<(String, Ipv4Addr)>,
}

/// A host or target name as compared.
fn host_key(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// What datagram `bytes` says (empty for a query or what does not read).
fn said(bytes: &[u8]) -> Said {
    let mut out = Said::default();
    let Ok(packet) = Packet::parse(bytes) else {
        return out;
    };
    if !packet.has_flags(simple_dns::PacketFlag::RESPONSE) {
        return out;
    }
    for rr in packet.answers.iter().chain(&packet.additional_records) {
        let owner = rr.name.to_string();
        match &rr.rdata {
            RData::A(a) => {
                let host = (host_key(&owner), Ipv4Addr::from(a.address));
                if rr.ttl == 0 {
                    out.hosts_gone.push(host);
                } else {
                    out.hosts.push(host);
                }
            }
            RData::PTR(ptr) if Service::of(&owner).is_some() => {
                let Some((service, instance)) = record_of(&ptr.0.to_string()) else {
                    continue;
                };
                if rr.ttl == 0 {
                    out.gone.push((service, instance));
                } else {
                    out.records.push((service, instance, None));
                }
            }
            RData::SRV(srv) => {
                let Some((service, instance)) = record_of(&owner) else {
                    continue;
                };
                if rr.ttl == 0 {
                    out.gone.push((service, instance));
                } else {
                    let target = host_key(&srv.target.to_string());
                    out.records
                        .push((service, instance, Some((srv.port, target))));
                }
            }
            RData::TXT(txt) if rr.ttl != 0 => {
                let Some((Service::Cmc, instance)) = record_of(&owner) else {
                    continue;
                };
                let id = txt.attributes().get("id").cloned().flatten();
                if let Some(id) = id.as_deref().and_then(parse_device_id) {
                    out.ids.push((instance, id));
                }
            }
            _ => {}
        }
    }
    out
}

/// A time span: first and last heard (ns).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    first: u64,
    last: u64,
}

impl Span {
    fn at(now: u64) -> Self {
        Span {
            first: now,
            last: now,
        }
    }

    /// Whether it and `other` ran side by side for [`SIDE_BY_SIDE_NS`].
    fn met(self, other: Span) -> bool {
        let both_from = self.first.max(other.first);
        let both_until = self.last.min(other.last);
        both_until.saturating_sub(both_from) >= SIDE_BY_SIDE_NS
    }

    fn join(&mut self, other: Span) {
        self.first = self.first.min(other.first);
        self.last = self.last.max(other.last);
    }
}

/// What one source said of one instance.
#[derive(Debug, Clone)]
struct Seen {
    /// The instance name as last answered: its ARC record's once heard.
    instance: String,
    /// Whether `instance` is the ARC record's.
    arc_named: bool,
    /// Each service's SRV: port and target, in [`Service`] order.
    srv: [Option<Target>; 3],
    /// The A records this source gave its targets, latest last.
    hosts: Vec<(String, Ipv4Addr)>,
    /// Each device id its CMC record gave, and when; at most [`MAX_IDS`].
    ids: BTreeMap<[u8; 8], Span>,
    span: Span,
}

impl Seen {
    fn new(instance: &str, now: u64) -> Self {
        Seen {
            instance: instance.to_string(),
            arc_named: false,
            srv: Default::default(),
            hosts: Vec::new(),
            ids: BTreeMap::new(),
            span: Span::at(now),
        }
    }

    /// `service`'s address: its SRV's port at its target's lowest address.
    fn at(&self, service: Service) -> Option<SocketAddrV4> {
        let (port, target) = self.srv[service as usize].as_ref()?;
        let ip = self
            .hosts
            .iter()
            .filter(|(h, _)| h == target)
            .map(|&(_, ip)| ip)
            .min()?;
        Some(SocketAddrV4::new(ip, *port))
    }

    /// Whether one of its SRVs names `host` as its target.
    fn targets(&self, host: &str) -> bool {
        self.srv.iter().flatten().any(|(_, t)| t == host)
    }

    /// `id` given at `now`.
    fn id(&mut self, id: [u8; 8], now: u64) {
        self.ids
            .entry(id)
            .and_modify(|s| s.last = now)
            .or_insert(Span::at(now));
        while self.ids.len() > MAX_IDS {
            let Some(oldest) = self
                .ids
                .iter()
                .min_by_key(|(_, s)| s.last)
                .map(|(id, _)| *id)
            else {
                break;
            };
            self.ids.remove(&oldest);
        }
    }

    /// Its devices: one per id (its own span when it gave one id only,
    /// else the id's), or itself without an id.
    fn devices(&self) -> Vec<(Option<[u8; 8]>, Span)> {
        match self.ids.len() {
            0 => vec![(None, self.span)],
            1 => self.ids.keys().map(|id| (Some(*id), self.span)).collect(),
            _ => self.ids.iter().map(|(id, s)| (Some(*id), *s)).collect(),
        }
    }
}

/// One device's records of one name, merged ([`Answers::answers`]).
#[derive(Debug, Clone)]
struct Merged<'a> {
    id: Option<[u8; 8]>,
    /// Its records and their sources, the latest last.
    seen: Vec<(Ipv4Addr, &'a Seen)>,
    span: Span,
}

impl Merged<'_> {
    /// The latest record's address of `service`.
    fn at(&self, service: Service) -> Option<SocketAddrV4> {
        self.seen.iter().rev().find_map(|(_, s)| s.at(service))
    }

    fn answer(&self, wall: &impl Fn(u64) -> SystemTime) -> Answer {
        let instance = self
            .seen
            .iter()
            .rev()
            .find(|(_, s)| s.arc_named)
            .or(self.seen.last())
            .map(|(_, s)| s.instance.clone())
            .unwrap_or_default();
        let mut sources: Vec<Ipv4Addr> = self.seen.iter().map(|&(ip, _)| ip).collect();
        sources.sort_unstable();
        sources.dedup();
        Answer {
            name: device_name(&instance).to_string(),
            instance,
            sources,
            arc: self.at(Service::Arc),
            dbc: self.at(Service::Dbc),
            cmc: self.at(Service::Cmc),
            device_id: self.id,
            first_seen: wall(self.span.first),
            last_seen: wall(self.span.last),
        }
    }
}

/// A record's key: its source, its device name (lower case) and its
/// instance (lower case).
type Key = (Ipv4Addr, String, String);

/// `instance` from `source` as a [`Key`].
fn key(source: Ipv4Addr, instance: &str) -> Key {
    (
        source,
        device_name(instance).to_ascii_lowercase(),
        instance.to_ascii_lowercase(),
    )
}

/// The answers heard, by source, name and instance (see the module).
#[derive(Debug, Default)]
pub struct Answers {
    seen: BTreeMap<Key, Seen>,
}

impl Answers {
    /// Takes datagram `bytes` from `source` at `now` (ns on the caller's
    /// clock).
    pub fn take(&mut self, bytes: &[u8], source: Ipv4Addr, now: u64) {
        let said = said(bytes);
        if said == Said::default() {
            return;
        }
        self.take_said(&said, source, now);
    }

    /// [`Answers::take`] of what a datagram said.
    fn take_said(&mut self, said: &Said, source: Ipv4Addr, now: u64) {
        for (service, instance) in &said.gone {
            let key = key(source, instance);
            let Some(seen) = self.seen.get_mut(&key) else {
                continue;
            };
            seen.srv[*service as usize] = None;
            if *service == Service::Cmc {
                seen.ids.clear();
            }
            if seen.srv.iter().all(Option::is_none) {
                self.seen.remove(&key);
            }
        }
        for (service, instance, srv) in &said.records {
            let Some(seen) = self.seen_mut(instance, source, now) else {
                continue;
            };
            seen.span.last = now;
            if *service == Service::Arc {
                instance.clone_into(&mut seen.instance);
                seen.arc_named = true;
            }
            if let Some(srv) = srv {
                seen.srv[*service as usize] = Some(srv.clone());
            }
        }
        for (instance, id) in &said.ids {
            if let Some(seen) = self.seen_mut(instance, source, now) {
                seen.span.last = now;
                seen.id(*id, now);
            }
        }
        if said.hosts.is_empty() && said.hosts_gone.is_empty() {
            return;
        }
        let from_source = self
            .seen
            .range((source, String::new(), String::new())..)
            .take_while(|((from, _, _), _)| *from == source)
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>();
        for k in from_source {
            let Some(seen) = self.seen.get_mut(&k) else {
                continue;
            };
            for gone in &said.hosts_gone {
                seen.hosts.retain(|h| h != gone);
            }
            let mut took = false;
            for (host, ip) in &said.hosts {
                if seen.targets(host) {
                    seen.hosts.retain(|(h, i)| !(h == host && i == ip));
                    seen.hosts.push((host.clone(), *ip));
                    took = true;
                }
            }
            if took {
                seen.span.last = now;
                let extra = seen.hosts.len().saturating_sub(MAX_HOSTS);
                seen.hosts.drain(..extra);
            }
        }
    }

    /// `instance`'s record from `source`, made at `now` if there is room.
    fn seen_mut(&mut self, instance: &str, source: Ipv4Addr, now: u64) -> Option<&mut Seen> {
        let key = key(source, instance);
        if self.seen.len() >= MAX_ANSWERS && !self.seen.contains_key(&key) {
            return None;
        }
        Some(
            self.seen
                .entry(key)
                .or_insert_with(|| Seen::new(instance, now)),
        )
    }

    /// The records and ids heard at most [`MAX_AGE_NS`] before `now`; older
    /// ones are forgotten.
    fn fresh(&mut self, now: u64) {
        let fresh = |s: &Span| now.saturating_sub(s.last) < MAX_AGE_NS;
        self.seen.retain(|_, s| fresh(&s.span));
        for seen in self.seen.values_mut() {
            seen.ids.retain(|_, s| fresh(s));
        }
    }

    /// Each name's devices at `now`: the fresh records grouped by name, the
    /// records of one id merged into one device.
    fn merged(&mut self, now: u64) -> Vec<Vec<Merged<'_>>> {
        self.fresh(now);
        let mut by_name: BTreeMap<&str, Vec<Merged<'_>>> = BTreeMap::new();
        for ((source, name, _), seen) in &self.seen {
            let devices = by_name.entry(name.as_str()).or_default();
            for (id, span) in seen.devices() {
                let same = id.and_then(|id| devices.iter_mut().find(|m| m.id == Some(id)));
                match same {
                    Some(m) => {
                        m.seen.push((*source, seen));
                        m.span.join(span);
                    }
                    None => devices.push(Merged {
                        id,
                        seen: vec![(*source, seen)],
                        span,
                    }),
                }
            }
        }
        by_name
            .into_values()
            .map(|mut devices| {
                for m in &mut devices {
                    m.seen.sort_by_key(|(_, s)| s.span.last);
                }
                devices
            })
            .collect()
    }

    /// Every device's answer at `now`, by name (case aside), `wall` giving a
    /// time's wall clock.
    pub fn answers(&mut self, now: u64, wall: impl Fn(u64) -> SystemTime) -> Vec<Answer> {
        self.merged(now)
            .iter()
            .flatten()
            .map(|m| m.answer(&wall))
            .collect()
    }

    /// The names two or more devices answer under at `now` (see the
    /// module): only the devices of known, different ids that answered side
    /// by side with another.
    pub fn same_names(&mut self, now: u64, wall: impl Fn(u64) -> SystemTime) -> Vec<SameName> {
        let mut out = Vec::new();
        for devices in self.merged(now) {
            let known: Vec<&Merged<'_>> = devices.iter().filter(|m| m.id.is_some()).collect();
            let met: Vec<Answer> = known
                .iter()
                .filter(|m| known.iter().any(|o| o.id != m.id && m.span.met(o.span)))
                .map(|m| m.answer(&wall))
                .collect();
            if let Some(first) = met.first() {
                out.push(SameName {
                    name: first.name.clone(),
                    answers: met,
                });
            }
        }
        out
    }

    /// The number of names two or more devices answer under at `now`
    /// ([`Answers::same_names`]), and whether it rose (`Some(true)`) or fell
    /// (`Some(false)`) from `before`.
    pub(crate) fn watch(&mut self, before: usize, now: u64) -> (usize, Option<bool>) {
        let count = self.same_names(now, |_| SystemTime::UNIX_EPOCH).len();
        let moved = match count.cmp(&before) {
            std::cmp::Ordering::Greater => Some(true),
            std::cmp::Ordering::Less => Some(false),
            std::cmp::Ordering::Equal => None,
        };
        (count, moved)
    }
}

/// The wall clock of a time `ns` after an instant whose wall clock was
/// `wall`.
pub(crate) fn wall_at(wall: SystemTime, ns: u64) -> SystemTime {
    wall + Duration::from_nanos(ns)
}

#[cfg(test)]
mod tests;
