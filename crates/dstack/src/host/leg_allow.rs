// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Only approved programs on the Dante leg (dstack #629, owner 18.12.2026:
//! "no other than an approved app binds to the Dante VLAN").
//!
//! Windows Firewall cannot except programs run by the same user from a
//! Block rule (its only exception is a user or service SID), so this is a
//! set of WFP filters of our own, under Windows Firewall: in our sublayer
//! a Block (weight [`BLOCK_WEIGHT`]) on the leg and, per approved program,
//! a soft Permit (weight [`PERMIT_WEIGHT`]) keyed on its application id.
//! WFP evaluates every sublayer and a Block anywhere wins, so the port
//! rules of `dstack Dante leg` (#264) still hold for the approved programs,
//! and our Block refuses every other program whatever Windows Firewall
//! allows. Never a hard permit (`FWPM_FILTER_FLAG_CLEAR_ACTION_RIGHT`): it
//! would override those port Blocks.
//!
//! Where each Block keys (the trial of 18.12.2026 on a non-production PC,
//! `examples/wfp_spike.rs`, #629):
//! - a bind ([`Layer::BindV4`]): on the leg's address and only for a
//!   socket that named it; refused with WSAEACCES (10013). WFP matches a
//!   bind to 0.0.0.0 (every connect of a socket with no address of its
//!   own) against each local address, so a Block on the address alone cut
//!   the other programs from every network (resolume-snv, 22.12.2026).
//!   Windows flags a bind to the leg's address with port 0 the same way,
//!   so that one goes through and only its traffic is cut, by the Blocks
//!   below;
//! - a send ([`Layer::ConnectV4`]): on the leg's address, and again on its
//!   interface (a socket on 0.0.0.0 that sends by the leg); dropped
//!   silently (the program's send returns success);
//! - a receive ([`Layer::RecvV4`]): on the interface only, since a
//!   multicast datagram's local address is its group, so a Block on the
//!   address lets it through;
//! - the IPv6 layers the same (a dual-mode socket's IPv4 traffic is
//!   classified there, with the IPv4-mapped address).
//!
//! The Blocks name UDP and TCP only, so ICMP (a ping on the leg) and IGMP
//! (the joins Dante needs) are never ours to refuse.
//!
//! Pure: the approved list ([`parse_list`]), the filters ([`plan`]) and the
//! read-back comparison ([`compare`]); the WFP calls are `dleg`'s.

use std::collections::BTreeSet;
use std::net::Ipv4Addr;

/// Our WFP provider's key (`{629d57ac-0e1f-4c2a-9b3e-5d1a2f7c6290}`).
pub const PROVIDER: u128 = 0x629d_57ac_0e1f_4c2a_9b3e_5d1a_2f7c_6290;
/// Our sublayer's key (`{629d57ac-0e1f-4c2a-9b3e-5d1a2f7c6291}`).
pub const SUBLAYER: u128 = 0x629d_57ac_0e1f_4c2a_9b3e_5d1a_2f7c_6291;
/// Our sublayer's weight: the highest, as Mullvad's and WireGuard's.
pub const SUBLAYER_WEIGHT: u16 = u16::MAX;
/// A Block's weight in our sublayer: the lowest, so any Permit outranks it.
pub const BLOCK_WEIGHT: u8 = 0;
/// An approved program's Permit's weight in our sublayer.
pub const PERMIT_WEIGHT: u8 = 15;
/// The start of every filter's description: what [`compare`] reads back.
pub const TAG: &str = "dstack leg-allow:";

const _: () = assert!(PROVIDER != SUBLAYER);
const _: () = assert!(BLOCK_WEIGHT < PERMIT_WEIGHT);

/// A WFP layer a filter sits in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    /// `FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V4`: a bind.
    BindV4,
    /// `FWPM_LAYER_ALE_AUTH_CONNECT_V4`: a send or a connect.
    ConnectV4,
    /// `FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4`: a receive or an accept.
    RecvV4,
    /// `FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V6`.
    BindV6,
    /// `FWPM_LAYER_ALE_AUTH_CONNECT_V6`.
    ConnectV6,
    /// `FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V6`.
    RecvV6,
}

