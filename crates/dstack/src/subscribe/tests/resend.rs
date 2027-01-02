// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #524: a flow's resend link and target. A receiver that asks links
//! to every source that passes the first check (its ARC record carries
//! `dstack_vers` at the flow's source address) unless the link is switched
//! off; only a linked unicast flow has a target.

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
        self.net.lookup(&tx_device.to_ascii_lowercase(), tx_channel)
    }

    fn resend_port(&self, tx_device: &str, src: Ipv4Addr) -> Option<u16> {
        assert_eq!((tx_device, src), ("Peer-Device", PEER_IP));
        self.asked.set(self.asked.get() + 1);
        self.port.get()
    }
}

/// The peer's resend address.
const TARGET: Option<SocketAddrV4> = Some(SocketAddrV4::new(PEER_IP, 31849));

/// A manager that asks, as the daemon makes a `normal` device's.
fn asking() -> Manager {
    let mut m = manager();
    m.set_resend_asks(true);
    m.set(0, Some(sub("TX 3", "Peer-Device")));
    m
}

#[test]
fn a_flow_from_a_dstack_source_is_linked_with_nothing_set() {
    let net = Linked::new(Some(31849));
    let mut m = asking();
    assert!(m.resend_on("any-device"));
    assert_eq!((m.resend_link(0), m.resend_links().len()), (None, 0));
    m.tick(0, &NONE, &net);
    assert_eq!(m.resend_target(0), TARGET, "at its request's tick");
    assert_eq!(m.resend_links(), ["peer-device"]);
    let link = m.resend_link(0).expect("a dstack source");
    assert_eq!(
        (link.on, link.multicast, link.target),
        (true, false, TARGET)
    );
    assert_eq!(Some(link.flow), m.flow(0).map(|f| f.id.generation));
    // Its record went: no target, still a dstack source's link.
    net.port.set(None);
    m.tick(S, &NONE, &net);
    assert_eq!(m.resend_target(0), None);
    assert_eq!(
        m.resend_link(0).map(|l| (l.on, l.target)),
        Some((true, None))
    );
    assert_eq!(m.resend_links(), ["peer-device"]);
    assert_eq!(
        (m.resend_target(1), m.resend_target(MAX_FLOWS)),
        (None, None)
    );
    assert_eq!((m.resend_link(1), m.resend_link(MAX_FLOWS)), (None, None));
}

#[test]
fn a_source_that_is_no_dstack_device_is_no_link() {
    let net = Linked::new(None);
    let mut m = asking();
    m.tick(0, &NONE, &net);
    m.tick(S, &NONE, &net);
    assert!(net.asked.get() >= 2, "looked at again each tick");
    assert_eq!((m.resend_link(0), m.resend_target(0)), (None, None));
    assert!(m.resend_links().is_empty());
}

#[test]
fn a_receiver_that_does_not_ask_looks_nothing_up() {
    let net = Linked::new(Some(31849));
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    m.tick(0, &NONE, &net);
    m.tick(S, &NONE, &net);
    assert!(!m.resend_on("peer-device"));
    assert_eq!((net.asked.get(), m.resend_target(0)), (0, None));
    assert_eq!(m.resend_link(0), None);
}

/// Our own flow looped back crosses no wire: nothing looked up, no link.
#[test]
fn our_own_flow_is_no_link() {
    let net = Linked::new(Some(31849));
    let mut m = asking();
    m.set_host("PEER-device");
    m.tick(0, &NONE, &net);
    assert!(m.flow(0).is_some());
    assert_eq!((net.asked.get(), m.resend_link(0)), (0, None));
}

