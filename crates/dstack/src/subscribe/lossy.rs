// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A flow that keeps losing packets is asked for again (dstack #707).
//!
//! A hardware transmitter with several TX flows skipped 15 % of the packets
//! of one of its two flows to us for 48 minutes (iemmixer, 27.12.2026):
//! never at our box, begun when another receiver of it started, ended by a
//! new request. The loss watch's look a second
//! ([`crate::media::late::RxWatch::watch_at`]) comes here
//! ([`Manager::note_losses`]); a flow with [`LOSS_SECONDS`] bad seconds in
//! a row is stopped and asked for again in one round of
//! [`Manager::tick`].
//!
//! **What bounds it:** a cut is a short silence of that flow, so
//! - only a unicast flow we were granted, only while its transmitter may be
//!   asked now and one request can carry all its channels: the stop and
//!   that request are made together, before any other channel's, so none
//!   of them takes the TX flow it gives back;
//! - one flow of a transmitter at a time, the one asked for longest ago
//!   first;
//! - a pause of [`LOSS_PAUSE_NS`] after the first try, four times as long
//!   after each next; [`LOSS_TRIES`] tries, then the flow stays as it is;
//!   [`LOSS_CLEAN_NS`] without a bad second give the tries back.
//!
//! A second in which our own socket dropped packets is never a bad one:
//! that loss is this box's, and a new flow would not end it. Only Linux
//! tells those drops ([`crate::media::rx::RxShared::socket_drops`]); on
//! Windows, and for packets our card lost, the tries alone bound what a
//! cut in vain costs.

use std::collections::BTreeSet;

use tracing::{info, warn};

use super::resolve::{Advertised, Resolver};
use super::{Action, MAX_FLOWS, Manager};
use crate::media::late::Loss;

/// Bad seconds in a row after which a flow is asked for again.
pub const LOSS_SECONDS: u32 = 5;
/// A second is bad when at least one in this many of its packets is
/// missing.
pub const LOSS_ONE_IN: u64 = 100;
/// Tries for one transmitter's flows before they are left as they are.
pub const LOSS_TRIES: u32 = 5;
/// The pause after the first try; each next is four times as long.
pub const LOSS_PAUSE_NS: u64 = 10_000_000_000;
/// This long without a bad second and a transmitter's tries start again.
pub const LOSS_CLEAN_NS: u64 = 600_000_000_000;
/// Transmitters kept at most; with that many, no other's flow is asked for
/// again.
pub const MAX_LOSSY: usize = 64;

/// How often a transmitter's flows were asked for again because of loss
/// ([`Manager::loss_asks`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LossAsks {
    /// Since the device started.
    pub count: u64,
    /// The newest's wall time, ms since the Unix epoch.
    pub last_unix_ms: u64,
}

/// A flow's losses, as the looks since it was made found them.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct LossRun {
    /// The slot's packet count at the last look; `None` before the first,
    /// which only learns it.
    packets: Option<u64>,
    /// Bad seconds in a row.
    seconds: u32,
}

/// A transmitter whose flow was asked for again because of loss.
#[derive(Debug, Clone, Copy)]
pub(super) struct Lossy {
    pub(super) asks: LossAsks,
    /// Its newest try, on the control side's clock.
    pub(super) last: u64,
    /// Tries since it last ran clean.
    pub(super) tries: u32,
    /// Its newest bad second.
    pub(super) bad: u64,
    /// That its flow is left as it is was said.
    pub(super) told: bool,
}

/// The pause after the `tries`-th try.
fn pause(tries: u32) -> u64 {
    LOSS_PAUSE_NS << (2 * tries.saturating_sub(1))
}

impl Manager {
    /// One look of the loss watch, at `now`: `packets` holds each flow
    /// slot's packet count, `losses` what the slots lost since the look
    /// before. A second is bad for a flow when at least one in
    /// [`LOSS_ONE_IN`] of its packets is missing and our socket dropped
    /// none.
    pub fn note_losses(&mut self, now: u64, packets: &[u64; MAX_FLOWS], losses: &[Loss]) {
        for (slot, flow) in self.flows.iter_mut().enumerate() {
            let Some(f) = flow.as_mut() else { continue };
            let Some(before) = f.loss.packets.replace(packets[slot]) else {
                continue;
            };
            let got = packets[slot].saturating_sub(before);
            let bad = losses.iter().any(|l| {
                let gone = l.frames / u64::from(f.fpp.max(1));
                l.slot == slot && l.drops == 0 && gone > 0 && gone * LOSS_ONE_IN >= gone + got
            });
            if !bad {
                f.loss.seconds = 0;
                continue;
            }
            f.loss.seconds = f.loss.seconds.saturating_add(1);
            if let Some(p) = self.lossy.get_mut(&f.to) {
                p.bad = now;
            }
        }
    }

