// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! Where a device's mDNS runs (dstack #612): the PC's hub (`dmdns`) through
//! the process's link, or the process's own daemon, from which the device
//! moves to the hub by itself once one runs. Glue over
//! [`crate::announce::link`] and [`crate::announce::mdns`].

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use mdns_sd::ServiceInfo;
use tracing::{info, warn};

use super::{HostError, run_failed};
use crate::announce::link::{self, Link, Search};
use crate::announce::mdns::Mdns;
use crate::announce::{Registry, ServiceRecord};
use crate::daemon::media::Media;

/// The longest the device's control loop waits for the goodbyes of its own
/// daemon at a move (they take milliseconds; the audio threads are others).
const LEAVE_WAIT: Duration = Duration::from_millis(250);

/// Where the records are now.
#[derive(Clone)]
pub(super) enum At {
    Process(Arc<Mdns>),
    Hub(Arc<Link>),
}

/// The registry of a device's announcer (see the module).
pub(super) struct MdnsSide {
    at: At,
    media: Arc<Media>,
    /// Looks for the hub while the records are in the process.
    search: Option<Search>,
}

/// The app's name for the hub's log: its binary's file name without the
/// extension (`obs64`, `dstack-dev`), `dstack` when not known.
pub(super) fn app_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "dstack".into())
}

impl MdnsSide {
    /// The device's mDNS on `ip`: the hub at `to` when it welcomes the
    /// process's link, else the process's own daemon (dstack #442: one
    /// socket on the address, its interface only, shared by every device
    /// there; on Windows bound to the address, dstack #444, #451) and a
    /// search for the hub every `every`, logged and shown (`mdns_via`) either way.
    pub(super) fn start(
        ip: Ipv4Addr,
        to: Option<SocketAddr>,
        media: &Arc<Media>,
        every: Duration,
    ) -> Result<MdnsSide, HostError> {
        let linked = match to {
            Some(to) => Link::shared(ip, to, &app_name()),
            None => Err("no mDNS hub named".to_string()),
        };
        let why = match linked {
            Ok(l) => return Ok(MdnsSide::on_hub(l, media)),
            Err(why) => why,
        };
        link::log_process(to, &why);
        let m = Mdns::shared(ip).map_err(run_failed)?;
        media.mdns_via.set_process();
        media.mdns_via.set_names(m.names());
        media.set_mdns_hearing(Some(m.hearing()));
        if let Some(meter) = m.meter() {
            media.set_mdns_meter(meter);
        }
        let search = to.and_then(|to| {
            Search::start(ip, to, app_name(), every)
                .inspect_err(|e| warn!(error = %e, "no search for the PC's mDNS service"))
                .ok()
        });
        Ok(MdnsSide {
            at: At::Process(m),
            media: Arc::clone(media),
            search,
        })
    }

    /// The device on the hub's link `l`, shown so, with the link's meter
    /// (dstack #289; the device runs on without it).
    fn on_hub(l: Arc<Link>, media: &Arc<Media>) -> MdnsSide {
        media.mdns_via.set_hub(l.up_flag());
        media.mdns_via.set_names(l.names());
        media.set_mdns_hearing(None);
        if let Some(meter) = l.meter() {
            media.set_mdns_meter(meter);
        }
        MdnsSide {
            at: At::Hub(l),
            media: Arc::clone(media),
            search: None,
        }
    }

    /// Where the records are now.
    pub(super) fn at(&self) -> At {
        self.at.clone()
    }
}

impl Registry for MdnsSide {
    fn register(&self, rec: &ServiceRecord, info: ServiceInfo) -> Result<(), mdns_sd::Error> {
        match &self.at {
            At::Process(m) => Registry::register(m.daemon(), rec, info),
            At::Hub(l) => Registry::register(l, rec, info),
        }
    }

    fn unregister(&self, fullname: &str) -> Result<(), mdns_sd::Error> {
        match &self.at {
            At::Process(m) => Registry::unregister(m.daemon(), fullname),
            At::Hub(l) => Registry::unregister(l, fullname),
        }
    }

    /// The hub, once the search found it: what listened on the process's
    /// daemon hears the hub from now on. While another device is still on
    /// that daemon (until its own move, a search apart) its listeners hear a
    /// datagram twice: lookups take that, the mDNS rate reads high so long.
    fn next(&self) -> Option<MdnsSide> {
        let l = self.search.as_ref()?.found()?;
        if let At::Process(m) = &self.at {
            l.feed_also(m.taps());
        }
        info!("the PC's mDNS service (dmdns) runs now: the device's mDNS moves to it");
        Some(MdnsSide::on_hub(l, &self.media))
    }

    /// Its goodbyes waited for ([`LEAVE_WAIT`]); the daemon's own end (its
    /// last device's) is waited for on a thread of its own, never on the
    /// device's control loop.
    fn left(self) {
        let At::Process(m) = self.at else {
            return;
        };
        if let Err(e) = m.settle(LEAVE_WAIT) {
            warn!(error = %e, "the own mDNS daemon's goodbyes were not confirmed before the move");
        }
        let ended = std::thread::Builder::new()
            .name("dstack-mdns-end".into())
            .spawn(move || drop(m));
        if let Err(e) = ended {
            warn!(error = %e, "the own mDNS daemon ended on the control loop");
        }
    }
}

#[cfg(test)]
mod tests;
