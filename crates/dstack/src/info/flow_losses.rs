// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A device's losses per RX flow over the info port (dstack #710, for
//! dcontroller's Map and alarms): which transmitter's flow loses, where
//! the loss figures ([`super::loss_figures`]) state the device's sum. A
//! dstack-own request on [`super::REQUEST_PORT`] (8700), answered UNICAST
//! to the asker as those are, by every running dstack device that knows it;
//! any other device leaves it unanswered.
//!
//! | | opcode |
//! |---|---|
//! | request | `07 xx d5 bd 00 00 00 00` (byte 1 anything), no body |
//! | reply | `07 2a d5 bc 00 00 00 00` ([`REPLY_OPCODE`]), the body below |
//!
//! **The body, version 1** ([`body_of`], [`parse`]): a [`HEAD_LEN`]-byte
//! head, then `count` entries of [`ENTRY_LEN`] bytes, big-endian. Every
//! slot's entry fits one datagram, so there are no pages. A reader takes
//! version 1 at exactly that length and refuses anything else.
//!
//! | offset | type | key | meaning |
//! |---|---|---|---|
//! | 0x00 | u16 | version | 1 |
//! | 0x02 | u16 | `count` | the entries below, 0 to [`MAX_FLOWS`] |
//! | 0x04 | u32 | `sequence` | this reply's number, from 1 at the device's start |
//! | 0x08 | u64 | `run_start_unix_ms` | when the device started, ms since 1970 on its PC's clock |
//! | 0x10 | u64 | `read_unix_ms` | when the counts were read, on the same clock |
//!
//! One entry per RX flow the device has now, in slot order, at
//! `HEAD_LEN + k * ENTRY_LEN`:
//!
//! | offset | type | key | meaning |
//! |---|---|---|---|
//! | 0x00 | u8 | `slot` | the RX flow slot, from 1 |
//! | 0x01 | u8 | `state` | [`FlowState`]: 0 asked for, 1 our own (unicast) flow, 2 the transmitter's multicast flow |
//! | 0x02 | u16 | `loss_asks` | how often a flow of this transmitter was ended and asked for again because it kept losing (dstack #707), since the device's start; 65535 = that or more |
//! | 0x04 | 4 bytes | `transmitter` | its IPv4 address |
//! | 0x08 | u32 | `number` | the flow's number since the device's start: another flow in the slot has another |
//! | 0x0c | u32 | `began_s` | when the flow began (was asked for, or its group joined), s after `run_start_unix_ms` |
//! | 0x10 | u64 | `packets` | packets received |
//! | 0x18 | u64 | `gaps` | runs of frames that never came |
//! | 0x20 | u64 | `lost_frames` | the frames of those runs |
//! | 0x28 | u16 | `fpp` | the flow's frames a packet |
//! | 0x2a | u16 | `transmitter_port` | its flow control's UDP port: tells several devices on one address apart |
//!
//! **The three counts are the flow's own** and only grow: 0 until the flow
//! is granted (a multicast flow: until the device's next round, a quarter
//! second at most), so what the flow before it in the slot still lost is
//! not in them. A reader takes a difference between two reads of one device run
//! only where the `slot` and the `number` are the same. A flow asked for
//! again starts from 0 under a new `number`; the device's sum in the loss
//! figures goes on. The packets lost are `lost_frames / fpp`, their share
//! is that over it and `packets` together.
//!
//! **The bound:** at most [`super::limit::PER_SPAN`] replies a second, one
//! bound for every asker, a kind of its own; the counts are read after it.

use std::net::{Ipv4Addr, SocketAddrV4};

use crate::media::rx::{MAX_FLOWS, RxShared};
use crate::subscribe::Manager;

