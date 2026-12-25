// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! One mDNS process per PC (dstack #612; owner 15.12.2026, #609: only the
//! Dante mDNS moves to one shared dstack process per PC, audio, ARC, CMC,
//! flows and info stay in each app's process).
//!
//! Why: Windows Firewall tells traffic apart by program, port and address,
//! never by socket. An app that embeds both NDI and a dstack device
//! (OBS, SongPlayer) sends NDI's mDNS and the device's from one exe on
//! 5353 and the Dante-leg address, so no rule of the Dante-leg group can
//! let the device's out and keep NDI's off the leg. With the records in a
//! process of their own (`dmdns`, as Audinate's `DanteDiscovery`), the
//! group can allow 5353 on the leg to that program alone.
//!
//! The topology is a hub and its spokes:
//!
//! - the hub ([`hub::Hub`], the `dmdns` binary): the only dstack 5353
//!   socket on the PC per Dante address (today's in-process daemon,
//!   [`super::mdns::Mdns`], moved whole: its bound socket on Windows and
//!   reopen watch, the legacy and QU answers), serving device links on
//!   loopback TCP [`PORT`];
//! - each device process's link ([`client::Link`], one per process and
//!   address): its devices' records registered and withdrawn through it
//!   (its [`Registry`]), the datagrams the hub hears handed back (the mDNS
//!   meter and `traffic::neighbours` read them as before), a lease ping
//!   every [`PING_EVERY`] (the hub withdraws a link silent for [`LEASE`]
//!   or closed: a crashed app's records get their goodbyes at once);
//! - the frames ([`wire`]): a versioned protocol ([`wire::PROTO`]) that
//!   carries our four `_netaudio-*` record types only;
//! - the lookups ([`relay`], protocol 2): a linked device's direct queries
//!   and sweeps go to the hub as their DNS bytes, the hub checks and sends
//!   them from its own query socket and hands their answers back to the
//!   asking link alone ([`client::Querier`] on the device side).

//!
//! The device chooses at its start (`host`): the hub when one welcomes it
//! within [`CONNECT_WAIT`] + [`WELCOME_WAIT`], else its own daemon as
//! before, never silently: the status's `mdns_via` ([`Via`]) says which,
//! and a WARN says so at the start and on each change ([`ViaWatch`]) while
//! it is not the hub. A device with its own daemon looks for the hub every
//! [`MOVE_EVERY`] ([`Search`]) and moves to it by itself: at a boot nothing
//! orders an app after `dmdns`, and on a leg with the 5353 rule its own
//! daemon would leave it off the network (dasio, 25.12.2026). Its records
//! move (withdrawn from its daemon first, then registered through the link,
//! [`super::Announcer::follow`]), its lookups
//! ([`crate::subscribe::instance::port`]) and the listeners on its daemon
//! ([`Link::feed_also`]). A linked device whose hub goes away connects
//! again every [`RECONNECT_EVERY`] and registers its records again; it
//! never opens a daemon of its own mid-run.
//!
//! With the lookups relayed, a linked device sends no mDNS of its own; the
//! Dante-leg group's 5353 rule still waits until the consumers report
//! `mdns_via: service` on a release with the relay (dstack #612).

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mdns_sd::ServiceInfo;
use tracing::{info, warn};

use super::{Registry, ServiceRecord};

pub mod cli;
pub mod client;
pub mod hub;
pub mod relay;
pub mod search;
pub mod service;
pub mod status;
pub mod wire;

use super::names::{Names, Renamed};
pub use client::Link;
pub use search::Search;

