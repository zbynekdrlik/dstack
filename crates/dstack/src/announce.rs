// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.
// Protocol facts (byte layouts, opcodes, behaviour) checked against
// inferno (https://github.com/teodly/inferno) as a reference; the code is
// our own.

//! The device's mDNS records, as Dante Controller browses for them:
//!
//! - `_netaudio-arc._udp` on 4440 and `_netaudio-cmc._udp` on 8800, both
//!   named by the device;
//! - `_netaudio-dbc._udp` on the flow-control port, named by the device,
//!   with no TXT (DVS sends its flow requests to the port it names);
//! - one `_netaudio-chan._udp` per TX channel on the flow-control port
//!   4455, named `<channel>@<device>` by its default name and marked
//!   `default`, and one more by its current name while the two differ (a
//!   subscription made by either name still finds the channel).
//!
//! [`records`] is pure: the full set for a device. [`Announcer`] hands it to
//! the mDNS daemon, withdrawing the records that are gone before it
//! registers the new ones and sending nothing that did not change.
//!
//! The daemon answers and announces only (dstack #319,
//! `vendor/mdns-sd/DSTACK.md`): it has no browse, so it never refreshes
//! what it hears. It registers our records:
//!
//! ```no_run
//! let daemon = mdns_sd::ServiceDaemon::new().unwrap();
//! let info = mdns_sd::ServiceInfo::new(
//!     "_x._udp.local.", "a", "a.local.", "192.0.2.1", 4440, None,
//! );
//! daemon.register(info.unwrap()).unwrap();
//! ```
//!
//! and no build can browse with it (each of these fails to compile; its one
//! question, `ServiceDaemon::ask`, is the hearing watch's, `mdns::deaf`):
//!
//! ```compile_fail
//! mdns_sd::ServiceDaemon::new().unwrap().browse("_x._udp.local.");
//! ```
//! ```compile_fail
//! mdns_sd::ServiceDaemon::new().unwrap().browse_cache("_x._udp.local.");
//! ```
//! ```compile_fail
//! mdns_sd::ServiceDaemon::new().unwrap().resolve_hostname("a.local.", None);
//! ```
//! ```compile_fail
//! let d = mdns_sd::ServiceDaemon::new().unwrap();
//! d.verify("a._x._udp.local.".into(), std::time::Duration::from_secs(10));
//! ```

use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mdns_sd::{ServiceDaemon, ServiceInfo, TxtProperty};

use crate::arc::{MAX_CHANNELS_IN_FLOW, PCM_TYPE};
use crate::cmc::device_id;
use crate::device::{DeviceConfig, DeviceState};
pub use crate::subscribe::directory::DBC_SERVICE;
pub use states::{
    LEG_FILTER_KEY, MDNS_KEY, OLD_CLIENT_KEY, RESEND_KEY, States, UNHEARD_KEY, with_old_client,
    with_states,
};

pub const ARC_SERVICE: &str = "_netaudio-arc._udp.local.";
pub const CMC_SERVICE: &str = "_netaudio-cmc._udp.local.";
pub const CHAN_SERVICE: &str = "_netaudio-chan._udp.local.";
/// Dante's flow-control port, where a receiver asks a transmitter for a
/// flow (inferno's `flows_control.rs`); the channel records point at it.
/// Phase A does not serve it.
pub const FLOWS_PORT: u16 = 4455;
/// The Dante model id inferno advertises (`model=`).
pub const MODEL_ID: &str = "_000000000000000b";
/// Frames per packet a channel offers, most and least (inferno's
/// `FPP_MAX_ADVERTISED` and `FPP_MIN`).
pub const FPP_MAX: u16 = 32;
pub const FPP_MIN: u16 = 2;

/// One mDNS service of the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceRecord {
    /// The service type, e.g. [`CHAN_SERVICE`].
    pub service: &'static str,
    /// The instance name: the device's, or `<channel>@<device>`.
    pub instance: String,
    /// The host the SRV record points at, ending in `.local.`.
    pub host: String,
    /// The host's address (its A record).
    pub ip: Ipv4Addr,
    pub port: u16,
    /// The TXT strings in their order: `key=value`, a bare `key`, or empty.
    pub txt: Vec<String>,
}

