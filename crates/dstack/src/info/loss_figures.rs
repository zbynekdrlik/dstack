// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A device's loss figures over the info port (dstack #673, for the rig
//! test and dcontroller): a dstack-own request on [`super::REQUEST_PORT`]
//! (8700), answered by every running dstack device that knows it, with a
//! fixed, versioned binary body: how much audio the device lost since its
//! start, where on its path. A reader reads it before and after a window
//! and takes the differences. Any other device leaves it unanswered.
//!
//! **Not the heartbeat, not the info group**, as the clock figures
//! ([`super::clock_figures`]): the reply goes back UNICAST to the asker,
//! through the manager for a device that shares its address's 8700
//! ([`super::share`]).
//!
//! | | opcode |
//! |---|---|
//! | request | `07 xx d5 bb 00 00 00 00` (byte 1 anything), no body |
//! | reply | `07 2a d5 ba 00 00 00 00` ([`REPLY_OPCODE`]), the body below |
//!
//! **The body, version 1** ([`figures_body`], [`parse_figures`]):
//! [`FIGURES_LEN`] bytes, big-endian, every field at a fixed offset. A
//! reader takes version 1 at exactly [`FIGURES_LEN`] bytes and refuses any
//! other version or length and a flag byte other than 0 or 1: a change of
//! the layout is a new version, appended (`.claude/rules/info-port.md`).
//!
//! | offset | type | key | meaning |
//! |---|---|---|---|
//! | 0x00 | u16 | version | 1 |
//! | 0x02 | u8 | `engine` | 1 when an engine of the stack reads or writes channels (the pump's own, or the app's TX pull), 0 when none: then every `engine_` field is 0 |
//! | 0x03 | u8 | `app` | 1 once the app handed its counts over ([`LossSlot::set_app`]), 0 before: then every `app_` field is 0 |
//! | 0x04 | u32 | `sequence` | this reply's number, from 1 at the device's start |
//! | 0x08 | u64 | `run_start_unix_ms` | when the device started, ms since 1970 on its PC's clock |
//! | 0x10 | u64 | `read_unix_ms` | when these figures were read, on the same clock |
//! | 0x18 | u64 | `rx_packets` | packets received, every flow |
//! | 0x20 | u64 | `rx_gaps` | runs of frames that never came |
//! | 0x28 | u64 | `rx_lost_frames` | the frames of those runs, summed over the flows (a frame holds one sample of each of its flow's channels) |
//! | 0x30 | u64 | `rx_last_lost_unix_ms` | when the newest of those runs began, ms since 1970; 0 = none since the device's first second. A long run can begin before the window it is counted in |
//! | 0x38 | u64 | `rx_unicast_drops` | datagrams the kernel dropped at our unicast flows' sockets (Linux; each is also in `rx_gaps` unless a resend filled it). A multicast flow's are not read: they show in `rx_gaps` only. `u64::MAX` = not known |
//! | 0x40 | u64 | `rx_late_packets` | packets that came after the engine or the app had read their place: heard as silence |
//! | 0x48 | u64 | `tx_packets` | packets sent, every flow |
//! | 0x50 | u64 | `tx_restarts` | flow schedules started again |
//! | 0x58 | u64 | `tx_send_errors` | packets not sent: the socket refused them |
//! | 0x60 | u64 | `tx_silent_samples` | samples (of one channel each) sent as silence because no audio was there: also while a channel's source has nothing yet |
//! | 0x68 | u64 | `engine_missed` | blocks the engine skipped |
//! | 0x70 | u64 | `engine_restarts` | the engine's re-bootstraps |
//! | 0x78 | u64 | `app_missed` | blocks the app never got, after its start-up (dasio: the ASIO host's) |
//! | 0x80 | u64 | `app_late` | blocks whose answer came too late to be used, sent as silence, after its start-up: a loss as well |
//! | 0x88 | u64 | `app_startup_missed` | both of them while the app started up: apart, no fault |
//!
//! Every count only grows while the device runs. A restart shows as a new
//! `run_start_unix_ms` and a `sequence` that falls: a window with one in it
//! has no difference to take. `rx_last_lost_unix_ms` and `rx_unicast_drops`
//! are kept by the once-a-second loss watch ([`crate::media::late::RxWatch`]),
//! so they follow `rx_gaps` by up to about 1 s; the app's part is its last
//! hand-over. The rest is read at the request. The counts are read one by
//! one while audio runs, so one reply may hold a packet in one count and
//! not yet in another.
//!
//! **A flow that stops is no gap.** A run is counted when a later packet of
//! the flow shows it. While a sender is silent, and for good when the flow
//! is subscribed again meanwhile, only `rx_packets` tells: a reader checks
//! that it moved as the window's length asks.
//!
//! One lost piece of audio can show in more than one count (a re-bootstrap
//! and the blocks it skipped, a block the app never got and so answered
//! too late): the counts say where, they are not to be
//! added up. Which transmitter's flow lost is in the losses per flow
//! ([`super::flow_losses`]), in the log (`RX packets missing from a flow`)
//! and in the resend links ([`super::resend_links`]).
//!
//! **The bound:** at most [`super::limit::PER_SPAN`] replies a second, one
//! bound for every asker, a kind of its own; the figures are read after it.

