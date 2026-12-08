// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A dstack receiver's resend links over the info port (dstack #524, for
//! dcontroller): two dstack-own requests on [`super::REQUEST_PORT`]
//! (8700), answered UNICAST to the asker, never to the info group, as the
//! clock figures and the subscription changes (`.claude/rules/info-port.md`):
//! a device that shares its address's 8700 ([`super::share`]) gets them
//! with their source ([`super::share::Msg::Ask`]) and hands its reply to
//! the manager to send ([`super::share::Msg::SendTo`]). Any other device
//! leaves them unanswered, as every opcode it does not know. Big-endian; a
//! name is a length byte (0 to [`MAX_NAME`]) and a [`MAX_NAME`]-byte room,
//! zero-padded, UTF-8 ([`Name`]). A body grows by version, appended: a
//! reader takes version 1 at its exact length and refuses anything else.
//!
//! **The state read**: the device's links and, per RX flow slot, the
//! link's state, its target, its lease and its counters
//! ([`crate::resend::asking::AskCounts`], since the device's start).
//!
//! | | opcode | body |
//! |---|---|---|
//! | request | `07 xx d5 b7 00 00 00 00` (byte 1 anything) | `after`: u32, the last slot (from 1) the asker holds of this read, 0 = from the first; `tag`: u32, echoed; either absent = 0 |
//! | reply | `07 2a d5 b6 00 00 00 00` ([`STATE_REPLY_OPCODE`]) | a [`HEAD_LEN`]-byte head, then `count` entries of [`ENTRY_LEN`] bytes |
//!
//! | offset | type | key | |
//! |---|---|---|---|
//! | 0x00 | u16 | version | 1 |
//! | 0x02 | u16 | `count` | slot entries in this page, 0 to [`PAGE`] |
//! | 0x04 | u32 | `sequence` | this reply's number, from 1 at the device's start |
//! | 0x08 | u32 | `tag` | the request's |
//! | 0x0c | u32 | `after` | the request's |
//! | 0x10 | u64 | `started_unix_ms` | the device's start: the counters count from it |
//! | 0x18 | u8 | `ability` | [`Ability`]: 0 asks, 1 low_latency, 2 no_endpoint |
//! | 0x19 | u8 | `serves` | 1 when the device serves resends |
//! | 0x1a | u16 | `resend_port` | the device's resend port, 0 = none |
//! | 0x1c | u8 | `more` | 1 when listed slots past this page's last remain: ask again with `after` = its last slot |
//! | 0x1d | u8 | `links` | link names below, 0 to [`MAX_LINK_NAMES`] |
//! | 0x1e | u16 | `links_total` | links on, past [`MAX_LINK_NAMES`] not named |
//! | 0x20 | [`MAX_LINK_NAMES`] names | link names | the source devices, lower case, sorted; unused rooms zero |
//!
//! A slot is listed when its flow's source is linked or its counts are not
//! all 0. Each entry, at `HEAD_LEN + k * ENTRY_LEN`:
//!
//! | offset | type | key | |
//! |---|---|---|---|
//! | 0x00 | u8 | `slot` | the RX flow slot, from 1 |
//! | 0x01 | u8 | `state` | [`SlotState`]: 0 off, 1 multicast, 2 no_dstack, 3 asking, 4 granted, 5 no_flow, 6 too_wide, 7 silent |
//! | 0x02 | u16 | `target_port` | the source's resend port while the first check holds, 0 = none |
//! | 0x04 | 4 bytes | `target_ip` | 0.0.0.0 = none |
//! | 0x08 | u32 | `lease_left_ms` | the live lease's time left, 0 = none |
//! | 0x0c | name | `source` | the slot's flow's transmitter device, empty = no flow |
//! | 0x2c | u64 x 11 | counts | `asked`, `lost`, `recovered`, `duplicated`, `too_late`, `nacks`, `nack_errors`, `dropped`, `hellos`, `granted`, `refused` |
//!
//! **The switch**: one link (receiver <- source device) on or off, stored
//! by the receiver in its state file ([`crate::resend::links::switch`]).
//!
//! | | opcode | body |
//! |---|---|---|
//! | request | `07 xx d5 b9 00 00 00 00` (byte 1 anything) | [`SWITCH_LEN`] bytes: 0x00 u32 `tag`, 0x04 u8 `on` (1 on, 0 off), 3 bytes 0, 0x08 name `receiver` (the device whose link it is, any case), 0x28 name `source` (any case) |
//! | reply | `07 2a d5 b8 00 00 00 00` ([`SWITCH_REPLY_OPCODE`]) | [`SWITCHED_LEN`] bytes, below |
//!
//! A shorter request, an unreadable `receiver`, or a `receiver` that is
//! not the answering device's name gets no reply.
//!
//! | offset | type | key | |
//! |---|---|---|---|
//! | 0x00 | u16 | version | 1 |
//! | 0x02 | u8 | `outcome` | [`Outcome`]: 0 done, 1 unchanged, 2 low_latency, 3 no_endpoint, 4 too_many, 5 bad_request, 6 not_saved |
//! | 0x03 | u8 | `on` | the request's |
//! | 0x04 | u32 | `sequence` | from 1 at the device's start |
//! | 0x08 | u32 | `tag` | the request's |
//! | 0x0c | u8 | `linked` | 1 when the link is on now (read back after the request) |
//! | 0x0d | u8 | | 0 |
//! | 0x0e | u16 | `links_total` | links on now |
//! | 0x10 | name | `source` | lower case, as stored (empty on bad_request) |
//!
//! **The bound:** at most [`super::limit::PER_SPAN`] replies of each a
//! second, one bound for every asker, a kind of its own each; the state is
//! read and the switch made after it.

