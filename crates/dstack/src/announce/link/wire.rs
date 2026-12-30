// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The link's frames (dstack #612): a `u16` length (big-endian, the tag and
//! payload's), a tag byte, the payload. Pure: no socket is touched; the
//! reads and writes over a stream are [`read_within`] (into [`Frames`]) and
//! [`write_frame`].
//!
//! Payload fields: a string is a `u16` length and its UTF-8 bytes, an
//! address its 4 bytes, a port or a count a `u16`, an id a `u32`, all
//! big-endian. A frame holds exactly its fields: trailing bytes are an
//! error.
//!
//! A record's service is one of our four `_netaudio-*` types or the frame
//! is refused ([`service_of`]): the hub announces Dante records only, never
//! what an app might ask it to (the bypass the firewall's 5353 rule closes).
//! A query ([`ToHub::Query`]) is carried as its DNS bytes; the hub checks
//! them before it sends anything ([`super::relay::check_query`]).

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::time::Duration;

use super::super::mdns::Datagram;
use super::super::names::Renamed;
use super::super::{ARC_SERVICE, CHAN_SERVICE, CMC_SERVICE, DBC_SERVICE, ServiceRecord};
use crate::network_floor::Version;

/// The link's protocol version (2: the query relay, dstack #612). A device
/// takes a Welcome of this version only; the hub takes a Hello of
/// [`MIN_PROTO`] to this one (a device of 0.6.298 to 0.6.300 speaks 1 and
/// sends no query) and answers with the device's.
pub const PROTO: u16 = 2;
/// The oldest protocol the hub serves.
pub const MIN_PROTO: u16 = 1;
/// The longest frame's tag and payload (its `u16` length's limit).
pub const MAX_FRAME: usize = u16::MAX as usize;

const HELLO: u8 = 0x01;
const REGISTER: u8 = 0x02;
const UNREGISTER: u8 = 0x03;
const LISTEN: u8 = 0x04;
const PING: u8 = 0x05;
const SYNC: u8 = 0x06;
const QUERY: u8 = 0x07;
const WELCOME: u8 = 0x81;
const SYNCED: u8 = 0x82;
const HEARD: u8 = 0x83;
const REFUSED: u8 = 0x84;
const ANSWER: u8 = 0x85;
const QUERY_REFUSED: u8 = 0x86;
const RENAMED: u8 = 0x87;

/// The first dstack whose device reads a [`ToDevice::Renamed`] (dstack
/// #680). An older one ends its link at a frame it does not know, so the hub
/// sends it none ([`takes_renamed`]); the protocol number stays, as an older
/// hub would refuse a higher one.
pub const RENAMED_SINCE: Version = Version::new(1, 0, 1);

/// The most records one [`ToDevice::Renamed`] names: DNS names are at most
/// 255 bytes, so they always fit a frame ([`MAX_FRAME`]).
pub const RENAMED_MOST: usize = 64;

/// Whether a device of dstack `version` (its Hello's) reads a
/// [`ToDevice::Renamed`].
pub fn takes_renamed(version: &str) -> bool {
    Version::parse(version).is_some_and(|v| v >= RENAMED_SINCE)
}

/// A device's frame to the hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToHub {
    /// The link's first frame: the protocol, the stack's version, the app
    /// (its binary's name, for the hub's log) and the device's address.
    Hello {
        proto: u16,
        version: String,
        app: String,
        ip: Ipv4Addr,
    },
    /// A record to announce (a changed one replaces its name's).
    Register(ServiceRecord),
    /// A record's withdrawal, by its full name.
    Unregister { fullname: String },
    /// Every datagram the hub's socket hears from now on, as [`ToDevice::Heard`].
    Listen,
    /// The lease: at least once a [`super::LEASE`], every
    /// [`super::PING_EVERY`].
    Ping,
    /// Answered [`ToDevice::Synced`] once the hub's daemon ran every frame
    /// before it (a withdrawal's goodbyes sent).
    Sync { id: u32 },
    /// A DNS query (`dns`, the whole datagram) for the hub to send to
    /// mDNS's group from its own query socket (protocol 2); `tag` names the
    /// asker in the device's process: its answers come back as
    /// [`ToDevice::Answer`] with the same tag.
    Query { tag: u32, dns: Vec<u8> },
}

