// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A receiver that asks for our flow again and again while nothing comes
//! from it (dstack #744). Its patch reads "connected" everywhere, and it
//! hears nothing: our audio does not reach it (a firewall on the way, a port
//! a filter does not know), so it asks anew, and we give each flow up after
//! [`KEEPALIVE_TIMEOUT_NS`].
//!
//! One give-up is ordinary: a receiver switched off, a source taken off. So
//! a receiver is told from its second give-up in a row: the later flow was
//! asked for after the earlier one was given up, and neither was heard
//! longer than [`HARDLY_NS`] after it was asked for (several flows that end
//! together are one, and a flow that had held is none). It is told until a
//! flow asked for later has held for [`HELD_NS`], or [`QUIET_NS`] have
//! passed without another give-up: it asks no more.
//!
//! A receiver that asks for the same port again before its flow is given up
//! keeps that flow alive by asking and is not told; its asking is no sign
//! that it is heard, so one told already stays told.
//!
//! [`Unheard`] decides on the caller's clock; the flow server feeds it at
//! its tick, logs, and [`Shown`] carries the first one to the ARC record's
//! TXT ([`crate::announce::UNHEARD_KEY`]) for a controller's alarm.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::media::tx::KEEPALIVE_TIMEOUT_NS;

/// How long after it was asked for a flow may still be heard and count as
/// one that hears nothing: the Yamaha AIC128-D of 1.1.2027 sent one
/// keepalive, 1.9 s after it asked.
pub const HARDLY_NS: u64 = KEEPALIVE_TIMEOUT_NS;

/// How long a flow must hold for its receiver to be heard again.
pub const HELD_NS: u64 = 30_000_000_000;

/// How long without a give-up ends it. That card asked every 5.5 s; a dstack
/// receiver waits longer each time, up to
/// [`RETRY_MAX_NS`](crate::subscribe::RETRY_MAX_NS), and its flow then lives
/// for the keepalive timeout.
pub const QUIET_NS: u64 = 90_000_000_000;
const _: () = assert!(QUIET_NS > crate::subscribe::RETRY_MAX_NS + 2 * KEEPALIVE_TIMEOUT_NS);

/// A flow's receiver and its two times, control-side ns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowTimes {
    pub slot: usize,
    pub dest: SocketAddrV4,
    /// When the receiver asked for it (again, after it was given up).
    pub asked: u64,
    /// When something last came from the receiver; `asked` if nothing did.
    pub heard: u64,
    /// The receiving device's name as it asked: several devices stand on
    /// one address.
    pub device: String,
}

/// What a look changed, to be told once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// This receiver keeps asking and nothing comes from it: its address
    /// and the port it named then.
    Unheard(SocketAddrV4),
    /// One told holds a flow again, or had no give-up for [`QUIET_NS`].
    Ended(Ipv4Addr),
}

/// A receiver whose flow was given up.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GaveUp {
    device: String,
    /// Once told it stays the same, so the announced record does too.
    dest: SocketAddrV4,
    at: u64,
    told: bool,
}

impl GaveUp {
    /// Whether `flow` goes to this receiver.
    fn is(&self, flow: &FlowTimes) -> bool {
        self.dest.ip() == flow.dest.ip() && self.device == flow.device
    }
}

/// Every receiver given up lately, by address and name: it may name another port each
/// time it asks.
#[derive(Debug, Default)]
pub struct Unheard {
    receivers: Vec<GaveUp>,
}

impl Unheard {
    /// `flow` was given up at `now`.
    pub fn gave_up(&mut self, flow: &FlowTimes, now: u64) -> Option<Change> {
        if flow.heard.saturating_sub(flow.asked) > HARDLY_NS {
            // It held: its receiver was there, and is gone now.
            return None;
        }
        let dest = flow.dest;
        let Some(known) = self.receivers.iter_mut().find(|r| r.is(flow)) else {
            self.receivers.push(GaveUp {
                device: flow.device.clone(),
                dest,
                at: now,
                told: false,
            });
            return None;
        };
        if flow.asked <= known.at {
            // Alive beside the one given up before, not asked for after it.
            return None;
        }
        known.at = now;
        if known.told {
            return None;
        }
        known.told = true;
        known.dest = dest;
        Some(Change::Unheard(dest))
    }

    /// Whether a receiver stands here, told or not: only then does
    /// [`look`](Self::look) need the live flows.
    pub fn is_empty(&self) -> bool {
        self.receivers.is_empty()
    }

    /// Forgets at `now` every receiver that holds one of the `live` flows,
    /// asked for after its last give-up, for [`HELD_NS`], and every one
    /// without a give-up for [`QUIET_NS`]; returns the ones that were told.
    pub fn look(&mut self, live: &[FlowTimes], now: u64) -> Vec<Change> {
        let mut ended = Vec::new();
        self.receivers.retain(|r| {
            let holds = live
                .iter()
                .any(|f| r.is(f) && f.asked > r.at && f.heard.saturating_sub(f.asked) >= HELD_NS);
            let stands = !holds && now.saturating_sub(r.at) < QUIET_NS;
            if !stands && r.told {
                ended.push(Change::Ended(*r.dest.ip()));
            }
            stands
        });
        ended
    }

    /// The receiver to show: of several told, the lowest address.
    pub fn first(&self) -> Option<SocketAddrV4> {
        self.receivers
            .iter()
            .filter(|r| r.told)
            .map(|r| r.dest)
            .min_by_key(|d| (*d.ip(), d.port()))
    }
}

/// [`Unheard::first`] as last set, for the ARC record's states.
#[derive(Debug, Default)]
pub struct Shown(AtomicU64);

impl Shown {
    pub fn set(&self, first: Option<SocketAddrV4>) {
        let word = first.map_or(0, |d| {
            1 << 48 | u64::from(u32::from(*d.ip())) << 16 | u64::from(d.port())
        });
        self.0.store(word, Ordering::Relaxed);
    }

    pub fn now(&self) -> Option<SocketAddrV4> {
        let word = self.0.load(Ordering::Relaxed);
        (word != 0).then(|| {
            SocketAddrV4::new(
                Ipv4Addr::from_bits((word >> 16) as u32),
                (word & 0xffff) as u16,
            )
        })
    }
}

#[cfg(test)]
mod tests;
