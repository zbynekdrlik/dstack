// SPDX-License-Identifier: MIT OR Apache-2.0

//! The resend server's decisions (dstack #524), pure on the caller's
//! clock: what one datagram on the resend port asks, what goes back, and
//! when a lease ends. The thread and its sockets are [`super::run`]'s.
//!
//! - A HELLO from the receiver one of our live unicast flows goes to (its
//!   address, and the flow port the HELLO names) grants that flow a lease,
//!   or renews it, for [`LEASE_NS`]; the answer is a WELCOME
//!   ([`Status::Granted`]). Only the lease's asker renews it; another port
//!   of the same receiver gets nothing until the lease ends (`refused`). A
//!   HELLO from a receiver of ours that names none of its flows gets a
//!   WELCOME [`Status::NoFlow`], one for a flow whose packets are too wide
//!   for a RESEND [`Status::TooWide`]; neither takes a lease. A HELLO from
//!   an address none of our flows goes to gets nothing (`strangers`).
//! - While a lease lives the TX pass keeps the flow's packets
//!   ([`History::lease`]); a NACK from the lease's asker, of that flow, is
//!   answered with a RESEND of each packet asked that the ring still holds,
//!   sent to the asker only. A NACK from anyone else, or of a flow without
//!   a live lease, gets nothing (`refused`).
//! - A lease's resends are capped ([`Budget`]): a quarter of the flow's
//!   packet rate, with a burst of the ring. Once the budget is empty the
//!   rest of the NACK is counted `capped` and not even looked up, so a
//!   flood of NACKs costs the thread nothing past the budget. A range
//!   longer than the ring is walked from its newest [`HISTORY`] packets
//!   (the older ones are `unavailable`).
//! - A lease ends [`LEASE_NS`] after its last HELLO, or when its slot's
//!   flow goes elsewhere (or ends): the TX pass then keeps nothing for it.
//!   Every datagram first ends the leases that are over
//!   ([`Server::expire`]), so a HELLO never replaces a lease unseen.
//!
//! The server never sends first, never to a group, never from a flow's
//! socket, and replies only to an address one of our flows goes to.
//!
//! Version 1 trusts the Dante LAN as Dante itself does (no login on the
//! wire): a datagram spoofed from a receiver's address can renew or hold
//! its lease, and at worst delay its resends until the lease ends; it can
//! never make the server send to anyone but our flows' receivers, nor more
//! than a lease's budget.

use std::net::{SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::history::{Found, HISTORY, History};
use super::wire::{self, Datagram, MAX_RESENT_PACKET, Status, Welcome};
use crate::clock;
use crate::media::packet::MEDIA_HEADER;
use crate::media::tx::{MAX_FLOWS, TxShared};

/// A lease lasts this long after its last HELLO (a receiver renews it
/// every second or so).
pub const LEASE_NS: u64 = 3_000_000_000;

/// A lease may resend this share of its flow's packet rate: 1 / 4 (750
/// packets a second of a 96 kHz flow of 32-frame packets).
pub const RATE_SHARE: u64 = 4;

/// One packet of a [`Budget`], in its units.
const UNIT: u64 = 1_000_000_000;

/// A lease's budget at most: [`HISTORY`] packets (a burst of the whole
/// ring).
const BURST: u64 = HISTORY as u64 * UNIT;

/// A lease's packets a second ([`RATE_SHARE`] of the flow's), at least 1.
pub fn per_second(rate: u32, fpp: u16) -> u64 {
    (u64::from(rate) / u64::from(fpp.max(1)) / RATE_SHARE).max(1)
}

/// A token bucket of resent packets (one `UNIT` a packet, refilled at
/// the lease's packets a second, at most `BURST`: the ring).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    units: u64,
    at_ns: u64,
}

impl Budget {
    /// A full budget at `now_ns`.
    pub fn full(now_ns: u64) -> Budget {
        Budget {
            units: BURST,
            at_ns: now_ns,
        }
    }