/// The hub's frame to a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToDevice {
    /// The Hello taken: the hub's protocol and version.
    Welcome { proto: u16, version: String },
    /// The [`ToHub::Sync`] of this id is done.
    Synced { id: u32 },
    /// A datagram the hub's socket heard, and its source.
    Heard(Datagram),
    /// A frame refused, and why (after a refused Hello the hub closes).
    Refused { why: String },
    /// An answer to the [`ToHub::Query`] of `tag` (its DNS id the query's
    /// own again), and its source.
    Answer {
        tag: u32,
        from: SocketAddrV4,
        dns: Vec<u8>,
    },
    /// The [`ToHub::Query`] of `tag` not sent, and why (the asker counts
    /// it as a failed send).
    QueryRefused { tag: u32, why: String },
    /// The link's records announced under another name, all of them now or
    /// the first [`RENAMED_MOST`] (dstack #680; only to a device that [`takes_renamed`]).
    Renamed(Vec<Renamed>),
}

/// Why a frame cannot be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    #[error("the frame ends inside a field")]
    Short,
    #[error("the frame is empty")]
    Empty,
    #[error("unknown frame tag 0x{0:02x}")]
    Tag(u8),
    #[error("{0} bytes after the frame's fields")]
    Trailing(usize),
    #[error("a string that is not UTF-8")]
    Utf8,
    #[error("the service {0:?} is not one of ours (_netaudio-arc/cmc/chan/dbc)")]
    Service(String),
    #[error("the frame is longer than {MAX_FRAME} bytes")]
    TooLong,
}

/// Our service type named `name` (exactly), `None` for any other: the
/// only record types the hub announces.
pub fn service_of(name: &str) -> Option<&'static str> {
    [ARC_SERVICE, CMC_SERVICE, CHAN_SERVICE, DBC_SERVICE]
        .into_iter()
        .find(|s| *s == name)
}

/// A frame being built: its tag, then fields.
struct Out(Vec<u8>);

impl Out {
    fn new(tag: u8) -> Out {
        Out(vec![tag])
    }

    fn u16(mut self, v: u16) -> Out {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    fn u32(mut self, v: u32) -> Out {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }

    fn ip(mut self, ip: Ipv4Addr) -> Out {
        self.0.extend_from_slice(&ip.octets());
        self
    }

    fn bytes(mut self, b: &[u8]) -> Out {
        self.0.extend_from_slice(b);
        self
    }

    /// A string: its length (cut at `u16::MAX`, which [`Out::done`]
    /// refuses as too long anyway) and bytes.
    fn str(self, s: &str) -> Out {
        let len = u16::try_from(s.len()).unwrap_or(u16::MAX);
        self.u16(len).bytes(s.as_bytes())
    }

    /// The tag and payload, or [`WireError::TooLong`] past [`MAX_FRAME`]
    /// (a string past `u16::MAX` makes the frame that long too).
    fn done(self) -> Result<Vec<u8>, WireError> {
        if self.0.len() > MAX_FRAME {
            return Err(WireError::TooLong);
        }
        Ok(self.0)
    }
}

/// A frame being read: its payload's fields in order.
struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        if self.0.len() < n {
            return Err(WireError::Short);
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn u16(&mut self) -> Result<u16, WireError> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, WireError> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn ip(&mut self) -> Result<Ipv4Addr, WireError> {
        let b = self.take(4)?;
        Ok(Ipv4Addr::new(b[0], b[1], b[2], b[3]))
    }

    fn str(&mut self) -> Result<String, WireError> {
        let len = usize::from(self.u16()?);
        let b = self.take(len)?;
        String::from_utf8(b.to_vec()).map_err(|_| WireError::Utf8)
    }

    /// Everything left.
    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }

