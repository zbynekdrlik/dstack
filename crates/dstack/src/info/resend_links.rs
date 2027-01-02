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
//! reader takes each version at its exact length and refuses anything
//! else. The state body is version 2 since dstack #583 (each entry's
//! `given_up` appended); this reader reads versions 1 and 2. The switch
//! body is version 1.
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
//! | 0x00 | u16 | version | 2 ([`STATE_VERSION`]); 1 before dstack #583 |
//! | 0x02 | u16 | `count` | slot entries in this page, 0 to [`PAGE`] |
//! | 0x04 | u32 | `sequence` | this reply's number, from 1 at the device's start |
//! | 0x08 | u32 | `tag` | the request's |
//! | 0x0c | u32 | `after` | the request's |
//! | 0x10 | u64 | `started_unix_ms` | the device's start: the counters count from it |
//! | 0x18 | u8 | `ability` | [`Ability`]: 0 asks, 1 low_latency (no time for a reply at its latency), 2 no_endpoint |
//! | 0x19 | u8 | `serves` | 1 when the device serves resends |
//! | 0x1a | u16 | `resend_port` | the device's resend port, 0 = none |
//! | 0x1c | u8 | `more` | 1 when listed slots past this page's last remain: ask again with `after` = its last slot |
//! | 0x1d | u8 | `links` | link names below, 0 to [`MAX_LINK_NAMES`] |
//! | 0x1e | u16 | `links_total` | sources linked now, past [`MAX_LINK_NAMES`] not named |
//! | 0x20 | [`MAX_LINK_NAMES`] names | link names | the source devices, lower case, sorted; unused rooms zero |
//!
//! A slot is listed when its flow's source is a dstack device (its link on,
//! or switched off) or its counts are not all 0; Dante hardware is not.
//! Each entry, at `HEAD_LEN + k * ENTRY_LEN`:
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
//! | 0x84 | u64 | `given_up` | version 2: packets asked and never played, their hole still open at the playout point, from its first ask on (dstack #583; a hole open when the lease ends is not counted) |
//!
//! A version 1 entry is the first [`ENTRY_V1_LEN`] bytes (no `given_up`:
//! it reads 0, and [`ResendState::version`] says 1).
//!
//! **The switch**: one link (receiver <- source device) on or off. Every
//! dstack source is linked by default; the receiver's state file keeps the
//! links switched off ([`crate::resend::links::switch`]).
//!
//! | | opcode | body |
//! |---|---|---|
//! | request | `07 xx d5 b9 00 00 00 00` (byte 1 anything) | [`SWITCH_LEN`] bytes: 0x00 u32 `tag`, 0x04 u8 `on` (1 on, 0 off), 3 bytes 0, 0x08 name `receiver` (the device whose link it is, any case), 0x28 name `source` (any case) |
//! | reply | `07 2a d5 b8 00 00 00 00` ([`SWITCH_REPLY_OPCODE`]) | [`SWITCHED_LEN`] bytes, below |
//!
//! A shorter request, an unreadable `receiver`, or a `receiver` that is
//! not the answering device's name gets no reply. The same request again
//! (the same `tag`, `on` and names, from the same address and port) within
//! 10 s of its first answer is not applied again: its reply repeats the
//! first `outcome`, with `linked` and `links_total` as they are now (since
//! v0.6.322; an older device decides it anew).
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
//! | 0x0e | u16 | `links_total` | sources linked now |
//! | 0x10 | name | `source` | lower case, as stored (empty on bad_request) |
//!
//! **The bound:** at most [`super::limit::PER_SPAN`] replies of each a
//! second, one bound for every asker, a kind of its own each; the state is
//! read and the switch made after it.

use std::net::SocketAddrV4;
use std::time::Instant;

use tracing::debug;

use super::{InfoBuilder, Kind, START_INFO, limit::Limit};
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
/// The switch bodies' version this stack writes and reads.
pub const VERSION: u16 = 1;
/// The state body's version this stack writes (it reads 1 too).
pub const STATE_VERSION: u16 = 2;
/// The longest name (Dante's limit).
pub const MAX_NAME: usize = crate::device::MAX_NAME;
/// A name's bytes on the wire: its length, then its room.
pub const NAME_LEN: usize = 1 + MAX_NAME;
/// The link names a state body holds.
pub const MAX_LINK_NAMES: usize = crate::resend::links::MAX_LINKS;
/// The state head's length.
pub const HEAD_LEN: usize = 0x20 + MAX_LINK_NAMES * NAME_LEN;
/// One slot entry's length (version 2).
pub const ENTRY_LEN: usize = 0x8c;
/// A version 1 entry's length.
pub const ENTRY_V1_LEN: usize = 0x84;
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
    /// The body's version: 2 carries `given_up`, 1 does not (it reads 0).
    pub version: u16,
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
            version: STATE_VERSION,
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
    #[error("resend links: {0} bytes, not a body of its version")]
    Length(usize),
    #[error("resend links: version {0}, this reader does not read it")]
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

