// SPDX-License-Identifier: MIT OR Apache-2.0

//! The standing check of a receiver's resend links (dstack #524): a link
//! that should ask and has had no lease for [`AFTER_NS`] is told, never
//! silent. A linked unicast flow without a lease is a WARN naming why, once
//! when it is raised and once when its reason changes, and an ARC TXT state
//! ([`crate::announce::RESEND_KEY`]) for a controller's alarm; both end
//! when the lease is back, the link is switched off or the flow goes. A
//! multicast flow and a link switched off are no alarm.
//!
//! [`Standing::look`] decides on the caller's clock; [`Standing::watch`]
//! reads the manager and the endpoint at the daemon's tick and logs.

use std::sync::atomic::{AtomicU8, Ordering};

use tracing::{info, warn};

use super::client::State;
use super::wire::Status;
use crate::media::rx::{MAX_FLOWS, RxShared};
use crate::subscribe::{Manager, ResendLink};

/// How long a link has no lease before it is told: the source's restart and
/// its record's first queries end well within it.
pub const AFTER_NS: u64 = 60_000_000_000;

/// Why a link has no lease, the worst first (one TXT value names the worst
/// of several links).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Missing {
    /// The source answers no HELLO: it serves none (`resend_serve =
    /// false`, a dstack before v0.6.261, a `low_latency` one up to
    /// v0.6.312 unless its config said `true`), or a filter drops the
    /// resend ports.
    Silent,
    /// The source answers that none of its flows goes to us.
    NoFlow,
    /// The source answers that the flow is too wide to resend.
    TooWide,
    /// The source's ARC record with `dstack_vers` is gone.
    NoRecord,
    /// This device asks nothing: its own endpoint does not run.
    NotAsked,
}

impl Missing {
    /// Every reason, the worst first.
    pub const ALL: [Missing; 5] = [
        Missing::Silent,
        Missing::NoFlow,
        Missing::TooWide,
        Missing::NoRecord,
        Missing::NotAsked,
    ];

    /// Its word in the TXT and the log.
    pub fn word(self) -> &'static str {
        match self {
            Missing::Silent => "silent",
            Missing::NoFlow => "no_flow",
            Missing::TooWide => "too_wide",
            Missing::NoRecord => "no_record",
            Missing::NotAsked => "not_asked",
        }
    }

    /// The reason of `word`; `None` for any other text.
    pub fn from_word(word: &str) -> Option<Missing> {
        Missing::ALL.into_iter().find(|m| m.word() == word)
    }
}

/// What the check sees of one slot at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// Nothing to judge: no flow of a dstack source, a multicast flow, or a
    /// link switched off.
    Nothing,
    /// The lease lives.
    Leased,
    /// No lease; the reason, `None` while the endpoint still asks (or
    /// never did).
    Without(Option<Missing>),
}

/// What slot's `link` is, given its live lease (`leased`) and the
/// endpoint's `client` state of it.
pub fn seen(link: Option<ResendLink>, leased: bool, client: Option<State>) -> Seen {
    let Some(link) = link.filter(|l| l.on && !l.multicast) else {
        return Seen::Nothing;
    };
    if link.target.is_none() {
        return Seen::Without(Some(Missing::NoRecord));
    }
    if leased {
        return Seen::Leased;
    }
    Seen::Without(match client {
        Some(State::Silent) => Some(Missing::Silent),
        Some(State::Refused(Status::NoFlow)) => Some(Missing::NoFlow),
        Some(State::Refused(Status::TooWide)) => Some(Missing::TooWide),
        Some(State::Asking | State::Granted | State::Refused(Status::Granted)) | None => None,
    })
}

/// What a look changed, to be told once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// No lease for [`AFTER_NS`], or the reason of one told moved.
    Missing(Missing),
    /// One told has its lease again.
    Back,
    /// One told is judged no more: its flow went, or its link is off.
    Ended,
}

/// A slot without a lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Without {
    /// The flow's generation: another flow starts the wait again.
    flow: u32,
    since: u64,
    told: Option<Missing>,
}