impl Layer {
    /// Every layer, in order.
    pub const ALL: [Layer; 6] = [
        Layer::BindV4,
        Layer::ConnectV4,
        Layer::RecvV4,
        Layer::BindV6,
        Layer::ConnectV6,
        Layer::RecvV6,
    ];

    /// The layer's word in a description.
    pub fn word(self) -> &'static str {
        match self {
            Layer::BindV4 => "bind_v4",
            Layer::ConnectV4 => "connect_v4",
            Layer::RecvV4 => "recv_v4",
            Layer::BindV6 => "bind_v6",
            Layer::ConnectV6 => "connect_v6",
            Layer::RecvV6 => "recv_v6",
        }
    }
}

/// What a Block keys on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum On {
    /// `FWPM_CONDITION_IP_LOCAL_ADDRESS`: the leg's address (on an IPv6
    /// layer its IPv4-mapped form, `::ffff:a.b.c.d`).
    Address(Ipv4Addr),
    /// The same address at a bind layer, for a socket that named it: no
    /// `FWP_CONDITION_FLAG_IS_WILDCARD_BIND` (a socket on 0.0.0.0 is the
    /// other layers' to refuse, on the leg only).
    Named(Ipv4Addr),
    /// `FWPM_CONDITION_IP_LOCAL_INTERFACE`: the leg's interface LUID.
    Interface(u64),
}

/// A filter's action: a Block on the leg, or an approved program's Permit
/// (its path, lower case as WFP's application ids are).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    Block(On),
    Permit(String),
}

/// One filter of the plan.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Filter {
    pub layer: Layer,
    pub action: Action,
}

impl Filter {
    /// Its description, unique in the plan: [`TAG`], the layer, the action
    /// and what it keys on. The glue writes it into the filter and reads it
    /// back for [`compare`].
    pub fn describe(&self) -> String {
        let what = match &self.action {
            Action::Block(On::Address(a)) => format!("block udp,tcp on address {a}"),
            Action::Block(On::Named(a)) => format!("block udp,tcp bound to {a} by name"),
            Action::Block(On::Interface(l)) => format!("block udp,tcp on interface {l}"),
            Action::Permit(p) => format!("permit {p}"),
        };
        format!("{TAG} {} {what}", self.layer.word())
    }

    /// The weight in our sublayer.
    pub fn weight(&self) -> u8 {
        match self.action {
            Action::Block(_) => BLOCK_WEIGHT,
            Action::Permit(_) => PERMIT_WEIGHT,
        }
    }
}

/// The Blocks a layer gets on the leg `ip` (interface `luid`): see the
/// module.
pub fn blocks(layer: Layer, ip: Ipv4Addr, luid: u64) -> Vec<On> {
    match layer {
        Layer::BindV4 | Layer::BindV6 => vec![On::Named(ip)],
        Layer::ConnectV4 => vec![On::Address(ip), On::Interface(luid)],
        Layer::RecvV4 | Layer::ConnectV6 | Layer::RecvV6 => vec![On::Interface(luid)],
    }
}

/// Every filter for the leg `ip` (interface `luid`) and the approved
/// `programs` (from [`parse_list`]): per layer its Blocks, then one Permit
/// per program, in order.
pub fn plan(ip: Ipv4Addr, luid: u64, programs: &[String]) -> Vec<Filter> {
    let mut out = Vec::new();
    for layer in Layer::ALL {
        for on in blocks(layer, ip, luid) {
            out.push(Filter {
                layer,
                action: Action::Block(on),
            });
        }
        for p in programs {
            out.push(Filter {
                layer,
                action: Action::Permit(p.clone()),
            });
        }
    }
    out
}

