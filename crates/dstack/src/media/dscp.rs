// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The DSCP of our audio on Windows (dstack #1, 3.11.2026). Dante hardware
//! marks its audio Expedited Forwarding ([`super::tx::DSCP_EF`]); switches
//! and NIC filters that rank traffic put it ahead of the rest. Linux marks
//! a flow socket with `IP_TOS` when it opens it. Windows ignores `IP_TOS`
//! from a program, so our audio left with DSCP 0 unless the PC had a QoS
//! policy: dasio's NDIS filter on the FOH PC deferred such a flow behind
//! TCP (peaks 4–7.5 ms at a receiver), while the card's EF flow went
//! through.
//!
//! On Windows the control side adds each TX flow socket to a QoS2 flow per
//! destination (`QOSAddSocketToFlow`, audio/video, not adaptive) and sets
//! its DSCP to EF (`QOSSetFlow`, `QOSSetOutgoingDSCPValue`). Windows lets
//! only an administrator process set the DSCP (a service is one); another
//! process gets one warning naming the QoS policy that does it instead.
//! The resend endpoint's one socket is marked the same way for each address
//! it talks to ([`Marks::resend`], [`kept_places`], dstack #753).
//! [`Marks`] follows the table's destinations; [`changes`] and [`verdict`]
//! hold the decisions, the platform glue only makes the calls.

use std::net::{SocketAddrV4, UdpSocket};

use super::tx::{DSCP_EF, MAX_FLOWS};

pub mod retry;
#[cfg(windows)]
mod windows;

/// The slots whose destination moved from `marked`: (slot, the new one,
/// or none when the flow ended).
pub fn changes(
    marked: &[Option<SocketAddrV4>],
    dests: &[Option<SocketAddrV4>],
) -> Vec<(usize, Option<SocketAddrV4>)> {
    marked
        .iter()
        .zip(dests)
        .enumerate()
        .filter(|(_, (m, d))| m != d)
        .map(|(slot, (_, d))| (slot, *d))
        .collect()
}

/// The places of one socket's destinations: each of `wanted` once, one
/// `marked` already where it stands (so it is not marked again), a new one
/// in a free place; more than there are places stay out (dstack #753).
pub fn kept_places(
    marked: &[Option<SocketAddrV4>; MAX_FLOWS],
    wanted: impl Iterator<Item = SocketAddrV4> + Clone,
) -> [Option<SocketAddrV4>; MAX_FLOWS] {
    let mut places = marked.map(|m| m.filter(|m| wanted.clone().any(|w| w == *m)));
    for w in wanted {
        if places.contains(&Some(w)) {
            continue;
        }
        let Some(free) = places.iter_mut().find(|p| p.is_none()) else {
            break;
        };
        *free = Some(w);
    }
    places
}

/// How setting the DSCP went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The flow sends EF.
    Set,
    /// Windows refused it: the process is not an administrator.
    NotAdmin,
    /// Another failure: the Windows error code.
    Failed(u32),
}

/// Windows' `ERROR_ACCESS_DENIED`.
pub const ERROR_ACCESS_DENIED: u32 = 5;

/// Windows' `ERROR_NOT_FOUND`: what `QOSAddSocketToFlow` returns for a
/// destination on this PC (QoS2 has no route to it).
pub const ERROR_NOT_FOUND: u32 = 1168;

/// Whether a failed `QOSAddSocketToFlow` with `code` only means a
/// destination on this PC (another device of ours on the same address):
/// nothing leaves the NIC to mark, so it is no fault.
pub fn local_destination(code: u32) -> bool {
    code == ERROR_NOT_FOUND
}

/// The verdict of a `QOSSetFlow` that returned `error` (none: it worked).
pub fn verdict(error: Option<u32>) -> Verdict {
    match error {
        None => Verdict::Set,
        Some(ERROR_ACCESS_DENIED) => Verdict::NotAdmin,
        Some(code) => Verdict::Failed(code),
    }
}

/// The registry key under `HKEY_LOCAL_MACHINE` that holds the PC's
/// Policy-based QoS rules, one subkey each: both the local group policy
/// editor and `New-NetQosPolicy` write there, and `Get-NetQosPolicy` lists
/// them from it (dstack #256).
pub const POLICY_KEY: &str = r"SOFTWARE\Policies\Microsoft\Windows\QoS";

