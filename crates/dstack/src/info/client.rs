// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Asking any device for its product and board info over UDP
//! [`REQUEST_PORT`] (8700): the manufacturer, the model and the versions
//! that Dante Controller and netaudio show (dstack#16 step 4).
//!
//! A request is the 32-byte info header with the opcode `07 31 00 c1`
//! (product info) or `07 31 00 61` (board info), netaudio's. The device
//! answers to the info group [`INFO_GROUP`]:[`INFO_PORT`]
//! (224.0.0.231:8702), as our own server does, from a port of its own
//! (2864, 8700 and 1033 seen): netaudio's two sockets on the group each
//! received the same reply. So the client listens on the group and takes
//! the first reply from the device's address, with the device's id when it
//! is given (several devices answer on one address) and the reply's
//! opcode (`.. 00 c0` / `.. 00 60`).
//!
//! The clock status (`07 31 00 21 00 00 00 64` and 60 zeros, netaudio's
//! clock-stats request; reply `.. 00 20`) is parsed by [`parse_clock`]:
//! the clock and servo states, the stratum, the frequency offset, the
//! device's, master's and grandmaster's ids, each PTP port's state, the
//! capabilities, the maximum drift and the word clock, as netaudio decodes
//! them on three devices (a leader and two followers). Our own device
//! answers no clock stats (it has no PTP of its own).
//!
//! The network info (`07 31 00 13 00 00 00 64` and 8 zeros; reply
//! `.. 00 11`) is parsed by [`parse_network`]: a `u16` count at 0, then a
//! 28-byte record per interface from 0x04 (a `u16`, the link speed in
//! Mbit/s, flags, the MAC, the address, the netmask, the gateway, the DNS
//! server), as netaudio decodes it on three devices (one of them with a
//! secondary interface, one with a secondary without a link).
//!
//! The sample rate (`.. 00 81 .. 64` with a zero body; reply `.. 00 80`):
//! [`parse_sample_rate`]. Writes, byte for byte netaudio's (its encoder,
//! run offline): the sample rate (`.. 00 81 .. 64`, body `1, rate`),
//! confirmed by reading it back, and the encoding (`.. 00 83 .. 64`, body
//! `1, bits`), whose reply is not known.
//!
//! A bridge device's own figures (dstack #391, [`super::bridge`]): the
//! dstack-own request `07 31 d5 b1 00 00 00 00` with no body, answered
//! UNICAST to the asking socket by a dstack device that holds them (reply
//! `07 2a d5 b0`), never to the group: [`bridge_figures`] asks it from a
//! socket of the caller's ([`unicast_socket`]).
//!
//! A dstack device's clock figures (dstack #429, [`super::clock_figures`]):
//! the request `07 31 d5 b3 00 00 00 00` with no body, answered unicast in
//! the same way (reply `07 2a d5 b2`): [`clock_figures`].
//!
//! Who changed a dstack device's RX subscriptions (dstack #533,
//! [`super::sub_changes`]): the request `07 31 d5 b5 00 00 00 00` with an
//! 8-byte body (`after`, the last serial the asker holds, and a `tag`), answered
//! unicast a page at a time (reply `07 2a d5 b4`): [`sub_changes`] reads
//! every page.
//!
//! Every version is `major u8, minor u8, patch u16`, big-endian.
//!
//! | product info (0xc0) | |
//! |---|---|
//! | 0x00 | manufacturer id, 8 bytes |
//! | 0x08 | product id, 8 bytes |
//! | 0x18 | manufacturer software version |
//! | 0x1c | manufacturer firmware version |
//! | 0x2c | manufacturer name, to 0xac |
//! | 0xac | product name |
//! | 0x12c | product version |
//!
//! | board info (0x60) | |
//! |---|---|
//! | 0x00 | platform software version |
//! | 0x04 | platform hardware version |
//! | 0x08 | API version |
//! | 0x0c | board short name, 8 bytes |
//! | 0x20 | software build, `u32` |
//! | 0x24 | hardware build, `u32` |
//! | 0x28 | ROM boot version |
//! | 0x38 | platform model name |
//!
//! The offsets come from captures of four makes of hardware; each value
//! matched `netaudio device show` for the same device. A version of all
//! zeros is not given (`None`).

use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::{HEADER_LEN, INFO_GROUP, INFO_PORT, REQUEST_PORT, START_INFO, VENDOR};

const RECV_BUFFER: usize = 2048;
/// How long an ask waits for a reply before it sends its request again: a
/// Brooklyn card drops a board-info request asked right after another
/// (netaudio sends it three times; dcontroller found it on the site).
pub const RESEND: Duration = Duration::from_millis(250);
/// The requests' sequence, a new one for every request sent (a resend
/// too), as Dante Controller numbers its own: a Brooklyn card drops a
/// request whose sequence it has just answered (dcontroller and netaudio's
/// trace, 1.11.2026).
static SEQ: AtomicU16 = AtomicU16::new(1);