/// Where the fields sit: the state head's, an entry's, the switch
/// request's and its reply's (each from its body's start).
mod at {
    pub const VERSION: usize = 0x00;
    pub const COUNT: usize = 0x02;
    pub const SEQUENCE: usize = 0x04;
    pub const TAG: usize = 0x08;
    pub const AFTER: usize = 0x0c;
    pub const STARTED: usize = 0x10;
    pub const ABILITY: usize = 0x18;
    pub const SERVES: usize = 0x19;
    pub const PORT: usize = 0x1a;
    pub const MORE: usize = 0x1c;
    pub const LINKS: usize = 0x1d;
    pub const LINKS_TOTAL: usize = 0x1e;
    pub const LINK_NAMES: usize = 0x20;
    pub const SLOT: usize = 0x00;
    pub const STATE: usize = 0x01;
    pub const TARGET_PORT: usize = 0x02;
    pub const TARGET_IP: usize = 0x04;
    pub const LEASE: usize = 0x08;
    pub const SOURCE: usize = 0x0c;
    pub const COUNTS: usize = 0x2c;
    pub const GIVEN_UP: usize = 0x84;
    pub const ASK_TAG: usize = 0x00;
    pub const ASK_ON: usize = 0x04;
    pub const ASK_RECEIVER: usize = 0x08;
    pub const ASK_SOURCE: usize = 0x28;
    pub const OUTCOME: usize = 0x02;
    pub const ON: usize = 0x03;
    pub const LINKED: usize = 0x0c;
    pub const SWITCHED_TOTAL: usize = 0x0e;
    pub const SWITCHED_SOURCE: usize = 0x10;
}

/// The counts an entry carries, in their wire order.
const COUNTS: usize = 11;

const _: () = assert!(at::LINK_NAMES + MAX_LINK_NAMES * NAME_LEN == HEAD_LEN);
const _: () = assert!(at::SOURCE + NAME_LEN == at::COUNTS);
const _: () = assert!(at::COUNTS + COUNTS * 8 == ENTRY_V1_LEN);
const _: () = assert!(at::GIVEN_UP == ENTRY_V1_LEN && at::GIVEN_UP + 8 == ENTRY_LEN);
const _: () = assert!(at::ASK_SOURCE + NAME_LEN == SWITCH_LEN);
const _: () = assert!(at::SWITCHED_SOURCE + NAME_LEN == SWITCHED_LEN);
// One page goes through the share relay's buffer with its header and the
// relay's kind and address ([`super::share::Msg::SendTo`]).
const _: () =
    assert!(super::HEADER_LEN + MAX_BODY + super::share::ADDRESSED_LEN <= super::RECV_BUFFER);

fn put(c: &mut [u8], o: usize, b: &[u8]) {
    c[o..o + b.len()].copy_from_slice(b);
}

fn put_name(c: &mut [u8], o: usize, n: &Name) {
    let s = n.as_str().as_bytes();
    c[o] = s.len() as u8;
    put(c, o + 1, s);
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    let mut w = [0u8; 8];
    w.copy_from_slice(&b[o..o + 8]);
    u64::from_be_bytes(w)
}

/// The name at `o` of `body`: its length within the room and UTF-8.
fn name_at(body: &[u8], o: usize) -> Result<Name, ResendLinksError> {
    let len = body[o];
    if usize::from(len) > MAX_NAME {
        return Err(ResendLinksError::Byte {
            at: o,
            byte: len,
            what: "name length",
        });
    }
    let text = &body[o + 1..o + 1 + usize::from(len)];
    let s = std::str::from_utf8(text).map_err(|e| ResendLinksError::Byte {
        at: o + 1 + e.valid_up_to(),
        byte: text[e.valid_up_to()],
        what: "UTF-8 name",
    })?;
    Ok(Name::new(s))
}

/// The byte at `o` when it is 0 or 1.
fn flag_at(body: &[u8], o: usize) -> Result<bool, ResendLinksError> {
    match body[o] {
        0 => Ok(false),
        1 => Ok(true),
        byte => Err(ResendLinksError::Byte {
            at: o,
            byte,
            what: "flag",
        }),
    }
}

