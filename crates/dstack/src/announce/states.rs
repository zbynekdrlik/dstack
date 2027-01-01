// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The device's states its ARC record carries beside its names, for a
//! controller on another PC (dcontroller alarms on them): a local client
//! below the network floor (dstack #323), a Dante leg without a working
//! filter (dstack #609), mDNS outside the PC's hub (dstack #612), a
//! resend link without a lease (dstack #524) and a receiver that keeps
//! asking for a flow and is never heard (dstack #744). Each
//! key is present only while its state is worth an alarm, so a healthy
//! device's records are byte for byte as before; [`States`] is that set,
//! and the daemon announces again only when it changes (`daemon::serve`,
//! at its tick).

use std::net::SocketAddrV4;

use crate::announce::link::Via;
use crate::host::leg_filter::Verdict;
use crate::network_floor::Version;
use crate::resend::standing::Missing;

use super::{ARC_SERVICE, ServiceRecord};

/// The ARC record's TXT key naming a local client of the device's status
/// endpoint below the network floor (`dstack_old_client=0.6.20`, dstack
/// #323): the lowest such version among the clients that asked within the
/// hour ([`crate::network_floor::Clients::lowest_below_floor`]). Absent
/// while there is none, so the records are then as before. A controller
/// reads it through [`crate::discover::Discovery::below_floor`].
pub const OLD_CLIENT_KEY: &str = "dstack_old_client";

/// The ARC record's TXT key with the device's Dante-leg filter verdict
/// (`dstack_leg_filter=open`, dstack #609): `open` (the leg has no
/// working filter: on Linux a datagram to a non-Dante port left it, on
/// Windows the group `dstack Dante leg` is not complete and enabled on the
/// Dante adapter or a firewall profile is off) or `unknown` (the check
/// could not be made). Absent while the leg is `filtered`, and on a device
/// that does not check its leg (a one-leg PC, loopback) or before its
/// first check. A controller reads it through
/// [`crate::discover::Device::leg_filter`].
pub const LEG_FILTER_KEY: &str = "dstack_leg_filter";

/// The ARC record's TXT key with where the device's mDNS runs
/// (`dstack_mdns=process`, dstack #612): `process`, the app's own daemon
/// (no hub at its start). Absent while it runs in the hub, and before the
/// device's start. Never `service_down` (linked to the hub, whose link is
/// down): while the link is down the hub has withdrawn the device's
/// records, so nothing announced then reaches the network, and the link
/// would register that record again only at its reconnect, when it is no
/// longer true (a false alarm each time the hub restarts). A controller
/// sees that state as the device's records going away. A controller reads
/// the key through [`crate::discover::Device::mdns_via`].
pub const MDNS_KEY: &str = "dstack_mdns";

/// The ARC record's TXT key with why a resend link has had no lease for a
/// minute (`dstack_resend=silent`, dstack #524): the receiver's lost
/// packets of that source are not asked again. Of several such links the
/// worst reason ([`Missing`]'s order); the info port's state read names
/// each slot. Absent while every linked unicast flow has its lease; a
/// multicast flow and a link switched off are no alarm. A controller reads
/// it through [`crate::discover::Device::resend_missing`].
pub const RESEND_KEY: &str = "dstack_resend";

/// The ARC record's TXT key naming a receiver that our audio does not reach
/// (`dstack_unheard=192.0.2.10:14593`, dstack #744): it asks for its flow
/// again and again and nothing comes from it, so each flow is given up
/// ([`crate::flows::unheard`]), while its subscription reads connected. Its
/// address and the port it named when it was first told; of several, the lowest address.
/// Absent while there is none. A controller reads it through
/// [`crate::discover::Device::unheard`].
pub const UNHEARD_KEY: &str = "dstack_unheard";

