// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The Dante leg's parent NIC, watched once a minute (dstack #425). A Dante
//! leg is often a VLAN on a NIC that also carries video: NDI on
//! resolume-pp's USB NIC delayed its Dante sends 6-9 ms behind each frame
//! burst (#425), program video on stream-pp's USB NIC dropped Dante RX
//! (#408). One NIC queue has no priority between them, so the case is the
//! other traffic on the NIC, which the leg's own counters never show.
//!
//! Once a minute the watch reads the counters of the leg and of its parent
//! NIC, takes the leg off the NIC (the rest is other traffic) and warns
//! ([`HEAVY`]) while the other traffic is over [`OTHER_BAR_BITS_PER_S`]
//! either way. It reads only counters the OS keeps anyway: never
//! `ethtool -S` (on r8152 each read is a USB control transfer on the same
//! NIC), and it changes no latency, timing or packet. A NIC whose driver
//! never fills the missed count it reads (r8152's sysfs `rx_missed_errors`
//! stays 0, dstack #408; [`MISSED_UNFILLED_BY`]) reads it as
//! [`Missed::Unknown`]: the line says `in_missed=unknown` and names the
//! driver (`nic_driver`), never 0.
//!
//! - [`judge`] (pure): two readings' rates, the other traffic and the NIC's
//!   drops in between.
//! - [`read_sys`] (Linux, a `/sys/class/net` root): the leg's parent is its
//!   one `lower_<nic>` entry (a VLAN); a leg with none, more than one, or a
//!   bridge (whose `lower_*` are its ports) is the NIC itself.
//! - [`parent_row_stacked`] and [`reading_stacked`] (pure): the same on
//!   Windows' interface table (`GetIfTable2`) and interface stack
//!   (`GetIfStackTable`), both read in `windows.rs`: the parent is the first
//!   physical row (hardware, a connector, not a filter) down the stack from
//!   the leg; without one, the physical row with the leg's MAC and another
//!   index ([`parent_row`]). A Realtek VLAN adapter has a MAC of its own
//!   (dstack #425, resolume-snv).
//! - [`LegWatch`]: the minute's look on the daemon's control tick
//!   ([`crate::daemon::media::Driver::tick`]), its log lines and the
//!   status's figures ([`Shown`]: `nic_other_in_mbit`, `nic_other_out_mbit`).
//!
//! A leg that is the NIC itself has no other traffic to tell apart: no
//! warning, and the status keys show the NIC's whole rate.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use tracing::{info, warn};

/// How often the watch looks, ns: the TX traffic watch's minute.
pub const EVERY_NS: u64 = crate::traffic::EVERY_NS;
/// Other traffic past this rate either way, bits per second, is warned
/// about (resolume-pp's NIC sent 209.5 Mbit/s of NDI beside 5.9 of Dante
/// in #425; stream-pp's carried ~570 in #408).
pub const OTHER_BAR_BITS_PER_S: u64 = 100_000_000;
/// The warning's message (consumers grep it: add fields, keep the text).
pub const HEAVY: &str = "the Dante leg's NIC carries other traffic in the last minute";
/// Where Linux lists its interfaces.
pub const SYS_NET: &str = "/sys/class/net";

/// Linux drivers that never fill sysfs `rx_missed_errors`: it stays 0
/// while the NIC misses packets (dstack #408, stream-pp 18.12.2026: r8152,
/// the USB RTL8156/8153, counts them only in `ethtool -S`'s `rx_missed`,
/// which this watch never reads).
pub const MISSED_UNFILLED_BY: &[&str] = &["r8152"];

/// Received packets the NIC missed or got in error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missed {
    /// The OS's count (Linux `rx_missed_errors`, Windows `InErrors`).
    Count(u64),
    /// Unknown: the NIC's `driver` never fills the count
    /// ([`MISSED_UNFILLED_BY`]), so its 0 means nothing.
    Unknown { driver: &'static str },
}

impl Default for Missed {
    fn default() -> Self {
        Missed::Count(0)
    }
}

impl Missed {
    /// The rise from `before`; unknown when either is; `None` when the
    /// count went back.
    fn since(self, before: Missed) -> Option<Missed> {
        match (self, before) {
            (Missed::Count(now), Missed::Count(then)) => now.checked_sub(then).map(Missed::Count),
            (Missed::Unknown { driver }, _) | (_, Missed::Unknown { driver }) => {
                Some(Missed::Unknown { driver })
            }
        }
    }

