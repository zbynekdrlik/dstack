// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Closing a kernel ring the filter detached, and opening one again
//! (dstack #464). An open handle keeps dasio's filter in STOP_PENDING, so
//! after a detach (a pause, a NIC rebind, the filter's stop) the ring's
//! handle has to go soon; and the ring comes back without a restart of the
//! application.
//!
//! **Who does it:** the control side only ([`Shared::tend`], the daemon's
//! tick). The close unmaps the ring and the open asks the driver: neither
//! ever runs on the pump or the RX thread.
//!
//! **Why no reader is in the mapping at the close.** Two threads read it
//! without a lock: the ring's writer (a drain, from `RingSide::prepare` to
//! its `finish`) and, under the low-latency split, the RX thread
//! ([`Shared::copies`]). Each has a [`Section`], a count that is odd while
//! it is inside: it raises the count, THEN reads the ring's pointer, and
//! uses the ring only until it raises the count again. The control side
//! sets the pointer to null, THEN reads both counts ([`Shared::retire`]).
//! All four are sequentially consistent, so in their one order either the
//! pointer's null comes first and the reader gets no ring, or the reader's
//! raise comes first and the control side sees the odd count. It closes
//! only when each count was even or is another one now ([`Section::past`]):
//! the section it saw is over and every later one gets no ring. Nothing
//! waits: a reader still inside is looked at again at the next round,
//! however long it takes.
//!
//! **What is lost at the close:** nothing. The ring is closed after its
//! writer said it is done with it ([`Shared::done_with`]: the ring read
//! once more, every slot back on its socket). When no drain ran for
//! [`NO_DRAIN_NS`] after the detach (an app that stopped pulling) it is
//! closed all the same: what is unread is then long past its playout.
//!
//! **Opening again** needs the writer's word too (a slot still on the old
//! ring must not take the new one for it, and a ring nobody reads is
//! none), then comes [`FIRST_WAIT`] after the close, each further try at
//! twice the wait before, at most a minute. A ring that did not last a
//! minute leaves the wait growing, so a filter that comes and goes costs a
//! few log lines a minute at most.

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use tracing::info;

use super::{Attached, Fallback, Shared};
use crate::media::dscp::retry::{LONGEST_WAIT, next_wait};

/// The wait from a ring's close to the first try for the next: a rebind of
/// the adapter or a restart of the filter takes a few seconds.
pub(super) const FIRST_WAIT: Duration = Duration::from_secs(5);

/// How long after the detach the control side waits for the writer to read
/// the ring once more before it closes the ring without it. It decides
/// only what is lost (nothing still in time), never whether the close is
/// safe (the [`Section`]s do).
pub(super) const NO_DRAIN_NS: u64 = 1_000_000_000;

/// One reader thread's stays in the ring's mapping (module doc).
#[derive(Debug, Default)]
pub(super) struct Section(AtomicU64);

impl Section {
    /// The reader goes in: before it reads the ring's pointer.
    pub(super) fn enter(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }

    /// The reader is out: it uses nothing of the ring any more.
    pub(super) fn leave(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }

    /// The count now (odd: the reader is inside).
    pub(super) fn count(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    /// Whether the reader is out of the stay it was in, if any, when the
    /// count was `seen`.
    pub(super) fn past(&self, seen: u64) -> bool {
        seen.is_multiple_of(2) || self.count() != seen
    }
}

/// A ring no reader can reach any more, and the readers' counts right
/// after that.
#[derive(Debug)]
pub(super) struct Retired {
    ring: Arc<Attached>,
    drain: u64,
    look: u64,
}

/// The control side's state between its rounds.
#[derive(Debug, Default)]
pub(super) struct Keeper {
    /// When the open ring was first seen attached.
    since: Option<u64>,
    /// When it was first seen detached.
    detached: Option<u64>,
    /// Retired, not closed yet: a reader was still inside.
    closing: Option<Retired>,
    /// When the next open is tried (`None`: a ring is open, or none ever
    /// was).
    next: Option<u64>,
    /// The wait before that try (`None`: none yet, or a ring lasted).
    wait: Option<Duration>,
    /// The reason told last for a refused try.
    told: Option<Fallback>,
}

fn ns(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

impl Keeper {
    /// The next try comes a wait after `now`: [`FIRST_WAIT`], then twice
    /// the one before. Returns the wait.
    fn put_off(&mut self, now: u64) -> Duration {
        let wait = self.wait.map_or(FIRST_WAIT, next_wait);
        self.wait = Some(wait);
        self.next = Some(now.saturating_add(ns(wait)));
        wait
    }
}

impl Shared {
    /// The control side's round at its clock `now`, ns: closes a ring the
    /// filter detached, and opens one again on the adapter holding `ip`
    /// (module doc). `true` when it opened one: its match table is to be
    /// set ([`Shared::program`]).
    pub(in crate::media::rx) fn tend(&self, now: u64, ip: Ipv4Addr) -> bool {
        let mut k = self.keeper.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(ring) = self.attached() {
            if !ring.mem.detached() {
                k.since.get_or_insert(now);
                return false;
            }
            let detached = *k.detached.get_or_insert(now);
            let done = self.is_done_with(ring.number);
            if !done && now.saturating_sub(detached) < NO_DRAIN_NS {
                return false;
            }
            let lasted = detached.saturating_sub(k.since.unwrap_or(detached));
            if lasted >= ns(LONGEST_WAIT) {
                k.wait = None;
            }
            k.closing = self.retire();
        }
        if let Some(r) = k.closing.take() {
            if !self.drain.past(r.drain) || !self.look.past(r.look) {
                k.closing = Some(r);
                return false;
            }
            // The last holder: its handle closes here, the mapping with it.
            drop(r.ring);
            let wait = k.put_off(now);
            info!(
                next_try_s = wait.as_secs(),
                "RX kernel ring closed after the filter detached it: our flows read their sockets until it opens again"
            );
        }
        if k.next.is_none_or(|next| now < next) || !self.is_done_with(self.opened()) {
            return false;
        }
        match self.open(ip) {
            Ok(ring) => {
                *k = Keeper {
                    since: Some(now),
                    wait: k.wait,
                    ..Keeper::default()
                };
                self.attach(ring)
            }
            Err(why) => {
                let wait = k.put_off(now);
                if k.told.replace(why) != Some(why) {
                    info!(
                        why = %why,
                        next_try_s = wait.as_secs(),
                        "RX kernel ring not open again: the flows read their sockets, asked again at growing waits"
                    );
                }
                false
            }
        }
    }

    /// Takes the open ring from its readers: no section entered from now
    /// on gets it. The filter's table went with it.
    fn retire(&self) -> Option<Retired> {
        let mut table = self
            .programmed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let ring = table.unset()?;
        self.live.store(std::ptr::null_mut(), Ordering::SeqCst);
        // After the pointer (module doc).
        let (drain, look) = (self.drain.count(), self.look.count());
        self.active.write(super::active_words(&[]));
        self.counts.detached.store(true, Ordering::Relaxed);
        self.set_ring_slots(0);
        Some(Retired { ring, drain, look })
    }

    /// The ring's writer is done with ring number `number`: it read it
    /// once more, or found it gone, and every slot is back on its socket.
    pub(in crate::media::rx) fn done_with(&self, number: u64) {
        self.done.store(number, Ordering::SeqCst);
    }

    fn is_done_with(&self, number: u64) -> bool {
        self.done.load(Ordering::SeqCst) == number
    }
}

#[cfg(test)]
mod tests;
