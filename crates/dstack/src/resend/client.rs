// SPDX-License-Identifier: MIT OR Apache-2.0

//! The receiver's leases (dstack #524, the receiver's half), pure on the
//! caller's clock (ns): for each RX flow slot whose link is on and whose
//! source passed the first check (its ARC record carries `dstack_vers`:
//! the slot's target, the source's address at its resend port), the
//! second check and the lease.
//!
//! - **A HELLO goes to the target at once, then every [`HELLO_EVERY_NS`]**
//!   ([`Client::due`]), naming our slot's flow port; the endpoint sends it
//!   from the device's own resend port.
//! - **Only a WELCOME from the target itself** (its address AND its resend
//!   port) for our slot's flow port counts ([`Client::welcome`]):
//!   [`Status::Granted`] makes the lease live for the WELCOME's lease time;
//!   [`Status::NoFlow`] or [`Status::TooWide`] is "not supported" (the
//!   reason kept, no lease). No WELCOME within a lease time
//!   ([`super::server::LEASE_NS`]) of the first HELLO, or a live lease not
//!   renewed in time, is [`State::Silent`]: no lease, normal audio goes on.
//!   The HELLOs go on, so a sender that comes back is used again.
//! - **A RESEND counts only from the target, for our slot's flow port,
//!   while its lease lives** ([`Client::resend_slot`]); anything else is
//!   dropped.
//! - **A target change** (another source, or the link off) ends the slot's
//!   lease at once ([`Client::follow`]).
//!
//! Nothing here is ever sent to a group or to an address that is not a
//! target, and nothing at all with every link off (no target).

use std::net::{SocketAddr, SocketAddrV4};

use super::server::LEASE_NS;
use super::wire::{Status, Welcome};
use crate::media::rx::MAX_FLOWS;

/// A live lease is renewed this often (the server's lease is 3 s).
pub const HELLO_EVERY_NS: u64 = 1_000_000_000;

/// Where a link stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// HELLOs sent, no WELCOME yet.
    Asking,
    /// The lease lives: NACKs go out.
    Granted,
    /// The source answered, and does not serve this flow (the reason).
    Refused(Status),
    /// No WELCOME within a lease time, or the lease ran out.
    Silent,
}

/// One slot's link.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Link {
    target: Option<SocketAddrV4>,
    /// When the next HELLO is due.
    next_hello: u64,
    /// When the first HELLO to this target went out.
    first_hello: Option<u64>,
    /// The live lease's end (0: none).
    until: u64,
    state: Option<State>,
}

/// Every slot's link (module doc).
#[derive(Debug, Clone, Default)]
pub struct Client {
    links: [Link; MAX_FLOWS],
}

impl Client {
    /// Slot `slot`'s target is `to` at `now`: a change ends its lease and
    /// asks at once; `true` when it changed. A slot past [`MAX_FLOWS`] is
    /// ignored.
    pub fn follow(&mut self, slot: usize, to: Option<SocketAddrV4>, now: u64) -> bool {
        let Some(link) = self.links.get_mut(slot) else {
            return false;
        };
        if link.target == to {
            return false;
        }
        *link = Link {
            target: to,
            next_hello: now,
            ..Link::default()
        };
        true
    }

    /// The target of slot `slot`.
    pub fn target(&self, slot: usize) -> Option<SocketAddrV4> {
        self.links.get(slot)?.target
    }

    /// At `now`: each link whose HELLO is due goes to `hello` (slot,
    /// target) and is next due [`HELLO_EVERY_NS`] on; a link that turned
    /// [`State::Silent`] goes to `silent` (slot, target).
    pub fn due(
        &mut self,
        now: u64,
        mut hello: impl FnMut(usize, SocketAddrV4),
        mut silent: impl FnMut(usize, SocketAddrV4),
    ) {
        for (slot, link) in self.links.iter_mut().enumerate() {
            let Some(to) = link.target else {
                continue;
            };
            let lapsed = link.until != 0 && now >= link.until;
            let unanswered = link.state.is_none_or(|s| s == State::Asking)
                && link
                    .first_hello
                    .is_some_and(|f| now.saturating_sub(f) >= LEASE_NS);
            if lapsed || unanswered {
                link.until = 0;
                if link.state != Some(State::Silent) {
                    link.state = Some(State::Silent);
                    silent(slot, to);
                }
            }
            if now >= link.next_hello {
                link.first_hello.get_or_insert(now);
                if link.state.is_none() {
                    link.state = Some(State::Asking);
                }
                link.next_hello = now.saturating_add(HELLO_EVERY_NS);
                hello(slot, to);
            }
        }
    }

    /// The slot of ours whose target is `from` (address and port) and whose
    /// flow port (`ports`, our slots' flow ports) is `flow_port`.
    fn slot_of(&self, from: SocketAddr, flow_port: u16, ports: &[u16]) -> Option<usize> {
        let SocketAddr::V4(from) = from else {
            return None;
        };
        self.links
            .iter()
            .zip(ports)
            .position(|(l, &p)| l.target == Some(from) && p == flow_port && p != 0)
    }

    /// A WELCOME `w` from `from` at `now` (module doc): the slot it answers
    /// and its new state (`None` when it changed nothing: a renewal);
    /// `None` for a WELCOME of no target of ours.
    pub fn welcome(
        &mut self,
        now: u64,
        from: SocketAddr,
        w: &Welcome,
        ports: &[u16],
    ) -> Option<(usize, Option<State>)> {
        let slot = self.slot_of(from, w.flow_port, ports)?;
        let link = &mut self.links[slot];
        let state = match w.status {
            Status::Granted => {
                link.until = now.saturating_add(u64::from(w.lease_ms) * 1_000_000);
                State::Granted
            }
            refused => {
                link.until = 0;
                State::Refused(refused)
            }
        };
        if link.state == Some(state) {
            return Some((slot, None));
        }
        link.state = Some(state);
        Some((slot, Some(state)))
    }

    /// The live lease's end of slot `slot` (0: none).
    pub fn until(&self, slot: usize) -> u64 {
        self.links.get(slot).map_or(0, |l| l.until)
    }

    /// Where slot `slot`'s link stands (`None`: no target, or not asked
    /// yet).
    pub fn state(&self, slot: usize) -> Option<State> {
        self.links.get(slot)?.state
    }

    /// The slot a RESEND from `from` for our flow port `flow_port` belongs
    /// to at `now`: its target's, with a live lease; `None` otherwise (the
    /// RESEND is dropped).
    pub fn resend_slot(
        &self,
        now: u64,
        from: SocketAddr,
        flow_port: u16,
        ports: &[u16],
    ) -> Option<usize> {
        self.slot_of(from, flow_port, ports)
            .filter(|&slot| now < self.links[slot].until)
    }
}

#[cfg(test)]
mod tests;