    /// Refills for the time since the last call at `per_s` packets a
    /// second: whether a packet is left (none is taken).
    pub fn ready(&mut self, now_ns: u64, per_s: u64) -> bool {
        let since = now_ns.saturating_sub(self.at_ns);
        self.at_ns = self.at_ns.max(now_ns);
        self.units = self
            .units
            .saturating_add(since.saturating_mul(per_s))
            .min(BURST);
        self.units >= UNIT
    }

    /// [`Budget::ready`], then takes one packet: `false` when none is left.
    pub fn take(&mut self, now_ns: u64, per_s: u64) -> bool {
        if !self.ready(now_ns, per_s) {
            return false;
        }
        self.units -= UNIT;
        true
    }
}

/// What the server reads of a TX slot: where its flow goes, its packets'
/// frames and their length (`None`: the slot sends nothing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flow {
    pub dest: SocketAddrV4,
    pub fpp: u16,
    /// A packet's bytes (the Dante header and the frames).
    pub bytes: usize,
}

/// Each TX slot's flow as the server reads it from `tx`: its destination
/// (unicast or a group), frames and packet length, `None` for a slot that
/// sends nothing.
pub fn flows_of(tx: &TxShared) -> [Option<Flow>; MAX_FLOWS] {
    std::array::from_fn(|slot| {
        let plan = tx.sent_plan(slot);
        plan.dest.map(|dest| Flow {
            dest,
            fpp: plan.fpp,
            bytes: MEDIA_HEADER
                + usize::from(plan.nch) * usize::from(plan.bps) * usize::from(plan.fpp),
        })
    })
}

/// A live lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lease {
    /// Where its HELLOs come from: the only address its WELCOMEs and
    /// RESENDs go to.
    pub asker: SocketAddr,
    /// The flow it was granted on.
    pub dest: SocketAddrV4,
    pub until_ns: u64,
    budget: Budget,
}

/// The server's counts (its log line).
#[derive(Debug, Default)]
pub struct ResendStats {
    pub hellos: AtomicU64,
    pub granted: AtomicU64,
    pub ended: AtomicU64,
    pub no_flow: AtomicU64,
    /// HELLOs from an address none of our flows goes to (not answered).
    pub strangers: AtomicU64,
    /// HELLOs for a flow whose packets are too wide for a RESEND.
    pub too_wide: AtomicU64,
    /// HELLOs from another port than a live lease's asker (not answered).
    pub held: AtomicU64,
    pub nacks: AtomicU64,
    pub resent: AtomicU64,
    pub unavailable: AtomicU64,
    pub capped: AtomicU64,
    pub refused: AtomicU64,
    pub malformed: AtomicU64,
    pub send_errors: AtomicU64,
}

/// [`ResendStats`] read at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResendCounts {
    pub hellos: u64,
    pub granted: u64,
    pub ended: u64,
    pub no_flow: u64,
    /// HELLOs from an address none of our flows goes to (not answered).
    pub strangers: u64,
    /// HELLOs for a flow whose packets are too wide for a RESEND.
    pub too_wide: u64,
    /// HELLOs from another port than a live lease's asker (not answered).
    pub held: u64,
    pub nacks: u64,
    pub resent: u64,
    pub unavailable: u64,
    pub capped: u64,
    pub refused: u64,
    pub malformed: u64,
    pub send_errors: u64,
}

impl ResendStats {
    fn add(c: &AtomicU64, n: u64) {
        c.fetch_add(n, Ordering::Relaxed);
    }

    /// The counts now.
    pub fn counts(&self) -> ResendCounts {
        let r = |c: &AtomicU64| c.load(Ordering::Relaxed);
        ResendCounts {
            hellos: r(&self.hellos),
            granted: r(&self.granted),
            ended: r(&self.ended),
            no_flow: r(&self.no_flow),
            strangers: r(&self.strangers),
            too_wide: r(&self.too_wide),
            held: r(&self.held),
            nacks: r(&self.nacks),
            resent: r(&self.resent),
            unavailable: r(&self.unavailable),
            capped: r(&self.capped),
            refused: r(&self.refused),
            malformed: r(&self.malformed),
            send_errors: r(&self.send_errors),
        }
    }
}