/// A PC's list: the programs approved on the leg, and the ones known on
/// the PC and refused there on purpose (the install's gate names every
/// other program it would cut, [`gate`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct List {
    pub approved: Vec<String>,
    pub refused: Vec<String>,
}

/// The list from a list file's text: one absolute Windows path to an
/// `.exe` per line (a drive letter or a `\\` share), approved; the same
/// with a leading `!`, refused on purpose. `#` starts a comment at a line's
/// start or after whitespace that follows the `.exe` (a `#` inside a path
/// stays: [`strip_comment`]); blank lines and a leading byte-order mark
/// (PowerShell 5.1's `-Encoding UTF8`) are skipped. Paths are lower-cased (WFP compares application ids so) and
/// each kept once. A list approving nothing, a relative path, a path that is
/// not an `.exe`, one with a character no Windows path holds, or one both
/// approved and refused is refused, naming the line.
pub fn parse_list(text: &str) -> Result<List, String> {
    let mut list = List::default();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (n, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        let at = n + 1;
        let (refuse, line) = match line.strip_prefix('!') {
            Some(rest) => (true, rest.trim()),
            None => (false, line),
        };
        let b = line.as_bytes();
        let drive = b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
        let share = line.starts_with("\\\\");
        if !drive && !share {
            return Err(format!("line {at}: not an absolute Windows path: {line}"));
        }
        if line
            .chars()
            .any(|c| matches!(c, '"' | '<' | '>' | '|' | '*' | '?'))
        {
            return Err(format!(
                "line {at}: a character no Windows path holds: {line}"
            ));
        }
        let lower = line.to_lowercase();
        if !lower.ends_with(".exe") {
            return Err(format!("line {at}: not a program (.exe): {line}"));
        }
        let (mine, other) = if refuse {
            (&mut list.refused, &list.approved)
        } else {
            (&mut list.approved, &list.refused)
        };
        if other.contains(&lower) {
            return Err(format!("line {at}: approved and refused both: {line}"));
        }
        if !mine.contains(&lower) {
            mine.push(lower);
        }
    }
    if list.approved.is_empty() {
        return Err("the list approves no program: the leg would carry nothing".to_string());
    }
    Ok(list)
}

/// A list line without its comment: all of it when the line starts with
/// `#`, the part before a `#` that follows whitespace after the `.exe`
/// (`C:\\x\\a.exe  # why`), else the line whole (`C:\\Tools #1\\a.exe`
/// is a path).
pub fn strip_comment(raw: &str) -> &str {
    if raw.trim_start().starts_with('#') {
        return "";
    }
    for (i, c) in raw.char_indices() {
        if c != '#' {
            continue;
        }
        let before = &raw[..i];
        if before.ends_with(char::is_whitespace)
            && before.trim_end().to_lowercase().ends_with(".exe")
        {
            return before;
        }
    }
    raw
}

/// One of our filters as read back: its description, whether WFP holds it
/// disabled (`FWPM_FILTER_FLAG_DISABLED`) and whether it is kept across
/// reboots (`FWPM_FILTER_FLAG_PERSISTENT`; a trial's are not).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    pub description: String,
    pub disabled: bool,
    pub persistent: bool,
}

/// The leg an install guards: its address and its interface's LUID. The
/// Blocks key on both, so a leg that got another address (resolume-snv,
/// 22.12.2026) is guarded only in part until the next install. A device
/// cannot read WFP's filters without elevation: the install writes the leg
/// down ([`cli::Os::record`]) and the device's check compares it with its
/// own ([`super::leg_filter::with_allow`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Leg {
    pub ip: Ipv4Addr,
    pub luid: u64,
}

impl std::fmt::Display for Leg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.ip, self.luid)
    }
}

impl Leg {
    /// The leg its text names; `None` for any other text.
    pub fn parse(text: &str) -> Option<Leg> {
        let mut words = text.split_whitespace();
        let leg = Leg {
            ip: words.next()?.parse().ok()?,
            luid: words.next()?.parse().ok()?,
        };
        words.next().is_none().then_some(leg)
    }