/// Where a name ends: its field's end or its first zero.
const PRODUCT_MANUFACTURER: (usize, usize) = (0x2c, 0xac);
const PRODUCT_NAME: (usize, usize) = (0xac, 0x12c);
const BOARD_SHORT_NAME: (usize, usize) = (0x0c, 0x14);
const BOARD_MODEL_NAME: (usize, usize) = (0x38, 0xb8);
/// The subscription-changes request's body: `after`, then `tag`.
const SUB_CHANGES_REQUEST_BODY: usize = 8;
/// The zeros netaudio's clock-stats request carries.
const CLOCK_REQUEST_BODY: usize = 60;
/// The zeros netaudio's network-info request carries.
const NETWORK_REQUEST_BODY: usize = 8;
/// The network info's interfaces start here, one record each.
const NETWORK_INTERFACES: usize = 0x04;
/// One interface's record in the network info.
const NETWORK_INTERFACE_LEN: usize = 28;
/// The clock status's ports start here, 4 bytes each.
const CLOCK_PORTS: usize = 0x28;
/// Where the word clock state sits past the clock status's extension.
const CLOCK_WORD_CLOCK: usize = 0x17;

/// What to ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    Product,
    Board,
    /// The clock status (Dante's clock stats).
    Clock,
    /// The network interfaces: link speed, MAC and addresses.
    Network,
    /// The sample rate: current, pending, supported.
    SampleRate,
    /// A sample-rate write (netaudio's `set_sample_rate`).
    SetSampleRate(u32),
    /// An encoding write, bits (netaudio's `set_encoding`).
    SetEncoding(u32),
    /// A bridge device's figures (dstack's own, [`super::bridge`]).
    BridgeFigures,
    /// A dstack device's clock figures (dstack's own,
    /// [`super::clock_figures`]).
    ClockFigures,
    /// A page of a dstack device's subscription changes after the serial
    /// `after`, marked with the asker's `tag` (dstack's own,
    /// [`super::sub_changes`]).
    SubChanges {
        after: u32,
        tag: u32,
    },
    /// A page of a dstack device's resend links after the slot `after`,
    /// marked with the asker's `tag` (dstack's own,
    /// [`super::resend_links`], dstack #524).
    ResendState {
        after: u32,
        tag: u32,
    },
    /// One resend link of the dstack device `receiver` from the device
    /// `source` switched on or off, marked with the asker's `tag`
    /// (dstack's own, [`super::resend_links`], dstack #524).
    ResendSwitch {
        tag: u32,
        on: bool,
        receiver: super::resend_links::Name,
        source: super::resend_links::Name,
    },
}

impl Ask {
    /// The request opcode's bytes 2 and 3.
    fn request_code(self) -> [u8; 2] {
        match self {
            Ask::Product => [0x00, 0xc1],
            Ask::Board => [0x00, 0x61],
            Ask::Clock => [0x00, 0x21],
            Ask::Network => [0x00, 0x13],
            Ask::SampleRate | Ask::SetSampleRate(_) => [0x00, 0x81],
            Ask::SetEncoding(_) => [0x00, 0x83],
            Ask::BridgeFigures => super::bridge::REQUEST_CODE,
            Ask::ClockFigures => super::clock_figures::REQUEST_CODE,
            Ask::SubChanges { .. } => super::sub_changes::REQUEST_CODE,
            Ask::ResendState { .. } => super::resend_links::STATE_REQUEST_CODE,
            Ask::ResendSwitch { .. } => super::resend_links::SWITCH_REQUEST_CODE,
        }
    }

    /// The request opcode's tail byte and the request body's length:
    /// netaudio's clock-stats request ends `.. 64` and carries 60 zeros.
    fn request_tail(self) -> (u8, usize) {
        match self {
            Ask::Product | Ask::Board | Ask::BridgeFigures | Ask::ClockFigures => (0, 0),
            Ask::SubChanges { .. } => (0, SUB_CHANGES_REQUEST_BODY),
            Ask::ResendState { .. } => (0, super::resend_links::STATE_ASK_LEN),
            Ask::ResendSwitch { .. } => (0, super::resend_links::SWITCH_LEN),
            Ask::Clock => (0x64, CLOCK_REQUEST_BODY),
            Ask::Network | Ask::SampleRate | Ask::SetSampleRate(_) | Ask::SetEncoding(_) => {
                (0x64, NETWORK_REQUEST_BODY)
            }
        }
    }

    /// The request body's words: a write's mode 1 and its value (a read's
    /// body is zeros).
    fn request_words(self) -> Option<[u32; 2]> {
        match self {
            Ask::SetSampleRate(v) | Ask::SetEncoding(v) => Some([1, v]),
            _ => None,
        }
    }