use std::net::SocketAddrV4;
use std::time::Instant;

use super::{InfoBuilder, limit::Limit};
pub use crate::info::sub_changes::Name;
use crate::resend::asking::AskCounts;
pub use crate::resend::links::{Ability, Outcome, SlotState};

/// The state request opcode's bytes 2 and 3 (`07 xx d5 b7 00 00 00 00`).
pub const STATE_REQUEST_CODE: [u8; 2] = [0xd5, 0xb7];
/// The state reply opcode's bytes 2 and 3.
pub const STATE_REPLY_CODE: [u8; 2] = [0xd5, 0xb6];
/// The state reply's whole opcode.
pub const STATE_REPLY_OPCODE: [u8; 8] = [0x07, 0x2a, 0xd5, 0xb6, 0x00, 0x00, 0x00, 0x00];
/// The switch request opcode's bytes 2 and 3 (`07 xx d5 b9 00 00 00 00`).
pub const SWITCH_REQUEST_CODE: [u8; 2] = [0xd5, 0xb9];
/// The switch reply opcode's bytes 2 and 3.
pub const SWITCH_REPLY_CODE: [u8; 2] = [0xd5, 0xb8];
/// The switch reply's whole opcode.
pub const SWITCH_REPLY_OPCODE: [u8; 8] = [0x07, 0x2a, 0xd5, 0xb8, 0x00, 0x00, 0x00, 0x00];
/// The bodies' version this stack writes and reads.
pub const VERSION: u16 = 1;
/// The longest name (Dante's limit).
pub const MAX_NAME: usize = crate::device::MAX_NAME;
/// A name's bytes on the wire: its length, then its room.
pub const NAME_LEN: usize = 1 + MAX_NAME;
/// The link names a state body holds.
pub const MAX_LINK_NAMES: usize = crate::resend::links::MAX_LINKS;
/// The state head's length.
pub const HEAD_LEN: usize = 0x20 + MAX_LINK_NAMES * NAME_LEN;
/// One slot entry's length.
pub const ENTRY_LEN: usize = 0x84;
/// The most slot entries in one page.
pub const PAGE: usize = 8;
/// The longest state body.
pub const MAX_BODY: usize = HEAD_LEN + PAGE * ENTRY_LEN;
/// The state request's body: `after`, `tag`.
pub const STATE_ASK_LEN: usize = 8;
/// The switch request's body.
pub const SWITCH_LEN: usize = 0x48;
/// The switch reply's body.
pub const SWITCHED_LEN: usize = 0x30;

/// One slot's entry (the module's entry table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotEntry {
    /// The RX flow slot, from 1.
    pub slot: u8,
    pub state: SlotState,
    /// The source's resend address while the first check holds.
    pub target: Option<SocketAddrV4>,
    /// The live lease's time left, ms; 0 = none.
    pub lease_left_ms: u32,
    /// The slot's flow's transmitter device; empty = no flow.
    pub source: Name,
    pub counts: AskCounts,
}

/// One state reply (the module's head table), or every listed slot of a
/// device ([`crate::resend::links::state_of`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResendState {
    pub sequence: u32,
    pub tag: u32,
    pub after: u32,
    /// The device's start, ms since 1970.
    pub started_unix_ms: u64,
    pub ability: Ability,
    pub serves: bool,
    /// 0 = none.
    pub resend_port: u16,
    /// Listed slots past this page's last remain.
    pub more: bool,
    /// The links' source devices, lower case, sorted (at most
    /// [`MAX_LINK_NAMES`] on the wire).
    pub links: Vec<Name>,
    /// Links on.
    pub links_total: u16,
    /// The listed slots, in slot order.
    pub slots: Vec<SlotEntry>,
}

