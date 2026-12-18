// SPDX-License-Identifier: MIT OR Apache-2.0

//! The dstack devices on this PC.
//!
//! - [`own_addresses`] and [`local_devices`] (pure): the PC's IPv4
//!   addresses, and of the devices discovery lists the ones whose ARC
//!   record sits on one of them and names a local status port.
//! - [`plan`] (pure): which addresses need a discovery started, and which
//!   running ones are gone.
//! - [`remote`] (pure): a device anywhere on the network by name, and the
//!   own address that found it (a switch's receiver, dstack #210).
//! - [`Scanner`]: a [`Discovery`] per own address, kept in step with the
//!   PC's addresses on each [`Scanner::refresh`] (a tray started before the
//!   network is up finds it later), and the readings of every local device
//!   ([`read`]).
//! - [`to_hub`], [`hub_wanted`] (pure, dstack #612): on each address where
//!   the PC's mDNS hub (`dmdns`) serves this PC's devices
//!   ([`hub::linked`]), the discovery's lookups and group reads go through
//!   it too ([`dstack::announce::link::Link`], as a device's do), so no
//!   socket of dtray's own sends to or listens on port 5353 there, which
//!   the Dante leg's 5353 rule refuses to every program but the hub. Other
//!   addresses (a LAN, a VPN's) keep sockets of their own: the hub opens
//!   no daemon there for dtray.
//! - [`steps`] and [`retire`] (pure): what a refresh starts, stops and
//!   moves to the hub, and when a discovery a move replaced ends (once
//!   the new one lists every device it listed, or after a sweep's
//!   longest wait), so the PC's devices never drop out of the list while
//!   the new one's first answers come.
//!
//! Logs carry counts, never a name or an address.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Instant;

use dstack::announce::link::{self, Link, relay::Retry};
use dstack::announce::mdns::Heard;
use dstack::daemon::IfAddr;
use dstack::discover::{Device, Discovery, SWEEP, SWEEP_JITTER};
use tracing::{debug, info, warn};

use crate::{hub, probe};

/// A dstack device on this PC: its name, its local status port and its
/// ARC (the latency menu's reads and writes).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Local {
    pub name: String,
    pub port: u16,
    pub arc: SocketAddrV4,
}

