// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The Dante leg's filter, checked once a minute (dstack #609, the owner's
//! "not silently disabled", 15.12.2026), each OS by what it can tell:
//!
//! - **Linux, by what the filter does.** The device sends one empty
//!   datagram from its Dante address, out of its Dante interface, to a port
//!   that is no Dante port on a link-local group nobody uses
//!   ([`PROBE_TO`]). With the generic filter loaded (docs/two-networks.md:
//!   UDP out only to Dante's ports, or from an audio port) the output hook's drop fails the send
//!   with EPERM ([`std::io::ErrorKind::PermissionDenied`]); a send that goes
//!   out means the leg has no working filter. It needs no privilege (an app
//!   such as OBS runs as a user), costs one socket a minute and tests the
//!   behaviour, not a rule's text.
//! - **Windows, by the firewall's own store** ([`group`]): Windows Firewall
//!   drops a blocked outbound datagram silently (measured 15.12.2026:
//!   `sendto` returns success with a Block rule on the destination), so the
//!   probe cannot tell. The device reads the registry instead (no
//!   PowerShell, no CIM: `.claude/rules/windows-pcs.md`, #312): the group
//!   `dstack Dante leg` exactly as `tools/windows/dante-leg.ps1` installs
//!   it, on the device's Dante adapter, and every firewall profile on.
//!
//!   With it, the leg `dleg install` was given ([`with_allow`]): a leg that
//!   got another address since is no longer guarded as planned.
//!
//! Only a two-leg PC is checked ([`checks_leg`], [`Shown::set_checked`]): a
//! one-leg PC by decision (its Dante interface holds the default route:
//! FOH, mbc) has the mDNS cap only, and a test run on loopback has no leg.

use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use tracing::{info, warn};

use super::leg_allow::{Leg, recorded_leg, unreadable};

/// How often the filter is checked.
pub const EVERY_NS: u64 = crate::traffic::EVERY_NS;

/// Where the probe goes: a link-local group no Dante device or program of
/// ours uses, on the discard port (no Dante port: the filter must refuse).
pub const PROBE_TO: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 250), 9);

/// The warning while the leg has no working filter.
pub const OPEN: &str = "the Dante leg has no working filter, or one for another address \
                        (`why` names it; docs/two-networks.md, dstack #609, #629)";

/// What a probe's send says about the leg's filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The OS refused the send: the filter drops non-Dante traffic.
    Filtered,
    /// The datagram went out: no working filter on the leg.
    Open,
    /// The probe could not be made (the socket's setup or the send failed
    /// otherwise): not known.
    Unknown,
}

impl Verdict {
    /// The status word.
    pub fn word(self) -> &'static str {
        match self {
            Verdict::Filtered => "filtered",
            Verdict::Open => "open",
            Verdict::Unknown => "unknown",
        }
    }

    /// The verdict a status word names ([`Verdict::word`]); `None` for any
    /// other text (a reader of another device's record,
    /// [`crate::discover::Device::leg_filter`]).
    pub fn from_word(word: &str) -> Option<Verdict> {
        match word {
            "filtered" => Some(Verdict::Filtered),
            "open" => Some(Verdict::Open),
            "unknown" => Some(Verdict::Unknown),
            _ => None,
        }
    }
}

/// What a probe gave: the socket's setup (outer) and, once set up, the
/// send's result (inner).
pub type Probed = io::Result<io::Result<usize>>;

/// The verdict of a probe: only the send's refusal is a working filter; a
/// failed setup (a sandbox refusing the socket, the address gone) is not
/// known, never "filtered" (the review of #611).
pub fn verdict(probed: &Probed) -> Verdict {
    match probed {
        Ok(Ok(_)) => Verdict::Open,
        Ok(Err(e)) if e.kind() == io::ErrorKind::PermissionDenied => Verdict::Filtered,
        Ok(Err(_)) | Err(_) => Verdict::Unknown,
    }
}

/// One check of the leg's filter: the verdict and what it rests on (the
/// log's reason: the probe's outcome on Linux, the group's or a profile's
/// state on Windows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    pub verdict: Verdict,
    pub why: String,
    /// Whether this verdict is reported only once the next check agrees
    /// ([`FilterWatch::watch`]): a Windows store read across a change (a
    /// reinstall writes the new rules before it removes the old ones) can
    /// read `open` once. A Linux probe tests the behaviour: never.
    pub confirm: bool,
}

