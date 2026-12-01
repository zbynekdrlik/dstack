// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Each device's own answers, by name and by the address they came from
//! (dstack #527, dcontroller#169): what a controller reads to see two
//! devices with the same name.
//!
//! [`super::Devices`] keeps ONE entry per name (case aside), filled from
//! whichever record of that name came last: two devices called `X` are one
//! entry there, its ARC from one and its CMC id from the other. This table
//! keeps every answer apart by its datagram's SOURCE address instead. Each
//! record holds what that source said of the name: the instance name as
//! mDNS has it, the ARC, flow control and CMC addresses (an SRV's port and
//! the address of its target, from the same source), the CMC record's `id`,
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
//!   from that source) is an answer of its own until the id comes.
//! - **The same-name warning** ([`Answers::same_names`]): two answers of one
//!   name count as two devices only when both ids are known and differ,
//!   both are fresh (heard within [`MAX_AGE_NS`]) and they answered side
//!   by side for at least [`SIDE_BY_SIDE_NS`] (each was heard that long
//!   after the other's first answer). So one device with several addresses
//!   (one id), an address change (a dstack device's id carries its address,
//!   [`crate::cmc::device_id`], but the old address stops answering when
//!   the new one starts) and several devices in one process (several names
//!   from one source) give no warning.
//!
//! **What it cannot see:** a device that is off, unreachable from this
//! interface (another subnet or VLAN, port 5353 blocked) or that answers no
//! mDNS is never an answer; a device whose records come only from another
//! host is not seen as itself. A second device with the name shows in the
//! warning only once both answered side by side for [`SIDE_BY_SIDE_NS`]
//! (the sweeps come every 30 to 60 s, so 1 to 2 minutes after it appears),
//! and it leaves [`MAX_AGE_NS`] after one of them stops answering.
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
pub use crate::subscribe::instance::MAX_AGE_NS;

/// Records kept at most (a name from a source): four for each of
/// [`MAX_DEVICES`]; a record of a further name or source is ignored.
pub const MAX_ANSWERS: usize = 4 * MAX_DEVICES;
/// The addresses kept of one record at most (the latest).
pub const MAX_HOSTS: usize = 8;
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
pub type Target = (u16, String);

/// What one datagram says of the three services' instances.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Said {
    /// An instance named or answered: its service, instance name, and its
    /// SRV's port and target (lower case, no dot at the end) when given.
    pub records: Vec<(Service, String, Option<Target>)>,
    /// A CMC instance's `id` (its TXT).
    pub ids: Vec<(String, [u8; 8])>,
    /// An instance withdrawn (a PTR or SRV of TTL 0).
    pub gone: Vec<(Service, String)>,
    /// Each A record: host (lower case, no dot at the end) and address.
    pub hosts: Vec<(String, Ipv4Addr)>,
}

/// A host or target name as compared.
fn host_key(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// What datagram `bytes` says (empty for a query or what does not read).
pub fn said(bytes: &[u8]) -> Said {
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
            RData::A(a) => out
                .hosts
                .push((host_key(&owner), Ipv4Addr::from(a.address))),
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

/// What one source said of one name.
#[derive(Debug, Clone, Default)]
struct Seen {
    /// The instance name, its ARC record's once heard.
    instance: String,
    /// Whether `instance` is the ARC record's.
    arc_named: bool,
    /// Each service's SRV: port and target, in [`Service`] order.
    srv: [Option<Target>; 3],
    /// The A records this source gave its targets, latest last.
    hosts: Vec<(String, Ipv4Addr)>,
    device_id: Option<[u8; 8]>,
    first: u64,
    last: u64,
}

impl Seen {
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
}

/// One device's records of one name, merged ([`Answers::answers`]).
#[derive(Debug, Clone)]
struct Merged<'a> {
    /// Its records, the latest last.
    seen: Vec<(Ipv4Addr, &'a Seen)>,
    first: u64,
    last: u64,
}

impl Merged<'_> {
    fn id(&self) -> Option<[u8; 8]> {
        self.seen.iter().find_map(|(_, s)| s.device_id)
    }

    /// The latest record's address of `service`.
    fn at(&self, service: Service) -> Option<SocketAddrV4> {
        self.seen.iter().rev().find_map(|(_, s)| s.at(service))
    }

    /// Whether it and `other` answered side by side for
    /// [`SIDE_BY_SIDE_NS`].
    fn met(&self, other: &Merged<'_>) -> bool {
        let both_from = self.first.max(other.first);
        let both_until = self.last.min(other.last);
        both_until.saturating_sub(both_from) >= SIDE_BY_SIDE_NS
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
            device_id: self.id(),
            first_seen: wall(self.first),
            last_seen: wall(self.last),
        }
    }
}