/// The hub's loopback TCP port: just below `info::share`'s loopback ports
/// (18700 and up, one an address).
pub const PORT: u16 = 18699;
/// The hub's address on the PC.
pub const HUB: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, PORT);
/// The TCP port of the hub's rig-service contract API (`GET /api/status`,
/// dstack #612): beside dlisten's 8711, above the Dante info ports
/// (8700-8708). Served by the Windows service and the systemd unit on
/// every address ([`API`]); the foreground `dmdns` serves it only with
/// `--api`. dtray reads it on 127.0.0.1.
pub const API_PORT: u16 = 8712;
/// Where the service serves its API: every address, as dsync's and
/// dlisten's (the Dante-leg filter keeps TCP in off the Dante leg).
pub const API: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, API_PORT);
/// A link with no frame for this long is withdrawn: the `info::share`
/// members' lease (3 s).
pub const LEASE: Duration = Duration::from_nanos(crate::info::share::LEASE_NS);
/// A link pings this often: as an `info::share` member renews its lease.
pub const PING_EVERY: Duration = crate::info::share::LEASE_EVERY;
/// A link whose hub went away connects again this often.
pub const RECONNECT_EVERY: Duration = Duration::from_secs(1);
/// A device with its own daemon looks for the hub this often ([`Search`]).
pub const MOVE_EVERY: Duration = Duration::from_secs(10);
/// How long a device's start waits for the hub's connection.
pub const CONNECT_WAIT: Duration = Duration::from_millis(200);
/// How long a device's start waits for the hub's Welcome.
pub const WELCOME_WAIT: Duration = Duration::from_secs(1);
/// A device link's read wait (its thread looks at its ping and stop this
/// often).
pub const READ_WAIT: Duration = Duration::from_millis(250);
/// A frame's write is given this long; past it the link ends (a frame may
/// be cut, so the stream cannot go on).
pub const WRITE_WAIT: Duration = Duration::from_secs(1);
/// The hub serves at most this many links.
pub const MAX_LINKS: usize = 32;
/// A link announces at most this many records (iemmixer's device has
/// about 200).
pub const MAX_RECORDS: usize = 1024;

/// A link's stream as a sender sees it: written, and closed once a write
/// failed.
pub trait Stream: std::io::Write {
    /// Both ways shut: the reader on the other side reads the end.
    fn close(&self);
}

impl Stream for std::net::TcpStream {
    fn close(&self) {
        let _closed = self.shutdown(std::net::Shutdown::Both);
    }
}

impl Stream for &std::net::TcpStream {
    fn close(&self) {
        let _closed = self.shutdown(std::net::Shutdown::Both);
    }
}

/// `frame` (a message's tag and payload) sent on `s` with its length;
/// a failed write closes `s` (part of the frame may have gone, so the
/// stream cannot go on: either side's reader then sees the link end).
/// Whether it was sent.
pub fn send_or_close<S: Stream>(s: &mut S, frame: &[u8]) -> bool {
    if wire::write_frame(s, frame).is_ok() {
        return true;
    }
    s.close();
    false
}

/// A device's records registered in the PC's hub through its process's
/// link.
impl Registry for Arc<Link> {
    fn register(&self, rec: &ServiceRecord, info: ServiceInfo) -> Result<(), mdns_sd::Error> {
        Link::register(self, rec, info.get_fullname());
        Ok(())
    }

    fn unregister(&self, fullname: &str) -> Result<(), mdns_sd::Error> {
        Link::unregister(self, fullname);
        Ok(())
    }
}

/// Which hub a device on this run tries: none in a test run
/// (`DSTACK_TEST_LOOPBACK=1`: a `dmdns` on a dev box never takes a test's
/// records) unless the test names one (`asked`), else `asked` or the PC's
/// [`HUB`].
pub fn hub_for(asked: Option<SocketAddr>, test_run: bool) -> Option<SocketAddr> {
    match (asked, test_run) {
        (Some(to), _) => Some(to),
        (None, true) => None,
        (None, false) => Some(SocketAddr::V4(HUB)),
    }
}

/// Where a device's mDNS runs (the status's `mdns_via`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// The PC's hub, linked now.
    Service,
    /// The PC's hub, whose link is down now: the device's records are off
    /// the network until it is back.
    ServiceDown,
    /// The process's own daemon (no hub welcomed it yet).
    Process,
}

impl Via {
    /// The status word.
    pub fn word(self) -> &'static str {
        match self {
            Via::Service => "service",
            Via::ServiceDown => "service_down",
            Via::Process => "process",
        }
    }

    /// Where a status word ([`Via::word`]) says the mDNS runs; `None` for
    /// any other text (a reader of another device's record,
    /// [`crate::discover::Device::mdns_via`]).
    pub fn from_word(word: &str) -> Option<Via> {
        match word {
            "service" => Some(Via::Service),
            "service_down" => Some(Via::ServiceDown),
            "process" => Some(Via::Process),
            _ => None,
        }
    }

    /// The warning while it is not the hub, `None` on the hub.
    pub fn warning(self) -> Option<&'static str> {
        match self {
            Via::Service => None,
            Via::ServiceDown => Some(DOWN),
            Via::Process => Some(PROCESS),
        }
    }
}