impl ResendCounts {
    /// Each count's rise since `before` (0 where it did not rise).
    pub fn since(&self, before: &ResendCounts) -> ResendCounts {
        let d = |now: u64, then: u64| now.saturating_sub(then);
        ResendCounts {
            hellos: d(self.hellos, before.hellos),
            granted: d(self.granted, before.granted),
            ended: d(self.ended, before.ended),
            no_flow: d(self.no_flow, before.no_flow),
            strangers: d(self.strangers, before.strangers),
            too_wide: d(self.too_wide, before.too_wide),
            held: d(self.held, before.held),
            nacks: d(self.nacks, before.nacks),
            resent: d(self.resent, before.resent),
            unavailable: d(self.unavailable, before.unavailable),
            capped: d(self.capped, before.capped),
            refused: d(self.refused, before.refused),
            malformed: d(self.malformed, before.malformed),
            send_errors: d(self.send_errors, before.send_errors),
        }
    }

    /// Whether every count is 0.
    pub fn is_zero(&self) -> bool {
        *self == ResendCounts::default()
    }
}

/// Whether `key` differs from the last one noted (`last`), which it then
/// becomes: a line logged once per asker and port, not per datagram.
pub fn first_of<K: PartialEq>(last: &mut Option<K>, key: K) -> bool {
    if last.as_ref() == Some(&key) {
        return false;
    }
    *last = Some(key);
    true
}

/// Why a lease ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// No HELLO for [`LEASE_NS`].
    Expired,
    /// Its slot's flow goes elsewhere now, or ended.
    FlowChanged,
}

/// What one datagram did ([`Server::on_datagram`]), for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A new lease on `slot`'s flow to `dest`.
    Granted {
        slot: usize,
        asker: SocketAddr,
        dest: SocketAddrV4,
    },
    /// A live lease renewed.
    Renewed { slot: usize },
    /// A HELLO from a receiver of ours for a flow we do not send it.
    NoFlow { asker: SocketAddr, flow_port: u16 },
    /// A HELLO from an address none of our flows goes to: not answered.
    Stranger { asker: SocketAddr, flow_port: u16 },
    /// A HELLO for `slot`'s flow, whose packets are too wide for a RESEND.
    TooWide { slot: usize, bytes: usize },
    /// A HELLO for `slot`'s leased flow from another port than the
    /// lease's asker: not answered until the lease ends.
    Held { slot: usize, asker: SocketAddr },
    /// A NACK answered.
    Nack {
        slot: usize,
        resent: u64,
        unavailable: u64,
        capped: u64,
    },
    /// A NACK with no live lease of its asker's on the flow it names.
    Refused { asker: SocketAddr, flow_port: u16 },
    /// Not our protocol, a kind a server never reads, or malformed.
    Ignored,
}

/// The server's state (module doc).
#[derive(Debug)]
pub struct Server {
    rate: u32,
    leases: [Option<Lease>; MAX_FLOWS],
    stats: Arc<ResendStats>,
    packet: Box<[u8; MAX_RESENT_PACKET]>,
    out: Vec<u8>,
}

impl Server {
    /// A server for a device at `rate` (its flows' stamps).
    pub fn new(rate: u32) -> Server {
        Server {
            rate,
            leases: [None; MAX_FLOWS],
            stats: Arc::default(),
            packet: Box::new([0; MAX_RESENT_PACKET]),
            out: Vec::with_capacity(crate::wire::MAX_DATAGRAM),
        }
    }

    /// The counts.
    pub fn stats(&self) -> Arc<ResendStats> {
        Arc::clone(&self.stats)
    }

    /// The live leases, by slot.
    pub fn leases(&self) -> &[Option<Lease>; MAX_FLOWS] {
        &self.leases
    }

