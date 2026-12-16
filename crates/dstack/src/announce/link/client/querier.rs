// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A device process's lookups through its link (dstack #612): each asker
//! has a tag; its queries go to the hub, which sends them from its own
//! query socket ([`super::super::relay`]), and the answers come back to it
//! alone, and so do the hub's refusals of its queries (counted by the
//! asker as failed sends).

use std::collections::HashMap;
use std::io;
use std::net::SocketAddrV4;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::super::wire::ToHub;
use super::{Link, Shared, lock};
use crate::announce::mdns::Datagram;

/// Answers waiting for one asker at most (more are dropped and counted:
/// it reads them every round, 250 ms, and a sweep brings one a device).
pub const WAITING: usize = 1024;

/// The hub's refusals of one asker's queries not taken yet.
#[derive(Default)]
struct Refusals {
    count: AtomicU64,
    last: Mutex<Option<String>>,
}

impl Refusals {
    /// How many since the last take and the last one's reason; `None`
    /// when there was none.
    fn take(&self) -> Option<(u64, String)> {
        let n = self.count.swap(0, Ordering::Relaxed);
        if n == 0 {
            return None;
        }
        let why = lock(&self.last).clone().unwrap_or_default();
        Some((n, why))
    }
}

/// One asker: its answers' queue and its refusals.
struct Asker {
    answers: SyncSender<Datagram>,
    refused: Arc<Refusals>,
}

/// The process's askers on one link, by tag.
#[derive(Default)]
pub(super) struct Queriers {
    askers: Mutex<HashMap<u32, Asker>>,
    next: AtomicU32,
    /// Answers dropped (an asker's queue full).
    dropped: AtomicU64,
}

impl Queriers {
    /// The answer `dns` from `from` to the asker of `tag` (none there: it
    /// is gone, the answer is dropped).
    pub(super) fn deliver(&self, tag: u32, from: SocketAddrV4, dns: Vec<u8>) {
        let Some(tx) = lock(&self.askers).get(&tag).map(|a| a.answers.clone()) else {
            return;
        };
        if tx.try_send(Datagram { bytes: dns, from }).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The hub's refusal (`why`) of a query of the asker of `tag`.
    pub(super) fn refuse(&self, tag: u32, why: String) {
        let Some(refused) = lock(&self.askers).get(&tag).map(|a| Arc::clone(&a.refused)) else {
            return;
        };
        *lock(&refused.last) = Some(why);
        refused.count.fetch_add(1, Ordering::Relaxed);
    }

    /// A new asker: its tag, answers and refusals.
    fn add(&self) -> (u32, Receiver<Datagram>, Arc<Refusals>) {
        let tag = self.next.fetch_add(1, Ordering::Relaxed);
        let (answers, rx) = sync_channel(WAITING);
        let refused = Arc::new(Refusals::default());
        lock(&self.askers).insert(
            tag,
            Asker {
                answers,
                refused: Arc::clone(&refused),
            },
        );
        (tag, rx, refused)
    }
}

/// One asker's way to the hub (see the module); its drop forgets its tag.
pub struct Querier {
    tag: u32,
    shared: Arc<Shared>,
    answers: Receiver<Datagram>,
    refused: Arc<Refusals>,
}

impl Link {
    /// A new asker of lookups on this link.
    pub fn querier(&self) -> Querier {
        let (tag, answers, refused) = self.shared.queriers.add();
        Querier {
            tag,
            shared: Arc::clone(&self.shared),
            answers,
            refused,
        }
    }

    /// Answers dropped so far because an asker's queue was full.
    pub fn answers_dropped(&self) -> u64 {
        self.shared.queriers.dropped.load(Ordering::Relaxed)
    }
}

impl Querier {
    /// The query `dns` (a whole DNS datagram) to the hub; an error at once
    /// while the link is down or its hub relays no query (an older
    /// `dmdns`): never a wait, the asker sends it from its own socket
    /// ([`crate::subscribe::instance::port::Port`]).
    pub fn send(&self, dns: &[u8]) -> io::Result<()> {
        if !super::relays(self.shared.proto.load(Ordering::Relaxed)) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the PC's mDNS hub (dmdns) relays no query (an older dmdns)",
            ));
        }
        let msg = ToHub::Query {
            tag: self.tag,
            dns: dns.to_vec(),
        };
        if lock(&self.shared.inner).send(&msg) {
            return Ok(());
        }
        Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "the PC's mDNS hub (dmdns) is not linked",
        ))
    }

    /// The next answer, waiting at most `wait` (`None` when none came; at
    /// once for a zero wait).
    pub fn recv_within(&self, wait: Duration) -> Option<Datagram> {
        if wait.is_zero() {
            return self.answers.try_recv().ok();
        }
        self.answers.recv_timeout(wait).ok()
    }

    /// The hub's refusals of this asker's queries since the last take: how
    /// many and the last one's reason; `None` when there was none.
    pub fn take_refusals(&self) -> Option<(u64, String)> {
        self.refused.take()
    }
}

impl Drop for Querier {
    fn drop(&mut self) {
        lock(&self.shared.queriers.askers).remove(&self.tag);
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn an_answer_goes_to_its_tag_s_asker_and_a_full_queue_drops_it_counted() {
        let q = Queriers::default();
        let (tx, rx) = sync_channel(1);
        lock(&q.askers).insert(
            7,
            Asker {
                answers: tx,
                refused: Arc::default(),
            },
        );
        let from = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5353);
        q.deliver(7, from, vec![1]);
        q.deliver(7, from, vec![2]);
        q.deliver(8, from, vec![3]);
        assert_eq!(q.dropped.load(Ordering::Relaxed), 1, "the full queue's");
        let d = rx.try_recv().unwrap();
        assert_eq!((d.bytes, d.from), (vec![1], from));
        assert!(rx.try_recv().is_err(), "tag 8 is nobody's");
    }

    #[test]
    fn a_refusal_goes_to_its_tag_s_asker_and_is_taken_once_with_the_last_reason() {
        let q = Queriers::default();
        let (a, _ra, refused_a) = q.add();
        let (b, _rb, refused_b) = q.add();
        assert_ne!(a, b);
        assert_eq!(refused_a.take(), None);
        q.refuse(a, "a query refused: rate".into());
        q.refuse(a, "a query refused: unsent".into());
        q.refuse(99, "nobody's".into());
        assert_eq!(
            refused_a.take(),
            Some((2, "a query refused: unsent".into()))
        );
        assert_eq!(refused_a.take(), None, "taken");
        assert_eq!(refused_b.take(), None, "b's are its own");
    }
}