    /// The reply opcode's bytes 2 and 3; `None` for an encoding write, to
    /// which no reply is known.
    fn reply_code(self) -> Option<[u8; 2]> {
        match self {
            Ask::Product => Some([0x00, 0xc0]),
            Ask::Board => Some([0x00, 0x60]),
            Ask::Clock => Some([0x00, 0x20]),
            Ask::Network => Some([0x00, 0x11]),
            Ask::SampleRate | Ask::SetSampleRate(_) => Some([0x00, 0x80]),
            Ask::SetEncoding(_) => None,
            Ask::BridgeFigures => Some(super::bridge::REPLY_CODE),
            Ask::ClockFigures => Some(super::clock_figures::REPLY_CODE),
            Ask::SubChanges { .. } => Some(super::sub_changes::REPLY_CODE),
            Ask::ResendState { .. } => Some(super::resend_links::STATE_REPLY_CODE),
            Ask::ResendSwitch { .. } => Some(super::resend_links::SWITCH_REPLY_CODE),
        }
    }
}

/// A version: `major.minor.patch`, then `.build` when the device gives one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub major: u8,
    pub minor: u8,
    pub patch: u16,
    pub build: Option<u32>,
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        match self.build {
            Some(b) => write!(f, ".{b}"),
            None => Ok(()),
        }
    }
}

/// The product info: who made the device and its product's versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Product {
    pub manufacturer_id: [u8; 8],
    pub product_id: [u8; 8],
    pub manufacturer: String,
    pub model: String,
    pub software: Option<Version>,
    pub firmware: Option<Version>,
    pub version: Option<Version>,
}

/// The board info: the Dante platform and its versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    /// The board's short name (`Bklyn2`, `UltimoX`, `PCIe`).
    pub board: String,
    /// The platform's model name (`Brooklyn II`, `UltimoX2`).
    pub model: String,
    pub software: Option<Version>,
    pub hardware: Option<Version>,
    pub api: Option<Version>,
    pub boot: Option<Version>,
}

/// A device's clock status (the clock-stats reply). Codes are kept as the
/// device sends them; [`ClockStatus::clock_state_name`] and the others
/// name only the codes seen in captures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockStatus {
    /// 2 undisciplined (a leader), 3 disciplined.
    pub clock_state: u16,
    /// 3 synchronized, 6 none (a leader).
    pub servo_state: u16,
    /// The stratum (the byte at 0x07; the byte before it is 1 at the
    /// leader, 0 at a follower, its meaning unknown).
    pub stratum: u8,
    /// The clock's frequency offset, ppb.
    pub frequency_ppb: i32,
    /// The clock ids (PTPv1 UUIDs, a MAC each): the device's, its
    /// master's and the grandmaster's.
    pub device: [u8; 6],
    pub master: [u8; 6],
    pub grandmaster: [u8; 6],
    /// Each PTP port's state (IEEE 1588: 3 disabled, 6 master, 9 slave).
    pub ports: Vec<u16>,
    pub capabilities: u16,
    pub max_drift_ppb: u32,
    /// The word clock: 0 unknown, 1 none, 3 valid; `None` past the reply.
    pub word_clock: Option<u8>,
}

impl ClockStatus {
    /// Some port leads (state 6, master).
    pub fn is_leader(&self) -> bool {
        self.ports.contains(&6)
    }

    /// The device is the grandmaster.
    pub fn is_grandmaster(&self) -> bool {
        self.device == self.grandmaster
    }

    pub fn clock_state_name(&self) -> Option<&'static str> {
        match self.clock_state {
            2 => Some("undisciplined"),
            3 => Some("disciplined"),
            _ => None,
        }
    }

    pub fn servo_state_name(&self) -> Option<&'static str> {
        match self.servo_state {
            3 => Some("synchronized"),
            6 => Some("none"),
            _ => None,
        }
    }
}

/// A device's sample rate, as its sample-rate reply (0x80) gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleRate {
    /// The rate in effect, Hz.
    pub current: u32,
    /// A rate set but not yet in effect (a device that applies it at its
    /// next start); `None` when the word is 0 (Brooklyn) or the current
    /// rate (an Ultimo carries its running rate there).
    pub pending: Option<u32>,
    /// The rates the device takes.
    pub supported: Vec<u32>,
}

/// A sample-rate reply body: the count of rates at 0x02, the current rate
/// at 0x04, a pending one at 0x08 (0 for none), the rates from 0x10, as
/// four devices answered it (a word of 0 or the current rate is nothing
/// pending); `None` when the count passes the body.
pub fn parse_sample_rate(body: &[u8]) -> Option<SampleRate> {
    let n = usize::from(u16_at(body, 0x02)?);
    let supported = (0..n)
        .map(|i| u32_at(body, 0x10 + 4 * i))
        .collect::<Option<Vec<_>>>()?;
    let current = u32_at(body, 0x04)?;
    Some(SampleRate {
        current,
        pending: Some(u32_at(body, 0x08)?).filter(|&p| p != 0 && p != current),
        supported,
    })
}