/// One value of a QoS policy's registry key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyValue {
    /// A string (REG_SZ).
    Text(String),
    /// A number (REG_DWORD).
    Number(u32),
}

/// One QoS policy as read from the registry: its key's name and its
/// string and DWORD values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Policy {
    /// The policy's name (its key).
    pub name: String,
    /// Its values, by name.
    pub values: Vec<(String, PolicyValue)>,
}

/// The name of the first policy in `policies` that marks this program's
/// UDP audio DSCP 46: its application is `exe` (this program's path), its
/// DSCP 46, its protocol any or UDP, and no other condition narrows it
/// (a port, an address, a network profile: such a policy may miss the
/// Dante flows, so it does not count and the warning stays).
///
/// The `New-NetQosPolicy` form (Version 2.0) writes `AppName`, `DSCP` and
/// `Protocol` (DWORDs but the name; protocol 0 none, 1 TCP, 2 UDP,
/// 3 both); the group policy editor's form (Version 1.0) writes
/// `Application Name`, `DSCP Value` and `Protocol` (`*`, `TCP`, `UDP`) as
/// text, with `*` for a condition it does not use. A policy for all
/// programs (no application, or `*`) is not counted: the warning errs
/// toward telling.
pub fn marking_policy<'a>(policies: &'a [Policy], exe: &str) -> Option<&'a str> {
    policies
        .iter()
        .find(|p| {
            p.text(&["AppName", "Application Name"])
                .is_some_and(|app| names_exe(app, exe))
                && p.number(&["DSCP", "DSCP Value"]) == Some(u32::from(DSCP_EF))
                && covers_udp(p.value(&["Protocol"]))
                && !p.values.iter().any(|(k, v)| narrows(k, v))
        })
        .map(|p| p.name.as_str())
}

impl Policy {
    /// The first of the values `names` the policy has.
    fn value(&self, names: &[&str]) -> Option<&PolicyValue> {
        names
            .iter()
            .find_map(|n| self.values.iter().find(|(k, _)| k == n).map(|(_, v)| v))
    }

    /// That value as text.
    fn text(&self, names: &[&str]) -> Option<&str> {
        match self.value(names)? {
            PolicyValue::Text(s) => Some(s),
            PolicyValue::Number(_) => None,
        }
    }

    /// That value as a number (a DWORD, or text holding one).
    fn number(&self, names: &[&str]) -> Option<u32> {
        match self.value(names)? {
            PolicyValue::Number(n) => Some(*n),
            PolicyValue::Text(s) => s.trim().parse().ok(),
        }
    }
}

/// Whether a policy's application `app` names `exe`: a full path the
/// whole path, a bare name the file name; Windows' names ignore case.
fn names_exe(app: &str, exe: &str) -> bool {
    let app = app.trim();
    if app.contains(['\\', '/']) {
        app.eq_ignore_ascii_case(exe)
    } else {
        exe.rsplit(['\\', '/'])
            .next()
            .is_some_and(|file| file.eq_ignore_ascii_case(app))
    }
}

/// The values of a policy that never narrow which traffic it marks: its
/// form, its order, its throttle, and what [`marking_policy`] checks.
const NEUTRAL_VALUES: [&str; 9] = [
    "Version",
    "Precedence",
    "Throttle Rate",
    "ThrottleRate",
    "AppName",
    "Application Name",
    "DSCP",
    "DSCP Value",
    "Protocol",
];

/// `New-NetQosPolicy`'s `NetProfile` for every network profile (domain,
/// private, public).
const ALL_PROFILES: u32 = 7;

/// Whether the policy value `name` = `value` narrows the traffic it marks
/// below "this program's UDP": a condition (a port, an address, a URL)
/// other than the group policy editor's `*`, or a network profile other
/// than all of them. A value we do not know narrows, so the warning stays.
fn narrows(name: &str, value: &PolicyValue) -> bool {
    if NEUTRAL_VALUES.iter().any(|n| n.eq_ignore_ascii_case(name)) {
        return false;
    }
    match value {
        PolicyValue::Number(n) => !(name.eq_ignore_ascii_case("NetProfile") && *n == ALL_PROFILES),
        PolicyValue::Text(s) => {
            let s = s.trim();
            !(s.is_empty() || s == "*")
        }
    }
}