    /// The driver that leaves the count unknown; `None` for a count.
    pub fn unknown_by(self) -> Option<&'static str> {
        match self {
            Missed::Count(_) => None,
            Missed::Unknown { driver } => Some(driver),
        }
    }
}

/// The count, or `unknown` (the log line's `in_missed`).
impl std::fmt::Display for Missed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Missed::Count(n) => write!(f, "{n}"),
            Missed::Unknown { .. } => f.write_str("unknown"),
        }
    }
}

/// One interface's counters, as the OS keeps them since it came up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub in_bytes: u64,
    pub out_bytes: u64,
    pub in_packets: u64,
    /// Received packets the OS dropped (Linux `rx_dropped`, Windows
    /// `InDiscards`).
    pub in_dropped: u64,
    /// Received packets the NIC missed or got in error (Linux
    /// `rx_missed_errors`, unknown on a driver that never fills it;
    /// Windows `InErrors`).
    pub in_missed: Missed,
}

impl Counters {
    /// The rise from `before`; `None` when any counter went back (an
    /// interface reset, or a 32-bit counter's wrap).
    pub fn since(&self, before: &Counters) -> Option<Counters> {
        Some(Counters {
            in_bytes: self.in_bytes.checked_sub(before.in_bytes)?,
            out_bytes: self.out_bytes.checked_sub(before.out_bytes)?,
            in_packets: self.in_packets.checked_sub(before.in_packets)?,
            in_dropped: self.in_dropped.checked_sub(before.in_dropped)?,
            in_missed: self.in_missed.since(before.in_missed)?,
        })
    }
}

/// The leg and its parent NIC, by the OS's names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mapping {
    /// The interface holding the device's address.
    pub leg: String,
    /// Its parent NIC; `None`: the leg is the NIC itself.
    pub nic: Option<String>,
}

/// One look's counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    pub mapping: Mapping,
    pub leg: Counters,
    /// The parent NIC's; `None` when the leg is the NIC.
    pub nic: Option<Counters>,
}

/// A rate each way, bits per second.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rates {
    pub in_bits: u64,
    pub out_bits: u64,
}

/// One window's load on the leg's NIC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Load {
    /// The leg's own traffic (the Dante VLAN's).
    pub dante: Rates,
    /// The NIC's whole traffic (the leg's when it is the NIC).
    pub nic: Rates,
    /// The NIC's less the leg's; `None` when the leg is the NIC.
    pub other: Option<Rates>,
    /// Packets the NIC received, per second.
    pub nic_in_packets: u64,
    /// The NIC's dropped and missed received packets in the window (the
    /// leg's when it is the NIC); missed is unknown on a driver that never
    /// counts it ([`Missed::Unknown`]).
    pub in_dropped: u64,
    pub in_missed: Missed,
}

impl Load {
    /// Whether the other traffic is over [`OTHER_BAR_BITS_PER_S`] either
    /// way; never on a leg that is the NIC.
    pub fn heavy(&self) -> bool {
        self.other
            .is_some_and(|o| o.in_bits > OTHER_BAR_BITS_PER_S || o.out_bits > OTHER_BAR_BITS_PER_S)
    }

    /// What the status shows: the other traffic, or the NIC's whole rate
    /// when the leg is the NIC.
    pub fn shown(&self) -> Rates {
        self.other.unwrap_or(self.nic)
    }
}

/// `count` over `elapsed_ns`, per second (saturating).
fn per_s(count: u64, elapsed_ns: u64) -> u64 {
    let r = u128::from(count) * 1_000_000_000 / u128::from(elapsed_ns);
    u64::try_from(r).unwrap_or(u64::MAX)
}

/// The bits per second of a window's rise `d` over `elapsed_ns`.
fn rates(d: &Counters, elapsed_ns: u64) -> Rates {
    Rates {
        in_bits: per_s(d.in_bytes.saturating_mul(8), elapsed_ns),
        out_bits: per_s(d.out_bytes.saturating_mul(8), elapsed_ns),
    }
}

