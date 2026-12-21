// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.
// Protocol facts (byte layouts, opcodes, behaviour) checked against
// inferno (https://github.com/teodly/inferno) as a reference; the code is
// our own.

//! Where a subscribed channel comes from: the transmitter's mDNS record of
//! that channel (`_netaudio-chan`), read into an [`Advertised`]: the
//! transmitter's flow-control address, the channel's id and the flow
//! formats it offers. Inferno reads these keys; we also read `rate`, so a
//! transmitter at another sample rate is never asked (it would refuse,
//! 0x0301).
//!
//! - [`Resolver`]: the manager's view, a lookup by device and channel name
//!   (case aside, as mDNS compares names); no lookup sends anything.
//! - [`Adverts`]: channel records kept by name, bounded at
//!   [`MAX_ADVERTS`].
//! - [`Own`]: our own device's channels, from the records it announces
//!   (a subscription to our own TX is resolved without the network).
//!
//! Another device's channel is asked by a direct query of its record
//! ([`super::instance`]); a device keeps no browse of a whole service
//! (dstack #141). A channel with no record is read through its device's
//! ARC ([`super::directory`], plan Task 9b: the band's Yamaha Dante cards
//! publish no `_netaudio-chan` record). The network listing
//! ([`crate::discover`]) keeps no standing browse either.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};

use mdns_sd::{ResolvedService, ServiceEvent};

use crate::announce::{CHAN_SERVICE, records};
use crate::daemon::host_of;
use crate::device::{DeviceConfig, DeviceState};

/// The most channel records kept (a band's network has hundreds; a flood
/// of invented ones stops here).
pub const MAX_ADVERTS: usize = 4096;

/// A transmitter's channel as its record offers it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Advertised {
    /// The transmitter's flow control (UDP 4455): where a request goes.
    pub control: SocketAddrV4,
    /// The channel's id in a flow request (from 1).
    pub tx_channel_id: u16,
    /// The most channel slots of one flow from it.
    pub nchan: u16,
    /// Bits per sample: 16, 24 or 32.
    pub bits: u32,
    pub rate: u32,
    /// Its flow control's start code (read, not used: inferno's client
    /// always sends 0x1102).
    pub dbcp1: u16,
    /// The least and most frames per packet it sends.
    pub fpp_min: u16,
    pub fpp_max: u16,
    /// The least latency a receiver may set, ns.
    pub latency_ns: u64,
}

/// Why a record was not read: the key, never its value or the record's
/// name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdvertError {
    #[error("the channel record has no {0}")]
    Missing(&'static str),
    #[error("the channel record's {0} is not valid")]
    Invalid(&'static str),
    #[error("the channel record has no IPv4 address")]
    NoAddress,
}

/// Reads a channel record's TXT (`get` gives a key's value) for the
/// transmitter whose flow control is `control`.
pub fn parse<'a>(
    get: impl Fn(&str) -> Option<&'a str>,
    control: SocketAddrV4,
) -> Result<Advertised, AdvertError> {
    let number = |key: &'static str| -> Result<u64, AdvertError> {
        let value = get(key).ok_or(AdvertError::Missing(key))?;
        int(value).ok_or(AdvertError::Invalid(key))
    };
    let within = |key: &'static str, low: u64, high: u64| -> Result<u64, AdvertError> {
        Some(number(key)?)
            .filter(|v| (low..=high).contains(v))
            .ok_or(AdvertError::Invalid(key))
    };
    let u16_max = u64::from(u16::MAX);
    let bits_key = if get("enc").is_some() { "enc" } else { "en" };
    let bits = number(bits_key).map_err(|e| match e {
        AdvertError::Missing(_) => AdvertError::Missing("enc"),
        other => other,
    })?;
    if ![16, 24, 32].contains(&bits) {
        return Err(AdvertError::Invalid(bits_key));
    }
    let fpp = get("fpp").ok_or(AdvertError::Missing("fpp"))?;
    let (most, least) = fpp
        .split_once(',')
        .and_then(|(m, l)| Some((int(m)?, int(l)?)))
        .filter(|&(m, l)| (1..=u16_max).contains(&m) && l <= u16_max)
        .ok_or(AdvertError::Invalid("fpp"))?;
    Ok(Advertised {
        control,
        tx_channel_id: within("id", 1, u16_max)? as u16,
        nchan: within("nchan", 1, u16_max)? as u16,
        bits: bits as u32,
        rate: within("rate", 1, u64::from(u32::MAX))? as u32,
        dbcp1: within("dbcp1", 0, u16_max)? as u16,
        fpp_min: least as u16,
        fpp_max: most as u16,
        latency_ns: number("latency_ns")?,
    })
}

