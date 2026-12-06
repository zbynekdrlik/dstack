// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Who changed an RX subscription (#533): the ARC server logs each change
//! with the request's peer and opcode, and the source before and after.
//! The ARC header carries no controller identity, so the UDP source address
//! of the request is the only identity there is (#533's finding,
//! issuecomment-7302704035). [`sub_changes`] is the pure part: the
//! channels whose subscription differs between two looks of the state.

use super::op;
use crate::device::Subscription;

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
    /// `<tx channel>@<tx device>`, or `-` when there was none.
    pub from: String,
    /// The same after the request.
    pub to: String,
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
            from: label(was),
            to: label(now),
        });
    }
    out
}

fn at(subs: &[Option<Subscription>], i: usize) -> Option<&Subscription> {
    subs.get(i).and_then(Option::as_ref)
}

fn label(sub: Option<&Subscription>) -> String {
    sub.map_or_else(
        || "-".to_string(),
        |s| format!("{}@{}", s.tx_channel, s.tx_device),
    )
}
