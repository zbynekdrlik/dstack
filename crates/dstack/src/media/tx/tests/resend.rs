// SPDX-License-Identifier: MIT OR Apache-2.0
//! dstack #524: the TX pass keeps a leased flow's packets for the resend
//! server, exactly as it sent them, and nothing else; the flow's own
//! packets are the same with or without it.
use super::*;
use crate::resend::history::Found;
use crate::resend::wire::MAX_RESENT_PACKET;

/// Steps the rig's TX from `from` to `to`, waking when it says.
fn run(rig: &mut Rig, from: u64, to: u64) {
    let mut t = from;
    while t < to {
        rig.tx.step(Some(t), 0);
        t = rig.tx.wake_ns(Some(t)).max(t + 1);
    }
}

/// A rig sending a counter on TX channels 1 and 2 to its receiver, its
/// first packets out: the flow's slot.
fn sending(rig: &mut Rig) -> usize {
    assert!(rig.shared.set_source(0, Source::Counter));
    assert!(rig.shared.set_source(1, Source::Counter));
    rig.tx.step(Some(T), 0);
    let (slot, _) = rig.flow(vec![Some(1), Some(2)]);
    slot
}

#[test]
fn a_leased_flow_s_packets_are_kept_byte_for_byte() {
    let mut rig = Rig::new(Vec::new());
    let history = rig.shared.serve_resends();
    let slot = sending(&mut rig);
    history.lease(slot, true);
    run(&mut rig, T + EVENTS_EVERY_NS, T + EVENTS_EVERY_NS + 5 * MS);
    let sent = drain(&rig.rx);
    assert!(sent.len() >= 10, "{} packets", sent.len());
    let kept = history.kept(slot).unwrap();
    let mut out = [0u8; MAX_RESENT_PACKET];
    for p in &sent {
        assert_eq!(
            kept.find(stamp_of(p), FPP as u16, v4(&rig.rx), &mut out),
            Found::Kept(p.len())
        );
        assert_eq!(&out[..p.len()], &p[..], "the packet as it went out");
    }
    assert_eq!(kept.newest(), stamp_of(sent.last().unwrap()));
    // Kept for this flow's receiver only.
    assert_eq!(
        kept.find(stamp_of(&sent[0]), FPP as u16, v4(&rig.stranger), &mut out),
        Found::Missing
    );
}

#[test]
fn nothing_is_kept_without_a_lease_or_after_it_ends() {
    let mut rig = Rig::new(Vec::new());
    let history = rig.shared.serve_resends();
    let slot = sending(&mut rig);
    // A ring exists (an earlier lease) but no lease lives now.
    history.lease(slot, true);
    history.lease(slot, false);
    run(&mut rig, T + EVENTS_EVERY_NS, T + EVENTS_EVERY_NS + 3 * MS);
    let sent = drain(&rig.rx);
    assert!(!sent.is_empty());
    let kept = history.kept(slot).unwrap();
    let mut out = [0u8; MAX_RESENT_PACKET];
    for p in &sent {
        assert_eq!(
            kept.find(stamp_of(p), FPP as u16, v4(&rig.rx), &mut out),
            Found::Missing
        );
    }
    assert_eq!(kept.newest(), 0, "nothing kept at all");
}

#[test]
fn a_device_with_no_resend_server_keeps_nothing() {
    let mut rig = Rig::new(Vec::new());
    sending(&mut rig);
    run(&mut rig, T + EVENTS_EVERY_NS, T + EVENTS_EVERY_NS + 3 * MS);
    assert!(!drain(&rig.rx).is_empty());
    assert!(rig.shared.resend_history().is_none());
}

/// The flow's packets are the same bytes at the same times whether the
/// device serves resends and the flow is leased, or not (the design's
/// rule 3: the normal flow does not change).
#[test]
fn the_flow_s_packets_are_the_same_with_a_lease_or_without() {
    let mut plain = Rig::new(Vec::new());
    let mut leased = Rig::new(Vec::new());
    let history = leased.shared.serve_resends();
    sending(&mut plain);
    let slot = sending(&mut leased);
    history.lease(slot, true);
    let mut t = T + EVENTS_EVERY_NS;
    let end = t + 10 * MS;
    while t < end {
        plain.tx.step(Some(t), 0);
        leased.tx.step(Some(t), 0);
        let (a, b) = (drain(&plain.rx), drain(&leased.rx));
        assert_eq!(a, b, "the packets sent at {t}");
        let w = plain.tx.wake_ns(Some(t));
        assert_eq!(w, leased.tx.wake_ns(Some(t)));
        t = w.max(t + 1);
    }
    assert!(
        history.kept(slot).unwrap().newest() > 0,
        "the lease kept them"
    );
}

#[test]
fn a_flow_s_plan_is_read_as_the_tx_thread_sends_it() {
    let rig = Rig::new(Vec::new());
    assert_eq!(rig.shared.sent_plan(0), Plan::default());
    assert_eq!(rig.shared.sent_plan(MAX_FLOWS), Plan::default());
    let (slot, _) = rig.flow(vec![Some(1), Some(2)]);
    let plan = rig.shared.sent_plan(slot);
    assert_eq!(plan.dest, Some(v4(&rig.rx)));
    assert_eq!((plan.fpp, plan.nch), (FPP as u16, 2));
    assert_eq!(&plan.channels[..2], &[1, 2]);
}

#[test]
fn the_resend_history_is_made_once() {
    let rig = Rig::new(Vec::new());
    assert!(rig.shared.resend_history().is_none());
    let a = rig.shared.serve_resends();
    let b = rig.shared.serve_resends();
    assert!(Arc::ptr_eq(&a, &b));
    assert!(Arc::ptr_eq(&a, rig.shared.resend_history().unwrap()));
}
