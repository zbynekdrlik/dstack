// SPDX-License-Identifier: MIT OR Apache-2.0
//! dstack #689: a flow granted from an ARC read (which names no latency)
//! was stopped when its transmitter's channel record arrived, and asked for
//! again only after the request wait: 5 to 14 s of silence on the band's
//! box after a start (25.12.2026). While the transmitter's flow control
//! stays at its address, a record never stops a flow: the flow takes the
//! record's latency, as it does a latency write.

use super::*;

/// What an ARC read offers of the mic's channel `id`.
fn arc_read(id: u16) -> Advertised {
    Advertised {
        latency_ns: 0,
        ..mic(id)
    }
}

/// The mic's record: 1 ms, 32 frames a packet (the read: 4).
fn record(id: u16) -> Advertised {
    Advertised {
        tx_channel_id: id,
        ..advertised_mic()
    }
}

/// A device at 0.25 ms in blocks of 16 with RX 1 and 2 on the mic's
/// channels, known from an ARC read, their one flow granted and heard.
fn started() -> (Manager, Fake, FlowId) {
    let net = Fake::default();
    net.add("mic", "Vox", arc_read(1));
    net.add("mic", "Gtr", arc_read(2));
    let mut cfg = cfg();
    cfg.latency_ns = 250_000;
    cfg.block = 16;
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("Vox", "mic")));
    m.set(1, Some(sub("Gtr", "mic")));
    let r = requests(&m.tick(0, &NONE, &net));
    assert_eq!(r.len(), 1);
    m.answered(r[0].0, Answer::Granted(handle(0, 5)), MS);
    assert_eq!(m.tick(100 * MS, &[1; MAX_FLOWS], &net), []);
    (m, net, r[0].0)
}

/// A second of ticks from `from` s with audio: no datagram goes out.
fn plays_on(m: &mut Manager, net: &Fake, from: u64) {
    for tick in 0..10 {
        let t = from * S + tick * 100 * MS;
        assert_eq!(m.tick(t, &[t; MAX_FLOWS], net), [], "at {t} ns");
        assert_eq!(m.status(0), Some(SubStatus::Receiving));
        assert_eq!(m.status(1), Some(SubStatus::Receiving));
    }
}

fn read_at(m: &Manager, flow: FlowId) -> (u32, u16) {
    let plan = m.rx_plan(flow.slot);
    assert_eq!(plan.generation, flow.generation, "the same flow");
    (plan.latency, plan.delay)
}

#[test]
fn a_record_after_an_arc_read_keeps_the_flow_and_gives_it_its_latency() {
    let (mut m, net, flow) = started();
    assert_eq!(read_at(&m, flow), (24, 0), "our 0.25 ms");
    net.add("mic", "Vox", record(1));
    net.add("mic", "Gtr", record(2));
    plays_on(&mut m, &net, 1);
    assert_eq!(read_at(&m, flow), (104, 80), "the mic's 1 ms");
    let v = m.flow(flow.slot).unwrap();
    assert_eq!((v.latency_ns, v.advertised_ns), (1_000_000, 1_000_000));
    assert_eq!(v.fpp, 4, "as granted");
}

/// The channels' records arrive one by one, and one may go again: the flow
/// takes the largest latency, and an ARC read never takes it back.
#[test]
fn an_arc_read_never_replaces_a_record() {
    for (first, second) in [((1, "Vox"), (2, "Gtr")), ((2, "Gtr"), (1, "Vox"))] {
        let (mut m, net, flow) = started();
        net.add("mic", first.1, record(first.0));
        plays_on(&mut m, &net, 1);
        assert_eq!(m.flow(flow.slot).unwrap().advertised_ns, 1_000_000);
        net.add("mic", second.1, record(second.0));
        plays_on(&mut m, &net, 2);
        net.add("mic", "Vox", arc_read(1));
        net.add("mic", "Gtr", arc_read(2));
        plays_on(&mut m, &net, 3);
        assert_eq!(m.flow(flow.slot).unwrap().advertised_ns, 1_000_000);
        assert_eq!(read_at(&m, flow), (104, 80));
    }
}

/// A transmitter set to a lower latency: its flow follows, no larger value
/// is kept; the change is said once, not every tick.
#[test]
fn a_record_s_lower_latency_is_taken_and_said_once() {
    let (mut m, net, flow) = started();
    net.add("mic", "Vox", record(1));
    net.add("mic", "Gtr", record(2));
    plays_on(&mut m, &net, 1);
    let lower = |id| Advertised {
        latency_ns: 500_000,
        ..record(id)
    };
    net.add("mic", "Vox", lower(1));
    net.add("mic", "Gtr", lower(2));
    let log = logged(tracing::Level::INFO, || plays_on(&mut m, &net, 2));
    assert_eq!(m.flow(flow.slot).unwrap().latency_ns, 500_000);
    assert_eq!(log.matches("record").count(), 1, "{log}");
    // A lookup that finds nothing for a moment changes nothing.
    plays_on(&mut m, &Fake::default(), 3);
    assert_eq!(m.flow(flow.slot).unwrap().latency_ns, 500_000);
}

/// The record comes while the request is in flight: the grant is taken.
#[test]
fn a_record_during_the_request_keeps_the_request() {
    let net = Fake::default();
    net.add("mic", "Vox", arc_read(1));
    let mut m = manager();
    m.set(0, Some(sub("Vox", "mic")));
    let r = requests(&m.tick(0, &NONE, &net));
    net.add("mic", "Vox", record(1));
    assert_eq!(m.tick(100 * MS, &NONE, &net), []);
    let granted = Answer::Granted(handle(0, 6));
    assert_eq!(m.answered(r[0].0, granted, 200 * MS), []);
    assert_eq!(m.rx_route(0).map(|r| r.flow), Some(r[0].0.slot));
}

/// Another address of its flow control is another transmitter: the old
/// flow is stopped, the new address asked in the same tick.
#[test]
fn another_flow_control_address_moves_the_channels_at_once() {
    let (mut m, net, _) = started();
    let to = SocketAddrV4::new(MIC_IP, 4456);
    for (id, name) in [(1, "Vox"), (2, "Gtr")] {
        let moved = Advertised {
            control: to,
            ..record(id)
        };
        net.add("mic", name, moved);
    }
    let out = m.tick(S, &[2; MAX_FLOWS], &net);
    assert_eq!(
        stops(&out),
        [(SocketAddrV4::new(MIC_IP, 4455), handle(0, 5))]
    );
    let r = requests(&out);
    assert_eq!((r.len(), r[0].1), (1, to), "{out:?}");
}

/// A joined multicast flow stays joined too.
#[test]
fn a_record_keeps_a_multicast_flow_joined() {
    let net = Shared::default();
    let read = Advertised {
        latency_ns: 0,
        ..adv(PEER_IP, 1)
    };
    net.records.add("peer-device", "TX 1", read);
    net.set("peer-device", mics());
    let mut m = manager();
    m.set(0, Some(sub("TX 1", "peer-device")));
    m.tick(0, &NONE, &net);
    let before = m.rx_route(0).expect("joined").flow;
    let generation = m.rx_plan(before).generation;
    net.records.add("peer-device", "TX 1", adv(PEER_IP, 1));
    assert_eq!(m.tick(S, &[1; MAX_FLOWS], &net), []);
    assert_eq!(m.rx_route(0).map(|r| r.flow), Some(before));
    assert_eq!(m.rx_plan(before).generation, generation);
    assert_eq!(m.flow(before).unwrap().advertised_ns, 2_000_000);
}