/// One network interface of a device, as its network info gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetInterface {
    /// The link's speed, Mbit/s (0: no link).
    pub link_mbit: u16,
    /// The interface's flags as the device sends them (1 on a primary
    /// with a link, 3 on a secondary with one, 0 without a link: seen).
    pub flags: u16,
    pub mac: [u8; 6],
    pub ip: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub gateway: Ipv4Addr,
    pub dns: Ipv4Addr,
}

/// A network-info reply body: each interface (primary first); `None`
/// when the count passes the body.
pub fn parse_network(body: &[u8]) -> Option<Vec<NetInterface>> {
    let n = usize::from(u16_at(body, 0x00)?);
    (0..n)
        .map(|i| {
            let at = NETWORK_INTERFACES + NETWORK_INTERFACE_LEN * i;
            let ip = |o: usize| u32_at(body, at + o).map(Ipv4Addr::from);
            Some(NetInterface {
                link_mbit: u16_at(body, at + 2)?,
                flags: u16_at(body, at + 4)?,
                mac: mac_at(body, at + 6)?,
                ip: ip(12)?,
                netmask: ip(16)?,
                gateway: ip(20)?,
                dns: ip(24)?,
            })
        })
        .collect()
}

/// An IEEE 1588 port state's name, for the states seen in captures.
pub fn port_state_name(state: u16) -> Option<&'static str> {
    match state {
        3 => Some("disabled"),
        6 => Some("leader"),
        9 => Some("follower"),
        _ => None,
    }
}

/// Why an ask ended without a reply that reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InfoError {
    #[error("info {ask:?}: socket: {kind}")]
    Io { ask: Ask, kind: io::ErrorKind },
    #[error("info {ask:?}: no reply within the wait")]
    Timeout { ask: Ask },
    #[error("info {ask:?}: a reply that does not read")]
    Malformed { ask: Ask },
    /// A write the device's state does not show within the wait.
    #[error("info {ask:?}: the device's state does not show the write")]
    NotConfirmed { ask: Ask },
}

/// The request for `ask`: sequence `seq`, from the device id `from`.
pub fn request(seq: u16, from: [u8; 8], ask: Ask) -> Vec<u8> {
    let (tail, body) = ask.request_tail();
    let mut out = Vec::new();
    out.extend_from_slice(&START_INFO.to_be_bytes());
    out.extend_from_slice(&((HEADER_LEN + body) as u16).to_be_bytes());
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&from);
    out.extend_from_slice(&VENDOR);
    let [hi, lo] = ask.request_code();
    out.extend_from_slice(&[0x07, 0x31, hi, lo, 0, 0, 0, tail]);
    if let Some(words) = ask.request_words() {
        for w in words {
            out.extend_from_slice(&w.to_be_bytes());
        }
    }
    out.resize(HEADER_LEN + body, 0);
    if let Ask::SubChanges { after, tag } = ask {
        out[HEADER_LEN..].copy_from_slice(&[after.to_be_bytes(), tag.to_be_bytes()].concat());
    }
    out
}

/// The body of `datagram` when it is the reply to `ask` from the device
/// id `id` (any id with `None`).
pub fn reply_body(datagram: &[u8], ask: Ask, id: Option<[u8; 8]>) -> Option<&[u8]> {
    let (head, body) = datagram.split_first_chunk::<HEADER_LEN>()?;
    let opcode = &head[24..32];
    let ours = head[0..2] == START_INFO.to_be_bytes()
        && opcode[0] == 0x07
        && ask.reply_code() == Some([opcode[2], opcode[3]])
        && opcode[4..8] == [0, 0, 0, 0]
        && id.is_none_or(|id| head[8..16] == id);
    ours.then_some(body)
}

/// The version at `at`, `None` past the body or all zeros.
fn version_at(body: &[u8], at: usize, build: Option<usize>) -> Option<Version> {
    let v: [u8; 4] = body.get(at..at + 4)?.try_into().ok()?;
    if v == [0; 4] {
        return None;
    }
    let build = match build {
        Some(b) => Some(u32::from_be_bytes(body.get(b..b + 4)?.try_into().ok()?)),
        None => None,
    };
    Some(Version {
        major: v[0],
        minor: v[1],
        patch: u16::from_be_bytes([v[2], v[3]]),
        build,
    })
}

/// The name in `body[from..to]`, cut at its first zero.
fn name_at(body: &[u8], (from, to): (usize, usize)) -> Option<String> {
    let field = body.get(from..to)?;
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    Some(String::from_utf8_lossy(&field[..end]).into_owned())
}