use std::sync::{Mutex, PoisonError};

use crate::media::rx::{MAX_FLOWS as RX_SLOTS, RxShared};
use crate::media::tx::{MAX_FLOWS as TX_SLOTS, TxShared};
use crate::stream::PumpStats;

/// The request opcode's bytes 2 and 3 (`07 xx d5 bb 00 00 00 00`).
pub const REQUEST_CODE: [u8; 2] = [0xd5, 0xbb];
/// The reply opcode's bytes 2 and 3.
pub const REPLY_CODE: [u8; 2] = [0xd5, 0xba];
/// The reply's whole opcode.
pub const REPLY_OPCODE: [u8; 8] = [0x07, 0x2a, 0xd5, 0xba, 0x00, 0x00, 0x00, 0x00];
/// The body's version this stack writes and reads.
pub const VERSION: u16 = 1;
/// The version 1 body's length.
pub const FIGURES_LEN: usize = 0x90;
/// The socket drops not known on the wire.
pub const NOT_KNOWN: u64 = u64::MAX;

/// Where the body's fields sit.
mod at {
    pub const VERSION: usize = 0x00;
    pub const ENGINE: usize = 0x02;
    pub const APP: usize = 0x03;
    pub const SEQUENCE: usize = 0x04;
    pub const RUN_START: usize = 0x08;
    pub const READ: usize = 0x10;
    pub const RX_PACKETS: usize = 0x18;
    pub const RX_GAPS: usize = 0x20;
    pub const RX_LOST_FRAMES: usize = 0x28;
    pub const RX_LAST_LOST: usize = 0x30;
    pub const RX_UNICAST_DROPS: usize = 0x38;
    pub const RX_LATE_PACKETS: usize = 0x40;
    pub const TX_PACKETS: usize = 0x48;
    pub const TX_RESTARTS: usize = 0x50;
    pub const TX_SEND_ERRORS: usize = 0x58;
    pub const TX_SILENT_SAMPLES: usize = 0x60;
    pub const ENGINE_MISSED: usize = 0x68;
    pub const ENGINE_RESTARTS: usize = 0x70;
    pub const APP_MISSED: usize = 0x78;
    pub const APP_LATE: usize = 0x80;
    pub const APP_STARTUP_MISSED: usize = 0x88;
}

const _: () = assert!(at::APP_STARTUP_MISSED + 8 == FIGURES_LEN);

/// The RX side's part (the module's table, `rx_`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RxLosses {
    pub packets: u64,
    pub gaps: u64,
    pub lost_frames: u64,
    /// The newest run's start; `None` before any.
    pub last_lost_unix_ms: Option<u64>,
    /// The unicast flows' only; `None` where the kernel's drops cannot be
    /// read (off Linux).
    pub unicast_drops: Option<u64>,
    pub late_packets: u64,
}

/// The TX side's part (the module's table, `tx_`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TxLosses {
    pub packets: u64,
    pub restarts: u64,
    pub send_errors: u64,
    pub silent_samples: u64,
}

/// The stack's engine's part (the module's table, `engine_`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EngineLosses {
    pub missed: u64,
    pub restarts: u64,
}

/// The app's own part ([`LossSlot::set_app`]; the module's table, `app_`):
/// totals since the device's start, in the app's blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AppLosses {
    /// Blocks the app never got, after its start-up.
    pub missed: u64,
    /// Blocks whose answer came too late to be used, sent as silence, after
    /// the start-up: a loss as well. A block can be in both counts.
    pub late: u64,
    /// Both of them while the app started up.
    pub startup_missed: u64,
}