/// The request opcode's bytes 2 and 3 (`07 xx d5 bd 00 00 00 00`).
pub const REQUEST_CODE: [u8; 2] = [0xd5, 0xbd];
/// The reply opcode's bytes 2 and 3.
pub const REPLY_CODE: [u8; 2] = [0xd5, 0xbc];
/// The reply's whole opcode.
pub const REPLY_OPCODE: [u8; 8] = [0x07, 0x2a, 0xd5, 0xbc, 0x00, 0x00, 0x00, 0x00];
/// The body's version this stack writes and reads.
pub const VERSION: u16 = 1;
/// The head's length.
pub const HEAD_LEN: usize = 0x18;
/// One flow's entry.
pub const ENTRY_LEN: usize = 0x2c;

// Every slot goes through the share relay's buffer in one reply
// ([`super::share::Msg::SendTo`]).
const _: () = assert!(
    super::HEADER_LEN + HEAD_LEN + MAX_FLOWS * ENTRY_LEN + super::share::ADDRESSED_LEN
        <= super::RECV_BUFFER
);

/// What a flow is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlowState {
    /// Asked for, not granted yet.
    #[default]
    Asked,
    /// Our own unicast flow, granted.
    Unicast,
    /// The transmitter's multicast flow.
    Multicast,
}

/// One RX flow's losses (the module's entry table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowLoss {
    /// The RX flow slot, from 1.
    pub slot: u8,
    pub state: FlowState,
    /// Of its transmitter, since the device's start.
    pub loss_asks: u16,
    /// The transmitter's flow control.
    pub transmitter: SocketAddrV4,
    /// The flow's number since the device's start.
    pub number: u32,
    /// Its begin, s after the device's start.
    pub began_s: u32,
    pub packets: u64,
    pub gaps: u64,
    pub lost_frames: u64,
    /// Its frames a packet.
    pub fpp: u16,
}

/// A device's losses per RX flow (the module's tables).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FlowLosses {
    /// This reply's number, from 1 at the device's start.
    pub sequence: u32,
    pub run_start_unix_ms: u64,
    pub read_unix_ms: u64,
    /// The flows the device has now, in slot order.
    pub flows: Vec<FlowLoss>,
}

/// Why a body does not read as losses per flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FlowLossesError {
    #[error("losses per flow: {0} bytes, not a body of its version and count")]
    Length(usize),
    #[error("losses per flow: version {0}, this reader reads {VERSION}")]
    Version(u16),
    #[error("losses per flow: state {0} is none")]
    State(u8),
}

/// The running device's flows (`sequence` 0: the reply sets it), read at
/// the wall time `read_unix_ms`: which there are from `manager`, their
/// counts from `rx`. A flow `rx` has no begin of yet is left out.
pub fn losses_of(
    manager: &Manager,
    rx: &RxShared,
    run_start_unix_ms: u64,
    read_unix_ms: u64,
) -> FlowLosses {
    let flows = (0..MAX_FLOWS).filter_map(|slot| {
        let f = manager.flow(slot)?;
        let own = rx.flow_losses(slot, f.id.generation)?;
        Some(FlowLoss {
            slot: slot as u8 + 1,
            state: match (f.group, f.handle) {
                (Some(_), _) => FlowState::Multicast,
                (None, Some(_)) => FlowState::Unicast,
                (None, None) => FlowState::Asked,
            },
            loss_asks: manager
                .loss_asks(slot)
                .map_or(0, |a| u16::try_from(a.count).unwrap_or(u16::MAX)),
            transmitter: f.to,
            number: f.id.generation,
            began_s: u32::try_from(own.began_unix_ms.saturating_sub(run_start_unix_ms) / 1_000)
                .unwrap_or(u32::MAX),
            packets: own.packets,
            gaps: own.gaps,
            lost_frames: own.lost_frames,
            fpp: f.fpp,
        })
    });
    FlowLosses {
        sequence: 0,
        run_start_unix_ms,
        read_unix_ms,
        flows: flows.collect(),
    }
}

