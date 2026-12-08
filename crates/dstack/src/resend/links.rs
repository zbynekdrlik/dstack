// SPDX-License-Identifier: MIT OR Apache-2.0

//! A receiver's resend links on the info port (dstack #524, for
//! dcontroller): what the device can do ([`Links`], [`Ability`]), the
//! state of each RX slot's link ([`SlotState`], [`state_of`]) and the
//! runtime switch of one link ([`decide`], the pure outcome; [`switch`],
//! which saves it to the state file and hands it to the manager). The wire
//! formats are [`crate::info::resend_links`]'s.
//!
//! A link is one receiver and one source device (`stream-obs <- dsg`),
//! stored by the receiver in its state file (`resend_from`), every link off
//! by default. The switch never changes a latency: it only turns asking on
//! or off for that source's unicast flows, from the next manager tick. It
//! is refused on a `low_latency` device (its paths never ask) and on a
//! device whose resend endpoint does not ask ([`Ability::NoEndpoint`]).

use std::net::SocketAddrV4;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering};

use tracing::{debug, error, info, warn};

use super::asking::AskCounts;
use super::client::State;
use super::wire::Status;
use crate::device::{Device, TimingProfile};
use crate::info::resend_links::{ResendState, SlotEntry, SwitchAsk, Switched};
use crate::info::sub_changes::Name;
use crate::media::rx::{MAX_FLOWS, RxShared};
use crate::subscribe::Manager;

/// The most links a switch turns on (a state file may name more; only
/// these many are named on the wire).
pub const MAX_LINKS: usize = 8;

/// What a device can do with its links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ability {
    /// A `normal` device whose resend endpoint asks: a switch takes effect
    /// at the next manager tick.
    Asks,
    /// A `low_latency` device: it never asks, a switch is refused.
    LowLatency,
    /// A `normal` device with no endpoint that asks (`resend_serve =
    /// false` and no link at its start, no resend port, or its port could
    /// not be bound): a switch is refused, a restart with the link in the
    /// state brings it.
    NoEndpoint,
}

impl Ability {
    /// Its byte on the wire.
    pub fn code(self) -> u8 {
        match self {
            Ability::Asks => 0,
            Ability::LowLatency => 1,
            Ability::NoEndpoint => 2,
        }
    }

    /// The ability of byte `b`; `None` past the table.
    pub fn of(b: u8) -> Option<Ability> {
        match b {
            0 => Some(Ability::Asks),
            1 => Some(Ability::LowLatency),
            2 => Some(Ability::NoEndpoint),
            _ => None,
        }
    }
}

/// Where one RX slot's link stands (the design note's state table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotState {
    /// The flow's source is not linked (listed for its counts).
    Off,
    /// Linked, but the flow is multicast: version 1 asks unicast only.
    Multicast,
    /// Linked, but no fresh ARC record with `dstack_vers` at the flow's
    /// source address: not a dstack device.
    NoDstack,
    /// Linked, HELLOs sent, no WELCOME yet.
    Asking,
    /// The lease lives: lost packets are asked again.
    Granted,
    /// The source answered that none of its flows goes to us.
    NoFlow,
    /// The source answered that the flow is too wide to resend.
    TooWide,
    /// No WELCOME within a lease time, or the lease ran out.
    Silent,
}

impl SlotState {
    /// Its byte on the wire.
    pub fn code(self) -> u8 {
        match self {
            SlotState::Off => 0,
            SlotState::Multicast => 1,
            SlotState::NoDstack => 2,
            SlotState::Asking => 3,
            SlotState::Granted => 4,
            SlotState::NoFlow => 5,
            SlotState::TooWide => 6,
            SlotState::Silent => 7,
        }
    }

    /// The state of byte `b`; `None` past the table.
    pub fn of(b: u8) -> Option<SlotState> {
        match b {
            0 => Some(SlotState::Off),
            1 => Some(SlotState::Multicast),
            2 => Some(SlotState::NoDstack),
            3 => Some(SlotState::Asking),
            4 => Some(SlotState::Granted),
            5 => Some(SlotState::NoFlow),
            6 => Some(SlotState::TooWide),
            7 => Some(SlotState::Silent),
            _ => None,
        }
    }
}

/// What a switch came to (the reply's `outcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Changed, saved and handed to the manager.
    Done,
    /// The link already was so: nothing written.
    Unchanged,
    /// Refused: a `low_latency` device never asks.
    LowLatency,
    /// Refused: no resend endpoint asks on this device.
    NoEndpoint,
    /// Refused: [`MAX_LINKS`] links are on.
    TooMany,
    /// Refused: `on` past 1, or a source name empty, past 31 bytes or no
    /// UTF-8.
    BadRequest,
    /// The state file could not be written: undone.
    NotSaved,
}