    /// The fields read are all there was.
    fn end<T>(self, v: T) -> Result<T, WireError> {
        match self.0.len() {
            0 => Ok(v),
            n => Err(WireError::Trailing(n)),
        }
    }
}

impl ToHub {
    /// The frame's tag and payload.
    pub fn encode(&self) -> Result<Vec<u8>, WireError> {
        match self {
            ToHub::Hello {
                proto,
                version,
                app,
                ip,
            } => Out::new(HELLO).u16(*proto).str(version).str(app).ip(*ip),
            ToHub::Register(r) => {
                let count = u16::try_from(r.txt.len()).map_err(|_| WireError::TooLong)?;
                let mut out = Out::new(REGISTER)
                    .str(r.service)
                    .str(&r.instance)
                    .str(&r.host)
                    .ip(r.ip)
                    .u16(r.port)
                    .u16(count);
                for t in &r.txt {
                    out = out.str(t);
                }
                out
            }
            ToHub::Unregister { fullname } => Out::new(UNREGISTER).str(fullname),
            ToHub::Listen => Out::new(LISTEN),
            ToHub::Ping => Out::new(PING),
            ToHub::Sync { id } => Out::new(SYNC).u32(*id),
            ToHub::Query { tag, dns } => Out::new(QUERY).u32(*tag).bytes(dns),
        }
        .done()
    }

    /// The frame `frame` (tag and payload) read.
    pub fn decode(frame: &[u8]) -> Result<ToHub, WireError> {
        let (&tag, payload) = frame.split_first().ok_or(WireError::Empty)?;
        let mut r = In(payload);
        let msg = match tag {
            HELLO => ToHub::Hello {
                proto: r.u16()?,
                version: r.str()?,
                app: r.str()?,
                ip: r.ip()?,
            },
            REGISTER => {
                let service = r.str()?;
                let service = service_of(&service).ok_or(WireError::Service(service))?;
                let instance = r.str()?;
                let host = r.str()?;
                let ip = r.ip()?;
                let port = r.u16()?;
                let count = r.u16()?;
                let txt = (0..count).map(|_| r.str()).collect::<Result<_, _>>()?;
                ToHub::Register(ServiceRecord {
                    service,
                    instance,
                    host,
                    ip,
                    port,
                    txt,
                })
            }
            UNREGISTER => ToHub::Unregister { fullname: r.str()? },
            LISTEN => ToHub::Listen,
            PING => ToHub::Ping,
            SYNC => ToHub::Sync { id: r.u32()? },
            QUERY => ToHub::Query {
                tag: r.u32()?,
                dns: r.rest().to_vec(),
            },
            other => return Err(WireError::Tag(other)),
        };
        r.end(msg)
    }
}

impl ToDevice {
    /// The frame's tag and payload.
    pub fn encode(&self) -> Result<Vec<u8>, WireError> {
        match self {
            ToDevice::Welcome { proto, version } => Out::new(WELCOME).u16(*proto).str(version),
            ToDevice::Synced { id } => Out::new(SYNCED).u32(*id),
            ToDevice::Heard(d) => Out::new(HEARD)
                .ip(*d.from.ip())
                .u16(d.from.port())
                .bytes(&d.bytes),
            ToDevice::Refused { why } => Out::new(REFUSED).str(why),
            ToDevice::Answer { tag, from, dns } => Out::new(ANSWER)
                .u32(*tag)
                .ip(*from.ip())
                .u16(from.port())
                .bytes(dns),
            ToDevice::QueryRefused { tag, why } => Out::new(QUERY_REFUSED).u32(*tag).str(why),
            ToDevice::Renamed(all) => {
                let count = u16::try_from(all.len()).map_err(|_| WireError::TooLong)?;
                let mut out = Out::new(RENAMED).u16(count);
                for r in all {
                    out = out.str(&r.record).str(&r.now).str(&r.by);
                }
                out
            }
        }
        .done()
    }