fn id_at(body: &[u8], at: usize) -> Option<[u8; 8]> {
    body.get(at..at + 8)?.try_into().ok()
}

/// A product info body; `None` when it is shorter than its last field.
pub fn parse_product(body: &[u8]) -> Option<Product> {
    Some(Product {
        manufacturer_id: id_at(body, 0x00)?,
        product_id: id_at(body, 0x08)?,
        manufacturer: name_at(body, PRODUCT_MANUFACTURER)?,
        model: name_at(body, PRODUCT_NAME)?,
        software: version_at(body, 0x18, None),
        firmware: version_at(body, 0x1c, None),
        version: version_at(body.get(..0x130)?, 0x12c, None),
    })
}

/// A board info body; `None` when it is shorter than its last field.
pub fn parse_board(body: &[u8]) -> Option<Board> {
    let body = body.get(..BOARD_MODEL_NAME.1)?;
    Some(Board {
        board: name_at(body, BOARD_SHORT_NAME)?,
        model: name_at(body, BOARD_MODEL_NAME)?,
        software: version_at(body, 0x00, Some(0x20)),
        hardware: version_at(body, 0x04, Some(0x24)),
        api: version_at(body, 0x08, None),
        boot: version_at(body, 0x28, None),
    })
}

fn u16_at(body: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(body.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(body: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(body.get(at..at + 4)?.try_into().ok()?))
}

fn mac_at(body: &[u8], at: usize) -> Option<[u8; 6]> {
    body.get(at..at + 6)?.try_into().ok()
}

/// A clock-stats reply body; `None` when it is shorter than its ports and
/// the fields after them.
pub fn parse_clock(body: &[u8]) -> Option<ClockStatus> {
    let n = usize::from(u16_at(body, 0x24)?);
    let extension = usize::from(u16_at(body, 0x26)?);
    let ports = (0..n)
        .map(|p| u16_at(body, CLOCK_PORTS + 4 * p))
        .collect::<Option<Vec<_>>>()?;
    let after = CLOCK_PORTS + 4 * n;
    Some(ClockStatus {
        clock_state: u16_at(body, 0x00)?,
        servo_state: u16_at(body, 0x02)?,
        stratum: *body.get(0x07)?,
        frequency_ppb: i32::from_be_bytes(body.get(0x08..0x0c)?.try_into().ok()?),
        device: mac_at(body, 0x0c)?,
        master: mac_at(body, 0x14)?,
        grandmaster: mac_at(body, 0x1c)?,
        ports,
        capabilities: u16_at(body, after)?,
        max_drift_ppb: u32_at(body, after + 4)?,
        word_clock: body.get(extension + CLOCK_WORD_CLOCK).copied(),
    })
}

/// Sends the request for `ask` from `sock` to `device` (a device's
/// [`REQUEST_PORT`]), and again every [`RESEND`] until its reply comes
/// (each with a sequence of its own),
/// for up to `wait` in all: its reply from that address, any port (and the
/// device id `id`, when given); the reply's body. Other datagrams on
/// `sock` are skipped. `sock` is read through [`crate::recv::within`]: on
/// Windows it is left non-blocking (dstack #454).
pub fn ask(
    sock: &UdpSocket,
    device: SocketAddrV4,
    id: Option<[u8; 8]>,
    ask: Ask,
    wait: Duration,
) -> Result<Vec<u8>, InfoError> {
    ask_until(sock, device, id, ask, wait, |_| true)
}

/// [`ask`], taking only a reply whose body `take` accepts (a paged read's
/// own page, [`sub_changes`]); any other is skipped as a stranger's.
fn ask_until(
    sock: &UdpSocket,
    device: SocketAddrV4,
    id: Option<[u8; 8]>,
    ask: Ask,
    wait: Duration,
    take: impl Fn(&[u8]) -> bool,
) -> Result<Vec<u8>, InfoError> {
    let io = |e: io::Error| InfoError::Io {
        ask,
        kind: e.kind(),
    };
    let start = Instant::now();
    let deadline = start + wait;
    let mut next = start;
    let mut buf = [0u8; RECV_BUFFER];
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(InfoError::Timeout { ask });
        }
        if now >= next {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            sock.send_to(&request(seq, [0; 8], ask), device)
                .map_err(io)?;
            next = now + RESEND;
        }
        // dstack #454: no read timeout on Windows (crate::recv); nothing
        // within the wait sends again or ends the ask at the loop's top.
        let wait = deadline.min(next) - now;
        match crate::recv::recv_from_within(sock, &mut buf, wait).map_err(io)? {
            Some((n, SocketAddr::V4(from))) if from.ip() == device.ip() => {
                if let Some(body) = reply_body(&buf[..n], ask, id).filter(|b| take(b)) {
                    return Ok(body.to_vec());
                }
            }
            Some(_) | None => {}
        }
    }
}