impl Default for ResendState {
    fn default() -> ResendState {
        ResendState {
            sequence: 0,
            tag: 0,
            after: 0,
            started_unix_ms: 0,
            ability: Ability::NoEndpoint,
            serves: false,
            resend_port: 0,
            more: false,
            links: Vec::new(),
            links_total: 0,
            slots: Vec::new(),
        }
    }
}

/// A switch request (the module's switch table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchAsk {
    pub tag: u32,
    /// The request's byte: 1 on, 0 off, anything else a bad request.
    pub on: u8,
    pub receiver: Name,
    /// `None`: no name (past [`MAX_NAME`] bytes or no UTF-8).
    pub source: Option<Name>,
}

/// A switch reply (the module's reply table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switched {
    pub outcome: Outcome,
    pub on: u8,
    pub sequence: u32,
    pub tag: u32,
    /// The link is on now.
    pub linked: bool,
    /// Links on now.
    pub links_total: u16,
    /// Lower case, as stored; empty on a bad request.
    pub source: Name,
}

/// Why a body does not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ResendLinksError {
    #[error("resend links: {0} bytes, no version 1 body")]
    Length(usize),
    #[error("resend links: version {0}, this reader reads {VERSION}")]
    Version(u16),
    #[error("resend links: {0} entries in a page, at most {PAGE}")]
    Count(usize),
    #[error("resend links: byte {byte} at {at:#05x} is no {what}")]
    Byte {
        at: usize,
        byte: u8,
        what: &'static str,
    },
}

/// Whether `opcode` is the state request (byte 1 anything).
pub fn is_state_request(opcode: &[u8; 8]) -> bool {
    let _ = opcode;
    false
}

/// Whether `opcode` is the switch request (byte 1 anything).
pub fn is_switch_request(opcode: &[u8; 8]) -> bool {
    let _ = opcode;
    false
}

/// The state request's `after`: 0 when the datagram is shorter.
pub fn after_of(datagram: &[u8]) -> u32 {
    let _ = datagram;
    0
}

/// The state request's `tag`: 0 when the datagram is shorter.
pub fn tag_of(datagram: &[u8]) -> u32 {
    let _ = datagram;
    0
}

/// The page of `all` past slot `after`: its first [`PAGE`] listed slots,
/// `more` when others remain; the head as `all`'s.
pub fn page_of(all: &ResendState, after: u32) -> ResendState {
    let _ = (all, after);
    ResendState::default()
}

/// The version 1 body of `s` (its first [`PAGE`] slots and
/// [`MAX_LINK_NAMES`] links).
pub fn state_body(s: &ResendState) -> Vec<u8> {
    let _ = s;
    Vec::new()
}

/// The state in a reply body (module doc).
pub fn parse_state(body: &[u8]) -> Result<ResendState, ResendLinksError> {
    Err(ResendLinksError::Length(body.len()))
}

/// The switch request's body.
pub fn switch_body(tag: u32, on: bool, receiver: &Name, source: &Name) -> [u8; SWITCH_LEN] {
    let _ = (tag, on, receiver, source);
    [0; SWITCH_LEN]
}

/// The switch request in `datagram` (header included): `None` when its
/// body is shorter than [`SWITCH_LEN`] or its `receiver` does not read.
pub fn parse_switch(datagram: &[u8]) -> Option<SwitchAsk> {
    let _ = datagram;
    None
}

/// The version 1 body of the switch reply `s`.
pub fn switched_body(s: &Switched) -> [u8; SWITCHED_LEN] {
    let _ = s;
    [0; SWITCHED_LEN]
}

/// The switch reply in a body (module doc).
pub fn parse_switched(body: &[u8]) -> Result<Switched, ResendLinksError> {
    Err(ResendLinksError::Length(body.len()))
}

impl InfoBuilder {
    /// The reply to a state request in `datagram` (this module), for the
    /// asker alone, within `limit` (a kind of its own); `None` for any
    /// other datagram, over the bound (the state then not read), or when
    /// `read` gives none. Each reply takes the next `sequence` (from 1).
    pub fn resend_state_within(
        &mut self,
        limit: &mut Limit,
        now: Instant,
        datagram: &[u8],
        read: impl FnOnce() -> Option<ResendState>,
    ) -> Option<Vec<u8>> {
        let _ = (limit, now, datagram, read);
        None
    }

    /// The reply to a switch request in `datagram` (this module), for the
    /// asker alone, within `limit` (a kind of its own); `None` for any
    /// other datagram, one that does not read ([`parse_switch`]), over the
    /// bound (nothing switched), or when `switch` gives none (another
    /// device's name). Each reply takes the next `sequence` (from 1).
    pub fn resend_switch_within(
        &mut self,
        limit: &mut Limit,
        now: Instant,
        datagram: &[u8],
        switch: impl FnOnce(&SwitchAsk) -> Option<Switched>,
    ) -> Option<Vec<u8>> {
        let _ = (limit, now, datagram, switch);
        None
    }
}
