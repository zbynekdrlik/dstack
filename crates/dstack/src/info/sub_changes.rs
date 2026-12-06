// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Who changed a dstack device's RX subscriptions, over the info port
//! (dstack #533, for dcontroller#175): a dstack-own request on
//! [`super::REQUEST_PORT`] (8700), answered by every dstack device from its
//! record of the last [`crate::arc::who::KEPT`] changes
//! ([`crate::arc::who::Record`]), with a fixed, versioned binary body. The
//! ARC header names no controller, so the request's UDP source is the only
//! identity a change has (#533's finding); a MAC is not in the packet. Any
//! other device leaves the request unanswered, as every opcode it does not
//! know.
//!
//! **Not the heartbeat, not the info group**, as the clock figures
//! ([`super::clock_figures`]): the reply goes back UNICAST to the asker's
//! address and port; a device that shares its address's 8700
//! ([`super::share`]) gets the request with its source
//! ([`super::share::Msg::Ask`]) and hands its reply to the manager to send
//! ([`super::share::Msg::SendTo`]).
//!
//! | | opcode | body |
//! |---|---|---|
//! | request | `07 xx d5 b5 00 00 00 00` (byte 1 anything) | `after`: u32, the last serial the asker holds, then `tag`: u32, the asker's own mark for this ask; either absent = 0 |
//! | reply | `07 2a d5 b4 00 00 00 00` ([`REPLY_OPCODE`]) | the page below |
//!
//! **A page** holds at most [`PAGE`] changes whose serial is past `after`,
//! oldest first: the record's 32 changes do not fit one datagram (the
//! share relay reads 1500 bytes). [`super::client::sub_changes`] asks page
//! after page until it holds `newest`. Serials start at 1 again when the
//! device starts again: `started_unix_ms` tells a reader so.
//!
//! **The body, version 1** ([`page_body`], [`parse_page`]): a
//! [`HEAD_LEN`]-byte head, then `count` changes of [`CHANGE_LEN`] bytes,
//! big-endian, every field at a fixed offset. A reader takes version 1 at
//! exactly `HEAD_LEN + count * CHANGE_LEN` bytes and refuses any other
//! version or length, a count past [`PAGE`], a flag byte other than 0 or 1,
//! a name length past [`MAX_NAME`] and a name that is no UTF-8: a change
//! of the layout is a new version, appended (`.claude/rules/info-port.md`).
//!
//! | offset | type | key | |
//! |---|---|---|---|
//! | 0x00 | u16 | version | 1 |
//! | 0x02 | u16 | `count` | the changes in this page, 0 to [`PAGE`] |
//! | 0x04 | u32 | `sequence` | this reply's number, from 1 at the device's start |
//! | 0x08 | u32 | `tag` | the request's `tag`, so a reader tells its own ask's reply from a late one |
//! | 0x0c | u32 | `after` | the request's `after` |
//! | 0x10 | u32 | `newest` | the newest change's serial; 0 = no change since the device started |
//! | 0x14 | u32 | `oldest` | the oldest serial the record still holds; 0 = none. `oldest > after + 1`: changes past `after` were dropped before this read |
//! | 0x18 | u64 | `started_unix_ms` | when the record began (the device's start), ms since 1970: another value than an earlier read's means the device started again and its serials began at 1 again |
//!
//! Each change, at `HEAD_LEN + k * CHANGE_LEN`:
//!
//! | offset | type | key | |
//! |---|---|---|---|
//! | 0x00 | u32 | `serial` | the device's changes counted from 1 since its start |
//! | 0x04 | u64 | `time_unix_ms` | when the device saved it, ms since 1970 (the device's clock) |
//! | 0x0c | 4 bytes | `peer_ip` | the request's IPv4 source |
//! | 0x10 | u16 | `peer_port` | its UDP source port |
//! | 0x12 | u16 | `op` | the ARC request's opcode (0x3010 subscribe, 0x3014 unsubscribe, 0x1001 device rename) |
//! | 0x14 | u16 | `rx_channel` | the RX channel, from 1 |
//! | 0x16 | u8 | `from` | 1 when the channel had a source before, else 0 (its two names all zeros) |
//! | 0x17 | u8 | `to` | 1 when it has one after, else 0 |
//! | 0x18 | name | `from_tx_channel` | |
//! | 0x38 | name | `from_tx_device` | |
//! | 0x58 | name | `to_tx_channel` | |
//! | 0x78 | name | `to_tx_device` | |
//!
//! A name is a length byte (0 to [`MAX_NAME`]) and a [`MAX_NAME`]-byte
//! room, zero-padded; the writer cuts a longer name at a char boundary
//! ([`Name::new`]), Dante's names hold 31 at most.
//!
//! **The bound:** at most [`super::limit::PER_SPAN`] replies a second, one
//! bound for every asker, a kind of its own; the record is read after it.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Instant;