impl Look {
    pub fn new(verdict: Verdict, why: impl Into<String>) -> Self {
        Look {
            verdict,
            why: why.into(),
            confirm: false,
        }
    }

    /// This look, reported only once the next check agrees.
    pub fn confirmed_by_the_next(mut self) -> Self {
        self.confirm = true;
        self
    }

    /// The look of a Linux probe ([`verdict`]), its reason the send's
    /// outcome.
    pub fn of_probe(probed: &Probed) -> Self {
        let v = verdict(probed);
        let why = match probed {
            Ok(Ok(_)) => format!("a datagram to {PROBE_TO} (no Dante port) left the leg"),
            Ok(Err(e)) if v == Verdict::Filtered => {
                format!("a datagram to {PROBE_TO} (no Dante port) was refused ({e})")
            }
            Ok(Err(e)) => format!("the probe's send failed: {e}"),
            Err(e) => format!("the probe's socket could not be set up: {e}"),
        };
        Look::new(v, why)
    }
}

/// `look` (the firewall group's) with the approved-programs filter's side
/// (dstack #629): `recorded` is the leg `dleg install` wrote down, `now`
/// the leg as it is. Nothing written down (dleg is not on this PC, or an
/// older one) or the same leg: `look` alone. A leg that is another one now
/// reads `open`, one that cannot be read `unknown`; with a `look` that is
/// not `filtered` the worse verdict and both reasons. Reported once the
/// next check agrees, as every such read.
pub fn with_allow(look: Look, recorded: &Result<Option<String>, String>, now: Leg) -> Look {
    let (verdict, why) = match recorded {
        Ok(None) => return look,
        Err(e) => (Verdict::Unknown, unreadable(e)),
        Ok(Some(text)) => match recorded_leg(text) {
            Err(e) => (Verdict::Unknown, e),
            Ok(was) => match now.moved_from(was) {
                None => return look,
                Some(why) => (Verdict::Open, why),
            },
        },
    };
    let out = match look.verdict {
        Verdict::Filtered => Look::new(verdict, why),
        Verdict::Open => Look::new(Verdict::Open, format!("{}; {why}", look.why)),
        Verdict::Unknown => Look::new(verdict, format!("{}; {why}", look.why)),
    };
    out.confirmed_by_the_next()
}

/// Whether this OS's devices check their leg (Linux by the probe, Windows
/// by the firewall's store); another OS has no check.
pub const OS_CHECKS: bool = cfg!(any(target_os = "linux", windows));

/// Whether a device on `ip` whose Dante interface's default gateway is
/// `gateway` checks its leg's filter: a two-leg PC (no default route on
/// the Dante interface; a one-leg PC such as FOH or mbc, Dante and the LAN
/// on one adapter with the gateway, has the mDNS cap only and is never
/// `open`), not loopback, and on an OS with a check (`os_checks`,
/// [`OS_CHECKS`]).
pub fn checks_leg(gateway: Ipv4Addr, ip: Ipv4Addr, os_checks: bool) -> bool {
    os_checks && gateway.is_unspecified() && !ip.is_loopback()
}