/// A TXT number: decimal, or hex after `0x` (inferno's
/// `parse_int_from_dict`).
fn int(s: &str) -> Option<u64> {
    match s.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => s.parse().ok(),
    }
}

/// A resolved record's lowest IPv4 address (one interface's, as our daemon
/// listens on one).
pub fn lowest_ipv4(r: &ResolvedService) -> Option<Ipv4Addr> {
    r.get_addresses()
        .iter()
        .filter_map(|a| match a.to_ip_addr() {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        })
        .min()
}

/// A resolved record's name (case aside) and channel: its lowest IPv4
/// address ([`lowest_ipv4`]) and its port.
pub fn from_resolved(r: &ResolvedService) -> Result<(String, Advertised), AdvertError> {
    let ip = lowest_ipv4(r).ok_or(AdvertError::NoAddress)?;
    let advertised = parse(
        |key| r.get_property_val_str(key),
        SocketAddrV4::new(ip, r.get_port()),
    )?;
    Ok((r.get_fullname().to_ascii_lowercase(), advertised))
}

/// The record name of `channel` on `device`, as the records are kept (case
/// aside).
pub fn instance(device: &str, channel: &str) -> String {
    format!("{channel}@{device}.{CHAN_SERVICE}").to_ascii_lowercase()
}

/// The manager's lookups.
pub trait Resolver {
    /// The record of `tx_channel` on `tx_device`, if one is known now.
    fn lookup(&self, tx_device: &str, tx_channel: &str) -> Option<Advertised>;

    /// A multicast flow `tx_device` sends that carries `tx_channel` (its
    /// record `a`), as far as is known now (dstack #148). The default knows
    /// of none: a resolver that cannot list a transmitter's flows answers
    /// [`MulticastLookup::None`], and the channel gets a unicast flow.
    fn multicast(&self, tx_device: &str, tx_channel: &str, a: &Advertised) -> MulticastLookup {
        let _ = (tx_device, tx_channel, a);
        MulticastLookup::None
    }

    /// The resend port of `tx_device` (dstack #524, the first check) when
    /// its `_netaudio-arc` record, fresh now, carries
    /// [`crate::announce::VERSION_KEY`] and lists `src` (the flow's source
    /// address): its slot's ([`crate::device::ports::resend_port`]).
    /// `None` otherwise (Dante hardware, no record yet). The manager asks
    /// it at every tick for each flow of a device that asks for resends;
    /// the default knows of none.
    fn resend_port(&self, tx_device: &str, src: Ipv4Addr) -> Option<u16> {
        let _ = (tx_device, src);
        None
    }
}

/// A transmitter's multicast flow that carries a channel: where it is sent
/// and its format, as the transmitter lists it (`crate::arc::flows`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Multicast {
    /// The group and port.
    pub group: SocketAddrV4,
    /// The TX channel id of each of its channel slots.
    pub channels: Vec<u16>,
    pub fpp: u16,
    pub bits: u32,
    /// The transmitter's TX flow slots not in use, as its flow list states
    /// them (dstack #297: our own unicast flow takes only a free one);
    /// `None` when the list names no slot count (an ARC 2.7 list).
    pub free_slots: Option<u16>,
}