use tracing::debug;

use super::{InfoBuilder, Kind, START_INFO, limit::Limit, parse_request};
use crate::arc::who::Record;

/// The request opcode's bytes 2 and 3 (`07 xx d5 b5 00 00 00 00`).
pub const REQUEST_CODE: [u8; 2] = [0xd5, 0xb5];
/// The reply opcode's bytes 2 and 3.
pub const REPLY_CODE: [u8; 2] = [0xd5, 0xb4];
/// The reply's whole opcode.
pub const REPLY_OPCODE: [u8; 8] = [0x07, 0x2a, 0xd5, 0xb4, 0x00, 0x00, 0x00, 0x00];
/// The body's version this stack writes and reads.
pub const VERSION: u16 = 1;
/// The head's length.
pub const HEAD_LEN: usize = 0x20;
/// One change's length.
pub const CHANGE_LEN: usize = 0x98;
/// The most changes in one page.
pub const PAGE: usize = 8;
/// The longest page body.
pub const MAX_BODY: usize = HEAD_LEN + PAGE * CHANGE_LEN;
/// The longest name the body holds (Dante's limit).
pub const MAX_NAME: usize = crate::device::MAX_NAME;
/// A name's bytes on the wire: its length, then its room.
const NAME_LEN: usize = 1 + MAX_NAME;

/// Where the fields sit: the head's, then a change's (from its start).
mod at {
    pub const VERSION: usize = 0x00;
    pub const COUNT: usize = 0x02;
    pub const SEQUENCE: usize = 0x04;
    pub const TAG: usize = 0x08;
    pub const AFTER: usize = 0x0c;
    pub const NEWEST: usize = 0x10;
    pub const OLDEST: usize = 0x14;
    pub const STARTED: usize = 0x18;
    pub const SERIAL: usize = 0x00;
    pub const TIME: usize = 0x04;
    pub const PEER_IP: usize = 0x0c;
    pub const PEER_PORT: usize = 0x10;
    pub const OP: usize = 0x12;
    pub const RX_CHANNEL: usize = 0x14;
    pub const FROM: usize = 0x16;
    pub const TO: usize = 0x17;
    pub const FROM_CHANNEL: usize = 0x18;
    pub const FROM_DEVICE: usize = 0x38;
    pub const TO_CHANNEL: usize = 0x58;
    pub const TO_DEVICE: usize = 0x78;
}

const _: () = assert!(at::STARTED + 8 == HEAD_LEN);
const _: () = assert!(at::FROM_CHANNEL + NAME_LEN == at::FROM_DEVICE);
const _: () = assert!(at::TO_DEVICE + NAME_LEN == CHANGE_LEN);
// One page goes through the share relay's buffer with its header and the
// relay's kind and address ([`super::share::Msg::SendTo`]).
const _: () =
    assert!(super::HEADER_LEN + MAX_BODY + super::share::ADDRESSED_LEN <= super::RECV_BUFFER);

/// A name of at most [`MAX_NAME`] bytes, kept without an allocation.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Name {
    len: u8,
    bytes: [u8; MAX_NAME],
}

impl Name {
    /// `s`, cut to [`MAX_NAME`] bytes at a char boundary.
    pub fn new(s: &str) -> Self {
        let mut end = s.len().min(MAX_NAME);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        let mut bytes = [0u8; MAX_NAME];
        bytes[..end].copy_from_slice(&s.as_bytes()[..end]);
        Name {
            len: end as u8,
            bytes,
        }
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        // Valid by construction: cut at a char boundary, or read as UTF-8.
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

impl std::fmt::Debug for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.as_str())
    }
}

impl std::fmt::Display for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A subscription's source: the TX channel and the TX device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source {
    pub tx_channel: Name,
    pub tx_device: Name,
}

impl Source {
    /// The source of a subscription to `tx_channel` at `tx_device`.
    pub fn new(tx_channel: &str, tx_device: &str) -> Self {
        Source {
            tx_channel: Name::new(tx_channel),
            tx_device: Name::new(tx_device),
        }
    }
}

/// One RX channel's subscription change (the module's change table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    /// The device's changes counted from 1 since its start.
    pub serial: u32,
    /// When the device saved it, ms since 1970.
    pub time_unix_ms: u64,
    /// The ARC request's source address and port.
    pub peer: SocketAddrV4,
    /// The ARC request's opcode.
    pub op: u16,
    /// The RX channel, from 1.
    pub rx_channel: u16,
    /// The source before; `None` when there was none.
    pub from: Option<Source>,
    /// The source after; `None` when there is none.
    pub to: Option<Source>,
}