/// The answers heard, by name (case aside) and source (see the module).
#[derive(Debug, Default)]
pub struct Answers {
    seen: BTreeMap<(String, Ipv4Addr), Seen>,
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
    pub fn take_said(&mut self, said: &Said, source: Ipv4Addr, now: u64) {
        for (service, instance) in &said.gone {
            let key = (device_name(instance).to_ascii_lowercase(), source);
            let Some(seen) = self.seen.get_mut(&key) else {
                continue;
            };
            seen.srv[*service as usize] = None;
            if *service == Service::Cmc {
                seen.device_id = None;
            }
            if seen.srv.iter().all(Option::is_none) {
                self.seen.remove(&key);
            }
        }
        for (service, instance, srv) in &said.records {
            let Some(seen) = self.seen_mut(instance, source, now) else {
                continue;
            };
            seen.last = now;
            if *service == Service::Arc || seen.instance.is_empty() {
                instance.clone_into(&mut seen.instance);
                seen.arc_named |= *service == Service::Arc;
            }
            if let Some(srv) = srv {
                seen.srv[*service as usize] = Some(srv.clone());
            }
        }
        for (instance, id) in &said.ids {
            if let Some(seen) = self.seen_mut(instance, source, now) {
                seen.last = now;
                seen.device_id = Some(*id);
            }
        }
        if said.hosts.is_empty() {
            return;
        }
        for ((_, from), seen) in &mut self.seen {
            if *from != source {
                continue;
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
                seen.last = now;
                let extra = seen.hosts.len().saturating_sub(MAX_HOSTS);
                seen.hosts.drain(..extra);
            }
        }
    }

    /// `instance`'s record from `source`, made at `now` if there is room.
    fn seen_mut(&mut self, instance: &str, source: Ipv4Addr, now: u64) -> Option<&mut Seen> {
        let key = (device_name(instance).to_ascii_lowercase(), source);
        if self.seen.len() >= MAX_ANSWERS && !self.seen.contains_key(&key) {
            return None;
        }
        Some(self.seen.entry(key).or_insert_with(|| Seen {
            instance: instance.to_string(),
            first: now,
            last: now,
            ..Seen::default()
        }))
    }

    /// The records heard at most [`MAX_AGE_NS`] before `now`; older ones are
    /// forgotten.
    fn fresh(&mut self, now: u64) {
        self.seen
            .retain(|_, s| now.saturating_sub(s.last) < MAX_AGE_NS);
    }

    /// Each name's devices at `now`: the fresh records grouped by name, those
    /// with the same device id merged into one.
    fn merged(&mut self, now: u64) -> Vec<Vec<Merged<'_>>> {
        self.fresh(now);
        let mut by_name: BTreeMap<&str, Vec<Merged<'_>>> = BTreeMap::new();
        for ((name, source), seen) in &self.seen {
            let devices = by_name.entry(name.as_str()).or_default();
            let same = seen
                .device_id
                .and_then(|id| devices.iter_mut().find(|m| m.id() == Some(id)));
            match same {
                Some(m) => {
                    m.seen.push((*source, seen));
                    m.first = m.first.min(seen.first);
                    m.last = m.last.max(seen.last);
                }
                None => devices.push(Merged {
                    seen: vec![(*source, seen)],
                    first: seen.first,
                    last: seen.last,
                }),
            }
        }
        by_name
            .into_values()
            .map(|mut devices| {
                for m in &mut devices {
                    m.seen.sort_by_key(|(_, s)| s.last);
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
            let known: Vec<&Merged<'_>> = devices.iter().filter(|m| m.id().is_some()).collect();
            let met: Vec<Answer> = known
                .iter()
                .filter(|m| known.iter().any(|o| o.id() != m.id() && m.met(o)))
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
}

/// How the same-name count moved ([`Answers::watch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    Up,
    Down,
    Same,
}

impl Answers {
    /// The number of names two or more devices answer under at `now`
    /// ([`Answers::same_names`]), and how it moved from `before`.
    pub fn watch(&mut self, before: usize, now: u64) -> (usize, Moved) {
        let count = self.same_names(now, |_| SystemTime::UNIX_EPOCH).len();
        let moved = match count.cmp(&before) {
            std::cmp::Ordering::Greater => Moved::Up,
            std::cmp::Ordering::Less => Moved::Down,
            std::cmp::Ordering::Equal => Moved::Same,
        };
        (count, moved)
    }
}

/// The wall clock of a time `ns` after `origin`, an instant whose wall
/// clock was `wall`.
pub fn wall_at(wall: SystemTime, ns: u64) -> SystemTime {
    wall + Duration::from_nanos(ns)
}

#[cfg(test)]
mod tests;