/// What is known of a channel's multicast flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MulticastLookup {
    /// Its transmitter's flows are being read: ask again (no unicast flow
    /// is asked for meanwhile, so none takes a transmitter's last slot).
    Unknown,
    /// None carries the channel (or its flows cannot be read).
    None,
    Found(Multicast),
}

/// Our own records first, then the second resolver's.
impl<A: Resolver, B: Resolver> Resolver for (A, B) {
    fn lookup(&self, tx_device: &str, tx_channel: &str) -> Option<Advertised> {
        self.0
            .lookup(tx_device, tx_channel)
            .or_else(|| self.1.lookup(tx_device, tx_channel))
    }

    /// The resolver that has the channel's record answers.
    fn multicast(&self, tx_device: &str, tx_channel: &str, a: &Advertised) -> MulticastLookup {
        if self.0.lookup(tx_device, tx_channel).is_some() {
            self.0.multicast(tx_device, tx_channel, a)
        } else {
            self.1.multicast(tx_device, tx_channel, a)
        }
    }

    /// The first that knows one.
    fn resend_port(&self, tx_device: &str, src: Ipv4Addr) -> Option<u16> {
        self.0
            .resend_port(tx_device, src)
            .or_else(|| self.1.resend_port(tx_device, src))
    }
}

/// What one browse event did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Applied {
    /// A record kept (new or newer).
    Resolved,
    /// A record gone.
    Removed,
    /// Nothing changed: another service, a record that does not read, a new
    /// record past [`MAX_ADVERTS`], or an event of the search itself.
    Ignored,
}

/// The channel records known, by name (case aside).
#[derive(Debug, Default)]
pub struct Adverts {
    map: HashMap<String, Advertised>,
}

impl Adverts {
    /// Keeps what a browse event says.
    pub fn apply(&mut self, ev: &ServiceEvent) -> Applied {
        match ev {
            ServiceEvent::ServiceResolved(r) if r.ty_domain == CHAN_SERVICE => {
                let Ok((name, a)) = from_resolved(r) else {
                    return Applied::Ignored;
                };
                if self.map.len() >= MAX_ADVERTS && !self.map.contains_key(&name) {
                    return Applied::Ignored;
                }
                self.map.insert(name, a);
                Applied::Resolved
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                if self.map.remove(&fullname.to_ascii_lowercase()).is_none() {
                    return Applied::Ignored;
                }
                Applied::Removed
            }
            _ => Applied::Ignored,
        }
    }

    /// The record of `channel` on `device`.
    pub fn get(&self, device: &str, channel: &str) -> Option<Advertised> {
        self.map.get(&instance(device, channel)).copied()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

impl Resolver for Adverts {
    fn lookup(&self, tx_device: &str, tx_channel: &str) -> Option<Advertised> {
        self.get(tx_device, tx_channel)
    }
}

/// Our own device's channels, read from the records it announces at `ip`
/// (built again after a rename).
#[derive(Debug, Default)]
pub struct Own(Adverts);

impl Own {
    pub fn new(state: &DeviceState, cfg: &DeviceConfig, ip: Ipv4Addr) -> Self {
        let mut adverts = Adverts::default();
        for rec in records(state, cfg, &host_of(&state.name), ip)
            .iter()
            .filter(|r| r.service == CHAN_SERVICE)
        {
            if let Ok(info) = rec.info() {
                adverts.apply(&ServiceEvent::ServiceResolved(Box::new(
                    info.as_resolved_service(),
                )));
            }
        }
        Own(adverts)
    }
}

impl Resolver for Own {
    fn lookup(&self, tx_device: &str, tx_channel: &str) -> Option<Advertised> {
        self.0.get(tx_device, tx_channel)
    }
}

#[cfg(test)]
mod tests;
