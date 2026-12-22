// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The client of a dstack device's resend links over the info port (dstack
//! #524, [`crate::info::resend_links`]): the state read page by page and
//! the switch of one link. dcontroller calls them.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::{Ask, InfoError, TAG, ask_until};
use crate::info::REQUEST_PORT;

/// The pages one [`resend_state`] asks for at most: every flow slot's,
/// and one page more for slots listed while it reads. A literal, tied to
/// the slots below.
pub const MAX_RESEND_PAGES: usize = 5;
const _: () = assert!(
    MAX_RESEND_PAGES == crate::media::rx::MAX_FLOWS.div_ceil(crate::info::resend_links::PAGE) + 1
);

/// The resend links of the dstack device at `device` with the device id
/// `id` (several devices can share one address, each with its own links):
/// its links and every listed slot's state, target, lease and counters
/// ([`crate::info::resend_links`]'s tables), asked from `sock`
/// ([`super::unicast_socket`]) page after page until a page says no more, at most
/// [`MAX_RESEND_PAGES`], each page with a tag of its own (a late reply to
/// an earlier ask is skipped), all within `wait`. The head is the last
/// page's; `more` is false. dcontroller polls it every few seconds per
/// device with a link, and diffs the counts of two reads.
///
/// [`InfoError::Timeout`] from a device that is no dstack device or runs a
/// dstack older than v0.6.267, from a device whose address's 8700 is held
/// by such an older dstack app on the same PC, or none within `wait`;
/// [`InfoError::Malformed`] for a reply that is no version 1 body
/// ([`crate::info::resend_links::parse_state`] says why), pages from two
/// starts of the device, a page that lists a slot not past the last one
/// read or says more with none, or more still at the page bound.
pub fn resend_state(
    sock: &UdpSocket,
    device: Ipv4Addr,
    id: [u8; 8],
    wait: Duration,
) -> Result<crate::info::resend_links::ResendState, InfoError> {
    use crate::info::resend_links::{ResendState, parse_state};
    let deadline = Instant::now() + wait;
    let mut slots = Vec::new();
    let mut started = None;
    let mut after = 0;
    for _ in 0..MAX_RESEND_PAGES {
        let tag = TAG.fetch_add(1, Ordering::Relaxed);
        let asked = Ask::ResendState { after, tag };
        let left = deadline.saturating_duration_since(Instant::now());
        // A late reply to an earlier ask carries another tag: skipped
        // while this one waits (a body that does not read is taken,
        // refused below).
        let mine = |b: &[u8]| parse_state(b).map_or(true, |p| p.tag == tag);
        let body = ask_until(
            sock,
            SocketAddrV4::new(device, REQUEST_PORT),
            Some(id),
            asked,
            left,
            mine,
        )?;
        let page = parse_state(&body).map_err(|_| InfoError::Malformed { ask: asked })?;
        // Pages from two starts of the device do not belong together; a
        // page lists only slots past `after`, and one that says more moves
        // on: anything else never ends.
        let stuck = page.slots.iter().any(|e| u32::from(e.slot) <= after)
            || page.more && page.slots.is_empty();
        if stuck || started.is_some_and(|s| s != page.started_unix_ms) {
            return Err(InfoError::Malformed { ask: asked });
        }
        started = Some(page.started_unix_ms);
        after = page.slots.last().map_or(after, |e| u32::from(e.slot));
        slots.extend_from_slice(&page.slots);
        if !page.more {
            return Ok(ResendState {
                slots,
                more: false,
                ..page
            });
        }
    }
    // Still more at the page bound: no whole read.
    Err(InfoError::Malformed {
        ask: Ask::ResendState { after, tag: 0 },
    })
}

/// Switches the resend link of the dstack device `receiver` (any case) at
/// `device` (with the device id `id`, when given) from the device `source`
/// (any case) on or off, asked from `sock` ([`super::unicast_socket`]) and resent
/// every [`super::RESEND`] for up to `wait`; the reply's `outcome` says what it
/// came to ([`crate::info::resend_links`]). A resent request reads its first
/// outcome within 10 s of it and is applied once. A device older than v0.6.322
/// applies every copy: after a lost reply it reads `unchanged`, and a late
/// copy of an earlier request can set the link back, so read the state again
/// before showing it.
///
/// [`InfoError::Timeout`] from a device of another name, a device that is
/// no dstack device or older than v0.6.267, or none within `wait`;
/// [`InfoError::Malformed`] for a reply that is no version 1 body.
pub fn resend_switch(
    sock: &UdpSocket,
    device: Ipv4Addr,
    id: Option<[u8; 8]>,
    receiver: &str,
    source: &str,
    on: bool,
    wait: Duration,
) -> Result<crate::info::resend_links::Switched, InfoError> {
    use crate::info::resend_links::{Name, parse_switched};
    let tag = TAG.fetch_add(1, Ordering::Relaxed);
    let asked = Ask::ResendSwitch {
        tag,
        on,
        receiver: Name::new(receiver),
        source: Name::new(source),
    };
    let mine = |b: &[u8]| parse_switched(b).map_or(true, |s| s.tag == tag);
    let body = ask_until(
        sock,
        SocketAddrV4::new(device, REQUEST_PORT),
        id,
        asked,
        wait,
        mine,
    )?;
    parse_switched(&body).map_err(|_| InfoError::Malformed { ask: asked })
}
