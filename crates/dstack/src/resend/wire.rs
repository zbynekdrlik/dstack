// SPDX-License-Identifier: MIT OR Apache-2.0

//! The resend protocol's datagrams, version 1 (dstack #524). All numbers
//! are big-endian. Every datagram starts with the same [`HEAD`] bytes:
//!
//! | bytes | field |
//! |---|---|
//! | 0..4 | [`MAGIC`] |
//! | 4 | [`VERSION`] |
//! | 5 | the kind |
//! | 6..8 | the flow port: the receiver's RX flow socket port, which names the flow (with the receiver's address) |
//!
//! - [`KIND_HELLO`] (receiver to sender): the head alone. Asks for a lease
//!   on the flow, or renews it.
//! - [`KIND_WELCOME`] (sender to receiver, the answer to a HELLO), 16
//!   bytes: 8 the status ([`Status`]: 0 granted, 1 no such flow, 2 too
//!   wide), 9 0, 10..12 the history (packets
//!   kept), 12..16 the lease, ms.
//! - [`KIND_NACK`] (receiver to sender): 8..10 the range count (at most
//!   [`MAX_RANGES`]), then per range 10 bytes: the first missing packet's
//!   stamp (seconds 4 bytes, samples into the second 4 bytes, as the Dante
//!   packet carries it) and the count of packets from it (2 bytes). Dante
//!   packets carry no sequence number: their stamps are the sequence.
//! - [`KIND_RESEND`] (sender to receiver): the head, then the original
//!   Dante packet, byte for byte.
//!
//! The range shape (a first and a 16-bit count) and the rule that a
//! sender answers only the asker its flow goes to follow the far
//! transport's NACK (`dstack_far::wire`, `dstack_far::send::answer`).

use crate::media::packet::MEDIA_HEADER;
use crate::wire::MAX_DATAGRAM;

/// Every datagram's first bytes: "dstack resend".
pub const MAGIC: [u8; 4] = *b"DSRS";
/// The protocol's version.
pub const VERSION: u8 = 1;
/// A HELLO: a lease asked or renewed.
pub const KIND_HELLO: u8 = 1;
/// A WELCOME: the answer to a HELLO (the capability answer).
pub const KIND_WELCOME: u8 = 2;
/// A NACK: packets asked again.
pub const KIND_NACK: u8 = 3;
/// A RESEND: a Dante packet sent again.
pub const KIND_RESEND: u8 = 4;
/// Every datagram's head, bytes.
pub const HEAD: usize = 8;
/// A WELCOME's length, bytes.
pub const WELCOME_LEN: usize = 16;
/// A NACK's head (the head and the range count), bytes.
pub const NACK_HEAD: usize = 10;
/// One NACK range, bytes.
pub const RANGE_BYTES: usize = 10;
/// The most ranges one NACK carries.
pub const MAX_RANGES: usize = 16;
/// The largest Dante packet a RESEND carries: a datagram less the head.
/// A flow's packet over it (a wide flow of 1465-1472 bytes) is not kept.
pub const MAX_RESENT_PACKET: usize = MAX_DATAGRAM - HEAD;

const _: () = assert!(NACK_HEAD + MAX_RANGES * RANGE_BYTES <= MAX_DATAGRAM);

/// A WELCOME's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The lease is granted (or renewed): NACKs of the flow are answered.
    Granted,
    /// None of our live unicast flows goes to the asker at that port: no
    /// lease.
    NoFlow,
    /// The flow's packets are too wide for a RESEND (over
    /// [`MAX_RESENT_PACKET`]): no lease.
    TooWide,
}

impl Status {
    fn byte(self) -> u8 {
        match self {
            Status::Granted => 0,
            Status::NoFlow => 1,
            Status::TooWide => 2,
        }
    }

    fn of(byte: u8) -> Option<Status> {
        match byte {
            0 => Some(Status::Granted),
            1 => Some(Status::NoFlow),
            2 => Some(Status::TooWide),
            _ => None,
        }
    }
}

/// A WELCOME.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Welcome {
    pub flow_port: u16,
    pub status: Status,
    /// The packets the sender keeps of the flow ([`super::history::HISTORY`]).
    pub history: u16,
    /// How long the lease lasts after this HELLO, ms.
    pub lease_ms: u32,
}

