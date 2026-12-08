// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #524: a flow's resend target. Only a unicast flow whose link is
//! on asks the resolver (the first check: the source's ARC record carries
//! `dstack_vers` at the flow's source address); every other flow has none
//! and asks nothing.

use std::cell::Cell;

use super::*;

/// [`peer_network`] that answers a resend port, and counts how often it was
/// asked.
struct Linked {
    net: Fake,
    port: Cell<Option<u16>>,
    asked: Cell<u32>,
}

impl Linked {
    fn new(port: Option<u16>) -> Linked {
        Linked {
            net: peer_network(),
            port: Cell::new(port),
            asked: Cell::new(0),
        }
    }
}

impl Resolver for Linked {
    fn lookup(&self, tx_device: &str, tx_channel: &str) -> Option<Advertised> {
        self.net.lookup(tx_device, tx_channel)
    }

    fn resend_port(&self, tx_device: &str, src: Ipv4Addr) -> Option<u16> {
        assert_eq!((tx_device, src), ("peer-device", PEER_IP));
        self.asked.set(self.asked.get() + 1);
        self.port.get()
    }
}

#[test]
fn a_linked_unicast_flow_gets_its_source_s_resend_address() {
    let net = Linked::new(Some(31849));
    let mut m = manager();
    m.set_resend_from(&["Peer-Device".to_string()]);
    assert!(m.resend_from("PEER-device") && !m.resend_from("other"));
    m.set(0, Some(sub("TX 3", "peer-device")));
    m.tick(0, &NONE, &net);
    assert_eq!(
        m.resend_target(0),
        Some(SocketAddrV4::new(PEER_IP, 31849)),
        "asked at its request's tick"
    );
    assert!(net.asked.get() >= 1);
    // The record lost its dstack_vers: no target at the next tick.
    net.port.set(None);
    m.tick(S, &NONE, &net);
    assert_eq!(m.resend_target(0), None);
    assert_eq!(
        (m.resend_target(1), m.resend_target(MAX_FLOWS)),
        (None, None)
    );
}

#[test]
fn with_every_link_off_the_resolver_is_never_asked() {
    let net = Linked::new(Some(31849));
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    m.tick(0, &NONE, &net);
    m.tick(S, &NONE, &net);
    assert_eq!((net.asked.get(), m.resend_target(0)), (0, None));
    // Another device's link changes nothing for this one.
    m.set_resend_from(&["other-device".to_string()]);
    m.tick(2 * S, &NONE, &net);
    assert_eq!((net.asked.get(), m.resend_target(0)), (0, None));
}

#[test]
fn a_link_turned_off_ends_the_target() {
    let net = Linked::new(Some(31849));
    let mut m = manager();
    m.set_resend_from(&["peer-device".to_string()]);
    m.set(0, Some(sub("TX 3", "peer-device")));
    m.tick(0, &NONE, &net);
    assert!(m.resend_target(0).is_some());
    m.set_resend_from(&[]);
    let asked = net.asked.get();
    m.tick(S, &NONE, &net);
    assert_eq!((m.resend_target(0), net.asked.get()), (None, asked));
}

#[test]
fn the_check_s_changes_are_logged() {
    let net = Linked::new(Some(31849));
    let mut m = manager();
    m.set_resend_from(&["peer-device".to_string()]);
    m.set(0, Some(sub("TX 3", "peer-device")));
    crate::test_log::undecided();
    let lines = crate::test_log::capture_at(tracing::Level::INFO, || {
        m.tick(0, &NONE, &net);
        m.tick(S / 4, &NONE, &net);
        net.port.set(None);
        m.tick(S / 2, &NONE, &net);
        net.port.set(Some(31849));
        m.tick(3 * S / 4, &NONE, &net);
        m.set_resend_from(&[]);
        m.tick(S, &NONE, &net);
        m.tick(5 * S / 4, &NONE, &net);
    });
    let count = |what: &str| lines.matches(what).count();
    assert_eq!(count("carries dstack_vers"), 2, "{lines}");
    assert_eq!(count("no fresh ARC record"), 1, "{lines}");
    assert_eq!(count("the link is off now"), 1, "{lines}");
}

#[test]
fn a_linked_multicast_flow_gets_no_target_asks_nothing_and_is_logged_once() {
    let net = Linked::new(Some(31849));
    let mut m = manager();
    m.set_resend_from(&["peer-device".to_string()]);
    m.set(0, Some(sub("TX 3", "peer-device")));
    m.tick(0, &NONE, &net);
    assert!(m.resend_target(0).is_some());
    // The same flow as a multicast one (its group): no resends.
    m.flows[0].as_mut().unwrap().group = Some(SocketAddrV4::new(Ipv4Addr::new(239, 1, 2, 3), 4321));
    let asked = net.asked.get();
    crate::test_log::undecided();
    let lines = crate::test_log::capture_at(tracing::Level::INFO, || {
        m.check_resend(&net);
        m.check_resend(&net);
        m.check_resend(&net);
    });
    assert_eq!((m.resend_target(0), net.asked.get()), (None, asked));
    assert_eq!(lines.matches("the flow is multicast").count(), 1, "{lines}");
    assert_eq!(lines.matches("the link is off now").count(), 0, "{lines}");
    assert_eq!(lines.matches("no fresh ARC record").count(), 0, "{lines}");
}