/// The code at `o` read by `of`, else refused as `what`.
fn code_at<T>(
    body: &[u8],
    o: usize,
    of: fn(u8) -> Option<T>,
    what: &'static str,
) -> Result<T, ResendLinksError> {
    of(body[o]).ok_or(ResendLinksError::Byte {
        at: o,
        byte: body[o],
        what,
    })
}

/// The counts in their wire order.
fn counts_of(c: &AskCounts) -> [u64; COUNTS] {
    [
        c.asked,
        c.lost,
        c.recovered,
        c.duplicated,
        c.too_late,
        c.nacks,
        c.nack_errors,
        c.dropped,
        c.hellos,
        c.granted,
        c.refused,
    ]
}

/// Whether `opcode` is the state request (byte 1 anything).
pub fn is_state_request(opcode: &[u8; 8]) -> bool {
    matches!(opcode, [0x07, _, 0xd5, 0xb7, 0, 0, 0, 0])
}

/// Whether `opcode` is the switch request (byte 1 anything).
pub fn is_switch_request(opcode: &[u8; 8]) -> bool {
    matches!(opcode, [0x07, _, 0xd5, 0xb9, 0, 0, 0, 0])
}

/// The u32 `k` of a request's body (0 `after`, 1 `tag`): 0 when the
/// datagram is shorter.
fn word_of(datagram: &[u8], k: usize) -> u32 {
    let o = super::HEADER_LEN + 4 * k;
    datagram.get(o..o + 4).map_or(0, |b| u32_at(b, 0))
}

/// The state request's `after`: 0 when the datagram is shorter.
pub fn after_of(datagram: &[u8]) -> u32 {
    word_of(datagram, 0)
}

/// The state request's `tag`: 0 when the datagram is shorter.
pub fn tag_of(datagram: &[u8]) -> u32 {
    word_of(datagram, 1)
}

/// The page of `all` past slot `after`: its first [`PAGE`] listed slots,
/// `more` when others remain; the head as `all`'s, with `after`.
pub fn page_of(all: &ResendState, after: u32) -> ResendState {
    let mut past = all.slots.iter().filter(|e| u32::from(e.slot) > after);
    let slots: Vec<SlotEntry> = past.by_ref().take(PAGE).copied().collect();
    ResendState {
        after,
        more: past.next().is_some(),
        slots,
        links: all.links.clone(),
        ..*all
    }
}

/// The version 2 body of `s` (its first [`PAGE`] slots and
/// [`MAX_LINK_NAMES`] links; `s.version` is not read: this stack writes
/// [`STATE_VERSION`] only).
pub fn state_body(s: &ResendState) -> Vec<u8> {
    let slots = &s.slots[..s.slots.len().min(PAGE)];
    let links = &s.links[..s.links.len().min(MAX_LINK_NAMES)];
    let mut c = vec![0u8; HEAD_LEN + slots.len() * ENTRY_LEN];
    put(&mut c, at::VERSION, &STATE_VERSION.to_be_bytes());
    put(&mut c, at::COUNT, &(slots.len() as u16).to_be_bytes());
    put(&mut c, at::SEQUENCE, &s.sequence.to_be_bytes());
    put(&mut c, at::TAG, &s.tag.to_be_bytes());
    put(&mut c, at::AFTER, &s.after.to_be_bytes());
    put(&mut c, at::STARTED, &s.started_unix_ms.to_be_bytes());
    c[at::ABILITY] = s.ability.code();
    c[at::SERVES] = u8::from(s.serves);
    put(&mut c, at::PORT, &s.resend_port.to_be_bytes());
    c[at::MORE] = u8::from(s.more);
    c[at::LINKS] = links.len() as u8;
    put(&mut c, at::LINKS_TOTAL, &s.links_total.to_be_bytes());
    for (k, n) in links.iter().enumerate() {
        put_name(&mut c, at::LINK_NAMES + k * NAME_LEN, n);
    }
    for (k, e) in slots.iter().enumerate() {
        let b = &mut c[HEAD_LEN + k * ENTRY_LEN..HEAD_LEN + (k + 1) * ENTRY_LEN];
        b[at::SLOT] = e.slot;
        b[at::STATE] = e.state.code();
        if let Some(t) = e.target {
            put(b, at::TARGET_PORT, &t.port().to_be_bytes());
            put(b, at::TARGET_IP, &t.ip().octets());
        }
        put(b, at::LEASE, &e.lease_left_ms.to_be_bytes());
        put_name(b, at::SOURCE, &e.source);
        for (i, v) in counts_of(&e.counts).into_iter().enumerate() {
            put(b, at::COUNTS + 8 * i, &v.to_be_bytes());
        }
        put(b, at::GIVEN_UP, &e.counts.given_up.to_be_bytes());
    }
    c
}