/// The warning while a device runs its own mDNS daemon.
pub const PROCESS: &str = "mDNS runs in this app's own process, not in the PC's mDNS service \
     (dmdns); the device moves there by itself once dmdns runs (dstack #612)";
/// The warning while a linked device's hub is gone.
pub const DOWN: &str = "the PC's mDNS service (dmdns) is not linked: this device's Dante records \
     are off the network until it is back (dstack #612)";

/// Where a device's mDNS runs, as the status shows it (set at the
/// start and at a move to the hub).
#[derive(Debug, Default)]
pub struct Shown {
    source: Mutex<Option<Source>>,
    /// The renamed records of its daemon, or of its link (dstack #680).
    names: Mutex<Option<Arc<Names>>>,
}

#[derive(Debug, Clone)]
enum Source {
    Process,
    Hub(Arc<AtomicBool>),
}

impl Shown {
    /// The device runs its own daemon.
    pub fn set_process(&self) {
        *self.source.lock().unwrap_or_else(PoisonError::into_inner) = Some(Source::Process);
    }

    /// The device's records go to the hub through a link whose connection
    /// `up` tells ([`Link::up_flag`]).
    pub fn set_hub(&self, up: Arc<AtomicBool>) {
        *self.source.lock().unwrap_or_else(PoisonError::into_inner) = Some(Source::Hub(up));
    }

    /// Its records announced under another name are read from `names`: its
    /// daemon's ([`super::mdns::Mdns::names`]) or its link's
    /// ([`Link::names`]).
    pub fn set_names(&self, names: Arc<Names>) {
        *self.names.lock().unwrap_or_else(PoisonError::into_inner) = Some(names);
    }

    /// The process's records announced under another name now.
    pub fn renamed(&self) -> Vec<Renamed> {
        let names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        names.as_ref().map(|n| n.all()).unwrap_or_default()
    }

    /// Where it runs now; `None` before the device's start.
    pub fn now(&self) -> Option<Via> {
        let source = self.source.lock().unwrap_or_else(PoisonError::into_inner);
        source.as_ref().map(|s| match s {
            Source::Process => Via::Process,
            Source::Hub(up) if up.load(Ordering::Relaxed) => Via::Service,
            Source::Hub(_) => Via::ServiceDown,
        })
    }
}

/// The warning when a device's mDNS leaves the hub (the start's own line
/// is the host's, [`log_process`]): logged once on each change, never
/// repeated; the status's `mdns_via` carries the lasting state (dcontroller
/// alarms on it). A warning every minute on every device would fill every
/// app's log for as long as no PC runs the hub.
#[derive(Debug, Default)]
pub struct ViaWatch {
    told: Option<Via>,
}

impl ViaWatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// A watch that last saw the hub (tests: a look off the hub warns).
    #[cfg(test)]
    pub(crate) fn armed() -> Self {
        ViaWatch {
            told: Some(Via::Service),
        }
    }

    /// With the device's mDNS `via`: the first look only notes it (the
    /// host logged the start); a change off the hub warns (returned), a
    /// change back to it is an INFO.
    pub fn watch(&mut self, via: Option<Via>) -> Option<&'static str> {
        let via = via?;
        let before = self.told.replace(via);
        if before.is_none() || before == Some(via) {
            return None;
        }
        match via.warning() {
            Some(text) => {
                warn!(mdns_via = via.word(), "{text}");
                Some(text)
            }
            None => {
                info!("mDNS runs in the PC's mDNS service (dmdns) again");
                None
            }
        }
    }
}

/// The start's line for a device whose hub `tried` refused or was not
/// there (`why`); `None` tried means a test run that names none.
pub fn log_process(tried: Option<SocketAddr>, why: &str) {
    match tried {
        Some(_) => warn!(why, "{PROCESS}"),
        None => info!("TEST RUN: mDNS in the process (no mDNS hub named)"),
    }
}

#[cfg(test)]
mod tests;