/// The states the ARC record carries, each kept only while it is worth an
/// alarm: two values are equal exactly when the record's TXT is the same,
/// so a change that leaves the TXT as it was (a `filtered` leg checked for
/// the first time, a hub linked at the start) announces nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct States {
    old_client: Option<Version>,
    leg_filter: Option<&'static str>,
    mdns: Option<&'static str>,
    resend: Option<&'static str>,
    unheard: Option<SocketAddrV4>,
}

impl States {
    /// The states from what the device knows now: its lowest local client
    /// below the floor, its last leg filter verdict (`None`: not checked)
    /// and where its mDNS runs (`None`: not started).
    pub fn new(
        old_client: Option<Version>,
        leg_filter: Option<Verdict>,
        mdns: Option<Via>,
    ) -> Self {
        States {
            old_client,
            leg_filter: leg_filter_word(leg_filter),
            mdns: mdns_word(mdns),
            resend: None,
            unheard: None,
        }
    }

    /// These states with the worst resend link without a lease (`None`:
    /// every one has its lease).
    pub fn with_resend(self, missing: Option<Missing>) -> Self {
        States {
            resend: missing.map(Missing::word),
            ..self
        }
    }

    /// These states with the receiver our audio does not reach.
    pub fn with_unheard(self, unheard: Option<SocketAddrV4>) -> Self {
        States { unheard, ..self }
    }

    /// The ARC record's TXT entries, in this order: [`OLD_CLIENT_KEY`],
    /// [`LEG_FILTER_KEY`], [`MDNS_KEY`], [`RESEND_KEY`], [`UNHEARD_KEY`]; none for a healthy
    /// device.
    pub fn txt(&self) -> Vec<String> {
        let mut txt = Vec::new();
        if let Some(version) = self.old_client {
            txt.push(format!("{OLD_CLIENT_KEY}={version}"));
        }
        if let Some(word) = self.leg_filter {
            txt.push(format!("{LEG_FILTER_KEY}={word}"));
        }
        if let Some(word) = self.mdns {
            txt.push(format!("{MDNS_KEY}={word}"));
        }
        if let Some(word) = self.resend {
            txt.push(format!("{RESEND_KEY}={word}"));
        }
        if let Some(dest) = self.unheard {
            txt.push(format!("{UNHEARD_KEY}={dest}"));
        }
        txt
    }

    /// The TXT entries as one line for a log (`none` when there are none).
    pub fn describe(&self) -> String {
        let txt = self.txt();
        if txt.is_empty() {
            "none".to_string()
        } else {
            txt.join(" ")
        }
    }
}

/// The leg filter's TXT value: the verdict's word unless it is `filtered`;
/// `None` (no key) also when the leg is not checked.
pub fn leg_filter_word(v: Option<Verdict>) -> Option<&'static str> {
    match v? {
        Verdict::Filtered => None,
        v @ (Verdict::Open | Verdict::Unknown) => Some(v.word()),
    }
}

/// The mDNS state's TXT value: `process` only. `None` (no key) in the hub,
/// before the device's start, and while the hub's link is down (see
/// [`MDNS_KEY`]: such a record would reach the network only once it is no
/// longer true).
pub fn mdns_word(v: Option<Via>) -> Option<&'static str> {
    match v? {
        Via::Service | Via::ServiceDown => None,
        v @ Via::Process => Some(v.word()),
    }
}

/// Adds `states`' entries ([`States::txt`]) to the ARC record of `recs`;
/// a healthy device's states add nothing.
pub fn with_states(recs: &mut [ServiceRecord], states: &States) {
    let txt = states.txt();
    if txt.is_empty() {
        return;
    }
    for r in recs.iter_mut().filter(|r| r.service == ARC_SERVICE) {
        r.txt.extend(txt.iter().cloned());
    }
}

/// Adds `old_client` ([`OLD_CLIENT_KEY`]) to the ARC record of `recs`;
/// `None` adds nothing. The one-state case of [`with_states`].
pub fn with_old_client(recs: &mut [ServiceRecord], old_client: Option<Version>) {
    with_states(recs, &States::new(old_client, None, None));
}

#[cfg(test)]
mod tests;