/// A device's loss figures (the module's table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LossFigures {
    /// This reply's number, from 1 at the device's start.
    pub sequence: u32,
    pub run_start_unix_ms: u64,
    pub read_unix_ms: u64,
    pub rx: RxLosses,
    pub tx: TxLosses,
    /// `None` when no engine of the stack touches a channel.
    pub engine: Option<EngineLosses>,
    /// `None` until the app hands its counts over.
    pub app: Option<AppLosses>,
}

/// Why a body does not read as loss figures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LossFiguresError {
    #[error("loss figures: {0} bytes, version 1 has {FIGURES_LEN}")]
    Length(usize),
    #[error("loss figures: version {0}, this reader reads {VERSION}")]
    Version(u16),
    #[error("loss figures: byte {byte} at {at:#04x} is no flag")]
    Flag { at: usize, byte: u8 },
}

/// A device's run start and what its app handed over: one per device
/// (`Media::loss_figures`).
#[derive(Debug)]
pub struct LossSlot {
    run_start_unix_ms: u64,
    app: Mutex<Option<AppLosses>>,
}

impl Default for LossSlot {
    /// A slot whose run starts now.
    fn default() -> Self {
        LossSlot::started_at(crate::stream::wake::unix_ms_now())
    }
}

impl LossSlot {
    /// A slot whose run started at `run_start_unix_ms`.
    pub fn started_at(run_start_unix_ms: u64) -> Self {
        LossSlot {
            run_start_unix_ms,
            app: Mutex::new(None),
        }
    }

    /// When the device started, ms since the Unix epoch.
    pub fn run_start_unix_ms(&self) -> u64 {
        self.run_start_unix_ms
    }

    /// The app's own counts since the device's start, which only grow. The
    /// app's loop calls it at its own pace (dasio: every counts tick),
    /// never from its audio callback (a lock); the next reply carries the
    /// last values.
    pub fn set_app(&self, app: AppLosses) {
        *self.app.lock().unwrap_or_else(PoisonError::into_inner) = Some(app);
    }