impl ServiceRecord {
    /// The record as mdns-sd sends it. Pure: no socket is touched.
    pub fn info(&self) -> Result<ServiceInfo, mdns_sd::Error> {
        let properties: Vec<TxtProperty> = self
            .txt
            .iter()
            .map(|entry| match entry.split_once('=') {
                Some((key, value)) => TxtProperty::from((key, value)),
                None => TxtProperty::from(entry.as_str()),
            })
            .collect();
        ServiceInfo::new(
            self.service,
            &self.instance,
            &self.host,
            IpAddr::V4(self.ip),
            self.port,
            properties,
        )
    }
}

/// The ARC record's TXT key that names a dstack device's local status
/// endpoint ([`crate::ctl::local`]): `dstack_ctl=<port>` on 127.0.0.1. Only
/// our devices carry it, so a reader on the PC (dtray, #104) tells them
/// from other Dante devices.
pub const STATUS_PORT_KEY: &str = "dstack_ctl";

/// The ARC record's TXT key with the stack's version (`dstack_vers=0.6.84`),
/// since v0.6.84 (dstack #190): a controller tells our devices, and how old
/// they are, from it ([`crate::discover::Device::states_flow_slots`]).
pub const VERSION_KEY: &str = "dstack_vers";

/// Adds the local status endpoint's `port` to the ARC record of `recs`.
pub fn with_status_port(recs: &mut [ServiceRecord], port: u16) {
    for r in recs.iter_mut().filter(|r| r.service == ARC_SERVICE) {
        r.txt.push(format!("{STATUS_PORT_KEY}={port}"));
    }
}

/// Every record of the device with `state`'s names, its SRV records
/// pointing at `host` (e.g. `<device>.local.`) at `ip`.
pub fn records(
    state: &DeviceState,
    cfg: &DeviceConfig,
    host: &str,
    ip: Ipv4Addr,
) -> Vec<ServiceRecord> {
    let record = |service, instance: String, port, txt: Vec<String>| ServiceRecord {
        service,
        instance,
        host: host.to_string(),
        ip,
        port,
        txt,
    };
    let mf = format!("mf={}", cfg.manufacturer);
    let model = format!("model={MODEL_ID}");
    let arc_txt = vec![
        format!("arcp_vers={}", crate::arc::ARCP_VERSION),
        "arcp_min=0.2.4".to_string(),
        format!("router_vers={}", crate::arc::ROUTER_VERSION),
        format!("router_info={}", cfg.model),
        mf.clone(),
        model.clone(),
        format!("{VERSION_KEY}={}", env!("CARGO_PKG_VERSION")),
    ];
    let cmc_txt = vec![
        format!("id={}", hex(&device_id(ip, cfg.process_id))),
        format!("process={}", cfg.process_id),
        "cmcp_vers=1.2.0".to_string(),
        "cmcp_min=1.0.0".to_string(),
        "server_vers=4.0.2".to_string(),
        "channels=0x6000004d".to_string(),
        mf,
        model,
        // Two empty entries last: the record as Dante Controller accepts it
        // (seen from DC-tested devices), kept byte for byte.
        String::new(),
        String::new(),
    ];
    let mut out = vec![
        record(ARC_SERVICE, state.name.clone(), cfg.arc_port, arc_txt),
        record(CMC_SERVICE, state.name.clone(), cfg.cmc_port, cmc_txt),
    ];
    let nchan = MAX_CHANNELS_IN_FLOW.min(u16::try_from(cfg.tx.len()).unwrap_or(u16::MAX));
    // Each TX channel is announced under its default name, marked
    // `default`, and under its current name too when that differs (mDNS
    // names compare without case, so a case-only rename is one record).
    let names: Vec<(usize, &str, bool)> = cfg
        .tx
        .iter()
        .zip(&state.tx)
        .enumerate()
        .flat_map(|(i, (default, now))| {
            let renamed = !now.eq_ignore_ascii_case(default);
            std::iter::once((i, default.as_str(), true)).chain(renamed.then_some((
                i,
                now.as_str(),
                false,
            )))
        })
        .collect();
    for (i, channel, is_default) in names {
        let base = [
            "txtvers=2".to_string(),
            "dbcp1=0x1102".to_string(),
            "dbcp=0x1004".to_string(),
            format!("id={}", i + 1),
            format!("rate={}", cfg.sample_rate),
            format!("pcm={} {PCM_TYPE:x}", cfg.encoding / 8),
            format!("enc={}", cfg.encoding),
            format!("en={}", cfg.encoding),
            format!("latency_ns={}", cfg.advertised_latency_ns()),
            format!("fpp={},{FPP_MIN}", cfg.tx_fpp_max),
            format!("nchan={nchan}"),
        ];
        let txt = base
            .into_iter()
            .chain(is_default.then(|| "default".to_string()))
            .collect();
        out.push(record(
            CHAN_SERVICE,
            format!("{channel}@{}", state.name),
            cfg.flows_port,
            txt,
        ));
    }
    // The flow-control service, on the port our chan records name: a
    // receiver such as DVS sends its flow requests where this record says,
    // and to 4455 without it (FOH 3.11.2026). Empty TXT, as every Dante
    // device on the site.
    out.push(record(
        DBC_SERVICE,
        state.name.clone(),
        cfg.flows_port,
        Vec::new(),
    ));
    out
}