/// The load between `before` and `now`, `elapsed_ns` apart. `None` for no
/// time between, another mapping (the leg moved, or its NIC), or any
/// counter that went back (a reset or a wrap: the window starts again).
pub fn judge(before: &Reading, now: &Reading, elapsed_ns: u64) -> Option<Load> {
    if elapsed_ns == 0 || before.mapping != now.mapping {
        return None;
    }
    let leg = now.leg.since(&before.leg)?;
    let nic = match (&before.nic, &now.nic) {
        (Some(b), Some(n)) => Some(n.since(b)?),
        (None, None) => None,
        _ => return None,
    };
    let dante = rates(&leg, elapsed_ns);
    let whole = nic.unwrap_or(leg);
    let nic_rates = rates(&whole, elapsed_ns);
    let other = nic.map(|_| Rates {
        in_bits: nic_rates.in_bits.saturating_sub(dante.in_bits),
        out_bits: nic_rates.out_bits.saturating_sub(dante.out_bits),
    });
    Some(Load {
        dante,
        nic: nic_rates,
        other,
        nic_in_packets: per_s(whole.in_packets, elapsed_ns),
        in_dropped: whole.in_dropped,
        in_missed: whole.in_missed,
    })
}

/// Bits per second as Mbit/s, one decimal (cut, not rounded).
pub fn mbit(bits_per_s: u64) -> f64 {
    (bits_per_s / 100_000) as f64 / 10.0
}

/// The driver of the interface folder `dir` that never fills
/// `rx_missed_errors` ([`MISSED_UNFILLED_BY`]), read from its
/// `device/driver` symlink's last component (no `ethtool`); `None` for
/// another driver or none (a VLAN, a bridge, `lo`).
fn missed_unfilled_by(dir: &Path) -> Option<&'static str> {
    let link = std::fs::read_link(dir.join("device").join("driver")).ok()?;
    let name = link.file_name()?.to_str()?;
    MISSED_UNFILLED_BY.iter().copied().find(|d| *d == name)
}