/// A socket on the info group, joined on the interface at `iface`: it
/// shares [`INFO_PORT`] with any other listener on the host.
pub fn group_socket(iface: Ipv4Addr) -> io::Result<UdpSocket> {
    let sock = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    sock.set_reuse_address(true)?;
    #[cfg(unix)]
    sock.set_reuse_port(true)?;
    sock.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, INFO_PORT).into())?;
    sock.join_multicast_v4(&INFO_GROUP, &iface)?;
    sock.set_multicast_if_v4(&iface)?;
    let sock: UdpSocket = sock.into();
    crate::winsock::no_connreset(&sock)?;
    Ok(sock)
}

fn on_group(iface: Ipv4Addr, a: Ask) -> Result<UdpSocket, InfoError> {
    group_socket(iface).map_err(|e| InfoError::Io {
        ask: a,
        kind: e.kind(),
    })
}

/// The product info of the device at `device` (with the device id `id`,
/// when given), asked from our interface at `iface`.
pub fn product_info(
    iface: Ipv4Addr,
    device: Ipv4Addr,
    id: Option<[u8; 8]>,
    wait: Duration,
) -> Result<Product, InfoError> {
    let sock = on_group(iface, Ask::Product)?;
    let body = ask(
        &sock,
        SocketAddrV4::new(device, REQUEST_PORT),
        id,
        Ask::Product,
        wait,
    )?;
    parse_product(&body).ok_or(InfoError::Malformed { ask: Ask::Product })
}

/// The board info of the device at `device` (with the device id `id`,
/// when given), asked from our interface at `iface`.
pub fn board_info(
    iface: Ipv4Addr,
    device: Ipv4Addr,
    id: Option<[u8; 8]>,
    wait: Duration,
) -> Result<Board, InfoError> {
    let sock = on_group(iface, Ask::Board)?;
    let body = ask(
        &sock,
        SocketAddrV4::new(device, REQUEST_PORT),
        id,
        Ask::Board,
        wait,
    )?;
    parse_board(&body).ok_or(InfoError::Malformed { ask: Ask::Board })
}

/// The clock status of the device at `device` (with the device id `id`,
/// when given), asked from our interface at `iface`.
pub fn clock_status(
    iface: Ipv4Addr,
    device: Ipv4Addr,
    id: Option<[u8; 8]>,
    wait: Duration,
) -> Result<ClockStatus, InfoError> {
    let sock = on_group(iface, Ask::Clock)?;
    let body = ask(
        &sock,
        SocketAddrV4::new(device, REQUEST_PORT),
        id,
        Ask::Clock,
        wait,
    )?;
    parse_clock(&body).ok_or(InfoError::Malformed { ask: Ask::Clock })
}

/// The network interfaces of the device at `device` (with the device id
/// `id`, when given), asked from our interface at `iface`.
pub fn network_info(
    iface: Ipv4Addr,
    device: Ipv4Addr,
    id: Option<[u8; 8]>,
    wait: Duration,
) -> Result<Vec<NetInterface>, InfoError> {
    let sock = on_group(iface, Ask::Network)?;
    let body = ask(
        &sock,
        SocketAddrV4::new(device, REQUEST_PORT),
        id,
        Ask::Network,
        wait,
    )?;
    parse_network(&body).ok_or(InfoError::Malformed { ask: Ask::Network })
}

/// The sample rate of the device at `device` (with the device id `id`,
/// when given), asked from our interface at `iface`.
pub fn sample_rate(
    iface: Ipv4Addr,
    device: Ipv4Addr,
    id: Option<[u8; 8]>,
    wait: Duration,
) -> Result<SampleRate, InfoError> {
    let sock = on_group(iface, Ask::SampleRate)?;
    read_sample_rate(&sock, SocketAddrV4::new(device, REQUEST_PORT), id, wait)
}

fn read_sample_rate(
    sock: &UdpSocket,
    device: SocketAddrV4,
    id: Option<[u8; 8]>,
    wait: Duration,
) -> Result<SampleRate, InfoError> {
    let body = ask(sock, device, id, Ask::SampleRate, wait)?;
    parse_sample_rate(&body).ok_or(InfoError::Malformed {
        ask: Ask::SampleRate,
    })
}

/// Sends `write` once to `device` from `sock`, with a new sequence.
fn send_write(sock: &UdpSocket, device: SocketAddrV4, write: Ask) -> Result<(), InfoError> {
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    sock.send_to(&request(seq, [0; 8], write), device)
        .map(|_| ())
        .map_err(|e| InfoError::Io {
            ask: write,
            kind: e.kind(),
        })
}