/// Lower-case hex, two digits a byte.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Where records go: the mDNS daemon, the PC's mDNS hub through a link
/// ([`link::Link`], dstack #612), or a test's log of the calls. A record
/// comes as ours (`rec`) and as mdns-sd's (`info`, built from it and
/// checked once by the [`Announcer`]): the daemon takes the latter, the
/// link sends the former.
pub trait Registry {
    fn register(&self, rec: &ServiceRecord, info: ServiceInfo) -> Result<(), mdns_sd::Error>;
    fn unregister(&self, fullname: &str) -> Result<(), mdns_sd::Error>;

    /// Where this registry's records move to from now on, once
    /// ([`Announcer::follow`]); `None` while they stay (dstack #612: a
    /// device whose PC's mDNS hub came up after it).
    fn next(&self) -> Option<Self>
    where
        Self: Sized,
    {
        None
    }

    /// Left for its [`Registry::next`], its records withdrawn: returns once
    /// their goodbyes are out (bounded), so no two answerers of one name
    /// overlap.
    fn left(self)
    where
        Self: Sized,
    {
    }
}

impl Registry for ServiceDaemon {
    fn register(&self, _rec: &ServiceRecord, info: ServiceInfo) -> Result<(), mdns_sd::Error> {
        ServiceDaemon::register(self, info)
    }

    /// The daemon sends the goodbye on its own; its status is not awaited.
    fn unregister(&self, fullname: &str) -> Result<(), mdns_sd::Error> {
        ServiceDaemon::unregister(self, fullname).map(drop)
    }
}

/// Why an announcement stopped. The record is named by its place in the
/// set and its service, never by a channel name.
#[derive(Debug, thiserror::Error)]
pub enum AnnounceError {
    #[error("mDNS record {index} ({service}): {source}")]
    Record {
        index: usize,
        service: &'static str,
        source: mdns_sd::Error,
    },
    #[error("mDNS record {index} ({service}) has the name of an earlier one")]
    Duplicate { index: usize, service: &'static str },
    #[error("withdrawing an mDNS record ({service}): {source}")]
    Withdraw {
        service: &'static str,
        source: mdns_sd::Error,
    },
}

/// How many times one call tries again while mdns-sd's command queue is
/// full, [`AGAIN_PAUSE`] apart (2 s at least). mdns-sd queues at most 100
/// commands and answers [`mdns_sd::Error::Again`] while the queue is full; a
/// device with more records than that (iemmixer's, about 200) fills it at
/// start. The daemon empties it in milliseconds, so a queue still full after
/// this is a daemon that does not run.
pub const AGAIN_TRIES: u64 = 2000;
/// The pause before each new try while the queue is full.
pub const AGAIN_PAUSE: Duration = Duration::from_millis(1);

/// `call`, and again while it answers [`mdns_sd::Error::Again`], at most
/// `tries` times more: its last answer, and how many times it tried again.
pub(crate) fn retried<T>(
    tries: u64,
    mut call: impl FnMut() -> Result<T, mdns_sd::Error>,
) -> (Result<T, mdns_sd::Error>, u64) {
    let mut again = 0;
    loop {
        match call() {
            Err(mdns_sd::Error::Again) if again < tries => {
                again += 1;
                std::thread::sleep(AGAIN_PAUSE);
            }
            result => return (result, again),
        }
    }
}

/// The device's records in the mDNS daemon: what is registered now, so the
/// next set replaces it without repeating what did not change.
pub struct Announcer<R: Registry> {
    registry: R,
    /// What the registry holds, by lower-case full name.
    live: BTreeMap<String, ServiceRecord>,
    /// [`AGAIN_TRIES`], fewer in tests.
    again_tries: u64,
    /// The records the last announcement made the registered set (kept in
    /// every build, read by tests only since dstack #444: a test reads the
    /// TXT here or answers with them on loopback).
    published: Arc<Mutex<Vec<ServiceRecord>>>,
    /// Waits for a full command queue so far.
    waited: u64,
}

impl<R: Registry> Announcer<R> {
    pub fn new(registry: R) -> Self {
        Self {
            registry,
            live: BTreeMap::new(),
            again_tries: AGAIN_TRIES,
            published: Arc::default(),
            waited: 0,
        }
    }

