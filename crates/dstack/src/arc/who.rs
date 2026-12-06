// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Who changed an RX subscription (#533): the ARC server logs each change
//! with the request's peer and opcode, and the source before and after.
//! The ARC header carries no controller identity, so the UDP source address
//! of the request is the only identity there is (#533's finding,
//! issuecomment-7302704035). `sub_changes` is the pure part: the
//! channels whose subscription differs between two looks of the state.
//! The server also keeps the last [`KEPT`] changes in the device's
//! [`Record`], which dcontroller reads over the info port
//! ([`crate::info::sub_changes`]).

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Mutex, PoisonError};

use super::op;
use crate::device::Subscription;
use crate::info::sub_changes::{Change, PAGE, Page, Source};

/// Whether a request with this first opcode can change an RX subscription:
/// a subscribe (0x3010, Dante Controller's and inferno's, also its
/// unsubscribe), netaudio's unsubscribe (0x3014), and a device rename (our
/// own RX subscribed to our own TX follow the name). Only these keep the
/// state before the request.
pub(crate) fn can_change(op1: u16) -> bool {
    matches!(
        op1,
        op::RX_SUBSCRIBE | op::RX_UNSUBSCRIBE | op::DEVICE_RENAME
    )
}

/// One RX channel's subscription change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SubChange {
    /// The RX channel, from 1 (as Dante Controller and the log name it).
    pub channel: usize,
    /// The subscription before; `None` when there was none.
    pub from: Option<Subscription>,
    /// The same after the request.
    pub to: Option<Subscription>,
}

/// The changes of the RX channels `rx` (from 0) between `before` and
/// `after`, in `rx`'s order: a channel named twice, or one whose
/// subscription is the same after, gives no line.
pub(crate) fn sub_changes(
    before: &[Option<Subscription>],
    after: &[Option<Subscription>],
    rx: &[usize],
) -> Vec<SubChange> {
    let mut out: Vec<SubChange> = Vec::new();
    for &i in rx {
        let (was, now) = (at(before, i), at(after, i));
        if was == now || out.iter().any(|c| c.channel == i + 1) {
            continue;
        }
        out.push(SubChange {
            channel: i + 1,
            from: was.cloned(),
            to: now.cloned(),
        });
    }
    out
}

fn at(subs: &[Option<Subscription>], i: usize) -> Option<&Subscription> {
    subs.get(i).and_then(Option::as_ref)
}

/// A source as the change line names it: `<tx channel>@<tx device>`, or
/// `-` for none.
pub(crate) fn label(sub: Option<&Subscription>) -> String {
    sub.map_or_else(
        || "-".to_string(),
        |s| format!("{}@{}", s.tx_channel, s.tx_device),
    )
}

/// The changes a device keeps: the last ones, older ones dropped.
pub const KEPT: usize = 32;

/// The device's last [`KEPT`] RX subscription changes, each with the
/// request's peer and opcode (dstack #533). Built once with its room: a
/// full record drops its oldest change, so adding allocates nothing. Its
/// own lock is taken by the ARC server for a change and by the info server
/// for a page, never with another lock held after it.
#[derive(Debug)]
pub struct Record(Mutex<Kept>);

#[derive(Debug)]
struct Kept {
    changes: VecDeque<Change>,
    /// The changes recorded since the start: the newest one's serial.
    recorded: u32,
    /// When the record began (the device's start), ms since 1970: serials
    /// begin at 1 again in a new one.
    started_unix_ms: u64,
}

impl Default for Record {
    fn default() -> Self {
        Self::new()
    }
}

impl Record {
    /// An empty record with room for [`KEPT`] changes, begun now.
    pub fn new() -> Self {
        Self::started_at(crate::stream::wake::unix_ms_now())
    }

    /// An empty record begun at `started_unix_ms`.
    pub fn started_at(started_unix_ms: u64) -> Self {
        Record(Mutex::new(Kept {
            changes: VecDeque::with_capacity(KEPT),
            recorded: 0,
            started_unix_ms,
        }))
    }

    /// Records `c`, made by a request with the opcode `op` from `peer`, at
    /// `time_unix_ms`: the next serial (from 1). A peer that is no IPv4
    /// address (the ARC socket is IPv4) is kept as 0.0.0.0.
    pub(crate) fn add(&self, time_unix_ms: u64, peer: SocketAddr, op: u16, c: &SubChange) {
        let peer = match peer {
            SocketAddr::V4(p) => p,
            SocketAddr::V6(p) => SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, p.port()),
        };
        let source =
            |s: &Option<Subscription>| s.as_ref().map(|s| Source::new(&s.tx_channel, &s.tx_device));
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        kept.recorded = kept.recorded.saturating_add(1);
        if kept.changes.len() == KEPT {
            kept.changes.pop_front();
        }
        let serial = kept.recorded;
        kept.changes.push_back(Change {
            serial,
            time_unix_ms,
            peer,
            op,
            rx_channel: u16::try_from(c.channel).unwrap_or(u16::MAX),
            from: source(&c.from),
            to: source(&c.to),
        });
    }

    /// The page after the serial `after` (`sequence` and `tag` 0: the reply
    /// sets them): at most [`PAGE`] changes past it, oldest first, the
    /// newest serial, the oldest kept and the record's start.
    pub fn page(&self, after: u32) -> Page {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Page {
            sequence: 0,
            tag: 0,
            after,
            started_unix_ms: kept.started_unix_ms,
            newest: kept.recorded,
            oldest: kept.changes.front().map_or(0, |c| c.serial),
            changes: kept
                .changes
                .iter()
                .filter(|c| c.serial > after)
                .take(PAGE)
                .copied()
                .collect(),
        }
    }

    /// The room the record holds without growing.
    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .changes
            .capacity()
    }
}