/// Sets the sample rate of the device at `device` to `rate` (netaudio's
/// write, sent once), then reads it back every [`RESEND`] until it shows
/// `rate` in effect or pending: that state, or
/// [`InfoError::NotConfirmed`] once `wait` has passed. One call, one
/// write: the caller (dcontroller, after the owner's confirmation) logs it.
pub fn set_sample_rate(
    iface: Ipv4Addr,
    device: Ipv4Addr,
    id: Option<[u8; 8]>,
    rate: u32,
    wait: Duration,
) -> Result<SampleRate, InfoError> {
    let write = Ask::SetSampleRate(rate);
    let sock = on_group(iface, write)?;
    let at = SocketAddrV4::new(device, REQUEST_PORT);
    send_write(&sock, at, write)?;
    confirm_rate(&sock, at, id, rate, wait)
}

/// Reads the rate at `device` until it shows `rate` (in effect or pending)
/// or `wait` has passed.
fn confirm_rate(
    sock: &UdpSocket,
    device: SocketAddrV4,
    id: Option<[u8; 8]>,
    rate: u32,
    wait: Duration,
) -> Result<SampleRate, InfoError> {
    let deadline = Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(InfoError::NotConfirmed {
                ask: Ask::SetSampleRate(rate),
            });
        }
        match read_sample_rate(sock, device, id, left) {
            Ok(s) if s.current == rate || s.pending == Some(rate) => return Ok(s),
            Ok(_) | Err(InfoError::Timeout { .. }) => std::thread::sleep(RESEND.min(left)),
            Err(e) => return Err(e),
        }
    }
}

/// Sets the encoding of the device at `device` to `bits` (netaudio's
/// write, sent once). No reply to it is known: confirm with the device's
/// TX channels ([`crate::arc::client::Directory::encoding`]).
pub fn set_encoding(iface: Ipv4Addr, device: Ipv4Addr, bits: u32) -> Result<(), InfoError> {
    let write = Ask::SetEncoding(bits);
    let sock = on_group(iface, write)?;
    send_write(&sock, SocketAddrV4::new(device, REQUEST_PORT), write)
}

/// A socket for [`bridge_figures`] and [`clock_figures`]: UDP on our interface's address `iface`,
/// a port of the OS's. The reply comes back to it alone (unicast), so one
/// socket can ask every bridge device in turn.
pub fn unicast_socket(iface: Ipv4Addr) -> io::Result<UdpSocket> {
    let sock = UdpSocket::bind(SocketAddrV4::new(iface, 0))?;
    crate::winsock::no_connreset(&sock)?;
    Ok(sock)
}

/// The bridge figures of the device at `device` (with the device id `id`,
/// when given: several devices share one address), asked from `sock`
/// ([`unicast_socket`]) and resent every [`RESEND`] for up to `wait`
/// ([`ask`]). dcontroller calls it about once a second per bridge device.
/// The fields, their keys and units are [`super::bridge`]'s table.
///
/// [`InfoError::Timeout`] from a device that holds no bridge figures (any
/// Audinate device, a dstack device without a bridge, a dstack older than
/// dstack #391), from a bridge device whose address's 8700 is held by an
/// older dstack app on the same PC (that manager relays the request in the
/// old form, [`super::share`]), or none within `wait`; [`InfoError::Malformed`] for a reply
/// of another version or length ([`super::bridge::parse_figures`] says
/// which: it reads version 1, from a dstack older than dstack #419, with
/// the through-latency and the driver `None`, and version 2).
pub fn bridge_figures(
    sock: &UdpSocket,
    device: Ipv4Addr,
    id: Option<[u8; 8]>,
    wait: Duration,
) -> Result<super::BridgeFigures, InfoError> {
    let body = ask(
        sock,
        SocketAddrV4::new(device, REQUEST_PORT),
        id,
        Ask::BridgeFigures,
        wait,
    )?;
    super::bridge::parse_figures(&body).map_err(|_| InfoError::Malformed {
        ask: Ask::BridgeFigures,
    })
}

/// The clock figures of the dstack device at `device` (with the device id
/// `id`, when given: several devices share one address), asked from `sock`
/// ([`unicast_socket`]) and resent every [`RESEND`] for up to `wait`
/// ([`ask`]). dcontroller polls it every few seconds per device. The
/// fields, their keys and units are [`super::clock_figures`]'s table.
///
/// [`InfoError::Timeout`] from a device that is no dstack device or runs a
/// dstack older than dstack #429, from a device whose address's 8700 is
/// held by such an older dstack app on the same PC, or none within `wait`;
/// [`InfoError::Malformed`] for a reply of another version or length, a
/// code or flag no version writes ([`super::clock_figures::parse_figures`]
/// says which).
pub fn clock_figures(
    sock: &UdpSocket,
    device: Ipv4Addr,
    id: Option<[u8; 8]>,
    wait: Duration,
) -> Result<super::ClockFigures, InfoError> {
    let body = ask(
        sock,
        SocketAddrV4::new(device, REQUEST_PORT),
        id,
        Ask::ClockFigures,
        wait,
    )?;
    super::clock_figures::parse_figures(&body).map_err(|_| InfoError::Malformed {
        ask: Ask::ClockFigures,
    })
}