    /// Handles one datagram from `from` at `now_ns`: `flows` holds each TX
    /// slot's flow now, `history` the kept packets; each reply goes to
    /// `send` (bytes, address; `false` when the send failed). The leases
    /// that are over end first ([`Server::expire`], each to `ended`).
    #[allow(clippy::too_many_arguments)]
    pub fn on_datagram(
        &mut self,
        now_ns: u64,
        from: SocketAddr,
        datagram: &[u8],
        flows: &[Option<Flow>],
        history: &History,
        mut send: impl FnMut(&[u8], SocketAddr) -> bool,
        ended: impl FnMut(usize, Lease, Ended),
    ) -> Event {
        self.expire(now_ns, flows, history, ended);
        let parsed = match wire::parse(datagram) {
            Ok(d) => d,
            Err(wire::WireError::NotOurs) => return Event::Ignored,
            Err(wire::WireError::Malformed) => {
                ResendStats::add(&self.stats.malformed, 1);
                return Event::Ignored;
            }
        };
        match parsed {
            Datagram::Hello { flow_port } => {
                self.hello(now_ns, from, flow_port, flows, history, &mut send)
            }
            Datagram::Nack { flow_port, ranges } => {
                self.nack(now_ns, from, flow_port, ranges, flows, history, &mut send)
            }
            Datagram::Welcome(_) | Datagram::Resend { .. } => Event::Ignored,
        }
    }

    /// The slot whose flow goes to `from`'s address at `flow_port`.
    fn slot_of(from: SocketAddr, flow_port: u16, flows: &[Option<Flow>]) -> Option<usize> {
        let SocketAddr::V4(asker) = from else {
            return None;
        };
        flows.iter().take(MAX_FLOWS).position(|f| {
            f.is_some_and(|f| f.dest.ip() == asker.ip() && f.dest.port() == flow_port)
        })
    }

    fn hello(
        &mut self,
        now_ns: u64,
        from: SocketAddr,
        flow_port: u16,
        flows: &[Option<Flow>],
        history: &History,
        send: &mut impl FnMut(&[u8], SocketAddr) -> bool,
    ) -> Event {
        ResendStats::add(&self.stats.hellos, 1);
        let Some(slot) = Self::slot_of(from, flow_port, flows) else {
            let ours = flows
                .iter()
                .flatten()
                .any(|f| SocketAddr::V4(f.dest).ip() == from.ip());
            if !ours {
                ResendStats::add(&self.stats.strangers, 1);
                return Event::Stranger {
                    asker: from,
                    flow_port,
                };
            }
            ResendStats::add(&self.stats.no_flow, 1);
            self.welcome(from, flow_port, Status::NoFlow, send);
            return Event::NoFlow {
                asker: from,
                flow_port,
            };
        };
        let flow = flows[slot].expect("slot_of found a flow");
        if flow.bytes > MAX_RESENT_PACKET {
            ResendStats::add(&self.stats.too_wide, 1);
            self.welcome(from, flow_port, Status::TooWide, send);
            return Event::TooWide {
                slot,
                bytes: flow.bytes,
            };
        }
        let until_ns = now_ns.saturating_add(LEASE_NS);
        // A lease on another destination was ended by `expire`, so a held
        // lease is this flow's.
        let event = match &mut self.leases[slot] {
            Some(lease) if lease.asker == from => {
                lease.until_ns = until_ns;
                Event::Renewed { slot }
            }
            Some(_) => {
                ResendStats::add(&self.stats.held, 1);
                return Event::Held { slot, asker: from };
            }
            held @ None => {
                *held = Some(Lease {
                    asker: from,
                    dest: flow.dest,
                    until_ns,
                    budget: Budget::full(now_ns),
                });
                history.lease(slot, true);
                ResendStats::add(&self.stats.granted, 1);
                Event::Granted {
                    slot,
                    asker: from,
                    dest: flow.dest,
                }
            }
        };
        self.welcome(from, flow_port, Status::Granted, send);
        event
    }

