// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A device process's lookups through its link (dstack #612): each asker
//! has a tag; its queries go to the hub, which sends them from its own
//! query socket ([`super::super::relay`]), and the answers come back to it
//! alone.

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

/// The process's askers on one link, by tag.
#[derive(Default)]
pub(super) struct Queriers {
    askers: Mutex<HashMap<u32, SyncSender<Datagram>>>,
    next: AtomicU32,
    /// Answers dropped (an asker's queue full).
    dropped: AtomicU64,
}

impl Queriers {
    /// The answer `dns` from `from` to the asker of `tag` (none there: it
    /// is gone, the answer is dropped).
    pub(super) fn deliver(&self, tag: u32, from: SocketAddrV4, dns: Vec<u8>) {
        let Some(tx) = lock(&self.askers).get(&tag).cloned() else {
            return;
        };
        if tx.try_send(Datagram { bytes: dns, from }).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// One asker's way to the hub (see the module); its drop forgets its tag.
pub struct Querier {
    tag: u32,
    shared: Arc<Shared>,
    answers: Receiver<Datagram>,
}

impl Link {
    /// A new asker of lookups on this link.
    pub fn querier(&self) -> Querier {
        let q = &self.shared.queriers;
        let tag = q.next.fetch_add(1, Ordering::Relaxed);
        let (tx, answers) = sync_channel(WAITING);
        lock(&q.askers).insert(tag, tx);
        Querier {
            tag,
            shared: Arc::clone(&self.shared),
            answers,
        }
    }

    /// Answers dropped so far because an asker's queue was full.
    pub fn answers_dropped(&self) -> u64 {
        self.shared.queriers.dropped.load(Ordering::Relaxed)
    }
}

impl Querier {
    /// The query `dns` (a whole DNS datagram) to the hub; an error at once
    /// while the link is down (never a wait: the asker asks again on its
    /// own schedule).
    pub fn send(&self, dns: &[u8]) -> io::Result<()> {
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
        lock(&q.askers).insert(7, tx);
        let from = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5353);
        q.deliver(7, from, vec![1]);
        q.deliver(7, from, vec![2]);
        q.deliver(8, from, vec![3]);
        assert_eq!(q.dropped.load(Ordering::Relaxed), 1, "the full queue's");
        let d = rx.try_recv().unwrap();
        assert_eq!((d.bytes, d.from), (vec![1], from));
        assert!(rx.try_recv().is_err(), "tag 8 is nobody's");
    }
}