/// The entry at `e` of `body` (module doc), of a version 2 body when
/// `v2` (else `given_up` reads 0).
fn entry_at(body: &[u8], e: usize, v2: bool) -> Result<SlotEntry, ResendLinksError> {
    let slot = body[e + at::SLOT];
    if slot == 0 || usize::from(slot) > crate::media::rx::MAX_FLOWS {
        return Err(ResendLinksError::Byte {
            at: e + at::SLOT,
            byte: slot,
            what: "slot",
        });
    }
    let ip = &body[e + at::TARGET_IP..e + at::TARGET_IP + 4];
    let target = SocketAddrV4::new(
        std::net::Ipv4Addr::new(ip[0], ip[1], ip[2], ip[3]),
        u16_at(body, e + at::TARGET_PORT),
    );
    let c = |i: usize| u64_at(body, e + at::COUNTS + 8 * i);
    Ok(SlotEntry {
        slot,
        state: code_at(body, e + at::STATE, SlotState::of, "state")?,
        target: (target != SocketAddrV4::new(std::net::Ipv4Addr::UNSPECIFIED, 0)).then_some(target),
        lease_left_ms: u32_at(body, e + at::LEASE),
        source: name_at(body, e + at::SOURCE)?,
        counts: AskCounts {
            asked: c(0),
            lost: c(1),
            recovered: c(2),
            duplicated: c(3),
            too_late: c(4),
            nacks: c(5),
            nack_errors: c(6),
            dropped: c(7),
            hellos: c(8),
            granted: c(9),
            refused: c(10),
            given_up: if v2 {
                u64_at(body, e + at::GIVEN_UP)
            } else {
                0
            },
        },
    })
}

/// The state in a reply body: version 2 at exactly `HEAD_LEN + count *
/// ENTRY_LEN` bytes or version 1 at `HEAD_LEN + count * ENTRY_V1_LEN`,
/// `count` at most [`PAGE`], at most
/// [`MAX_LINK_NAMES`] links, every code in its table, each flag 0 or 1,
/// each slot 1 to [`crate::media::rx::MAX_FLOWS`], each name within its
/// room and UTF-8.
pub fn parse_state(body: &[u8]) -> Result<ResendState, ResendLinksError> {
    if body.len() < HEAD_LEN {
        return Err(ResendLinksError::Length(body.len()));
    }
    let version = u16_at(body, at::VERSION);
    let entry = match version {
        STATE_VERSION => ENTRY_LEN,
        1 => ENTRY_V1_LEN,
        _ => return Err(ResendLinksError::Version(version)),
    };
    let count = usize::from(u16_at(body, at::COUNT));
    if count > PAGE {
        return Err(ResendLinksError::Count(count));
    }
    if body.len() != HEAD_LEN + count * entry {
        return Err(ResendLinksError::Length(body.len()));
    }
    let links = body[at::LINKS];
    if usize::from(links) > MAX_LINK_NAMES {
        return Err(ResendLinksError::Byte {
            at: at::LINKS,
            byte: links,
            what: "link count",
        });
    }
    let names = (0..usize::from(links))
        .map(|k| name_at(body, at::LINK_NAMES + k * NAME_LEN))
        .collect::<Result<Vec<_>, _>>()?;
    let slots = (0..count)
        .map(|k| entry_at(body, HEAD_LEN + k * entry, version == STATE_VERSION))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ResendState {
        version,
        sequence: u32_at(body, at::SEQUENCE),
        tag: u32_at(body, at::TAG),
        after: u32_at(body, at::AFTER),
        started_unix_ms: u64_at(body, at::STARTED),
        ability: code_at(body, at::ABILITY, Ability::of, "ability")?,
        serves: flag_at(body, at::SERVES)?,
        resend_port: u16_at(body, at::PORT),
        more: flag_at(body, at::MORE)?,
        links: names,
        links_total: u16_at(body, at::LINKS_TOTAL),
        slots,
    })
}

/// The switch request's body.
pub fn switch_body(tag: u32, on: bool, receiver: &Name, source: &Name) -> [u8; SWITCH_LEN] {
    let mut c = [0u8; SWITCH_LEN];
    put(&mut c, at::ASK_TAG, &tag.to_be_bytes());
    c[at::ASK_ON] = u8::from(on);
    put_name(&mut c, at::ASK_RECEIVER, receiver);
    put_name(&mut c, at::ASK_SOURCE, source);
    c
}