/// The version 1 body of `f`, its first [`MAX_FLOWS`] flows.
pub fn body_of(f: &FlowLosses) -> Vec<u8> {
    let flows = &f.flows[..f.flows.len().min(MAX_FLOWS)];
    let mut b = Vec::with_capacity(HEAD_LEN + flows.len() * ENTRY_LEN);
    b.extend_from_slice(&VERSION.to_be_bytes());
    b.extend_from_slice(&(flows.len() as u16).to_be_bytes());
    b.extend_from_slice(&f.sequence.to_be_bytes());
    b.extend_from_slice(&f.run_start_unix_ms.to_be_bytes());
    b.extend_from_slice(&f.read_unix_ms.to_be_bytes());
    for e in flows {
        b.push(e.slot);
        b.push(match e.state {
            FlowState::Asked => 0,
            FlowState::Unicast => 1,
            FlowState::Multicast => 2,
        });
        b.extend_from_slice(&e.loss_asks.to_be_bytes());
        b.extend_from_slice(&e.transmitter.ip().octets());
        b.extend_from_slice(&e.number.to_be_bytes());
        b.extend_from_slice(&e.began_s.to_be_bytes());
        b.extend_from_slice(&e.packets.to_be_bytes());
        b.extend_from_slice(&e.gaps.to_be_bytes());
        b.extend_from_slice(&e.lost_frames.to_be_bytes());
        b.extend_from_slice(&e.fpp.to_be_bytes());
        b.extend_from_slice(&e.transmitter.port().to_be_bytes());
    }
    b
}

/// The `N` bytes at `o` of `b`, which holds them.
fn at<const N: usize>(b: &[u8], o: usize) -> [u8; N] {
    std::array::from_fn(|i| b[o + i])
}

/// The losses in a reply body: version 1 at exactly its count's length.
pub fn parse(body: &[u8]) -> Result<FlowLosses, FlowLossesError> {
    let Some(version) = body.first_chunk::<2>() else {
        return Err(FlowLossesError::Length(body.len()));
    };
    let version = u16::from_be_bytes(*version);
    if version != VERSION {
        return Err(FlowLossesError::Version(version));
    }
    let Some((head, entries)) = body.split_first_chunk::<HEAD_LEN>() else {
        return Err(FlowLossesError::Length(body.len()));
    };
    let count = usize::from(u16::from_be_bytes(at(head, 0x02)));
    if count > MAX_FLOWS || entries.len() != count * ENTRY_LEN {
        return Err(FlowLossesError::Length(body.len()));
    }
    let flow = |e: &[u8; ENTRY_LEN]| {
        Ok(FlowLoss {
            slot: e[0],
            state: match e[1] {
                0 => FlowState::Asked,
                1 => FlowState::Unicast,
                2 => FlowState::Multicast,
                other => return Err(FlowLossesError::State(other)),
            },
            loss_asks: u16::from_be_bytes(at(e, 0x02)),
            transmitter: SocketAddrV4::new(
                Ipv4Addr::from(at::<4>(e, 0x04)),
                u16::from_be_bytes(at(e, 0x2a)),
            ),
            number: u32::from_be_bytes(at(e, 0x08)),
            began_s: u32::from_be_bytes(at(e, 0x0c)),
            packets: u64::from_be_bytes(at(e, 0x10)),
            gaps: u64::from_be_bytes(at(e, 0x18)),
            lost_frames: u64::from_be_bytes(at(e, 0x20)),
            fpp: u16::from_be_bytes(at(e, 0x28)),
        })
    };
    Ok(FlowLosses {
        sequence: u32::from_be_bytes(at(head, 0x04)),
        run_start_unix_ms: u64::from_be_bytes(at(head, 0x08)),
        read_unix_ms: u64::from_be_bytes(at(head, 0x10)),
        flows: entries
            .as_chunks::<ENTRY_LEN>()
            .0
            .iter()
            .map(flow)
            .collect::<Result<_, _>>()?,
    })
}

/// Whether `opcode` is this request (byte 1 anything).
pub fn is_request(opcode: &[u8; 8]) -> bool {
    matches!(opcode, [0x07, _, 0xd5, 0xbd, 0, 0, 0, 0])
}
