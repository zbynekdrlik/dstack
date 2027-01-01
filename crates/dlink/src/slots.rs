// SPDX-License-Identifier: MIT OR Apache-2.0

//! A free set of control ports for a device sharing its PC's address with
//! other Dante devices (dasio, 10.11.2026: dsend on FOH stopped at "ARC on
//! UDP 4440: Only one usage of each socket address" beside dlisten on 4440
//! and band on 4441). Slot `k` is ARC `4440 + k`, CMC `8800 + k`, flows
//! `4455 + k` and process id `k`, the numbering the site's devices use; the
//! first slot whose three ports are free ([`binds_with`]) is taken.
//!
//! A port held by another program on the wildcard address is used too
//! (dstack #200): Audinate's ConMon service (Dante Controller, DVS) holds
//! 0.0.0.0:8700 and 0.0.0.0:8800 on a Windows PC. Windows lets a socket
//! bind the PC's address beside it and hands that socket the unicast to
//! the address first, so a device on 8800 took ConMon's CMC replies and
//! Dante Controller on the PC read no device. Each port is therefore tried
//! on the address and then on the wildcard address (no options, the probe
//! closed before the next): Windows refuses that second bind while a
//! wildcard socket holds the port, Linux while any socket does.
//!
//! A device keeps its slot beside its state file ([`kept_file`]) and takes
//! it again at the next start while it is free (dstack #713: after a
//! restart of a PC an app was there before the one fixed to slot 2, took
//! that slot, and the other had no device).

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::Duration;

use dstack::daemon::{IfAddr, pick_interface};

use crate::{Place, Ports};

/// How many slots are tried: ARC 4440-4454 never meets flows 4455 up.
pub const SLOTS: u16 = 15;

/// Slot `k`'s ports and process id.
pub fn slot(k: u16) -> (Ports, u16) {
    (
        Ports {
            arc: 4440 + k,
            cmc: 8800 + k,
            flows: 4455 + k,
        },
        k,
    )
}

/// The first of the [`SLOTS`] whose ports `free` says are free.
pub fn first_free(free: impl Fn(&Ports) -> bool) -> Option<(Ports, u16)> {
    (0..SLOTS).map(slot).find(|(p, _)| free(p))
}

/// Whether UDP `ports` are all free for a device on `ip` now
/// ([`binds_with`] on real sockets, which close again).
pub fn binds(ip: Ipv4Addr, ports: &Ports) -> bool {
    binds_with(ip, ports, |at| UdpSocket::bind(at).is_ok())
}

/// Whether `ports` are all free for a device on `ip`, `try_bind` saying
/// whether a UDP socket binds at an address and port now: each port binds
/// on `ip` (no other device of ours holds it) and on the wildcard address
/// (no other program holds it there, such as Audinate's ConMon; see the
/// module).
pub fn binds_with(ip: Ipv4Addr, ports: &Ports, try_bind: impl Fn(SocketAddrV4) -> bool) -> bool {
    [ports.arc, ports.cmc, ports.flows].iter().all(|&port| {
        try_bind(SocketAddrV4::new(ip, port))
            && try_bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port))
    })
}

/// Where a device whose state is in `state` keeps its slot: the file next
/// to it with `.slot` in place of its extension.
pub fn kept_file(state: &Path) -> PathBuf {
    state.with_extension("slot")
}

/// How often a kept slot that is taken is looked at, [`LOOK`] apart (3 s),
/// before the device moves: the run before may still be closing it.
const LOOKS: u32 = 16;
const LOOK: Duration = Duration::from_millis(200);

/// The slot of a device whose state is in `state`, `free` saying which
/// ports are free: the one it had last time once that is free within
/// [`LOOKS`] looks (`pause` between two), else the first free one, kept for
/// the next start.
fn pick_free(
    state: &Path,
    free: impl Fn(&Ports) -> bool,
    mut pause: impl FnMut(),
) -> Option<(Ports, u16)> {
    let file = kept_file(state);
    let last = kept(&file).unwrap_or_else(|e| {
        tracing::warn!("the device's kept control ports are not read: {e}");
        None
    });
    let same = last.map(slot).filter(|(p, _)| {
        (0..LOOKS).any(|n| {
            if n > 0 {
                pause();
            }
            free(p)
        })
    });
    let (p, k) = same.or_else(|| first_free(free))?;
    if last != Some(k) {
        if let Err(e) = keep(&file, k) {
            tracing::warn!(slot = k, "the device's control ports are not kept: {e}");
        }
        if let Some(last) = last {
            tracing::warn!(
                last,
                slot = k,
                "the device's control ports of last time are taken: it moves to others"
            );
        }
    }
    tracing::info!(
        arc = p.arc,
        cmc = p.cmc,
        flows = p.flows,
        process_id = k,
        same = last == Some(k),
        "the device's control ports: its set of last time, else the first free on its address"
    );
    Some((p, k))
}

/// The slot in `file`: `None` with no file yet, or one that says none (a
/// cut one).
fn kept(file: &Path) -> std::io::Result<Option<u16>> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(text.trim().parse().ok().filter(|&k| k < SLOTS)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Writes slot `k` into `file`, its folder made first: into a file beside
/// it, then renamed, so a failed write leaves the old one.
fn keep(file: &Path, k: u16) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let new = file.with_extension("slot.tmp");
    std::fs::write(&new, format!("{k}\n"))?;
    std::fs::rename(&new, file)
}

/// The ports and process id a device on `place` starts with: the ones
/// given (`--ports`, `--process-id`) when either is, else the slot it had
/// last time ([`kept_file`] of its state file `state`), or the first free
/// one ([`first_free`], [`binds`]) on the place's address; `None`s keep the
/// defaults (an interface that gives no one address, or no free slot: the
/// start then names the reason or the port).
pub fn pick(
    place: &Place,
    state: &Path,
    ports: Option<Ports>,
    id: Option<u16>,
) -> (Option<Ports>, Option<u16>) {
    if ports.is_some() || id.is_some() {
        return (ports, id);
    }
    let Some(ip) = address(place, dstack::host::interfaces) else {
        return (None, None);
    };
    pick_free(state, |p| binds(ip, p), || std::thread::sleep(LOOK)).unzip()
}

/// The address the slots are probed on for a device on `place`: a named
/// interface's one address, as the device's start picks it a moment later
/// (dstack #735: with the defaults instead, a device beside another one on
/// the interface had no ports). `None` for a name with no address, or with
/// several, and an interface list that cannot be read.
fn address(
    place: &Place,
    interfaces: impl FnOnce() -> std::io::Result<Vec<IfAddr>>,
) -> Option<Ipv4Addr> {
    match place {
        Place::Ip(ip) => Some(*ip),
        Place::Iface(_) => pick_interface(place, &interfaces().ok()?)
            .ok()
            .map(|at| at.ip),
    }
}

/// [`pick`] once `place` is there: `wait` (`dlink::wait_for_place` in the
/// apps) first, so the slots are probed on the address itself (dstack
/// #225: probed before an interface held it, every slot failed and the
/// device kept Dante's defaults beside another device of the PC). The
/// wait's error is the pick's.
pub fn pick_when_there(
    place: &Place,
    state: &Path,
    ports: Option<Ports>,
    id: Option<u16>,
    wait: impl FnOnce(&Place) -> Result<(), String>,
) -> Result<(Option<Ports>, Option<u16>), String> {
    wait(place)?;
    Ok(pick(place, state, ports, id))
}

#[cfg(test)]
mod tests;