/// The switch request in `datagram` (header included): `None` when its
/// body is shorter than [`SWITCH_LEN`] or its `receiver` does not read; a
/// `source` that does not read is `None` in it (a bad request).
pub fn parse_switch(datagram: &[u8]) -> Option<SwitchAsk> {
    let body = datagram.get(super::HEADER_LEN..super::HEADER_LEN + SWITCH_LEN)?;
    Some(SwitchAsk {
        tag: u32_at(body, at::ASK_TAG),
        on: body[at::ASK_ON],
        receiver: name_at(body, at::ASK_RECEIVER).ok()?,
        source: name_at(body, at::ASK_SOURCE).ok(),
    })
}

/// The version 1 body of the switch reply `s`.
pub fn switched_body(s: &Switched) -> [u8; SWITCHED_LEN] {
    let mut c = [0u8; SWITCHED_LEN];
    put(&mut c, at::VERSION, &VERSION.to_be_bytes());
    c[at::OUTCOME] = s.outcome.code();
    c[at::ON] = s.on;
    put(&mut c, at::SEQUENCE, &s.sequence.to_be_bytes());
    put(&mut c, at::TAG, &s.tag.to_be_bytes());
    c[at::LINKED] = u8::from(s.linked);
    put(&mut c, at::SWITCHED_TOTAL, &s.links_total.to_be_bytes());
    put_name(&mut c, at::SWITCHED_SOURCE, &s.source);
    c
}

/// The switch reply in a body: version 1 at exactly [`SWITCHED_LEN`]
/// bytes, the outcome in its table, `linked` 0 or 1, the source within its
/// room and UTF-8.
pub fn parse_switched(body: &[u8]) -> Result<Switched, ResendLinksError> {
    if body.len() != SWITCHED_LEN {
        return Err(ResendLinksError::Length(body.len()));
    }
    let version = u16_at(body, at::VERSION);
    if version != VERSION {
        return Err(ResendLinksError::Version(version));
    }
    Ok(Switched {
        outcome: code_at(body, at::OUTCOME, Outcome::of, "outcome")?,
        on: body[at::ON],
        sequence: u32_at(body, at::SEQUENCE),
        tag: u32_at(body, at::TAG),
        linked: flag_at(body, at::LINKED)?,
        links_total: u16_at(body, at::SWITCHED_TOTAL),
        source: name_at(body, at::SWITCHED_SOURCE)?,
    })
}

impl InfoBuilder {
    /// The reply to a state request in `datagram` (this module), for the
    /// asker alone, within `limit` (a kind of its own); `None` for any
    /// other datagram, over the bound (the state then not read), or when
    /// `read` gives none. The reply is the page past the request's
    /// `after` ([`page_of`]); each takes the next `sequence` (from 1).
    pub fn resend_state_within(
        &mut self,
        limit: &mut Limit,
        now: Instant,
        datagram: &[u8],
        read: impl FnOnce() -> Option<ResendState>,
    ) -> Option<Vec<u8>> {
        let req = super::parse_request(datagram)?;
        if req.kind != Kind::ResendState || !limit.allow(now, Kind::ResendState) {
            return None;
        }
        let Some(all) = read() else {
            debug!(
                seq = req.seq,
                "resend links asked: this device keeps none, no reply"
            );
            return None;
        };
        let mut page = page_of(&all, after_of(datagram));
        self.resend_replies = self.resend_replies.wrapping_add(1);
        page.sequence = self.resend_replies;
        page.tag = tag_of(datagram);
        debug!(
            seq = req.seq,
            after = page.after,
            sequence = page.sequence,
            slots = page.slots.len(),
            more = page.more,
            "resend links answered"
        );
        Some(self.packet(START_INFO, STATE_REPLY_OPCODE, &state_body(&page)))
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
        let req = super::parse_request(datagram)?;
        if req.kind != Kind::ResendSwitch {
            return None;
        }
        let Some(ask) = parse_switch(datagram) else {
            debug!(
                seq = req.seq,
                len = datagram.len(),
                "resend switch: the request does not read, no reply"
            );
            return None;
        };
        if !limit.allow(now, Kind::ResendSwitch) {
            return None;
        }
        let mut s = switch(&ask)?;
        self.switch_replies = self.switch_replies.wrapping_add(1);
        s.sequence = self.switch_replies;
        debug!(
            seq = req.seq,
            sequence = s.sequence,
            outcome = ?s.outcome,
            "resend switch answered"
        );
        Some(self.packet(START_INFO, SWITCH_REPLY_OPCODE, &switched_body(&s)))
    }
}