    fn app(&self) -> Option<AppLosses> {
        *self.app.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The running device's figures (`sequence` 0: the reply sets it), read at
/// the wall time `read_unix_ms`. The pump's counts are the engine's only
/// when it owns a channel ([`PumpStats::owns_channels`]): another one loses
/// no audio when it starts again.
pub fn figures_of(
    slot: &LossSlot,
    rx: &RxShared,
    tx: &TxShared,
    pump: Option<&PumpStats>,
    read_unix_ms: u64,
) -> LossFigures {
    let seen = rx.losses_seen();
    let mut r = RxLosses {
        last_lost_unix_ms: seen.last_unix_ms,
        unicast_drops: seen.socket_drops,
        ..RxLosses::default()
    };
    for lane in (0..RX_SLOTS).map(|slot| rx.lane(slot)) {
        r.packets += lane.packets;
        r.gaps += lane.gaps;
        r.lost_frames += lane.gap_frames;
        r.late_packets += lane.late_at_read;
    }
    let mut t = TxLosses::default();
    for lane in (0..TX_SLOTS).map(|slot| tx.lane(slot)) {
        t.packets += lane.packets;
        t.restarts += lane.rebootstraps;
        t.send_errors += lane.send_errors;
        t.silent_samples += lane.holes;
    }
    let pump = pump.filter(|p| p.owns_channels()).map(|p| {
        let v = p.view();
        (v.missed, v.rebootstraps)
    });
    let pull = tx.tx_fill().map(|v| (v.skipped, v.rebootstraps));
    let engine = (pump.is_some() || pull.is_some()).then(|| {
        let (a, b) = (pump.unwrap_or_default(), pull.unwrap_or_default());
        EngineLosses {
            missed: a.0 + b.0,
            restarts: a.1 + b.1,
        }
    });
    LossFigures {
        sequence: 0,
        run_start_unix_ms: slot.run_start_unix_ms,
        read_unix_ms,
        rx: r,
        tx: t,
        engine,
        app: slot.app(),
    }
}

/// The version 1 body of `f` (a `None` written as its not-known value, an
/// absent part as zeros).
pub fn figures_body(f: &LossFigures) -> [u8; FIGURES_LEN] {
    let mut c = [0u8; FIGURES_LEN];
    c[at::VERSION..at::VERSION + 2].copy_from_slice(&VERSION.to_be_bytes());
    c[at::ENGINE] = u8::from(f.engine.is_some());
    c[at::APP] = u8::from(f.app.is_some());
    c[at::SEQUENCE..at::SEQUENCE + 4].copy_from_slice(&f.sequence.to_be_bytes());
    let engine = f.engine.unwrap_or_default();
    let app = f.app.unwrap_or_default();
    let words = [
        (at::RUN_START, f.run_start_unix_ms),
        (at::READ, f.read_unix_ms),
        (at::RX_PACKETS, f.rx.packets),
        (at::RX_GAPS, f.rx.gaps),
        (at::RX_LOST_FRAMES, f.rx.lost_frames),
        (at::RX_LAST_LOST, f.rx.last_lost_unix_ms.unwrap_or(0)),
        (
            at::RX_UNICAST_DROPS,
            f.rx.unicast_drops.unwrap_or(NOT_KNOWN),
        ),
        (at::RX_LATE_PACKETS, f.rx.late_packets),
        (at::TX_PACKETS, f.tx.packets),
        (at::TX_RESTARTS, f.tx.restarts),
        (at::TX_SEND_ERRORS, f.tx.send_errors),
        (at::TX_SILENT_SAMPLES, f.tx.silent_samples),
        (at::ENGINE_MISSED, engine.missed),
        (at::ENGINE_RESTARTS, engine.restarts),
        (at::APP_MISSED, app.missed),
        (at::APP_LATE, app.late),
        (at::APP_STARTUP_MISSED, app.startup_missed),
    ];
    for (o, v) in words {
        c[o..o + 8].copy_from_slice(&v.to_be_bytes());
    }
    c
}

/// The figures in a reply body: version 1 at exactly [`FIGURES_LEN`]
/// bytes, each flag 0 or 1. An absent part's fields are not read.
pub fn parse_figures(body: &[u8]) -> Result<LossFigures, LossFiguresError> {
    let Some(v) = body.first_chunk::<2>() else {
        return Err(LossFiguresError::Length(body.len()));
    };
    let version = u16::from_be_bytes(*v);
    if version != VERSION {
        return Err(LossFiguresError::Version(version));
    }
    let Ok(b) = <&[u8; FIGURES_LEN]>::try_from(body) else {
        return Err(LossFiguresError::Length(body.len()));
    };
    let word = |o: usize| {
        let mut w = [0u8; 8];
        w.copy_from_slice(&b[o..o + 8]);
        u64::from_be_bytes(w)
    };
    let flag = |o: usize| match b[o] {
        0 => Ok(false),
        1 => Ok(true),
        byte => Err(LossFiguresError::Flag { at: o, byte }),
    };
    let mut sequence = [0u8; 4];
    sequence.copy_from_slice(&b[at::SEQUENCE..at::SEQUENCE + 4]);
    Ok(LossFigures {
        sequence: u32::from_be_bytes(sequence),
        run_start_unix_ms: word(at::RUN_START),
        read_unix_ms: word(at::READ),
        rx: RxLosses {
            packets: word(at::RX_PACKETS),
            gaps: word(at::RX_GAPS),
            lost_frames: word(at::RX_LOST_FRAMES),
            last_lost_unix_ms: Some(word(at::RX_LAST_LOST)).filter(|&ms| ms != 0),
            unicast_drops: Some(word(at::RX_UNICAST_DROPS)).filter(|&n| n != NOT_KNOWN),
            late_packets: word(at::RX_LATE_PACKETS),
        },
        tx: TxLosses {
            packets: word(at::TX_PACKETS),
            restarts: word(at::TX_RESTARTS),
            send_errors: word(at::TX_SEND_ERRORS),
            silent_samples: word(at::TX_SILENT_SAMPLES),
        },
        engine: flag(at::ENGINE)?.then(|| EngineLosses {
            missed: word(at::ENGINE_MISSED),
            restarts: word(at::ENGINE_RESTARTS),
        }),
        app: flag(at::APP)?.then(|| AppLosses {
            missed: word(at::APP_MISSED),
            late: word(at::APP_LATE),
            startup_missed: word(at::APP_STARTUP_MISSED),
        }),
    })
}

/// Whether `opcode` is dstack's loss-figures request (byte 1 anything).
pub fn is_request(opcode: &[u8; 8]) -> bool {
    matches!(opcode, [0x07, _, 0xd5, 0xbb, 0, 0, 0, 0])
}
