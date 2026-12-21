// SPDX-License-Identifier: MIT OR Apache-2.0

//! The device's resend endpoint as its config and state say (dstack
//! #524): the server's port and whether it serves, whether it asks.

use std::sync::Arc;

use tracing::{info, warn};

use crate::media::rx::RxShared;
use crate::media::tx::TxShared;

/// The resend endpoint of `tx`'s device (dstack #524) as its config says,
/// asking for `rx`'s links on the `normal` profile, whether or not a
/// source is linked yet ([`asks`]): `None` when it neither serves (logged
/// with why) nor asks, has no port to ask from (a WARN), or its port cannot
/// be bound (a WARN: the device runs on, its flows unchanged, and a
/// receiver that asks reads it as silent).
/// A started endpoint is noted in `links` (its port, whether it serves and
/// asks). Glue: the decision is [`crate::device::ports::resend_serving`].
pub(super) fn start_resend(
    tx: &Arc<TxShared>,
    rx: &Arc<RxShared>,
    links: &crate::resend::links::Links,
) -> Option<crate::resend::ResendServer> {
    let cfg = &tx.cfg;
    let serving =
        crate::device::ports::resend_serving(cfg.resend_serve, cfg.resend_port, cfg.arc_port);
    let asking = asks(cfg.timing);
    if let Err(why) = serving {
        info!(why, "resend server: off (dstack #524)");
    }
    // A receiver asks from the same port.
    let port = match (serving, asking) {
        (Ok(port), _) => port,
        (Err(_), true) => {
            let Some(port) = crate::device::ports::resend_port(cfg.resend_port, cfg.arc_port)
            else {
                warn!(
                    "resend: the device has no resend port (no slot, no resend_port): no lost \
                     packet is asked again (dstack #524)"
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
                "resend server: its port cannot be bound, no resends served or asked (dstack #524)"
            );
            None
        }
    }
}

/// Whether a device on `timing` asks its dstack sources for lost packets
/// (dstack #524): on `normal`; never on `low_latency` (no time for a round
/// trip, rule 5 of the design).
pub(super) fn asks(timing: crate::device::TimingProfile) -> bool {
    timing == crate::device::TimingProfile::Normal
}