/// One NACK range: `count` packets from the one stamped (`secs`, `sub`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub secs: u32,
    pub sub: u32,
    pub count: u16,
}

/// A datagram read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Datagram<'a> {
    Hello {
        flow_port: u16,
    },
    Welcome(Welcome),
    /// The ranges' bytes ([`ranges`] reads them).
    Nack {
        flow_port: u16,
        ranges: &'a [u8],
    },
    /// The Dante packet sent again.
    Resend {
        flow_port: u16,
        packet: &'a [u8],
    },
}

/// Why a datagram was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// Not ours (the magic), or another version.
    NotOurs,
    /// Another kind, or a length or a value that does not match it.
    Malformed,
}

fn head(out: &mut Vec<u8>, kind: u8, flow_port: u16) {
    out.clear();
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&[VERSION, kind]);
    out.extend_from_slice(&flow_port.to_be_bytes());
}

/// Writes a HELLO for the flow to our port `flow_port` into `out`.
pub fn write_hello(out: &mut Vec<u8>, flow_port: u16) {
    head(out, KIND_HELLO, flow_port);
}

/// Writes `w` into `out`.
pub fn write_welcome(out: &mut Vec<u8>, w: &Welcome) {
    head(out, KIND_WELCOME, w.flow_port);
    out.extend_from_slice(&[w.status.byte(), 0]);
    out.extend_from_slice(&w.history.to_be_bytes());
    out.extend_from_slice(&w.lease_ms.to_be_bytes());
}

/// Writes a NACK of `ranges` (at most [`MAX_RANGES`]) into `out`.
pub fn write_nack(out: &mut Vec<u8>, flow_port: u16, ranges: &[Range]) {
    debug_assert!(ranges.len() <= MAX_RANGES);
    head(out, KIND_NACK, flow_port);
    out.extend_from_slice(&(ranges.len() as u16).to_be_bytes());
    for r in ranges {
        out.extend_from_slice(&r.secs.to_be_bytes());
        out.extend_from_slice(&r.sub.to_be_bytes());
        out.extend_from_slice(&r.count.to_be_bytes());
    }
}

/// Writes a RESEND of the Dante packet `packet` (at most
/// [`MAX_RESENT_PACKET`] bytes) into `out`.
pub fn write_resend(out: &mut Vec<u8>, flow_port: u16, packet: &[u8]) {
    debug_assert!(packet.len() <= MAX_RESENT_PACKET);
    head(out, KIND_RESEND, flow_port);
    out.extend_from_slice(packet);
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Reads one datagram.
pub fn parse(b: &[u8]) -> Result<Datagram<'_>, WireError> {
    if b.len() < HEAD || b[..4] != MAGIC || b[4] != VERSION {
        return Err(WireError::NotOurs);
    }
    let flow_port = u16_at(b, 6);
    match b[5] {
        KIND_HELLO if b.len() == HEAD => Ok(Datagram::Hello { flow_port }),
        KIND_WELCOME if b.len() == WELCOME_LEN => {
            let status = Status::of(b[8]).ok_or(WireError::Malformed)?;
            Ok(Datagram::Welcome(Welcome {
                flow_port,
                status,
                history: u16_at(b, 10),
                lease_ms: u32_at(b, 12),
            }))
        }
        KIND_NACK if b.len() >= NACK_HEAD => {
            let count = usize::from(u16_at(b, 8));
            let ranges = &b[NACK_HEAD..];
            if count > MAX_RANGES || ranges.len() != count * RANGE_BYTES {
                return Err(WireError::Malformed);
            }
            Ok(Datagram::Nack { flow_port, ranges })
        }
        KIND_RESEND if b.len() >= HEAD + MEDIA_HEADER => Ok(Datagram::Resend {
            flow_port,
            packet: &b[HEAD..],
        }),
        _ => Err(WireError::Malformed),
    }
}

/// The ranges of a NACK's range bytes ([`Datagram::Nack`]).
pub fn ranges(bytes: &[u8]) -> impl Iterator<Item = Range> + '_ {
    bytes.as_chunks::<RANGE_BYTES>().0.iter().map(|c| Range {
        secs: u32_at(c, 0),
        sub: u32_at(c, 4),
        count: u16_at(c, 8),
    })
}

#[cfg(test)]
mod tests;