/// The counters under `dir` (an interface's folder in [`SYS_NET`]);
/// `None` when one cannot be read. The missed count is unknown on a
/// driver that never fills it ([`missed_unfilled_by`]).
fn counters_at(dir: &Path) -> Option<Counters> {
    let stats = dir.join("statistics");
    let n = |f: &str| -> Option<u64> {
        std::fs::read_to_string(stats.join(f))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    let in_missed = match missed_unfilled_by(dir) {
        Some(driver) => Missed::Unknown { driver },
        None => Missed::Count(n("rx_missed_errors")?),
    };
    Some(Counters {
        in_bytes: n("rx_bytes")?,
        out_bytes: n("tx_bytes")?,
        in_packets: n("rx_packets")?,
        in_dropped: n("rx_dropped")?,
        in_missed,
    })
}

/// The parent NIC of the interface folder `dir`: its one `lower_<nic>`
/// entry. `None` (the leg is the NIC) for none, more than one, or a
/// bridge, whose `lower_*` entries are its ports.
fn parent_in(dir: &Path) -> Option<String> {
    if dir.join("bridge").exists() {
        return None;
    }
    let mut lowers = std::fs::read_dir(dir).ok()?.filter_map(|e| {
        let name = e.ok()?.file_name().into_string().ok()?;
        name.strip_prefix("lower_").map(str::to_string)
    });
    let first = lowers.next()?;
    lowers.next().is_none().then_some(first)
}

/// The leg `leg`'s reading under the interface root `root` (Linux:
/// [`SYS_NET`]; tests: a folder of their own); `None` when the leg's or
/// its parent's counters cannot be read.
pub fn read_sys(root: &Path, leg: &str) -> Option<Reading> {
    let leg_counters = counters_at(&root.join(leg))?;
    let nic = parent_in(&root.join(leg));
    let nic_counters = match &nic {
        Some(n) => Some(counters_at(&root.join(n))?),
        None => None,
    };
    Some(Reading {
        mapping: Mapping {
            leg: leg.to_string(),
            nic,
        },
        leg: leg_counters,
        nic: nic_counters,
    })
}

/// The reading of the leg holding `ip`; `None` when no interface holds it
/// or its counters cannot be read.
#[cfg(target_os = "linux")]
pub fn read(ip: std::net::Ipv4Addr) -> Option<Reading> {
    let ifaces: Vec<_> = if_addrs::get_if_addrs()
        .ok()?
        .into_iter()
        .map(|i| (i.name.clone(), i.ip()))
        .collect();
    let leg = crate::traffic::name_of(ip, &ifaces)?;
    read_sys(Path::new(SYS_NET), &leg)
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::read;

/// No reading on another OS.
#[cfg(not(any(target_os = "linux", windows)))]
pub fn read(_ip: std::net::Ipv4Addr) -> Option<Reading> {
    None
}

/// One row of Windows' interface table (`MIB_IF_ROW2`), as the parent
/// pick reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfRow {
    pub index: u32,
    /// Its alias ("Ethernet 4").
    pub name: String,
    pub mac: Vec<u8>,
    /// `HardwareInterface`.
    pub hardware: bool,
    /// `ConnectorPresent`: a physical adapter.
    pub connector: bool,
    /// `FilterInterface` (an NDIS filter's row: the NIC's MAC too).
    pub filter: bool,
    pub counters: Counters,
}

impl IfRow {
    /// A physical NIC's own row: hardware, a connector, not a filter.
    fn physical(&self) -> bool {
        self.hardware && self.connector && !self.filter
    }
}

/// The parent NIC of the leg at `leg_index` among `rows`: the physical row
/// with the leg's MAC and another index (the lowest such index). `None`
/// when the leg is itself physical (the leg is the NIC), has no MAC, or no
/// row matches. Another VLAN adapter on the same NIC shares the MAC but is
/// no physical row.
pub fn parent_row(rows: &[IfRow], leg_index: u32) -> Option<&IfRow> {
    let leg = rows.iter().find(|r| r.index == leg_index)?;
    if leg.physical() || leg.mac.is_empty() {
        return None;
    }
    rows.iter()
        .filter(|r| r.index != leg_index && r.physical() && r.mac == leg.mac)
        .min_by_key(|r| r.index)
}

/// The parent NIC of the leg at `leg_index`, down Windows' interface stack
/// (`stack`: `(higher, lower)` index pairs, `GetIfStackTable`): from the
/// leg one lower at a time to the first physical row. A Realtek VLAN
/// adapter has a MAC of its own (resolume-snv's Dante70, dstack #425), so
/// the MAC alone misses its NIC. When the walk ends on none (no stack, a
/// row with no lower or two, back at the leg), the MAC pick
/// ([`parent_row`]). `None` when the leg is itself physical or not there.
pub fn parent_row_stacked<'a>(
    rows: &'a [IfRow],
    stack: &[(u32, u32)],
    leg_index: u32,
) -> Option<&'a IfRow> {
    let leg = rows.iter().find(|r| r.index == leg_index)?;
    if leg.physical() {
        return None;
    }
    let mut at = leg_index;
    // Each step goes one row lower; a table with a cycle ends at its length.
    for _ in 0..stack.len() {
        let mut lowers = stack.iter().filter(|(h, _)| *h == at).map(|(_, l)| *l);
        let (Some(lower), None) = (lowers.next(), lowers.next()) else {
            break;
        };
        if lower == leg_index {
            break;
        }
        at = lower;
        if let Some(r) = rows.iter().find(|r| r.index == at && r.physical()) {
            return Some(r);
        }
    }
    parent_row(rows, leg_index)
}

/// The reading of the leg at `leg_index` among `rows`, its parent by the
/// MAC alone ([`parent_row`]); `None` when no row has that index.
pub fn reading_of(rows: &[IfRow], leg_index: u32) -> Option<Reading> {
    reading_stacked(rows, &[], leg_index)
}

/// The reading of the leg at `leg_index` among `rows`, its parent down
/// `stack` ([`parent_row_stacked`]); `None` when no row has that index.
pub fn reading_stacked(rows: &[IfRow], stack: &[(u32, u32)], leg_index: u32) -> Option<Reading> {
    let leg = rows.iter().find(|r| r.index == leg_index)?;
    let nic = parent_row_stacked(rows, stack, leg_index);
    Some(Reading {
        mapping: Mapping {
            leg: leg.name.clone(),
            nic: nic.map(|n| n.name.clone()),
        },
        leg: leg.counters,
        nic: nic.map(|n| n.counters),
    })
}

/// The last window's figures for the status (`nic_other_in_mbit`,
/// `nic_other_out_mbit`): written by the watch, read by the status. Both
/// ways in one atomic (tenths of Mbit/s, in the high half), so a read never
/// pairs one window's `in` with another's `out`.
#[derive(Debug)]
pub struct Shown(AtomicU64);

/// No window yet.
const NONE: u64 = u64::MAX;
/// Bits per second in a tenth of a Mbit/s.
const TENTH: u64 = 100_000;

impl Default for Shown {
    fn default() -> Self {
        Shown(AtomicU64::new(NONE))
    }
}