#[test]
fn a_link_switched_off_ends_the_target_and_on_again_brings_it_back() {
    let net = Linked::new(Some(31849));
    let mut m = asking();
    m.set_resend_off(&["another-device".to_string()]);
    m.tick(0, &NONE, &net);
    assert!(m.resend_target(0).is_some(), "another source's switch");
    m.set_resend_off(&["PEER-Device".to_string()]);
    assert!(!m.resend_on("peer-DEVICE") && m.resend_on("another-device"));
    assert!(m.resend_links().is_empty());
    m.tick(S, &NONE, &net);
    assert_eq!(m.resend_target(0), None);
    assert_eq!(
        m.resend_link(0).map(|l| l.on),
        Some(false),
        "a dstack source still, switched off"
    );
    m.set_resend_off(&[]);
    assert_eq!(m.resend_links(), ["peer-device"], "at once");
    m.tick(2 * S, &NONE, &net);
    assert_eq!(m.resend_target(0), TARGET);
}

#[test]
fn the_check_s_changes_are_logged() {
    let net = Linked::new(Some(31849));
    let mut m = asking();
    crate::test_log::undecided();
    let lines = crate::test_log::capture_at(tracing::Level::INFO, || {
        m.tick(0, &NONE, &net);
        m.tick(S / 4, &NONE, &net);
        net.port.set(None);
        m.tick(S / 2, &NONE, &net);
        net.port.set(Some(31849));
        m.tick(3 * S / 4, &NONE, &net);
        m.set_resend_off(&["peer-device".to_string()]);
        m.tick(S, &NONE, &net);
        m.tick(5 * S / 4, &NONE, &net);
    });
    let count = |what: &str| lines.matches(what).count();
    assert_eq!(count("carries dstack_vers"), 2, "{lines}");
    assert_eq!(count("no fresh ARC record"), 1, "{lines}");
    assert_eq!(count("the link is off now"), 1, "{lines}");
}

#[test]
fn a_multicast_flow_gets_no_target_and_is_logged_once() {
    let net = Linked::new(None);
    let mut m = asking();
    m.tick(0, &NONE, &net);
    // A multicast flow (its group, as it is made), its source not known as
    // a dstack device, then known but switched off, then on.
    m.flows[0].as_mut().unwrap().group = Some(SocketAddrV4::new(Ipv4Addr::new(239, 1, 2, 3), 4321));
    crate::test_log::undecided();
    let quiet = crate::test_log::capture_at(tracing::Level::INFO, || {
        m.check_resend(&net);
        net.port.set(Some(31849));
        m.set_resend_off(&["peer-device".to_string()]);
        m.check_resend(&net);
        m.set_resend_off(&[]);
    });
    assert_eq!(quiet, "");
    let lines = crate::test_log::capture_at(tracing::Level::INFO, || {
        m.check_resend(&net);
        m.check_resend(&net);
        m.check_resend(&net);
    });
    assert_eq!(m.resend_target(0), None);
    assert_eq!(
        m.resend_link(0).map(|l| (l.on, l.multicast)),
        Some((true, true))
    );
    assert_eq!(lines.matches("the flow is multicast").count(), 1, "{lines}");
    assert_eq!(lines.matches("dstack #524").count(), 1, "{lines}");
}

/// dstack #753: a latency lowered under the floor while the device runs
/// drops the targets at the next tick and looks nothing up; raised again,
/// the flow is asked as before.
#[test]
fn a_latency_under_the_floor_drops_the_target_until_it_is_back() {
    let net = Linked::new(Some(31849));
    let mut m = asking();
    m.set_latency(4_000_000);
    m.set_resend_floor(3_000_000);
    m.tick(0, &NONE, &net);
    assert_eq!(m.resend_target(0), TARGET);
    m.set_latency(1_000_000);
    let asked = net.asked.get();
    m.tick(S, &NONE, &net);
    assert_eq!((m.resend_target(0), net.asked.get()), (None, asked));
    assert!(!m.resend_on("peer-device") && m.resend_links().is_empty());
    assert!(m.resend_link(0).is_none());
    m.set_latency(3_000_000);
    m.tick(2 * S, &NONE, &net);
    assert_eq!(m.resend_target(0), TARGET);
}
