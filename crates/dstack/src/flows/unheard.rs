// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A receiver that asks for our flow again and again while nothing comes
//! from it (dstack #744). Its patch reads "connected" everywhere, and it
//! hears nothing: our audio does not reach it (a firewall on the way, a port
//! a filter does not know), so it asks anew, and we give each flow up after
//! [`KEEPALIVE_TIMEOUT_NS`](crate::media::tx::KEEPALIVE_TIMEOUT_NS).
//!
//! One give-up is ordinary: a receiver switched off, a source taken off. So
//! a receiver is told from its second give-up in a row, where the later flow
//! was asked for after the earlier one was given up (several flows of one
//! receiver that end together are one), and until [`QUIET_NS`] have passed
//! without another: its flow holds, or it asks no more.
//!
//! [`Unheard`] decides on the caller's clock; the flow server feeds it at
//! its tick, logs, and [`Shown`] carries the first one to the ARC record's
//! TXT ([`crate::announce::UNHEARD_KEY`]) for a controller's alarm.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicU64, Ordering};

/// How long without a give-up ends it. A receiver that hears nothing asks
/// again within a second or two (5 to 6 s from give-up to give-up, measured
/// with a Yamaha AIC128-D on 1.1.2027).
pub const QUIET_NS: u64 = 30_000_000_000;

/// What a look changed, to be told once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// This receiver keeps asking and nothing comes from it: its address
    /// and the port it named last.
    Unheard(SocketAddrV4),
    /// One told had no give-up for [`QUIET_NS`].
    Ended(Ipv4Addr),
}

/// A receiver whose flow was given up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GaveUp {
    dest: SocketAddrV4,
    at: u64,
    told: bool,
}

/// Every receiver given up within [`QUIET_NS`], by address: it may name
/// another port each time it asks.
#[derive(Debug, Default)]
pub struct Unheard {
    receivers: Vec<GaveUp>,
}

impl Unheard {
    /// The flow to `dest`, last heard of at `heard` (when it was asked for,
    /// if nothing came), was given up at `now`.
    pub fn gave_up(&mut self, dest: SocketAddrV4, heard: u64, now: u64) -> Option<Change> {
        let Some(known) = self
            .receivers
            .iter_mut()
            .find(|r| r.dest.ip() == dest.ip() && now.saturating_sub(r.at) < QUIET_NS)
        else {
            self.receivers.retain(|r| r.dest.ip() != dest.ip());
            self.receivers.push(GaveUp {
                dest,
                at: now,
                told: false,
            });
            return None;
        };
        if heard <= known.at {
            // Alive beside the one given up before, not asked for after it.
            return None;
        }
        let first = !known.told;
        *known = GaveUp {
            dest,
            at: now,
            told: true,
        };
        first.then_some(Change::Unheard(dest))
    }

    /// Forgets every receiver without a give-up for [`QUIET_NS`] at `now`;
    /// the ones that were told, in the order they came.
    pub fn look(&mut self, now: u64) -> Vec<Change> {
        let mut ended = Vec::new();
        self.receivers.retain(|r| {
            let stands = now.saturating_sub(r.at) < QUIET_NS;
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
            .min_by_key(|d| *d.ip())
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
