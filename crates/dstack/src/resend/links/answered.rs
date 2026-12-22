// SPDX-License-Identifier: MIT OR Apache-2.0

//! The switches a device answered last (dstack #524). The client sends its
//! request again when no reply came ([`crate::info::client::resend_switch`]),
//! so a lost reply brings the same request a second time: it is answered
//! with its first outcome and not applied again.

use std::collections::VecDeque;
use std::net::SocketAddrV4;
use std::time::{Duration, Instant};

use super::Outcome;
use crate::info::resend_links::SwitchAsk;

/// The switches remembered; the oldest goes first. The info port answers
/// at most [`crate::info::limit::PER_SPAN`] a second, so a flood pushes one
/// out after 3 s at the earliest.
pub(super) const KEPT: usize = 32;

/// How long a switch is remembered after its first answer. Short: an asker
/// that starts again may count its tags from 1 again.
pub(super) const WINDOW: Duration = Duration::from_secs(10);

/// One answered switch: who asked, the whole request, what it came to.
#[derive(Debug)]
struct Entry {
    at: Instant,
    asker: SocketAddrV4,
    ask: SwitchAsk,
    outcome: Outcome,
}

/// The last [`KEPT`] answered switches, oldest first.
#[derive(Debug)]
pub(super) struct Answered(VecDeque<Entry>);

impl Answered {
    pub(super) fn new() -> Answered {
        Answered(VecDeque::with_capacity(KEPT))
    }

    /// The first outcome of `ask` from `asker`, when it was answered less
    /// than [`WINDOW`] before `now`. A tag is the asker's own (its address
    /// and port), and the whole request must be the same.
    pub(super) fn first(
        &self,
        now: Instant,
        asker: SocketAddrV4,
        ask: &SwitchAsk,
    ) -> Option<Outcome> {
        // The newest first: a request asked anew past the window stands
        // behind its older entry.
        self.0
            .iter()
            .rev()
            .find(|e| e.asker == asker && e.ask == *ask)
            .filter(|e| now.saturating_duration_since(e.at) < WINDOW)
            .map(|e| e.outcome)
    }

    /// Remembers that `ask` from `asker` came to `outcome` at `now`.
    pub(super) fn keep(
        &mut self,
        now: Instant,
        asker: SocketAddrV4,
        ask: &SwitchAsk,
        outcome: Outcome,
    ) {
        if self.0.len() >= KEPT {
            self.0.pop_front();
        }
        self.0.push_back(Entry {
            at: now,
            asker,
            ask: *ask,
            outcome,
        });
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::info::resend_links::Name;

    const ASKER: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 9), 40000);

    fn ask(tag: u32) -> SwitchAsk {
        SwitchAsk {
            tag,
            on: 0,
            receiver: Name::new("test-device"),
            source: Some(Name::new("stream-snd")),
        }
    }

    #[test]
    fn a_switch_is_remembered_for_the_window_and_then_asked_anew() {
        let t = Instant::now();
        let mut a = Answered::new();
        assert_eq!(a.first(t, ASKER, &ask(1)), None);
        a.keep(t, ASKER, &ask(1), Outcome::Done);
        let last = t + WINDOW - Duration::from_nanos(1);
        assert_eq!(a.first(last, ASKER, &ask(1)), Some(Outcome::Done));
        assert_eq!(a.first(t + WINDOW, ASKER, &ask(1)), None);
        // Asked anew past the window: the newer answer counts.
        a.keep(t + WINDOW, ASKER, &ask(1), Outcome::Unchanged);
        assert_eq!(
            a.first(t + WINDOW, ASKER, &ask(1)),
            Some(Outcome::Unchanged)
        );
    }

    #[test]
    fn the_memory_is_bounded_and_the_oldest_goes_first() {
        let t = Instant::now();
        let mut a = Answered::new();
        for tag in 0..32 {
            a.keep(t, ASKER, &ask(tag), Outcome::Done);
        }
        assert_eq!(a.first(t, ASKER, &ask(0)), Some(Outcome::Done));
        for tag in 32..200 {
            a.keep(t, ASKER, &ask(tag), Outcome::Done);
        }
        assert_eq!(a.0.len(), 32);
        assert_eq!(a.first(t, ASKER, &ask(167)), None);
        assert_eq!(a.first(t, ASKER, &ask(168)), Some(Outcome::Done));
    }
}