    /// How often a flow of the transmitter of the flow in `slot` was asked
    /// for again because of loss; `None` for never.
    pub fn loss_asks(&self, slot: usize) -> Option<LossAsks> {
        let f = self.flows.get(slot)?.as_ref()?;
        Some(self.lossy.get(&f.to)?.asks)
    }

    /// Ends each flow that keeps losing and asks for it again, when that
    /// may be done now (see the module).
    pub(super) fn ask_lossy(
        &mut self,
        resolver: &dyn Resolver,
        now: u64,
        packets: &[u64; MAX_FLOWS],
        out: &mut Vec<Action>,
    ) {
        for p in self.lossy.values_mut() {
            if now.saturating_sub(p.bad) >= LOSS_CLEAN_NS {
                (p.tries, p.told) = (0, false);
            }
        }
        let mut losing: Vec<(u64, usize)> = self
            .flows
            .iter()
            .enumerate()
            .filter_map(|(slot, f)| Some((slot, f.as_ref()?)))
            .filter(|(_, f)| f.loss.seconds >= LOSS_SECONDS)
            .map(|(slot, f)| (f.since, slot))
            .collect();
        losing.sort_unstable();
        for (_, slot) in losing {
            let Some(f) = self.flows[slot].clone() else {
                continue;
            };
            // A multicast flow is its transmitter's own: never ended here.
            let (to, Some(handle)) = (f.to, f.handle) else {
                continue;
            };
            // A request made this round is in flight: one flow at a time.
            if !self.may_request(to, now) || !self.loss_try(slot, now) {
                continue;
            }
            let Some(waiting) = self.waiting_of(slot, resolver) else {
                continue;
            };
            let p = self.lossy.entry(to).or_insert(Lossy {
                asks: LossAsks {
                    count: 0,
                    last_unix_ms: 0,
                },
                last: now,
                tries: 0,
                bad: now,
                told: false,
            });
            p.asks = LossAsks {
                count: p.asks.count + 1,
                last_unix_ms: crate::stream::wake::unix_ms_now(),
            };
            p.last = now;
            p.tries += 1;
            info!(
                slot = slot + 1,
                device = %f.name,
                attempt = p.tries,
                of = LOSS_TRIES,
                "RX flow keeps losing packets that never reached our socket: it is ended and asked for again (dstack #707)"
            );
            out.push(Action::Stop { to, handle });
            self.ask_again(slot, now);
            out.extend(self.request(&waiting, now, packets, false));
        }
    }

    /// Whether the losing flow in `slot` has a try left and its
    /// transmitter's pause is over; a flow left as it is is said once.
    fn loss_try(&mut self, slot: usize, now: u64) -> bool {
        let Some(f) = &self.flows[slot] else {
            return false;
        };
        let full = self.lossy.len() >= MAX_LOSSY;
        let Some(p) = self.lossy.get_mut(&f.to) else {
            return !full;
        };
        if p.tries < LOSS_TRIES {
            return p.tries == 0 || now.saturating_sub(p.last) >= pause(p.tries);
        }
        if !p.told {
            p.told = true;
            warn!(
                slot = slot + 1,
                device = %f.name,
                tries = p.tries,
                "RX flow keeps losing packets although it was asked for again: it stays as it is until it runs clean (dstack #707)"
            );
        }
        false
    }

    /// The channels of the flow in `slot` with their records, in RX order,
    /// when one request can carry them all ([`Manager::request`]): every
    /// record known (one at another address left the flow in
    /// [`Manager::reresolve`] already), at our rate, in one format, with
    /// the slots and a frame count for them. `None` otherwise: the flow is
    /// kept, a bad one is better than none.
    fn waiting_of(&self, slot: usize, resolver: &dyn Resolver) -> Option<Vec<(usize, Advertised)>> {
        let format = |a: &Advertised| (a.nchan, a.bits, a.dbcp1);
        let mut waiting: Vec<(usize, Advertised)> = Vec::new();
        let mut ids = BTreeSet::new();
        for (rx, route) in self.routes.iter().enumerate() {
            let Some(r) = route.as_ref().filter(|r| r.flow.slot == slot) else {
                continue;
            };
            let a = resolver.lookup(&r.sub.tx_device, &r.sub.tx_channel)?;
            let first = waiting.first().map_or(a, |w| w.1);
            if a.rate != self.rate || format(&a) != format(&first) {
                return None;
            }
            ids.insert(a.tx_channel_id);
            waiting.push((rx, a));
        }
        let first = waiting.first()?.1;
        self.unicast_fpp(self.source_of(&waiting), &first)?;
        (ids.len() <= self.flow_slots(&first)).then_some(waiting)
    }
}