/// Every slot's standing (module doc).
#[derive(Debug, Default)]
pub struct Standing {
    slots: [Option<Without>; MAX_FLOWS],
}

impl Standing {
    /// Slot `slot`, whose flow is generation `flow`, as `seen` at `now`
    /// (ns): what is to be told now, if anything. A slot past
    /// [`MAX_FLOWS`] is ignored.
    pub fn look(&mut self, slot: usize, flow: u32, seen: Seen, now: u64) -> Option<Change> {
        let entry = self.slots.get_mut(slot)?;
        let told = entry.is_some_and(|w| w.told.is_some());
        let reason = match seen {
            Seen::Without(reason) => reason,
            Seen::Leased | Seen::Nothing => {
                *entry = None;
                let change = if seen == Seen::Leased {
                    Change::Back
                } else {
                    Change::Ended
                };
                return told.then_some(change);
            }
        };
        let fresh = Without {
            flow,
            since: now,
            told: None,
        };
        let Some(w) = entry.as_mut().filter(|w| w.flow == flow) else {
            *entry = Some(fresh);
            return told.then_some(Change::Ended);
        };
        if now.saturating_sub(w.since) < AFTER_NS {
            return None;
        }
        // While the endpoint asks again the reason told stays.
        let why = reason.or(w.told).unwrap_or(Missing::NotAsked);
        if w.told == Some(why) {
            return None;
        }
        w.told = Some(why);
        Some(Change::Missing(why))
    }

    /// The worst reason told and not over; `None` when there is none.
    pub fn worst(&self) -> Option<Missing> {
        self.slots.iter().flatten().filter_map(|w| w.told).min()
    }

    /// One look at every slot of `manager` and `rx` at `now` (the RX
    /// clock, ns): a change is logged and `shown` then holds the worst reason.
    pub fn watch(&mut self, now: u64, manager: &Manager, rx: &RxShared, shown: &Shown) {
        let asking = rx.asking();
        for slot in 0..MAX_FLOWS {
            let link = manager.resend_link(slot);
            let seen = seen(
                link,
                asking.is_some_and(|a| a.leased(slot, now).is_some()),
                asking.and_then(|a| a.state(slot)),
            );
            let Some(change) = self.look(slot, link.map_or(0, |l| l.flow), seen, now) else {
                continue;
            };
            shown.set(self.worst());
            let device = manager.flow_device(slot).unwrap_or("-");
            match change {
                Change::Missing(why) => warn!(
                    slot = slot + 1,
                    device = %device,
                    reason = why.word(),
                    after_s = AFTER_NS / 1_000_000_000,
                    "resend: a dstack source has given no lease: its lost packets are not asked \
                     again (dstack #524)"
                ),
                Change::Back => info!(
                    slot = slot + 1,
                    device = %device,
                    "resend: the source's lease is back (dstack #524)"
                ),
                Change::Ended => info!(
                    slot = slot + 1,
                    device = %device,
                    "resend: the link without a lease is over: its flow went or the link is off \
                     (dstack #524)"
                ),
            }
        }
    }
}

/// The worst reason, for the ARC record's state
/// ([`crate::daemon::states_of`]).
#[derive(Debug, Default)]
pub struct Shown(AtomicU8);

impl Shown {
    /// Shows `missing` (the watch; a test of a reader sets it directly).
    pub(crate) fn set(&self, missing: Option<Missing>) {
        let code = Missing::ALL
            .into_iter()
            .zip(1..)
            .find(|&(m, _)| Some(m) == missing)
            .map_or(0, |(_, code)| code);
        self.0.store(code, Ordering::Relaxed);
    }

    /// The worst reason now; `None` when every link has its lease.
    pub fn now(&self) -> Option<Missing> {
        let at = usize::from(self.0.load(Ordering::Relaxed)).checked_sub(1)?;
        Missing::ALL.get(at).copied()
    }
}

#[cfg(test)]
mod tests;
