// SPDX-License-Identifier: MIT OR Apache-2.0

//! A receiver's resend links on the info port (dstack #524, for
//! dcontroller): what the device can do ([`Links`], [`Ability`]), the
//! state of each RX slot's link ([`SlotState`], [`state_of`]) and the
//! runtime switch of one link ([`decide`], the pure outcome; [`switch`],
//! which saves it to the state file and hands it to the manager). The wire
//! formats are [`crate::info::resend_links`]'s.
//!
//! A link is one receiver and one source device (`receiver <- source`). A
//! receiver that asks ([`super::asks::may_ask`]) links to every dstack
//! source by itself; the receiver's state file keeps only the links switched off
//! ([`crate::device::DeviceState::resend_off`]).
//! The switch never changes a latency: it only turns asking on
//! or off for that source's unicast flows, from the next manager tick. It
//! is refused on a `low_latency` device whose latency leaves no time for a
//! reply ([`Ability::LowLatency`]) and on a
//! device whose resend endpoint does not ask ([`Ability::NoEndpoint`]).

use std::net::SocketAddrV4;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use tracing::{debug, error, info, warn};

use super::asking::{AskCounts, Asking};
use super::client::State;
use super::wire::Status;
use crate::device::Device;
use crate::info::resend_links::{ResendState, SlotEntry, SwitchAsk, Switched};
use crate::info::sub_changes::Name;
use crate::media::rx::{MAX_FLOWS, RxShared};
use crate::subscribe::Manager;

mod answered;
use answered::Answered;

/// The most links named on the wire (a receiver may have more).
pub const MAX_LINKS: usize = 8;

/// The most links a switch turns off: the request comes from the network,
/// so the state file's list is bounded.
pub const MAX_OFF: usize = 64;

/// What a device can do with its links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ability {
    /// A device whose resend endpoint asks: a switch takes effect
    /// at the next manager tick.
    Asks,
    /// A `low_latency` device under [`super::asks::LOW_LATENCY_ASK_NS`]: no
    /// time for a reply, so it does not ask and a switch is refused.
    LowLatency,
    /// A device that may ask with no endpoint that does (no resend port, or
    /// its port could not be bound): a switch is refused.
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
    /// The link to the flow's source is switched off, or the source is not
    /// linked and the slot is listed for its counts.
    Off,
    /// Linked, but the flow is multicast: version 1 asks unicast only.
    Multicast,
    /// Linked, but the source's ARC record with `dstack_vers` at the
    /// flow's source address is gone (a source that never had one is no
    /// dstack device and is not listed).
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
    /// Refused: [`Ability::LowLatency`].
    LowLatency,
    /// Refused: no resend endpoint asks on this device.
    NoEndpoint,
    /// Refused: [`MAX_OFF`] links are switched off.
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
/// the endpoint's facts: its ability, its endpoint, its start and the
/// switches it answered last.
#[derive(Debug)]
pub struct Links {
    ability: AtomicU8,
    serves: AtomicBool,
    port: AtomicU16,
    started_unix_ms: u64,
    /// Locked by [`switch`] alone (the info server's thread), under the
    /// device's lock.
    answered: Mutex<Answered>,
}

impl Links {
    /// A device started at `started_unix_ms`: one that `may_ask`
    /// ([`super::asks::may_ask`]) has no endpoint until
    /// [`Links::set_endpoint`]; the other never asks in this run.
    pub fn new(may_ask: bool, started_unix_ms: u64) -> Links {
        let ability = if may_ask {
            Ability::NoEndpoint
        } else {
            Ability::LowLatency
        };
        Links {
            ability: AtomicU8::new(ability.code()),
            serves: AtomicBool::new(false),
            port: AtomicU16::new(0),
            started_unix_ms,
            answered: Mutex::new(Answered::new()),
        }
    }

    /// The resend endpoint runs on `port`, serving when `serves`, asking
    /// when `asks` (the device then switches its links at run time; one
    /// that may not ask stays as it is).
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