/// `bits_per_s` in tenths of Mbit/s, capped below the half's all-ones
/// (which only [`NONE`] holds).
fn tenths(bits_per_s: u64) -> u64 {
    (bits_per_s / TENTH).min(u64::from(u32::MAX - 1))
}

impl Shown {
    /// Shows `r` (to a tenth of a Mbit/s, cut).
    pub fn set(&self, r: Rates) {
        let packed = (tenths(r.in_bits) << 32) | tenths(r.out_bits);
        self.0.store(packed, Ordering::Relaxed);
    }

    /// Shows nothing (the leg could not be read).
    pub fn clear(&self) {
        self.0.store(NONE, Ordering::Relaxed);
    }

    /// The figures shown, to a tenth of a Mbit/s; `None` before the first
    /// window and while the leg cannot be read.
    pub fn get(&self) -> Option<Rates> {
        let packed = self.0.load(Ordering::Relaxed);
        (packed != NONE).then(|| Rates {
            in_bits: (packed >> 32) * TENTH,
            out_bits: (packed & u64::from(u32::MAX)) * TENTH,
        })
    }
}

/// The watch's memory: the last look's time and reading, and the mapping
/// last told.
#[derive(Debug, Default)]
pub struct LegWatch {
    at: Option<u64>,
    /// The last reading and its look's time.
    last: Option<(u64, Reading)>,
    /// `Some(None)`: told that the leg cannot be read.
    told: Option<Option<Mapping>>,
}

impl LegWatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a look at `now_ns` is due: the first one, or [`EVERY_NS`]
    /// after the last.
    pub fn due(&self, now_ns: u64) -> bool {
        self.at
            .is_none_or(|at| now_ns.saturating_sub(at) >= EVERY_NS)
    }

    /// At `now_ns`, when a look is due: reads the leg (`read`), tells its
    /// mapping at the first look and when it changes (INFO), and once a
    /// window closed shows its figures on `shown` and warns ([`HEAVY`])
    /// while the other traffic is heavy ([`Load::heavy`]). The window's
    /// load; `None` between looks, at the first, when the leg cannot be
    /// read (the figures cleared) and after a reset ([`judge`]).
    pub fn watch(
        &mut self,
        now_ns: u64,
        read: impl FnOnce() -> Option<Reading>,
        shown: &Shown,
    ) -> Option<Load> {
        if !self.due(now_ns) {
            return None;
        }
        self.at = Some(now_ns);
        let reading = read();
        self.tell(reading.as_ref().map(|r| &r.mapping));
        let Some(now) = reading else {
            self.last = None;
            shown.clear();
            return None;
        };
        let (then, before) = self.last.replace((now_ns, now.clone()))?;
        let load = judge(&before, &now, now_ns.saturating_sub(then))?;
        shown.set(load.shown());
        if load.heavy() {
            let other = load.other.unwrap_or_default();
            warn!(
                nic = now.mapping.nic.as_deref().unwrap_or_default(),
                other_in_mbit = mbit(other.in_bits),
                other_out_mbit = mbit(other.out_bits),
                dante_in_mbit = mbit(load.dante.in_bits),
                dante_out_mbit = mbit(load.dante.out_bits),
                nic_in_packets_per_s = load.nic_in_packets,
                in_dropped = load.in_dropped,
                in_missed = %load.in_missed,
                nic_driver = load.in_missed.unknown_by(),
                "{HEAVY}"
            );
        }
        Some(load)
    }

    /// The mapping's line, once per change: the leg and its NIC, the leg
    /// as the NIC, or a leg that cannot be read.
    fn tell(&mut self, mapping: Option<&Mapping>) {
        if self.told.as_ref().is_some_and(|t| t.as_ref() == mapping) {
            return;
        }
        self.told = Some(mapping.cloned());
        match mapping {
            Some(Mapping {
                leg,
                nic: Some(nic),
            }) => info!(
                leg = leg.as_str(),
                nic = nic.as_str(),
                "the Dante leg rides a NIC: its other traffic is watched once a minute"
            ),
            Some(Mapping { leg, nic: None }) => info!(
                leg = leg.as_str(),
                "the Dante leg is the NIC itself: no other traffic to tell apart, no warning (the status shows the NIC's rate)"
            ),
            None => {
                info!("the Dante leg's NIC counters cannot be read: its NIC load is not watched")
            }
        }
    }
}

#[cfg(test)]
mod tests;