    /// What is wrong when the filters were installed for `was` and the leg
    /// is this one; `None` when they are the same.
    pub fn moved_from(self, was: Leg) -> Option<String> {
        (was != self).then(|| {
            format!(
                "dleg's approved-programs filter was installed for {} (interface {}), the leg is {} (interface {}): run `dleg install --ip {}` again",
                was.ip, was.luid, self.ip, self.luid, self.ip
            )
        })
    }
}

/// The leg written down (`text`), or why it cannot be read.
pub fn recorded_leg(text: &str) -> Result<Leg, String> {
    Leg::parse(text).ok_or_else(|| unreadable(&format!("'{}'", text.trim())))
}

/// The reason for a leg written down that cannot be read.
pub fn unreadable(why: &str) -> String {
    format!("the leg dleg installed for could not be read: {why}")
}

/// How many of `read` a running trial holds (not kept across reboots): a
/// trial of another dleg process, which an install would end unasked.
pub fn held_by_trial(read: &[Read]) -> usize {
    read.iter().filter(|r| !r.persistent).count()
}

/// The problems of `read` (our provider's filters on the PC) against the
/// `expected` plan, one line each, empty when they match: a filter missing,
/// one not ours to expect (a program no longer approved, the leg's address
/// or interface changed: run the install again), one held twice, one
/// disabled.
pub fn compare(expected: &[Filter], read: &[Read]) -> Vec<String> {
    let want: BTreeSet<String> = expected.iter().map(Filter::describe).collect();
    let mut seen = BTreeSet::new();
    let mut problems = Vec::new();
    for r in read {
        if !seen.insert(r.description.clone()) {
            problems.push(format!("held twice: {}", r.description));
        }
        if !want.contains(&r.description) {
            problems.push(format!(
                "not expected (run the install again): {}",
                r.description
            ));
        }
        if r.disabled {
            problems.push(format!("disabled: {}", r.description));
        }
    }
    for w in &want {
        if !seen.contains(w) {
            problems.push(format!("missing: {w}"));
        }
    }
    problems
}

/// Windows' own process (pid 4): its kernel sockets on the leg (NetBIOS,
/// SMB) are refused like any program's and never approved.
pub const SYSTEM_PID: u32 = 4;

/// A process with a TCP or UDP endpoint on the leg's address now: its
/// executable's full path, `None` when it cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    pub pid: u32,
    pub path: Option<String>,
}

/// The install's gate over the processes bound to the leg now: the ones
/// the filters would cut that the list does not name ([`Gate::unknown`]: the
/// install is refused) and the ones it refuses on purpose
/// ([`Gate::refused`]: cut, and said so). A process whose path cannot be
/// read is unknown (fail closed: it cannot be told approved); Windows' own
/// process ([`SYSTEM_PID`]) is never named, its kernel sockets have no
/// program to approve. Each process once, by pid, as `pid N <path>`.
pub fn gate(bound: &[Bound], list: &List) -> Gate {
    let mut seen = BTreeSet::new();
    let mut out = Gate::default();
    for b in bound {
        if b.pid == SYSTEM_PID || !seen.insert(b.pid) {
            continue;
        }
        let Some(p) = &b.path else {
            out.unknown
                .push(format!("pid {} (its path cannot be read)", b.pid));
            continue;
        };
        let lower = p.to_lowercase();
        if list.approved.contains(&lower) {
            continue;
        }
        let line = format!("pid {} {p}", b.pid);
        if list.refused.contains(&lower) {
            out.refused.push(line);
        } else {
            out.unknown.push(line);
        }
    }
    out
}

/// What [`gate`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gate {
    pub unknown: Vec<String>,
    pub refused: Vec<String>,
}

pub mod cli;
#[cfg(windows)]
pub mod windows;

#[cfg(test)]
mod tests;