    /// What the device can do with its links now: one whose `manager` stopped
    /// asking for its latency reads as one without the time (dstack #753).
    fn ability_now(&self, manager: &Manager) -> Ability {
        match self.ability() {
            Ability::Asks if !manager.resend_asking() => Ability::LowLatency,
            a => a,
        }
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

/// What a switch does to the stored list of links switched off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// The links switched off become these (lower case, sorted).
    Change(Vec<String>),
    /// Nothing changes, for this outcome.
    Keep(Outcome),
}

/// The switch `ask` on a device that can do `ability`, whose state names
/// the links switched off `stored` (any case).
pub fn decide(ability: Ability, stored: &[String], ask: &SwitchAsk) -> Decision {
    let source = ask.source.filter(|s| !s.as_str().is_empty());
    let on = match ask.on {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    };
    let (Some(source), Some(on)) = (source, on) else {
        return Decision::Keep(Outcome::BadRequest);
    };
    match ability {
        Ability::Asks => {}
        Ability::LowLatency => return Decision::Keep(Outcome::LowLatency),
        Ability::NoEndpoint => return Decision::Keep(Outcome::NoEndpoint),
    }
    let name = source.as_str().to_ascii_lowercase();
    let mut off: Vec<String> = stored.iter().map(|n| n.to_ascii_lowercase()).collect();
    off.sort();
    off.dedup();
    if off.contains(&name) != on {
        return Decision::Keep(Outcome::Unchanged);
    }
    if on {
        off.retain(|n| *n != name);
    } else {
        if off.len() >= MAX_OFF {
            return Decision::Keep(Outcome::TooMany);
        }
        off.push(name);
        off.sort();
    }
    Decision::Change(off)
}

/// Where a slot's link stands: `linked` (its flow's source is), its flow
/// `multicast`, a `target` found (the first check), and the endpoint's
/// `client` state of it (read only with a target: the endpoint's state of
/// a target gone is not the slot's).
pub fn slot_state(linked: bool, multicast: bool, target: bool, client: Option<State>) -> SlotState {
    if !linked {
        return SlotState::Off;
    }
    if multicast {
        return SlotState::Multicast;
    }
    if !target {
        return SlotState::NoDstack;
    }
    match client {
        Some(State::Granted) => SlotState::Granted,
        Some(State::Refused(Status::NoFlow)) => SlotState::NoFlow,
        Some(State::Refused(Status::TooWide)) => SlotState::TooWide,
        Some(State::Silent) => SlotState::Silent,
        Some(State::Asking | State::Refused(Status::Granted)) | None => SlotState::Asking,
    }
}

/// The time left of slot `slot`'s lease at `now` (the RX clock, ns), ms:
/// 0 unless a lease of the slot's own target lives.
fn lease_left_ms(asking: &Asking, slot: usize, now: u64) -> u32 {
    if asking.leased(slot, now).is_none() {
        return 0;
    }
    let ms = asking.lease_until(slot).saturating_sub(now) / 1_000_000;
    u32::try_from(ms).unwrap_or(u32::MAX)
}

/// The device's links and each listed slot's state, target, lease and
/// counts (the state read, all slots, `sequence` 0): a slot is listed
/// when its flow's source is a dstack device (linked, or switched off) or
/// its counts are not all 0, so Dante hardware is never shown as a link.
pub fn state_of(links: &Links, manager: &Manager, rx: &RxShared) -> ResendState {
    let on = manager.resend_links();
    let asking = rx.asking();
    let now = rx.now_ns();
    let mut slots = Vec::new();
    for slot in 0..MAX_FLOWS {
        let link = manager.resend_link(slot);
        let counts = asking.map_or_else(AskCounts::default, |a| a.counts(slot));
        if link.is_none() && counts.is_zero() {
            continue;
        }
        let target = link.and_then(|l| l.target);
        slots.push(SlotEntry {
            slot: u8::try_from(slot + 1).unwrap_or(u8::MAX),
            state: slot_state(
                link.is_some_and(|l| l.on),
                link.is_some_and(|l| l.multicast),
                target.is_some(),
                asking.and_then(|a| a.state(slot)),
            ),
            target,
            lease_left_ms: asking.map_or(0, |a| lease_left_ms(a, slot, now)),
            source: Name::new(manager.flow_device(slot).unwrap_or("")),
            counts,
        });
    }
    ResendState {
        started_unix_ms: links.started_unix_ms(),
        ability: links.ability_now(manager),
        serves: links.serves(),
        resend_port: links.port(),
        links: on.iter().map(|n| Name::new(n)).collect(),
        links_total: u16::try_from(on.len()).unwrap_or(u16::MAX),
        slots,
        ..ResendState::default()
    }
}

/// A link's state in a log line.
fn word(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// The switch `ask` from `asker` on the device in `device`, whose manager
/// is `manager`: `None` (no reply) when it names another device. A change
/// is saved to the state file before it is answered (a failed save is
/// undone: [`Outcome::NotSaved`]) and then handed to the manager, which
/// checks the flows at its next tick. The same request from the same asker
/// again (its reply was lost, or a late copy) is not applied again: it
/// reads its first outcome and the links as they are now. Every switch is
/// logged: a change, an unchanged link and a repeat at INFO, a refusal at
/// WARN, a failed save at ERROR, each with the asker, the receiver, the source and on/off.
pub fn switch(
    links: &Links,
    device: &Mutex<Device>,
    manager: &Mutex<Manager>,
    ask: &SwitchAsk,
    asker: Option<SocketAddrV4>,
) -> Option<Switched> {
    let mut d = device.lock().unwrap_or_else(PoisonError::into_inner);
    if !ask.receiver.as_str().eq_ignore_ascii_case(&d.state.name) {
        debug!(
            receiver = %ask.receiver,
            "resend: a link switch for another device on this address, not ours (dstack #524)"
        );
        return None;
    }
    let asked_at = Instant::now();
    let mut answered = links
        .answered
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let first = asker.and_then(|a| answered.first(asked_at, a, ask));
    let from = asker;
    let asker = asker.map_or_else(|| "-".to_string(), |a| a.to_string());
    let source = ask.source.map(|s| s.as_str().to_ascii_lowercase());
    // On and off are read from the links in effect (the manager's, as the
    // state read): a device that does not ask has none.
    let in_effect = |m: &Manager| {
        let on = source.as_deref().is_some_and(|s| m.resend_on(s));
        (on, m.resend_links().len())
    };
    let (was, ability) = {
        let m = manager.lock().unwrap_or_else(PoisonError::into_inner);
        (in_effect(&m).0, links.ability_now(&m))
    };
    let decision = match first {
        Some(outcome) => Decision::Keep(outcome),
        None => decide(ability, &d.state.resend_off, ask),
    };
    let outcome = match decision {
        Decision::Keep(o) => o,
        Decision::Change(new) => {
            let before = std::mem::replace(&mut d.state.resend_off, new);
            match d.state.save(&d.cfg.state_file) {
                Ok(()) => {
                    manager
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .set_resend_off(&d.state.resend_off);
                    Outcome::Done
                }
                Err(e) => {
                    error!(
                        error = %e,
                        asker = %asker,
                        receiver = %d.state.name,
                        source = source.as_deref().unwrap_or("-"),
                        "resend: a link switch could not be saved to the state file: undone and \
                         refused (dstack #524)"
                    );
                    d.state.resend_off = before;
                    Outcome::NotSaved
                }
            }
        }
    };
    let (now, total) = in_effect(&manager.lock().unwrap_or_else(PoisonError::into_inner));
    if let (None, Some(from)) = (first, from) {
        answered.keep(asked_at, from, ask, outcome);
    }
    let named = source.as_deref().unwrap_or("-");
    match outcome {
        repeated if first.is_some() => info!(
            asker = %asker,
            receiver = %d.state.name,
            source = named,
            outcome = ?repeated,
            state = %word(now),
            "resend: a link switch asked again over the info port: its first outcome repeated, \
             nothing applied (dstack #524)"
        ),
        Outcome::Done => info!(
            asker = %asker,
            receiver = %d.state.name,
            source = named,
            from = %word(was),
            to = %word(now),
            switched_off = ?d.state.resend_off,
            "resend: a link switched over the info port; its flows are checked at the next \
             manager tick, no latency moves (dstack #524)"
        ),
        Outcome::Unchanged => info!(
            asker = %asker,
            receiver = %d.state.name,
            source = named,
            state = %word(now),
            "resend: a link switch over the info port changed nothing, the link already was so \
             (dstack #524)"
        ),
        Outcome::NotSaved => {}
        refused => warn!(
            asker = %asker,
            receiver = %d.state.name,
            source = named,
            on = ask.on,
            outcome = ?refused,
            switched_off = ?d.state.resend_off,
            "resend: a link switch over the info port refused (dstack #524)"
        ),
    }
    let source = match outcome {
        Outcome::BadRequest => Name::new(""),
        _ => Name::new(source.as_deref().unwrap_or("")),
    };
    Some(Switched {
        outcome,
        on: ask.on,
        sequence: 0,
        tag: ask.tag,
        linked: now,
        links_total: u16::try_from(total).unwrap_or(u16::MAX),
        source,
    })
}

#[cfg(test)]
mod tests;