/// The check of the leg holding `ip` on this OS: Linux probes ([`probe`]),
/// Windows reads the firewall's store ([`group::look`] on the adapter that
/// holds `ip`).
#[cfg(not(windows))]
pub fn check(ip: Ipv4Addr) -> Look {
    Look::of_probe(&probe(ip))
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::check;

pub mod group;
pub mod store;

/// One probe from `ip`: an empty datagram to [`PROBE_TO`], out of the
/// interface that holds `ip`, one hop.
pub fn probe(ip: Ipv4Addr) -> Probed {
    probe_to(ip, PROBE_TO)
}

/// [`probe`] to `to` (tests: a receiver of their own).
pub fn probe_to(ip: Ipv4Addr, to: SocketAddrV4) -> Probed {
    let s = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    s.bind(&SocketAddrV4::new(ip, 0).into())?;
    s.set_multicast_if_v4(&ip)?;
    s.set_multicast_ttl_v4(1)?;
    s.set_multicast_loop_v4(false)?;
    Ok(s.send_to(&[], &to.into()))
}

const NONE: u8 = 0;

/// The leg filter's state the status shows: whether it is checked here
/// (set at the start) and the last verdict.
#[derive(Debug, Default)]
pub struct Shown {
    checked: AtomicBool,
    last: AtomicU8,
}

impl Shown {
    /// Whether this device checks its leg's filter ([`checks_leg`]: a
    /// two-leg PC's device on Linux or Windows, not on loopback).
    pub fn set_checked(&self, checked: bool) {
        self.checked.store(checked, Ordering::Relaxed);
    }

    pub fn checked(&self) -> bool {
        self.checked.load(Ordering::Relaxed)
    }

    /// Shows `v` as the last verdict (the watch; a test of a reader, such
    /// as the daemon's announcement, sets it directly).
    pub(crate) fn set(&self, v: Verdict) {
        let code = match v {
            Verdict::Filtered => 1,
            Verdict::Open => 2,
            Verdict::Unknown => 3,
        };
        self.last.store(code, Ordering::Relaxed);
    }

    /// The last verdict, `None` before the first check or when not checked.
    pub fn last(&self) -> Option<Verdict> {
        match self.last.load(Ordering::Relaxed) {
            1 => Some(Verdict::Filtered),
            2 => Some(Verdict::Open),
            3 => Some(Verdict::Unknown),
            _ => None,
        }
    }

    fn clear(&self) {
        self.last.store(NONE, Ordering::Relaxed);
    }
}

/// The once-a-minute check of the leg's filter and its log.
#[derive(Debug, Default)]
pub struct FilterWatch {
    /// When the next check is due; `None` before the first look.
    next: Option<u64>,
    told: Option<Verdict>,
    /// A verdict to confirm ([`Look::confirm`]) read once and held back:
    /// reported when the next check reads it again.
    held: Option<Verdict>,
}

impl FilterWatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// A watch whose next check is due at once (tests: the next look
    /// probes).
    #[cfg(test)]
    pub(crate) fn armed() -> Self {
        FilterWatch {
            next: Some(0),
            told: None,
            held: None,
        }
    }

    /// The next look checks at once, the verdicts told and held kept
    /// (tests: a second check without a minute's wait).
    #[cfg(test)]
    pub(crate) fn rearm(&mut self) {
        self.next = Some(0);
    }

    /// Whether a check at `now_ns` is due: [`EVERY_NS`] after the last, the
    /// first one [`EVERY_NS`] after the watch's first look (a filter loaded
    /// after the device at boot is never reported open: the review of #611).
    fn due(&self, now_ns: u64) -> bool {
        self.next.is_some_and(|next| now_ns >= next)
    }

    /// At `now_ns`, when the device checks its leg ([`Shown::checked`]) and
    /// a check is due: checks (`check`, [`check`] in production), shows the
    /// verdict on `shown` and logs it when it changes: the first time and
    /// on a return an INFO, an open leg ([`OPEN`]) or a check that cannot
    /// be made a WARN, each with the look's reason. A look to confirm
    /// ([`Look::confirm`]) whose verdict differs from the one shown is held
    /// back once (an INFO, the status unchanged) and shown when the next
    /// check reads the same. The verdict; `None` when not due, not checked
    /// here or held.
    pub fn watch(
        &mut self,
        now_ns: u64,
        check: impl FnOnce() -> Look,
        shown: &Shown,
    ) -> Option<Verdict> {
        if !shown.checked() {
            // Checked again later, the watch starts over (armed a minute).
            *self = FilterWatch::new();
            shown.clear();
            return None;
        }
        if self.next.is_none() {
            self.next = Some(now_ns + EVERY_NS);
            return None;
        }
        if !self.due(now_ns) {
            return None;
        }
        self.next = Some(now_ns + EVERY_NS);
        let look = check();
        let v = look.verdict;
        if look.confirm && self.told != Some(v) && self.held != Some(v) {
            self.held = Some(v);
            info!(
                why = %look.why,
                verdict = v.word(),
                "the Dante leg's filter reads {} once: the next check (in a minute) must agree before it is reported",
                v.word()
            );
            return None;
        }
        self.held = None;
        shown.set(v);
        let before = self.told.replace(v);
        if before == Some(v) {
            return Some(v);
        }
        let why = &look.why;
        match v {
            Verdict::Open => warn!(why = %why, "{OPEN}"),
            Verdict::Unknown => warn!(error = %why, "the Dante leg's filter could not be checked"),
            Verdict::Filtered if before.is_none() => info!(
                how = %why,
                "the Dante leg's filter refuses non-Dante traffic (checked once a minute)"
            ),
            Verdict::Filtered => info!(how = %why, "the Dante leg's filter works again"),
        }
        Some(v)
    }
}

#[cfg(test)]
mod tests;