/// The PC's own IPv4 addresses discovery listens on: every interface's
/// address but loopback (a Dante device never serves on it), each once.
pub fn own_addresses(ifs: &[IfAddr]) -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = ifs
        .iter()
        .map(|i| i.ip)
        .filter(|ip| !ip.is_loopback())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Of `found` (every discovery's list), the devices on this PC: an ARC
/// address in `own` and a status port ([`Device::status_port`],
/// `dstack_ctl`). Sorted by name, each once (a device two discoveries both
/// list).
pub fn local_devices(found: &[Device], own: &[Ipv4Addr]) -> Vec<Local> {
    let mut out: Vec<Local> = found
        .iter()
        .filter(|d| own.contains(d.arc.ip()))
        .filter_map(|d| {
            d.status_port().map(|port| Local {
                name: d.name.clone(),
                port,
                arc: d.arc,
            })
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The addresses of `own` with no discovery yet (to start), and the
/// running ones no longer in `own` (to stop).
pub fn plan(running: &[Ipv4Addr], own: &[Ipv4Addr]) -> (Vec<Ipv4Addr>, Vec<Ipv4Addr>) {
    let start = own
        .iter()
        .filter(|ip| !running.contains(ip))
        .copied()
        .collect();
    let stop = running
        .iter()
        .filter(|ip| !own.contains(ip))
        .copied()
        .collect();
    (start, stop)
}

/// A device anywhere on the network (dstack #210: a switch's receiver,
/// [`crate::switches`]): its ARC, and the PC's own address whose discovery
/// found it, which an exchange with it is sent from
/// ([`crate::arc::call_from`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Remote {
    pub from: Ipv4Addr,
    pub arc: SocketAddrV4,
}

/// The device named `name` (case aside, as Dante names compare) in
/// `found` (each own address with its discovery's list), from the first
/// address that lists it; the reason when none does.
pub fn remote(found: &[(Ipv4Addr, Vec<Device>)], name: &str) -> Result<Remote, String> {
    found
        .iter()
        .find_map(|(from, devices)| {
            devices
                .iter()
                .find(|d| d.name.eq_ignore_ascii_case(name))
                .map(|d| Remote {
                    from: *from,
                    arc: d.arc,
                })
        })
        .ok_or_else(|| format!("the device {name} is not found on the network"))
}

/// A device's reading: its name and its status line, or why there is none.
pub type Reading = (String, Result<String, String>);

/// The name dtray's links give the PC's mDNS hub (its log names it).
pub const LINK_APP: &str = "dtray";

/// Whether a discovery on sockets of its own (`linked` false) moves to the
/// PC's mDNS hub now that the hub serves devices on its address (`listed`,
/// dstack #612). A linked one stays linked: its link reconnects by itself,
/// and its lookups go out from a socket of its own while the link is down,
/// as a device's do.
pub fn to_hub(linked: bool, listed: bool) -> bool {
    listed && !linked
}

/// Whether the hub is worth reading for discoveries linked as `linked`
/// (one entry per address): none started yet, or one on sockets of its
/// own (a linked discovery needs no read).
pub fn hub_wanted(linked: &[bool]) -> bool {
    linked.is_empty() || linked.contains(&false)
}

/// What one refresh does (dstack #612): stop the discoveries of gone
/// addresses, start one on each new address (through the hub first where
/// the hub serves devices: `true`), and move to the hub each one on
/// sockets of its own whose address the hub now serves.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Steps {
    pub stop: Vec<Ipv4Addr>,
    pub start: Vec<(Ipv4Addr, bool)>,
    pub to_hub: Vec<Ipv4Addr>,
}

/// The [`Steps`] for discoveries `running` (each address with whether it
/// is linked to the hub), the PC's addresses `own` and the addresses the
/// hub serves devices on (`hub`).
pub fn steps(running: &[(Ipv4Addr, bool)], own: &[Ipv4Addr], hub: &[Ipv4Addr]) -> Steps {
    let ips: Vec<Ipv4Addr> = running.iter().map(|(ip, _)| *ip).collect();
    let (start, stop) = plan(&ips, own);
    Steps {
        to_hub: running
            .iter()
            .filter(|(ip, linked)| own.contains(ip) && to_hub(*linked, hub.contains(ip)))
            .map(|(ip, _)| *ip)
            .collect(),
        start: start
            .into_iter()
            .map(|ip| (ip, hub.contains(&ip)))
            .collect(),
        stop,
    }
}

/// The longest a discovery a move to the hub replaced stays: the new one
/// sweeps at its start, and again within [`SWEEP`] + [`SWEEP_JITTER`];
/// 5 s more for the answers.
pub const RETIRE_MAX_NS: u64 = (SWEEP.as_secs() + SWEEP_JITTER.as_secs() + 5) * 1_000_000_000;

/// Whether a discovery a move replaced, listing `old` (device names), ends
/// now: the new one lists every one of them (case aside, as Dante names
/// compare), or it has stayed `age_ns` of [`RETIRE_MAX_NS`].
pub fn retire(old: &[String], new: &[String], age_ns: u64) -> bool {
    age_ns >= RETIRE_MAX_NS
        || old
            .iter()
            .all(|o| new.iter().any(|n| n.eq_ignore_ascii_case(o)))
}

/// A discovery on one address and, when its lookups and group reads go
/// through the PC's mDNS hub, the link that keeps them there.
struct Running {
    discovery: Discovery,
    link: Option<Arc<Link>>,
}

impl Running {
    /// The names its discovery lists now.
    fn names(&self) -> Vec<String> {
        self.discovery
            .devices()
            .into_iter()
            .map(|d| d.name)
            .collect()
    }

    /// The discovery stopped, then its link dropped.
    fn end(self) {
        if let Err(e) = self.discovery.stop() {
            warn!(error = %e, "dtray: a discovery did not stop cleanly");
        }
        drop(self.link);
    }
}

/// Discovery on each of the PC's addresses (see the module).
#[derive(Default)]
pub struct Scanner {
    running: BTreeMap<Ipv4Addr, Running>,
    /// Each address's discovery a move to the hub replaced, and when: still
    /// listed until [`retire`] says it ends (the new one's list is empty at
    /// first).
    retiring: BTreeMap<Ipv4Addr, (Running, u64)>,
    /// Each address's tries to link to the hub (1 s, doubling, at most 60 s).
    tries: BTreeMap<Ipv4Addr, Retry>,
    /// The time base of the tries.
    origin: Option<Instant>,
    /// Refreshes so far, the one whose [`Scanner::refresh`] read the hub
    /// last, and the addresses it read ([`hub::linked`]).
    refreshes: u32,
    hub_read: Option<u32>,
    hub: Vec<Ipv4Addr>,
}

impl Scanner {
    /// A scanner with no discovery yet; [`Scanner::refresh`] starts them.
    pub fn new() -> Self {
        Self::default()
    }

    /// [`Scanner::refresh_with`] the addresses the PC's mDNS hub serves
    /// devices on, read from its status ([`hub::linked`]) at the first
    /// refresh and then every [`hub::EVERY_TICKS`] refreshes while a
    /// discovery is not on it.
    pub fn refresh(&mut self) -> Vec<String> {
        let linked: Vec<bool> = self.running.values().map(|r| r.link.is_some()).collect();
        if hub_wanted(&linked) && hub::due(self.hub_read, self.refreshes) {
            let status = hub::read_status(SocketAddr::V4(hub::STATUS_AT), hub::READ_WAIT);
            self.hub = hub::linked(&status);
            self.hub_read = Some(self.refreshes);
        }
        self.refreshes = self.refreshes.wrapping_add(1);
        let hub = std::mem::take(&mut self.hub);
        let failed = self.refresh_with(&hub);
        self.hub = hub;
        failed
    }

    /// Reads the PC's addresses, starts discovery on each new one and stops
    /// it on each gone one; on each address in `hub` (where the PC's mDNS
    /// hub serves devices, dstack #612) a discovery starts through it, and
    /// one on sockets of its own moves to it. The failures, as text: the
    /// interfaces could not be read, or a discovery did not start (tried
    /// again on the next refresh).
    pub fn refresh_with(&mut self, hub: &[Ipv4Addr]) -> Vec<String> {
        let now = self.now_ns();
        let ifs = match dstack::host::interfaces() {
            Ok(ifs) => ifs,
            Err(e) => {
                warn!(error = %e, "dtray: the interfaces could not be read");
                return vec![format!("the interfaces could not be read: {e}")];
            }
        };
        let own = own_addresses(&ifs);
        let running: Vec<(Ipv4Addr, bool)> = self
            .running
            .iter()
            .map(|(ip, r)| (*ip, r.link.is_some()))
            .collect();
        let steps = steps(&running, &own, hub);
        for ip in steps.stop {
            self.tries.remove(&ip);
            if let Some((r, _)) = self.retiring.remove(&ip) {
                r.end();
            }
            if let Some(r) = self.running.remove(&ip) {
                info!("dtray: an address went away; its discovery stops");
                r.end();
            }
        }
        let done: Vec<Ipv4Addr> = self
            .retiring
            .iter()
            .filter(|(ip, (old, since))| {
                let new = self.running.get(ip).map(Running::names).unwrap_or_default();
                retire(&old.names(), &new, now.saturating_sub(*since))
            })
            .map(|(ip, _)| *ip)
            .collect();
        for ip in done {
            if let Some((r, _)) = self.retiring.remove(&ip) {
                debug!("dtray: the discovery a move to the hub replaced ends");
                r.end();
            }
        }
        let mut failed = Vec::new();
        for (ip, through_hub) in steps.start {
            if let Some(r) = through_hub.then(|| self.link_on(ip, now)).flatten() {
                info!("dtray: discovery started on an address, through the PC's mDNS hub");
                self.running.insert(ip, r);
                continue;
            }
            match Discovery::start(ip) {
                Ok((d, _changes)) => {
                    info!("dtray: discovery started on an address");
                    self.running.insert(
                        ip,
                        Running {
                            discovery: d,
                            link: None,
                        },
                    );
                }
                Err(e) => {
                    warn!(error = %e, "dtray: discovery did not start on an address");
                    failed.push(format!("discovery did not start on an interface: {e}"));
                }
            }
        }
        for ip in steps.to_hub {
            if let Some(r) = self.link_on(ip, now) {
                info!("dtray: discovery on an address moved to the PC's mDNS hub");
                if let Some(old) = self.running.insert(ip, r)
                    && let Some((older, _)) = self.retiring.insert(ip, (old, now))
                {
                    older.end();
                }
            }
        }
        debug!(addresses = self.running.len(), "dtray: discovery running");
        failed
    }

    /// Nanoseconds since this scanner's first refresh (the time base of
    /// the tries and the retiring discoveries).
    fn now_ns(&mut self) -> u64 {
        u64::try_from(
            self.origin
                .get_or_insert_with(Instant::now)
                .elapsed()
                .as_nanos(),
        )
        .unwrap_or(u64::MAX)
    }

    /// A discovery on `ip` through the PC's mDNS hub, when a link may be
    /// tried now ([`Retry`]) and is made; a failed link is warned at the
    /// 1st, 2nd, 4th, ... failure in a row. It runs on the tray's thread: a
    /// hub that accepts but never welcomes holds it up to the link's
    /// connect and welcome waits (about 1.2 s) a try, the tries doubling to
    /// 60 s apart.
    fn link_on(&mut self, ip: Ipv4Addr, now: u64) -> Option<Running> {
        let tries = self.tries.entry(ip).or_default();
        if !tries.due(now) {
            return None;
        }
        let to = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, link::PORT));
        let made = Link::shared(ip, to, LINK_APP).and_then(|l| {
            Discovery::start_heard(ip, l.listen(Heard::All))
                .map(|(d, _changes)| (d, l))
                .map_err(|e| format!("discovery through the link did not start: {e}"))
        });
        match made {
            Ok((discovery, l)) => {
                tries.worked();
                Some(Running {
                    discovery,
                    link: Some(l),
                })
            }
            Err(why) => {
                let failures = tries.failed(now);
                if failures.is_power_of_two() {
                    warn!(
                        failures,
                        why, "dtray: no discovery through the PC's mDNS hub on an address"
                    );
                }
                None
            }
        }
    }

    /// The devices on this PC now (a discovery just moved to the hub
    /// still lists through the one it replaced).
    pub fn devices(&self) -> Vec<Local> {
        let own: Vec<Ipv4Addr> = self.running.keys().copied().collect();
        let found: Vec<Device> = self
            .running
            .values()
            .chain(self.retiring.values().map(|(r, _)| r))
            .flat_map(|r| r.discovery.devices())
            .collect();
        local_devices(&found, &own)
    }

    /// The device named `name` anywhere on the networks of the PC's
    /// addresses ([`remote`]), a discovery a move replaced included.
    pub fn remote(&self, name: &str) -> Result<Remote, String> {
        let found: Vec<(Ipv4Addr, Vec<Device>)> = self
            .running
            .iter()
            .chain(self.retiring.iter().map(|(ip, (r, _))| (ip, r)))
            .map(|(ip, r)| (*ip, r.discovery.devices()))
            .collect();
        remote(&found, name)
    }

    /// Every local device's status now ([`read`]), by name.
    pub fn readings(&self) -> Vec<Reading> {
        read(&self.devices())
    }
}

/// Each of `devices`' status now, asked as this program's client
/// ([`probe::status_as`], [`crate::client`]: dstack #321), by name, in
/// order.
pub fn read(devices: &[Local]) -> Vec<Reading> {
    devices
        .iter()
        .map(|d| {
            let r = probe::status_as(d.port, crate::client()).map_err(|e| e.to_string());
            (d.name.clone(), r)
        })
        .collect()
}

#[cfg(test)]
mod tests;
