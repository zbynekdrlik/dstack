// SPDX-License-Identifier: MIT OR Apache-2.0

//! The RX side's shared state for resend on request (dstack #524, the
//! receiver's half): the slots' resend targets handed to the endpoint and
//! the ring writer ([`RxShared::publish_resend`]), and the tests' wire loss
//! ([`RxShared::drop_flow_packets`]).

use std::net::SocketAddrV4;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::{MAX_FLOWS, RxShared};
use crate::resend::asking::Asking;

/// The RX side's resend state.
#[derive(Debug, Default)]
pub(super) struct Side {
    /// What the resend endpoint and the ring writer share
    /// ([`crate::resend::asking`]): made at the first link with a target
    /// ([`RxShared::publish_resend`]), never with every link off.
    pub(super) asking: OnceLock<Asking>,
    /// A `low_latency` device: its asks' waits follow the flows' latency
    /// ([`crate::resend::asks::waits`]).
    pub(super) tight: AtomicBool,
    /// TEST ONLY ([`RxShared::drop_flow_packets`]): every this many'th
    /// packet of a flow is read and dropped as if the wire lost it (0:
    /// none), and the packets counted for it.
    pub(super) drop_every: AtomicU64,
    drop_seen: AtomicU64,
}

impl RxShared {
    /// Drops every `every`th packet of the flows (0: none) after its read,
    /// as if the wire lost it: it counts nowhere and fills nothing (dstack
    /// #524: a deterministic loss for the resend's whole-path test). A
    /// running device never calls it.
    #[doc(hidden)]
    pub fn drop_flow_packets(&self, every: u64) {
        self.resend.drop_every.store(every, Ordering::Relaxed);
    }

    /// Whether the packet just read is one [`RxShared::drop_flow_packets`]
    /// drops (`every`: its value as the read began).
    pub(super) fn test_drops(&self, every: u64) -> bool {
        every != 0
            && self
                .resend
                .drop_seen
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1)
                .is_multiple_of(every)
    }

    /// Hands each flow slot's resend target (dstack #524: the source's
    /// address at its resend port while its link is on and it passed the
    /// first check; `None` otherwise) to the resend endpoint and the ring
    /// writer. The shared state ([`crate::resend::asking::Asking`]) is made
    /// at the first target, never with every target `None`.
    pub fn publish_resend(&self, target: impl Fn(usize) -> Option<SocketAddrV4>) {
        let asking = match self.resend.asking.get() {
            Some(a) => a,
            None if (0..MAX_FLOWS).any(|slot| target(slot).is_some()) => {
                self.resend.asking.get_or_init(Asking::new)
            }
            None => return,
        };
        for slot in 0..MAX_FLOWS {
            asking.set_target(slot, target(slot));
        }
    }

    /// Whether this is a `low_latency` device's RX side (dstack #753): its
    /// holes are then asked after shares of the flow's own latency
    /// ([`crate::resend::asks::waits`]). Set at the device's start.
    pub fn set_resend_tight(&self, tight: bool) {
        self.resend.tight.store(tight, Ordering::Relaxed);
    }

    /// What the resend endpoint and the ring writer share, once a link had
    /// a target ([`RxShared::publish_resend`]).
    pub fn asking(&self) -> Option<&Asking> {
        self.resend.asking.get()
    }
}
