// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The client of a dstack device's subscription changes over the info
//! port (dstack #533, [`crate::info::sub_changes`]): page after page from
//! a cursor. dcontroller calls it.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::{Ask, InfoError, TAG, ask_until};
use crate::info::REQUEST_PORT;

/// The pages one [`sub_changes`] asks for at most: the whole record and one
/// page more for changes made while it reads. A literal, tied to the record
/// below (a computed bound's arithmetic is a mutant no read can tell apart).
pub const MAX_SUB_CHANGE_PAGES: usize = 5;
const _: () = assert!(
    MAX_SUB_CHANGE_PAGES == crate::arc::who::KEPT.div_ceil(crate::info::sub_changes::PAGE) + 1
);

/// Where a reader of [`sub_changes`] stands: the record it read (its
/// start) and the last serial it holds of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    /// The record's start, ms since 1970 ([`crate::info::sub_changes`]'s
    /// `started_unix_ms`).
    pub started_unix_ms: u64,
    /// The last serial read.
    pub serial: u32,
}

/// What [`sub_changes`] read ([`crate::info::sub_changes`]'s head table): every
/// change past the reader's cursor, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubChanges {
    /// The record's start (the device's), ms since 1970.
    pub started_unix_ms: u64,
    /// The newest serial the device named; 0 = no change since its start.
    pub newest: u32,
    /// The oldest serial its record held at the last page.
    pub oldest: u32,
    /// The device started again since the cursor's read: its serials began
    /// at 1 again, and `changes` are the new start's from its first kept.
    pub restarted: bool,
    /// Changes past the cursor were dropped from the record (it keeps
    /// [`crate::arc::who::KEPT`]) before this read reached them.
    pub dropped: bool,
    /// The changes past the cursor, oldest first.
    pub changes: Vec<crate::info::sub_changes::Change>,
    /// The cursor to read on from next time.
    pub next: Cursor,
}

/// Who changed the RX subscriptions of the dstack device at `device` with
/// the device id `id` (several devices can share one address, each with its
/// own record, so the id is needed): every change past `from` (`None`: every
/// change the device still holds), asked from `sock` ([`super::unicast_socket`])
/// page after page until the last page holds the device's newest, at most
/// [`MAX_SUB_CHANGE_PAGES`] pages of one record (and those of the record
/// before it when the device started again), each resent every [`super::RESEND`], all within
/// `wait` ([`super::ask`]). Each page's ask carries a tag of its own, and a reply
/// with another tag (a late reply to an earlier ask) is skipped while it
/// waits. A record
/// that began at another time than `from`'s is read from its start
/// ([`SubChanges::restarted`]). dcontroller keeps [`SubChanges::next`] and
/// reads on from it when the device's channel-change notification comes.
///
/// [`InfoError::Timeout`] from a device that is no dstack device or runs a
/// dstack older than dstack #533, from a device whose address's 8700 is
/// held by such an older dstack app on the same PC, or none within `wait`;
/// [`InfoError::Malformed`] for a reply that is no version 1 page
/// ([`crate::info::sub_changes::parse_page`] says why), or when the record's start
/// changes twice in one read.
pub fn sub_changes(
    sock: &UdpSocket,
    device: Ipv4Addr,
    id: [u8; 8],
    from: Option<Cursor>,
    wait: Duration,
) -> Result<SubChanges, InfoError> {
    let deadline = Instant::now() + wait;
    let mut read = SubChanges::default();
    let mut started = from.map(|c| c.started_unix_ms);
    let mut cursor = from.map_or(0, |c| c.serial);
    let mut pages = 0;
    loop {
        let tag = TAG.fetch_add(1, Ordering::Relaxed);
        let asked = Ask::SubChanges { after: cursor, tag };
        let left = deadline.saturating_duration_since(Instant::now());
        // A late reply to an earlier ask carries another tag: skipped
        // while this one waits (a body that is no page is taken, refused
        // below).
        let mine =
            |b: &[u8]| crate::info::sub_changes::parse_page(b).map_or(true, |p| p.tag == tag);
        let body = ask_until(
            sock,
            SocketAddrV4::new(device, REQUEST_PORT),
            Some(id),
            asked,
            left,
            mine,
        )?;
        let page = crate::info::sub_changes::parse_page(&body)
            .map_err(|_| InfoError::Malformed { ask: asked })?;
        if started.is_some_and(|s| s != page.started_unix_ms) {
            // The device started again: read its new record from the start,
            // once. A start that changes again within the read is no
            // device's record (two devices under one id, or a forger).
            if read.restarted {
                return Err(InfoError::Malformed { ask: asked });
            }
            read = SubChanges {
                restarted: true,
                ..SubChanges::default()
            };
            started = Some(page.started_unix_ms);
            cursor = 0;
            pages = 0;
            continue;
        }
        started = Some(page.started_unix_ms);
        if page.oldest > cursor.saturating_add(1) {
            read.dropped = true;
        }
        read.started_unix_ms = page.started_unix_ms;
        read.newest = page.newest;
        read.oldest = page.oldest;
        cursor = page.changes.last().map_or(cursor, |c| c.serial);
        read.changes.extend(page.changes);
        pages += 1;
        if cursor >= page.newest || pages == MAX_SUB_CHANGE_PAGES {
            read.next = Cursor {
                started_unix_ms: page.started_unix_ms,
                serial: cursor,
            };
            return Ok(read);
        }
    }
}