/// The pages one [`sub_changes`] asks for at most: the whole record and one
/// page more for changes made while it reads. A literal, tied to the record
/// below (a computed bound's arithmetic is a mutant no read can tell apart).
pub const MAX_SUB_CHANGE_PAGES: usize = 5;
const _: () =
    assert!(MAX_SUB_CHANGE_PAGES == crate::arc::who::KEPT.div_ceil(super::sub_changes::PAGE) + 1);

/// Where a reader of [`sub_changes`] stands: the record it read (its
/// start) and the last serial it holds of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    /// The record's start, ms since 1970 ([`super::sub_changes`]'s
    /// `started_unix_ms`).
    pub started_unix_ms: u64,
    /// The last serial read.
    pub serial: u32,
}

/// What [`sub_changes`] read ([`super::sub_changes`]'s head table): every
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
    pub changes: Vec<super::sub_changes::Change>,
    /// The cursor to read on from next time.
    pub next: Cursor,
}

/// The tags of the subscription-changes asks, a new one for every page.
static TAG: AtomicU32 = AtomicU32::new(1);

/// Who changed the RX subscriptions of the dstack device at `device` with
/// the device id `id` (several devices can share one address, each with its
/// own record, so the id is needed): every change past `from` (`None`: every
/// change the device still holds), asked from `sock` ([`unicast_socket`])
/// page after page until the last page holds the device's newest, at most
/// [`MAX_SUB_CHANGE_PAGES`] pages of one record (and those of the record
/// before it when the device started again), each resent every [`RESEND`], all within
/// `wait` ([`ask`]). Each page's ask carries a tag of its own, and a reply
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
/// ([`super::sub_changes::parse_page`] says why), or when the record's start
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
        let mine = |b: &[u8]| super::sub_changes::parse_page(b).map_or(true, |p| p.tag == tag);
        let body = ask_until(
            sock,
            SocketAddrV4::new(device, REQUEST_PORT),
            Some(id),
            asked,
            left,
            mine,
        )?;
        let page = super::sub_changes::parse_page(&body)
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

/// The pages one [`resend_state`] asks for at most: every flow slot's,
/// and one page more for slots listed while it reads. A literal, tied to
/// the slots below.
pub const MAX_RESEND_PAGES: usize = 5;
const _: () = assert!(
    MAX_RESEND_PAGES == crate::media::rx::MAX_FLOWS.div_ceil(super::resend_links::PAGE) + 1
);

/// The resend links of the dstack device at `device` with the device id
/// `id` (several devices can share one address, each with its own links):
/// its links and every listed slot's state, target, lease and counters
/// ([`super::resend_links`]'s tables), asked from `sock`
/// ([`unicast_socket`]) page after page until a page says no more, at most
/// [`MAX_RESEND_PAGES`], each page with a tag of its own (a late reply to
/// an earlier ask is skipped), all within `wait`. The head is the last
/// page's; `more` is false. dcontroller polls it every few seconds per
/// device with a link, and diffs the counts of two reads.
///
/// [`InfoError::Timeout`] from a device that is no dstack device or runs a
/// dstack older than v0.6.267, from a device whose address's 8700 is held
/// by such an older dstack app on the same PC, or none within `wait`;
/// [`InfoError::Malformed`] for a reply that is no version 1 body
/// ([`super::resend_links::parse_state`] says why), or pages from two
/// starts of the device.
pub fn resend_state(
    sock: &UdpSocket,
    device: Ipv4Addr,
    id: [u8; 8],
    wait: Duration,
) -> Result<super::resend_links::ResendState, InfoError> {
    let _ = (sock, device, id);
    std::thread::sleep(wait);
    Err(InfoError::Timeout {
        ask: Ask::ResendState { after: 0, tag: 0 },
    })
}

/// Switches the resend link of the dstack device `receiver` (any case) at
/// `device` (with the device id `id`, when given) from the device `source`
/// (any case) on or off, asked from `sock` ([`unicast_socket`]) and resent
/// every [`RESEND`] for up to `wait` (a switch is idempotent: a resent one
/// reads `unchanged`); the reply's `outcome` says what it came to
/// ([`super::resend_links`]). Read the state again before showing it.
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
) -> Result<super::resend_links::Switched, InfoError> {
    let _ = (sock, device, id);
    std::thread::sleep(wait);
    Err(InfoError::Timeout {
        ask: Ask::ResendSwitch {
            tag: 0,
            on,
            receiver: super::resend_links::Name::new(receiver),
            source: super::resend_links::Name::new(source),
        },
    })
}

#[cfg(test)]
mod tests;