    /// The frame `frame` (tag and payload) read.
    pub fn decode(frame: &[u8]) -> Result<ToDevice, WireError> {
        let (&tag, payload) = frame.split_first().ok_or(WireError::Empty)?;
        let mut r = In(payload);
        let msg = match tag {
            WELCOME => ToDevice::Welcome {
                proto: r.u16()?,
                version: r.str()?,
            },
            SYNCED => ToDevice::Synced { id: r.u32()? },
            HEARD => {
                let ip = r.ip()?;
                let port = r.u16()?;
                ToDevice::Heard(Datagram {
                    from: SocketAddrV4::new(ip, port),
                    bytes: r.rest().to_vec(),
                })
            }
            REFUSED => ToDevice::Refused { why: r.str()? },
            ANSWER => {
                let tag = r.u32()?;
                let ip = r.ip()?;
                let port = r.u16()?;
                ToDevice::Answer {
                    tag,
                    from: SocketAddrV4::new(ip, port),
                    dns: r.rest().to_vec(),
                }
            }
            QUERY_REFUSED => ToDevice::QueryRefused {
                tag: r.u32()?,
                why: r.str()?,
            },
            RENAMED => {
                let count = r.u16()?;
                let one = |r: &mut In<'_>| {
                    Ok(Renamed {
                        record: r.str()?,
                        now: r.str()?,
                        by: r.str()?,
                    })
                };
                ToDevice::Renamed((0..count).map(|_| one(&mut r)).collect::<Result<_, _>>()?)
            }
            other => return Err(WireError::Tag(other)),
        };
        r.end(msg)
    }
}

/// Writes `frame` (tag and payload, at most [`MAX_FRAME`]) with its length.
pub fn write_frame(w: &mut impl Write, frame: &[u8]) -> io::Result<()> {
    let len = u16::try_from(frame.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, WireError::TooLong))?;
    let mut out = Vec::with_capacity(frame.len() + 2);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(frame);
    w.write_all(&out)
}

/// The frames a stream brings, as its bytes come: [`Frames::push`] what
/// was read, then take each whole frame with [`Frames::take`]. A read that
/// ends mid-frame (a read timeout) loses nothing: the rest comes with the
/// next read.
#[derive(Debug, Default)]
pub struct Frames {
    buf: Vec<u8>,
}

impl Frames {
    /// Bytes read from the stream.
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole frame's tag and payload, `None` until its last byte
    /// came; a zero length is [`WireError::Empty`] (the stream is then
    /// unreadable: its next length is not known).
    pub fn take(&mut self) -> Result<Option<Vec<u8>>, WireError> {
        let Some(len) = self.buf.get(..2) else {
            return Ok(None);
        };
        let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
        if len == 0 {
            return Err(WireError::Empty);
        }
        if self.buf.len() < 2 + len {
            return Ok(None);
        }
        let frame = self.buf[2..2 + len].to_vec();
        self.buf.drain(..2 + len);
        Ok(Some(frame))
    }
}

/// The bytes one read takes at most (16 KiB; a frame longer comes in
/// several reads).
const READ_BUF: usize = 16_384;

/// One read of `r` into `frames`: how many bytes came (0: the stream
/// ended). The stream's errors (a read timeout among them) are returned as
/// they are.
pub fn read_into(r: &mut impl Read, frames: &mut Frames) -> io::Result<usize> {
    let mut buf = [0u8; READ_BUF];
    let n = r.read(&mut buf)?;
    frames.push(&buf[..n]);
    Ok(n)
}

/// [`read_into`] of a link's stream, waiting at most `wait` for bytes
/// ([`crate::recv::stream_within`]): none within it is a timed-out read.
pub fn read_within(stream: &TcpStream, frames: &mut Frames, wait: Duration) -> io::Result<usize> {
    let mut buf = [0u8; READ_BUF];
    let read = crate::recv::stream_within(stream, &mut buf, wait)?;
    let n = read.ok_or(io::ErrorKind::TimedOut)?;
    frames.push(&buf[..n]);
    Ok(n)
}
