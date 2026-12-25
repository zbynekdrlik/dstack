// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A device's look for a hub that came up after it (dstack #612): a thread
//! (`dstack-mdns-hub`) that tries the hub every so often and hands its link
//! over once, for the device to move to ([`super::super::Announcer::follow`]).
//! It never waits on the device, and the device never on it: a hub that
//! accepts but does not welcome holds the thread only.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use super::Link;

/// The search (see the module); its drop ends the thread, which is not
/// waited for (at most a connect and a welcome wait late).
pub struct Search {
    found: Receiver<Arc<Link>>,
    /// Never sent on: its drop stops the thread.
    _stop: Sender<()>,
}

impl Search {
    /// Tries the hub at `to` for address `ip` every `every`, the first time
    /// after one `every`; `app` names the process in the hub's log.
    pub fn start(
        ip: Ipv4Addr,
        to: SocketAddr,
        app: String,
        every: Duration,
    ) -> std::io::Result<Search> {
        let (tell, found) = channel();
        let (stop, stopped) = channel::<()>();
        std::thread::Builder::new()
            .name("dstack-mdns-hub".into())
            .spawn(move || {
                while stopped.recv_timeout(every) == Err(RecvTimeoutError::Timeout) {
                    if let Ok(link) = Link::shared(ip, to, &app) {
                        // A device gone meanwhile: the link ends here.
                        let _gone = tell.send(link);
                        return;
                    }
                }
            })?;
        Ok(Search { found, _stop: stop })
    }

    /// The hub's link, once it was found (given once).
    pub fn found(&self) -> Option<Arc<Link>> {
        self.found.try_recv().ok()
    }
}