/// One reply: a page of the record (the module's head table).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Page {
    /// This reply's number, from 1 at the device's start.
    pub sequence: u32,
    /// The request's `tag`.
    pub tag: u32,
    /// The request's `after`.
    pub after: u32,
    /// The newest serial; 0 = no change yet.
    pub newest: u32,
    /// The oldest serial the record holds; 0 = none.
    pub oldest: u32,
    /// When the record began (the device's start), ms since 1970.
    pub started_unix_ms: u64,
    /// At most [`PAGE`] changes past the request's `after`, oldest first.
    pub changes: Vec<Change>,
}

/// Why a body does not read as a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SubChangesError {
    #[error("subscription changes: {0} bytes, no version 1 page")]
    Length(usize),
    #[error("subscription changes: version {0}, this reader reads {VERSION}")]
    Version(u16),
    #[error("subscription changes: {0} changes in a page, at most {PAGE}")]
    Count(usize),
    #[error("subscription changes: byte {byte} at {at:#05x} is no {what}")]
    Byte {
        at: usize,
        byte: u8,
        what: &'static str,
    },
}

fn put(c: &mut [u8], o: usize, b: &[u8]) {
    c[o..o + b.len()].copy_from_slice(b);
}

fn put_name(c: &mut [u8], o: usize, n: &Name) {
    c[o] = n.len;
    put(c, o + 1, &n.bytes);
}