    fn welcome(
        &mut self,
        to: SocketAddr,
        flow_port: u16,
        status: Status,
        send: &mut impl FnMut(&[u8], SocketAddr) -> bool,
    ) {
        let w = Welcome {
            flow_port,
            status,
            history: HISTORY as u16,
            lease_ms: (LEASE_NS / 1_000_000) as u32,
        };
        wire::write_welcome(&mut self.out, &w);
        if !send(&self.out, to) {
            ResendStats::add(&self.stats.send_errors, 1);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn nack(
        &mut self,
        now_ns: u64,
        from: SocketAddr,
        flow_port: u16,
        ranges: &[u8],
        flows: &[Option<Flow>],
        history: &History,
        send: &mut impl FnMut(&[u8], SocketAddr) -> bool,
    ) -> Event {
        ResendStats::add(&self.stats.nacks, 1);
        let refused = Event::Refused {
            asker: from,
            flow_port,
        };
        let Some(slot) = Self::slot_of(from, flow_port, flows) else {
            ResendStats::add(&self.stats.refused, 1);
            return refused;
        };
        let flow = flows[slot].expect("slot_of found a flow");
        let (Some(lease), Some(kept)) = (self.leases[slot].as_mut(), history.kept(slot)) else {
            ResendStats::add(&self.stats.refused, 1);
            return refused;
        };
        // `on_datagram` ended every lease past its time or of a flow that
        // moved before this NACK (`expire`), so a held lease is live and
        // this flow's: only its asker is left to check.
        if lease.asker != from {
            ResendStats::add(&self.stats.refused, 1);
            return refused;
        }
        let per_s = per_second(self.rate, flow.fpp);
        let fpp = u64::from(flow.fpp);
        let (mut resent, mut unavailable, mut capped) = (0, 0, 0);
        let mut empty = false;
        for r in wire::ranges(ranges) {
            // A range past the ring holds packets it cannot have: its
            // oldest are counted at once, never walked; its newest
            // HISTORY are, the ones most likely still kept and in time.
            let walked = u64::from(r.count).min(HISTORY as u64);
            let older = u64::from(r.count) - walked;
            unavailable += older;
            if empty {
                capped += walked;
                continue;
            }
            let first = clock::from_stamp(r.secs, r.sub, self.rate, kept.newest())
                .wrapping_add(older * fpp);
            for k in 0..walked {
                // An empty budget ends the walk: the rest is capped, not
                // looked up.
                if !lease.budget.ready(now_ns, per_s) {
                    empty = true;
                    capped += walked - k;
                    break;
                }
                let stamp = first.wrapping_add(k * fpp);
                match kept.find(stamp, flow.fpp, flow.dest, &mut self.packet) {
                    Found::Kept(len) => {
                        lease.budget.take(now_ns, per_s);
                        wire::write_resend(&mut self.out, flow_port, &self.packet[..len]);
                        if send(&self.out, lease.asker) {
                            resent += 1;
                        } else {
                            ResendStats::add(&self.stats.send_errors, 1);
                        }
                    }
                    Found::Missing | Found::Torn => unavailable += 1,
                }
            }
        }
        ResendStats::add(&self.stats.resent, resent);
        ResendStats::add(&self.stats.unavailable, unavailable);
        ResendStats::add(&self.stats.capped, capped);
        Event::Nack {
            slot,
            resent,
            unavailable,
            capped,
        }
    }

    /// Ends the leases past their time at `now_ns`, and those whose slot's
    /// flow (`flows`) goes elsewhere now: the TX pass keeps nothing more
    /// for them. Each ended lease goes to `ended` with its slot and why.
    pub fn expire(
        &mut self,
        now_ns: u64,
        flows: &[Option<Flow>],
        history: &History,
        mut ended: impl FnMut(usize, Lease, Ended),
    ) {
        for (slot, held) in self.leases.iter_mut().enumerate() {
            let Some(lease) = *held else {
                continue;
            };
            let why = if flows.get(slot).copied().flatten().map(|f| f.dest) != Some(lease.dest) {
                Ended::FlowChanged
            } else if now_ns >= lease.until_ns {
                Ended::Expired
            } else {
                continue;
            };
            *held = None;
            history.lease(slot, false);
            ResendStats::add(&self.stats.ended, 1);
            ended(slot, lease, why);
        }
    }
}

#[cfg(test)]
mod tests;