    /// The records the last announcement made the registered set (shared:
    /// a test reads them, or answers with them on loopback).
    pub fn published(&self) -> Arc<Mutex<Vec<ServiceRecord>>> {
        Arc::clone(&self.published)
    }

    /// How many times a call waited for mdns-sd's full command queue so far.
    pub fn waited(&self) -> u64 {
        self.waited
    }

    #[cfg(test)]
    fn with_again_tries(mut self, tries: u64) -> Self {
        self.again_tries = tries;
        self
    }

    pub fn registry(&self) -> &R {
        &self.registry
    }

    /// The records moved to the registry's [`Registry::next`], when it names
    /// one now: withdrawn from the old one, which is then left, and nothing
    /// registered in the new one yet (`true`: announce the set again now).
    /// A withdrawal that fails is warned about and the move goes on: what is
    /// left ends with the old daemon, at the last device's move from it.
    pub fn follow(&mut self) -> bool {
        let Some(next) = self.registry.next() else {
            return false;
        };
        if let Err(e) = self.announce(&[]) {
            tracing::warn!(error = %e, "the mDNS records were not all withdrawn before their move");
        }
        self.live.clear();
        std::mem::replace(&mut self.registry, next).left();
        true
    }

    /// Makes `recs` the registered set: the records that are gone are
    /// unregistered first, then every new or changed one is registered. A
    /// full mDNS command queue is waited out ([`AGAIN_TRIES`] a call,
    /// [`AGAIN_PAUSE`] apart, which blocks the calling thread meanwhile).
    /// Every record is built before anything is sent, so a record mdns-sd
    /// refuses changes nothing; a failed call leaves its record to the next
    /// announcement.
    pub fn announce(&mut self, recs: &[ServiceRecord]) -> Result<(), AnnounceError> {
        let mut wanted = Vec::with_capacity(recs.len());
        let mut names = HashSet::with_capacity(recs.len());
        for (index, rec) in recs.iter().enumerate() {
            let info = rec.info().map_err(|source| AnnounceError::Record {
                index,
                service: rec.service,
                source,
            })?;
            let name = info.get_fullname().to_lowercase();
            if !names.insert(name.clone()) {
                return Err(AnnounceError::Duplicate {
                    index,
                    service: rec.service,
                });
            }
            wanted.push((index, name, info, rec));
        }
        let gone: Vec<String> = self
            .live
            .keys()
            .filter(|name| !names.contains(*name))
            .cloned()
            .collect();
        for name in gone {
            let service = self.live[&name].service;
            let registry = &self.registry;
            let (result, waits) = retried(self.again_tries, || registry.unregister(&name));
            self.waited += waits;
            result.map_err(|source| AnnounceError::Withdraw { service, source })?;
            self.live.remove(&name);
        }
        for (index, name, info, rec) in wanted {
            if self.live.get(&name) == Some(rec) {
                continue;
            }
            let registry = &self.registry;
            let (result, waits) =
                retried(self.again_tries, || registry.register(rec, info.clone()));
            self.waited += waits;
            result.map_err(|source| AnnounceError::Record {
                index,
                service: rec.service,
                source,
            })?;
            self.live.insert(name, rec.clone());
        }
        *self
            .published
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = recs.to_vec();
        Ok(())
    }
}

pub mod link;
pub mod mdns;
pub mod names;
/// Test builds only: our records as an mDNS answer, and a loopback
/// responder serving them (dstack #444: no production responder).
#[cfg(test)]
pub mod responder;
// The states the ARC record carries for a controller (dstack #323, #609, #612).
pub mod states;

#[cfg(test)]
mod tests;