/// The version 1 body of `p` (its first [`PAGE`] changes).
pub fn page_body(p: &Page) -> Vec<u8> {
    let changes = &p.changes[..p.changes.len().min(PAGE)];
    let mut c = vec![0u8; HEAD_LEN + changes.len() * CHANGE_LEN];
    put(&mut c, at::VERSION, &VERSION.to_be_bytes());
    put(&mut c, at::COUNT, &(changes.len() as u16).to_be_bytes());
    put(&mut c, at::SEQUENCE, &p.sequence.to_be_bytes());
    put(&mut c, at::TAG, &p.tag.to_be_bytes());
    put(&mut c, at::AFTER, &p.after.to_be_bytes());
    put(&mut c, at::NEWEST, &p.newest.to_be_bytes());
    put(&mut c, at::OLDEST, &p.oldest.to_be_bytes());
    put(&mut c, at::STARTED, &p.started_unix_ms.to_be_bytes());
    for (k, ch) in changes.iter().enumerate() {
        let e = &mut c[HEAD_LEN + k * CHANGE_LEN..HEAD_LEN + (k + 1) * CHANGE_LEN];
        put(e, at::SERIAL, &ch.serial.to_be_bytes());
        put(e, at::TIME, &ch.time_unix_ms.to_be_bytes());
        put(e, at::PEER_IP, &ch.peer.ip().octets());
        put(e, at::PEER_PORT, &ch.peer.port().to_be_bytes());
        put(e, at::OP, &ch.op.to_be_bytes());
        put(e, at::RX_CHANNEL, &ch.rx_channel.to_be_bytes());
        for (flag, names, s) in [
            (at::FROM, at::FROM_CHANNEL, &ch.from),
            (at::TO, at::TO_CHANNEL, &ch.to),
        ] {
            if let Some(s) = s {
                e[flag] = 1;
                put_name(e, names, &s.tx_channel);
                put_name(e, names + NAME_LEN, &s.tx_device);
            }
        }
    }
    c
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

/// The name at `o` of the change at `base` in `body`.
fn name_at(body: &[u8], base: usize, o: usize) -> Result<Name, SubChangesError> {
    let len = body[base + o];
    if usize::from(len) > MAX_NAME {
        return Err(SubChangesError::Byte {
            at: base + o,
            byte: len,
            what: "name length",
        });
    }
    let text = &body[base + o + 1..base + o + 1 + usize::from(len)];
    let s = std::str::from_utf8(text).map_err(|e| SubChangesError::Byte {
        at: base + o + 1 + e.valid_up_to(),
        byte: text[e.valid_up_to()],
        what: "UTF-8 name",
    })?;
    Ok(Name::new(s))
}

/// The source at `names` of the change at `base`, when its flag at `flag`
/// says there is one.
fn source_at(
    body: &[u8],
    base: usize,
    flag: usize,
    names: usize,
) -> Result<Option<Source>, SubChangesError> {
    match body[base + flag] {
        0 => Ok(None),
        1 => Ok(Some(Source {
            tx_channel: name_at(body, base, names)?,
            tx_device: name_at(body, base, names + NAME_LEN)?,
        })),
        byte => Err(SubChangesError::Byte {
            at: base + flag,
            byte,
            what: "flag",
        }),
    }
}

/// The page in a reply body: version 1 at exactly `HEAD_LEN + count *
/// CHANGE_LEN` bytes, `count` at most [`PAGE`], each flag 0 or 1, each
/// name within its room and UTF-8. An absent source's names are not read.
pub fn parse_page(body: &[u8]) -> Result<Page, SubChangesError> {
    if body.len() < HEAD_LEN {
        return Err(SubChangesError::Length(body.len()));
    }
    let version = u16_at(body, at::VERSION);
    if version != VERSION {
        return Err(SubChangesError::Version(version));
    }
    let count = usize::from(u16_at(body, at::COUNT));
    if count > PAGE {
        return Err(SubChangesError::Count(count));
    }
    if body.len() != HEAD_LEN + count * CHANGE_LEN {
        return Err(SubChangesError::Length(body.len()));
    }
    let mut changes = Vec::with_capacity(count);
    for k in 0..count {
        let e = HEAD_LEN + k * CHANGE_LEN;
        let ip = &body[e + at::PEER_IP..e + at::PEER_IP + 4];
        changes.push(Change {
            serial: u32_at(body, e + at::SERIAL),
            time_unix_ms: u64_at(body, e + at::TIME),
            peer: SocketAddrV4::new(
                Ipv4Addr::new(ip[0], ip[1], ip[2], ip[3]),
                u16_at(body, e + at::PEER_PORT),
            ),
            op: u16_at(body, e + at::OP),
            rx_channel: u16_at(body, e + at::RX_CHANNEL),
            from: source_at(body, e, at::FROM, at::FROM_CHANNEL)?,
            to: source_at(body, e, at::TO, at::TO_CHANNEL)?,
        });
    }
    Ok(Page {
        sequence: u32_at(body, at::SEQUENCE),
        tag: u32_at(body, at::TAG),
        after: u32_at(body, at::AFTER),
        newest: u32_at(body, at::NEWEST),
        oldest: u32_at(body, at::OLDEST),
        started_unix_ms: u64_at(body, at::STARTED),
        changes,
    })
}

/// Whether `opcode` is dstack's subscription-changes request (byte 1
/// anything).
pub fn is_request(opcode: &[u8; 8]) -> bool {
    matches!(opcode, [0x07, _, 0xd5, 0xb5, 0, 0, 0, 0])
}

/// The u32 `k` of a request's body (0 `after`, 1 `tag`): 0 when the
/// datagram is shorter.
fn word_of(datagram: &[u8], k: usize) -> u32 {
    let at = super::HEADER_LEN + 4 * k;
    datagram.get(at..at + 4).map_or(0, |b| u32_at(b, 0))
}

/// The request's `after`: the first u32 after the header; 0 when the
/// datagram is shorter.
pub fn after_of(datagram: &[u8]) -> u32 {
    word_of(datagram, 0)
}

/// The request's `tag`: the second u32 after the header; 0 when the
/// datagram is shorter.
pub fn tag_of(datagram: &[u8]) -> u32 {
    word_of(datagram, 1)
}

impl InfoBuilder {
    /// The reply to a subscription-changes request in `datagram` (this
    /// module), for the asker alone, within `limit` (a kind of its own, one
    /// for every asker); `None` for any other datagram, when the device
    /// keeps no `record`, or over the bound (the record then not read).
    /// Each reply takes the next `sequence` (from 1) and the next packet
    /// sequence.
    pub fn sub_changes_within(
        &mut self,
        limit: &mut Limit,
        now: Instant,
        datagram: &[u8],
        record: Option<&Record>,
    ) -> Option<Vec<u8>> {
        let req = parse_request(datagram)?;
        if req.kind != Kind::SubChanges {
            return None;
        }
        let Some(record) = record else {
            debug!(
                seq = req.seq,
                "subscription changes asked: this device keeps none, no reply"
            );
            return None;
        };
        if !limit.allow(now, Kind::SubChanges) {
            return None;
        }
        let after = after_of(datagram);
        let mut page = record.page(after);
        self.sub_changes_replies = self.sub_changes_replies.wrapping_add(1);
        page.sequence = self.sub_changes_replies;
        page.tag = tag_of(datagram);
        debug!(
            seq = req.seq,
            after,
            sequence = page.sequence,
            changes = page.changes.len(),
            newest = page.newest,
            "subscription changes answered"
        );
        Some(self.packet(START_INFO, REPLY_OPCODE, &page_body(&page)))
    }
}