/// Whether a policy's protocol covers UDP: none set, `*` or UDP in text;
/// `New-NetQosPolicy`'s numbers 0 (none), 2 (UDP) and 3 (both).
fn covers_udp(protocol: Option<&PolicyValue>) -> bool {
    match protocol {
        None => true,
        Some(PolicyValue::Number(n)) => matches!(n, 0 | 2 | 3),
        Some(PolicyValue::Text(s)) => {
            let s = s.trim();
            s == "*" || s.eq_ignore_ascii_case("udp")
        }
    }
}

/// The info line that replaces the "unmarked" warning when `policy` (its
/// name) marks `what`; none: warn.
pub fn unmarked_note(what: &str, policy: Option<&str>) -> Option<String> {
    policy.map(|name| format!("{what} marked DSCP 46 by QoS policy '{name}'"))
}

/// The platform's half of [`Marks`]: the calls that mark a flow socket.
pub trait Marker: std::fmt::Debug {
    /// Whether marking became possible since the last call, after it was
    /// not when the device started: what was asked before marked nothing.
    fn reopened(&mut self) -> bool;

    /// Marks slot `slot`'s `socket` for `dest`; `None` only leaves the
    /// slot's previous destination.
    fn mark(&mut self, slot: usize, socket: &UdpSocket, dest: Option<SocketAddrV4>);
}

/// Everywhere but on Windows the socket was marked when it opened.
#[derive(Debug, Default)]
pub struct AtOpen;

impl Marker for AtOpen {
    fn reopened(&mut self) -> bool {
        false
    }

    fn mark(&mut self, _: usize, _: &UdpSocket, _: Option<SocketAddrV4>) {}
}

/// This platform's [`Marker`].
#[cfg(windows)]
pub type Platform = windows::Qos;
/// This platform's [`Marker`].
#[cfg(not(windows))]
pub type Platform = AtOpen;

/// The marks of the TX flow sockets, or of the resend endpoint's one: each
/// slot's destination as last marked, and the platform's QoS state.
#[derive(Debug)]
pub struct Marks<M = Platform> {
    marked: [Option<SocketAddrV4>; MAX_FLOWS],
    marker: M,
}

impl Default for Marks {
    fn default() -> Self {
        Self::new()
    }
}

impl Marks {
    /// No slot marked yet.
    pub fn new() -> Self {
        Self::with(Platform::default())
    }

    /// The marks of the resend endpoint's socket (dstack #753): no address
    /// marked yet.
    pub fn resend() -> Self {
        #[cfg(windows)]
        let marker = windows::Qos::new("the resends and their asks");
        #[cfg(not(windows))]
        let marker = AtOpen;
        Self::with(marker)
    }
}

impl<M: Marker> Marks<M> {
    /// No slot marked yet, the calls made through `marker`.
    pub fn with(marker: M) -> Self {
        Marks {
            marked: [None; MAX_FLOWS],
            marker,
        }
    }

    /// Each slot's destination as last marked.
    pub fn marked(&self) -> &[Option<SocketAddrV4>] {
        &self.marked
    }

    /// Follows the slots' destinations `dests`: a slot whose destination
    /// changed is marked for its new one, and every running flow is when
    /// marking became possible only now (dstack #643).
    pub fn follow(&mut self, sockets: &[UdpSocket], dests: &[Option<SocketAddrV4>]) {
        self.follow_with(|slot| sockets.get(slot), dests);
    }

    /// Follows the addresses `wanted` that the one `socket` sends to
    /// ([`kept_places`]).
    pub fn follow_one(
        &mut self,
        socket: &UdpSocket,
        wanted: impl Iterator<Item = SocketAddrV4> + Clone,
    ) {
        let places = kept_places(&self.marked, wanted);
        self.follow_with(|_| Some(socket), &places);
    }

    fn follow_with<'a>(
        &mut self,
        socket: impl Fn(usize) -> Option<&'a UdpSocket>,
        dests: &[Option<SocketAddrV4>],
    ) {
        if self.marker.reopened() {
            self.marked = [None; MAX_FLOWS];
        }
        for (slot, dest) in changes(&self.marked, dests) {
            if let Some(socket) = socket(slot) {
                self.marker.mark(slot, socket, dest);
            }
            self.marked[slot] = dest;
        }
    }
}

#[cfg(test)]
mod tests;