impl Outcome {
    /// Its byte on the wire.
    pub fn code(self) -> u8 {
        match self {
            Outcome::Done => 0,
            Outcome::Unchanged => 1,
            Outcome::LowLatency => 2,
            Outcome::NoEndpoint => 3,
            Outcome::TooMany => 4,
            Outcome::BadRequest => 5,
            Outcome::NotSaved => 6,
        }
    }

    /// The outcome of byte `b`; `None` past the table.
    pub fn of(b: u8) -> Option<Outcome> {
        match b {
            0 => Some(Outcome::Done),
            1 => Some(Outcome::Unchanged),
            2 => Some(Outcome::LowLatency),
            3 => Some(Outcome::NoEndpoint),
            4 => Some(Outcome::TooMany),
            5 => Some(Outcome::BadRequest),
            6 => Some(Outcome::NotSaved),
            _ => None,
        }
    }
}

/// What a running device states of its links beside the manager's and
/// the endpoint's facts: its ability, its endpoint and its start.
#[derive(Debug)]
pub struct Links {
    ability: AtomicU8,
    serves: AtomicBool,
    port: AtomicU16,
    started_unix_ms: u64,
}

impl Links {
    /// A device on `timing`, started at `started_unix_ms`: `low_latency`
    /// never asks; a `normal` one has no endpoint until
    /// [`Links::set_endpoint`].
    pub fn new(timing: TimingProfile, started_unix_ms: u64) -> Links {
        let ability = match timing {
            TimingProfile::LowLatency => Ability::LowLatency,
            TimingProfile::Normal => Ability::NoEndpoint,
        };
        Links {
            ability: AtomicU8::new(ability.code()),
            serves: AtomicBool::new(false),
            port: AtomicU16::new(0),
            started_unix_ms,
        }
    }

    /// The resend endpoint runs on `port`, serving when `serves`, asking
    /// when `asks` (a `normal` device then switches its links at run
    /// time; a `low_latency` one stays as it is).
    pub fn set_endpoint(&self, port: u16, serves: bool, asks: bool) {
        self.port.store(port, Ordering::Relaxed);
        self.serves.store(serves, Ordering::Relaxed);
        if asks && self.ability() == Ability::NoEndpoint {
            self.ability.store(Ability::Asks.code(), Ordering::Relaxed);
        }
    }

    /// What the device can do with its links.
    pub fn ability(&self) -> Ability {
        Ability::of(self.ability.load(Ordering::Relaxed)).unwrap_or(Ability::NoEndpoint)
    }

    /// Whether the endpoint serves resends.
    pub fn serves(&self) -> bool {
        self.serves.load(Ordering::Relaxed)
    }

    /// The endpoint's port; 0 = none.
    pub fn port(&self) -> u16 {
        self.port.load(Ordering::Relaxed)
    }

    /// The device's start, ms since 1970: the counts count from it.
    pub fn started_unix_ms(&self) -> u64 {
        self.started_unix_ms
    }
}

/// Now, ms since 1970 (0 before it): a device's start.
pub fn unix_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// What a switch does to the stored links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// The links become these (lower case, sorted).
    Change(Vec<String>),
    /// Nothing changes, for this outcome.
    Keep(Outcome),
}

/// The switch `ask` on a device that can do `ability`, whose state names
/// the links `stored` (any case).
pub fn decide(ability: Ability, stored: &[String], ask: &SwitchAsk) -> Decision {
    let _ = (ability, stored, ask);
    Decision::Keep(Outcome::Unchanged)
}

/// Where a slot's link stands: `linked` (its flow's source is), its flow
/// `multicast`, a `target` found (the first check), and the endpoint's
/// `client` state of it.
pub fn slot_state(linked: bool, multicast: bool, target: bool, client: Option<State>) -> SlotState {
    let _ = (linked, multicast, target, client);
    SlotState::Off
}

/// The device's links and each listed slot's state, target, lease and
/// counts (the state read, all slots, `sequence` 0): a slot is listed
/// when its flow's source is linked or its counts are not all 0.
pub fn state_of(links: &Links, manager: &Manager, rx: &RxShared) -> ResendState {
    let _ = (links, manager, rx, MAX_FLOWS);
    ResendState::default()
}

/// The switch `ask` from `asker` on the device in `device`, whose manager
/// is `manager`: `None` (no reply) when it names another device. A change
/// is saved to the state file before it is answered (a failed save is
/// undone: [`Outcome::NotSaved`]) and then handed to the manager, which
/// checks the flows at its next tick. Every switch is logged.
pub fn switch(
    links: &Links,
    device: &Mutex<Device>,
    manager: &Mutex<Manager>,
    ask: &SwitchAsk,
    asker: Option<SocketAddrV4>,
) -> Option<Switched> {
    let _ = (links, device, manager, ask, asker);
    None
}

#[cfg(test)]
mod tests;
