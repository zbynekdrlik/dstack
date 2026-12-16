// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The control side's hand-over to the RX thread ([`RxShared::publish`]):
//! the flow slots' plans and the RX channels' routes, the restart of the
//! rings a new flow feeds (dstack #234), and the (address, port) pairs the
//! plans receive on, for a reader of our flows' packets before the host's
//! stack (dstack #464, [`RxShared::rx_destinations`]).

use std::net::SocketAddrV4;
use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use tracing::info;

use super::destinations::{destination, destinations};
use super::plan::new_flow;
use super::{MAX_FLOWS, RxDestinations, RxPlan, RxRoute, RxShared};

impl RxShared {
    /// Hands the flow slots' plans and the RX channels' routes to the RX
    /// thread (what changed). Routes that leave a flow go first and routes
    /// that join one last, so no channel ever reads another flow's samples.
    /// The plans' (address, port) pairs follow ([`RxShared::rx_destinations`];
    /// a changed set moves its generation and logs one line).
    pub fn publish(
        &self,
        plan: impl Fn(usize) -> RxPlan,
        route: impl Fn(usize) -> Option<RxRoute>,
    ) {
        let _writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let mut changed = false;
        for (rx, cell) in self.routes.iter().enumerate() {
            let have = cell.load(Ordering::Relaxed);
            if have != 0 && have != RxRoute::word(route(rx)) {
                cell.store(0, Ordering::Release);
                changed = true;
            }
        }
        let mut delays = [0u16; MAX_FLOWS];
        // dstack #234: the slots whose flow is new; their rings restart.
        let mut fresh = [false; MAX_FLOWS];
        let mut plans = [RxPlan::default(); MAX_FLOWS];
        for (slot, cell) in self.plans.iter().enumerate() {
            let p = plan(slot);
            plans[slot] = p;
            delays[slot] = p.delay;
            let w = p.words();
            let had = cell.peek();
            if had != w {
                fresh[slot] = new_flow(RxPlan::from_words(had), p);
                cell.write(w);
            }
        }
        for (rx, cell) in self.delays.iter().enumerate() {
            let delay = route(rx).and_then(|r| delays.get(r.flow).copied());
            cell.store(u32::from(delay.unwrap_or(0)), Ordering::Relaxed);
        }
        for (rx, cell) in self.routes.iter().enumerate() {
            let r = route(rx);
            let want = RxRoute::word(r);
            let joins = want != cell.load(Ordering::Relaxed);
            // Before the route is stored, so the pump never reads the new
            // flow's ring unrestarted. The RX thread restarts it again at
            // its next refresh (`Receiver::refresh`): until then it may
            // still write the old flow's packets there.
            if let Some(r) = r
                && (joins || fresh.get(r.flow) == Some(&true))
                && let Some(ring) = self.rings.get(rx)
            {
                ring.restart();
            }
            if joins {
                cell.store(want, Ordering::Release);
                changed = true;
            }
        }
        if changed {
            self.routes_version.fetch_add(1, Ordering::Release);
        }
        let pairs = destinations(self.ip, plans.into_iter().zip(self.slot_ports));
        let moved = {
            let mut held = self
                .destinations
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            held.update(pairs.as_slice()).then(|| held.clone())
        };
        // dstack #464: the kernel ring's match table follows them, less the
        // flows from this PC (local traffic never passes the filter: its
        // pair in the table would read nothing while its socket's copies
        // are dropped, mbc 16.12.2026).
        let remote = plans.map(|p| {
            if self.is_local(p) {
                RxPlan::default()
            } else {
                p
            }
        });
        let ring_pairs = destinations(self.ip, remote.into_iter().zip(self.slot_ports));
        let ring_moved = {
            let mut held = self
                .ring_destinations
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            held.update(ring_pairs.as_slice()).then(|| held.clone())
        };
        // Logged after the lock: a reader's poll never waits on the format.
        if let Some(now) = moved {
            info!(
                generation = now.generation,
                count = now.pairs.len(),
                pairs = ?now.pairs,
                "RX flow destinations changed"
            );
        }
        if let Some(now) = ring_moved {
            self.kring.program(&now);
        }
    }

    /// The pairs the kernel ring's match table is set from (dstack #464):
    /// [`RxShared::rx_destinations`]' less the flows whose transmitter is
    /// on this PC, with a generation of its own.
    pub(super) fn ring_destinations(&self) -> RxDestinations {
        self.ring_destinations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether `plan`'s transmitter is on this PC (`rx/local.rs`): its flow
    /// is local traffic, never in the kernel ring.
    fn is_local(&self, plan: RxPlan) -> bool {
        plan.src.is_some_and(|src| self.local.holds(src))
    }

    /// Where a flow slot's flow (`plan`, its socket's `port`) arrives in
    /// the kernel ring: its destination, `None` without a flow or when its
    /// transmitter is on this PC (dstack #464: local traffic never passes
    /// the filter, so the slot reads its socket in every profile).
    pub(super) fn ring_destination(&self, plan: RxPlan, port: u16) -> Option<SocketAddrV4> {
        (!self.is_local(plan))
            .then(|| destination(self.ip, plan, port))
            .flatten()
    }

    /// The (destination IPv4, UDP port) pairs our RX flows arrive on, as
    /// the flow plan was last published, with their generation (dstack
    /// #464, [`RxDestinations`]): a reader that takes our flows' packets
    /// before the host's stack (dasio's NDIS filter) polls this and sets
    /// its match table again when the generation moved. Never on the hot
    /// path: it takes the publish's own lock for a copy.
    pub fn rx_destinations(&self) -> RxDestinations {
        self.destinations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Flow slot `slot`'s playout point as last published, samples
    /// (dstack #342, [`RxPlan::latency`]: the flow's latency, at least its
    /// frames per packet; a packet counts late past it plus the reader's
    /// step); `None` for a slot without a flow, past the slots, or while
    /// a publish writes the slot (read again).
    pub fn flow_playout(&self, slot: usize) -> Option<u32> {
        let (_, words) = self.plans.get(slot)?.read()?;
        let plan = RxPlan::from_words(words);
        plan.src.map(|_| plan.latency)
    }
}
