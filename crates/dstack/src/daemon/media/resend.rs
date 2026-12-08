// SPDX-License-Identifier: MIT OR Apache-2.0

//! The device's resend endpoint as its config and state say (dstack
//! #524): the server's port and whether it serves, the receiver's links.

use std::sync::Arc;

use tracing::{info, warn};

use crate::media::rx::RxShared;
use crate::media::tx::TxShared;

/// The resend endpoint of `tx`'s device (dstack #524) as its config says,
/// asking for `rx`'s links on the `normal` profile (a link switched on at
/// run time is asked by it, [`crate::resend::links`]): `None` when
/// it serves none and no link was on at the start (`linked`; logged with
/// why), or its port cannot be bound (a WARN: the device runs on, its
/// flows unchanged, and a receiver that asks reads it as not supported).
/// A started endpoint is noted in `links` (its port, whether it serves and
/// asks). Glue: the decision is [`crate::device::ports::resend_serving`].
pub(super) fn start_resend(
    tx: &Arc<TxShared>,
    rx: &Arc<RxShared>,
    linked: bool,
    links: &crate::resend::links::Links,
) -> Option<crate::resend::ResendServer> {
    let cfg = &tx.cfg;
    let serving = crate::device::ports::resend_serving(
        cfg.resend_serve,
        cfg.timing,
        cfg.resend_port,
        cfg.arc_port,
    );
    if let Err(why) = serving {
        info!(why, "resend server: off (dstack #524)");
    }
    // dstack #524: a receiver with a link on asks from the same port.
    let port = match (serving, linked) {
        (Ok(port), _) => port,
        (Err(_), true) => {
            let Some(port) = crate::device::ports::resend_port(cfg.resend_port, cfg.arc_port)
            else {
                warn!(
                    "resend: a link is on but the device has no resend port (no slot, no \
                     resend_port): nothing is asked (dstack #524)"
                );
                return None;
            };
            port
        }
        (Err(_), false) => return None,
    };
    let serve = serving.is_ok();
    if serve && !crate::device::ports::resend_port_found(cfg.resend_port, cfg.arc_port) {
        warn!(
            port,
            "resend server: resend_port is not the device slot's, which receivers derive from its \
             ARC record: no dstack receiver finds it (dstack #524)"
        );
    }
    let asking = cfg.timing == crate::device::TimingProfile::Normal;
    let rx = asking.then(|| Arc::clone(rx));
    match crate::resend::ResendServer::start_with(Arc::clone(tx), rx, tx.ip(), port, serve) {
        Ok(server) => {
            links.set_endpoint(server.port(), serve, asking);
            Some(server)
        }
        Err(error) => {
            warn!(
                port,
                %error,
                "resend server: its port cannot be bound, no resends served (dstack #524)"
            );
            None
        }
    }
}

/// The resend links a device uses (dstack #524): its state's
/// `resend_from` on the `normal` timing profile; none on `low_latency`
/// (its paths never ask, rule 5 of the design), with a WARN when the state
/// names some. Logged at start.
pub(crate) fn resend_links(timing: crate::device::TimingProfile, links: &[String]) -> &[String] {
    if links.is_empty() {
        return links;
    }
    if timing == crate::device::TimingProfile::LowLatency {
        warn!(
            links = ?links,
            "resend: the state names links, but a low_latency device never asks: every link off (dstack #524)"
        );
        return &[];
    }
    info!(links = ?links, "resend: links on, lost packets of their flows are asked again (dstack #524)");
    links
}
