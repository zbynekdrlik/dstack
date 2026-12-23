use super::*;

use std::cell::RefCell;
use std::collections::HashMap;

use crate::flows::control::handle;

const TEST_DEVICE: &str = include_str!("../../../../config/test-device.toml");
const OUR_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 10);
const PEER_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 11);
const OTHER_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 12);
const S: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;

fn cfg() -> DeviceConfig {
    DeviceConfig::from_toml(TEST_DEVICE).expect("config/test-device.toml")
}

fn ports() -> [u16; MAX_FLOWS] {
    std::array::from_fn(|slot| 50_000 + slot as u16)
}

fn manager() -> Manager {
    Manager::new(&cfg(), "test-device", OUR_IP, ports())
}

fn sub(channel: &str, device: &str) -> Subscription {
    Subscription {
        tx_channel: channel.to_string(),
        tx_device: device.to_string(),
    }
}

/// A transmitter's channel record: 4 slots a flow, 24 bits at 96 kHz,
/// 4–16 frames a packet, a 2 ms latency.
fn adv(ip: Ipv4Addr, id: u16) -> Advertised {
    Advertised {
        control: SocketAddrV4::new(ip, 4455),
        tx_channel_id: id,
        nchan: 4,
        bits: 24,
        rate: 96_000,
        dbcp1: 0x1102,
        fpp_min: 4,
        fpp_max: 16,
        latency_ns: 2_000_000,
    }
}

/// The records a test's network holds, changed as the test goes.
#[derive(Default)]
struct Fake(RefCell<HashMap<(String, String), Advertised>>);

impl Fake {
    fn add(&self, device: &str, channel: &str, a: Advertised) {
        self.0
            .borrow_mut()
            .insert((device.to_string(), channel.to_string()), a);
    }

    fn remove(&self, device: &str, channel: &str) {
        self.0
            .borrow_mut()
            .remove(&(device.to_string(), channel.to_string()));
    }
}

impl Resolver for Fake {
    fn lookup(&self, tx_device: &str, tx_channel: &str) -> Option<Advertised> {
        self.0
            .borrow()
            .get(&(tx_device.to_string(), tx_channel.to_string()))
            .copied()
    }
}

/// The peer's TX 1…8 as ids 1…8.
fn peer_network() -> Fake {
    let f = Fake::default();
    for id in 1..=8 {
        f.add("peer-device", &format!("TX {id}"), adv(PEER_IP, id));
    }
    f
}

fn requests(actions: &[Action]) -> Vec<(FlowId, SocketAddrV4, FlowRequest)> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Request { flow, to, req } => Some((*flow, *to, req.clone())),
            Action::Stop { .. } => None,
        })
        .collect()
}

fn stops(actions: &[Action]) -> Vec<(SocketAddrV4, Handle)> {
    actions
        .iter()
        .filter_map(|a| match a {
            Action::Stop { to, handle } => Some((*to, *handle)),
            Action::Request { .. } => None,
        })
        .collect()
}

const NONE: [u64; MAX_FLOWS] = [0; MAX_FLOWS];

#[test]
fn a_subscription_asks_its_transmitter_for_one_flow_of_nchan_slots() {
    let net = peer_network();
    let mut m = manager();
    assert!(m.set(0, Some(sub("TX 3", "peer-device"))));
    assert!(!m.set(32, Some(sub("TX 3", "peer-device"))));
    assert!(m.subscribed());
    let out = m.tick(0, &NONE, &net);
    let r = requests(&out);
    assert_eq!(r.len(), 1, "{out:?}");
    let (flow, to, req) = &r[0];
    assert_eq!(
        *flow,
        FlowId {
            slot: 0,
            generation: 1
        }
    );
    assert_eq!(*to, SocketAddrV4::new(PEER_IP, 4455));
    assert_eq!(
        *req,
        FlowRequest {
            rx_host: "test-device".to_string(),
            rx_flow_name: "1_0".to_string(),
            sample_rate: 96_000,
            bits: 24,
            channels: vec![Some(3), None, None, None],
            fpp: 16,
            rx: SocketAddrV4::new(OUR_IP, 50_000),
        }
    );
    // The RX thread's view: the transmitter, 3 bytes, 4 slots, the larger
    // latency (2 ms = 192 samples) as the playout, read 96 samples after
    // ours (1 ms), the block of 32, not granted yet.
    assert_eq!(
        m.rx_plan(0),
        RxPlan {
            src: Some(PEER_IP),
            bps: 3,
            nslots: 4,
            latency: 192,
            delay: 96,
            block: 32,
            live: false,
            generation: 1,
            group: None,
        }
    );
    assert_eq!(m.rx_route(0), Some(RxRoute { flow: 0, slot: 0 }));
    assert_eq!(m.rx_route(1), None);
    assert_eq!(m.rx_plan(1), RxPlan::default());
    assert_eq!(m.status(0), Some(SubStatus::InProgress));
    assert_eq!(m.status(1), None);
    // Asked once: nothing more while the request is in flight.
    for t in 1..30 {
        assert_eq!(m.tick(t * 100 * MS, &NONE, &net), []);
    }
    let h = handle(0, 7);
    assert_eq!(m.answered(*flow, Answer::Granted(h), 3 * S), []);
    assert!(m.rx_plan(0).live);
    let v = m.flow(0).unwrap();
    assert_eq!(
        v,
        FlowView {
            id: *flow,
            port: 50_000,
            to: *to,
            handle: Some(h),
            group: None,
            channels: vec![Some(3), None, None, None],
            rx: vec![vec![0], vec![], vec![], vec![]],
            bits: 24,
            fpp: 16,
            latency_ns: 2_000_000,
            played_ns: 2_000_000,
            advertised_ns: 2_000_000,
            below_advertised: false,
            device: "peer-device".into(),
        }
    );
    assert_eq!(m.flow(1), None);
    assert_eq!(m.flow_device(0), Some("peer-device"));
    assert_eq!(m.flow_device(1), None);
    assert_eq!(m.flow_device(MAX_FLOWS), None, "no such slot");
}

/// dstack #266: a flow names its transmitter as the subscription writes
/// it (Dante names are case-blind; the status and logs keep the case).
#[test]
fn a_flow_names_its_transmitter_as_the_subscription_writes_it() {
    let net = Fake::default();
    net.add("FOH-Card", "TX 2", adv(PEER_IP, 2));
    let mut m = manager();
    assert!(m.set(0, Some(sub("TX 2", "FOH-Card"))));
    let reqs = requests(&m.tick(0, &NONE, &net));
    assert_eq!(reqs.len(), 1, "one flow asked for");
    let slot = reqs[0].0.slot;
    assert_eq!(m.flow_device(slot), Some("FOH-Card"));
    assert_eq!(m.flow(slot).map(|v| v.device), Some("FOH-Card".to_string()));
}

#[test]
fn channels_group_by_transmitter_and_share_a_slot_per_tx_channel() {
    let net = peer_network();
    net.add("other-device", "TX 1", adv(OTHER_IP, 1));
    let mut m = manager();
    // RX 1 and 2 both want TX 3; then TX 1, 2, 4, 5 of the peer and one of
    // another transmitter.
    for (rx, ch) in [
        (0, "TX 3"),
        (1, "TX 3"),
        (2, "TX 1"),
        (3, "TX 2"),
        (4, "TX 4"),
        (5, "TX 5"),
    ] {
        m.set(rx, Some(sub(ch, "peer-device")));
    }
    m.set(6, Some(sub("TX 1", "other-device")));
    let out = m.tick(0, &NONE, &net);
    let r = requests(&out);
    // dstack #20 (iemmixer, 9.11.2026): a transmitter's flows are asked
    // together, not 9 s apart: two to the peer (TX 5 does not fit the
    // first), one to the other.
    assert_eq!(r.len(), 3, "every flow needed at once: {out:?}");
    assert_eq!(r[0].2.channels, [Some(3), Some(1), Some(2), Some(4)]);
    assert_eq!(r[0].1.ip(), &PEER_IP);
    assert_eq!(r[1].2.channels, [Some(5), None, None, None]);
    assert_eq!(r[1].1.ip(), &PEER_IP);
    assert_eq!(r[2].2.channels, [Some(1), None, None, None]);
    assert_eq!(r[2].1.ip(), &OTHER_IP);
    // Three flows take three slots, so three ports.
    assert_eq!((r[1].0.slot, r[2].0.slot), (1, 2));
    assert_eq!(r[2].2.rx.port(), 50_002);
    assert_eq!(r[2].2.rx_flow_name, "3_0");
    for (rx, slot) in [(0, 0), (1, 0), (2, 1), (3, 2), (4, 3)] {
        assert_eq!(m.rx_route(rx), Some(RxRoute { flow: 0, slot }), "RX {rx}");
    }
    assert_eq!(m.rx_route(5), Some(RxRoute { flow: 1, slot: 0 }));
    for (k, req) in r.iter().enumerate() {
        m.answered(req.0, Answer::Granted(handle(0, k as u16 + 1)), 10 * MS);
    }
    let mut heard = NONE;
    let mut t = 0;
    while t < 9 * S {
        t += 100 * MS;
        for h in heard.iter_mut().take(3) {
            *h += 1;
        }
        assert_eq!(m.tick(t, &heard, &net), [], "at {t}");
    }
    // A later channel whose TX channel a flow carries already joins it
    // without a request.
    m.set(7, Some(sub("TX 4", "peer-device")));
    assert_eq!(requests(&m.tick(t + 100 * MS, &heard, &net)), []);
    assert_eq!(m.rx_route(7), Some(RxRoute { flow: 0, slot: 3 }));
    assert_eq!(
        m.flow(0).unwrap().rx,
        [vec![0, 1], vec![2], vec![3], vec![4, 7]]
    );
}

#[test]
fn a_flow_has_at_most_8_slots_and_never_more_than_our_rx_channels() {
    let net = Fake::default();
    let mut wide = adv(PEER_IP, 1);
    wide.nchan = 64;
    for id in 1..=10 {
        net.add(
            "peer-device",
            &format!("TX {id}"),
            Advertised {
                tx_channel_id: id,
                ..wide
            },
        );
    }
    let mut m = manager();
    for rx in 0..10 {
        m.set(rx, Some(sub(&format!("TX {}", rx + 1), "peer-device")));
    }
    let r = requests(&m.tick(0, &NONE, &net));
    assert_eq!(r[0].2.channels, (1..=8u16).map(Some).collect::<Vec<_>>());
    // A device with two RX channels asks for flows of two slots.
    let mut small = cfg();
    small.rx.truncate(2);
    let mut m = Manager::new(&small, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("TX 1", "peer-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    assert_eq!(r[0].2.channels, [Some(1), None]);
}

/// Runs `m` from `from` to `to` in 100 ms ticks, answering each request
/// with `answer` (or never), and returns every action with its time.
fn run(
    m: &mut Manager,
    net: &Fake,
    from: u64,
    to: u64,
    answer: Option<Answer>,
) -> Vec<(u64, Action)> {
    let mut all = Vec::new();
    let mut t = from;
    while t <= to {
        for a in m.tick(t, &NONE, net) {
            if let (Action::Request { flow, .. }, Some(ans)) = (&a, answer) {
                for b in m.answered(*flow, ans, t) {
                    all.push((t, b));
                }
            }
            all.push((t, a));
        }
        t += 100 * MS;
    }
    all
}

fn request_times(all: &[(u64, Action)]) -> Vec<u64> {
    all.iter()
        .filter(|(_, a)| matches!(a, Action::Request { .. }))
        .map(|(t, _)| t / S)
        .collect()
}

#[test]
fn a_refusing_transmitter_gets_one_request_per_9_s() {
    let net = peer_network();
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    // Ten simulated minutes, every request refused (another sample rate).
    let all = run(
        &mut m,
        &net,
        0,
        600 * S,
        Some(Answer::Refused(status::SAMPLE_RATE_MISMATCH)),
    );
    let times = request_times(&all);
    // 9 s after one failure, then doubling to 72 s.
    assert_eq!(
        times,
        [0, 9, 27, 63, 135, 207, 279, 351, 423, 495, 567],
        "{all:?}"
    );
    assert!(times.windows(2).all(|w| w[1] - w[0] >= 9));
    assert!(times.len() as u64 <= 600 / 9 + 1);
    assert_eq!(
        stops(&all.iter().map(|(_, a)| a.clone()).collect::<Vec<_>>()),
        []
    );
    assert_eq!(m.status(0), Some(SubStatus::TxFail));
    // Too many TX flows reads as such.
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    run(
        &mut m,
        &net,
        0,
        0,
        Some(Answer::Refused(status::TOO_MANY_TX_FLOWS)),
    );
    assert_eq!(m.status(0), Some(SubStatus::TooManyTxFlows));
    assert_eq!(m.rx_plan(0), RxPlan::default());
    assert_eq!(m.rx_route(0), None);
}

#[test]
fn the_wait_doubles_from_9_to_72_s() {
    assert_eq!(
        (0..7).map(retry_after).collect::<Vec<_>>(),
        [9, 9, 18, 36, 72, 72, 72].map(|s| s * S)
    );
    assert_eq!(retry_after(u32::MAX), 72 * S);
}

#[test]
fn a_silent_transmitter_never_has_two_requests_in_flight() {
    let net = peer_network();
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    m.set(1, Some(sub("TX 4", "peer-device")));
    let mut asked = Vec::new();
    let mut t = 0;
    while t <= 600 * S {
        for a in m.tick(t, &NONE, &net) {
            if let Action::Request { flow, .. } = a {
                asked.push((t, flow));
            }
        }
        let in_flight = (0..MAX_FLOWS)
            .filter_map(|s| m.flow(s))
            .filter(|f| f.handle.is_none())
            .count();
        assert!(in_flight <= 1, "at {t}");
        if t < 4 * S {
            assert_eq!(m.status(0), Some(SubStatus::InProgress));
        } else if t < 6 * S {
            // Given up after 4 s.
            assert_eq!(m.status(0), Some(SubStatus::TxFail), "at {t}");
        }
        t += 100 * MS;
    }
    let times: Vec<u64> = asked.iter().map(|(t, _)| t / S).collect();
    // dstack #20: a request with no answer is asked again 2 s after it was
    // given up (4 s), every 6 s for as long as the transmitter stays
    // silent: a starting transmitter answers nothing until its clock is
    // ready, which took mbc-snv 37 s after a reboot (dasio, 10.11.2026),
    // and the 18/36/72 s backoff after three tries turned that into a
    // 2 min silence at stream-obs.
    let every_6_s: Vec<u64> = (0..=100).map(|i| i * 6).collect();
    assert_eq!(times, every_6_s);
    // A grant of an earlier request after all (one of the last
    // MAX_FLOWS given up on): released at once.
    let first = asked[asked.len() - 2].1;
    assert_eq!(
        m.answered(first, Answer::Granted(handle(0, 9)), t),
        [Action::Stop {
            to: SocketAddrV4::new(PEER_IP, 4455),
            handle: handle(0, 9),
        }]
    );
    // Once only; and a refusal of it changes nothing.
    assert_eq!(m.answered(first, Answer::Granted(handle(0, 9)), t), []);
    assert_eq!(m.answered(asked[1].1, Answer::Refused(1), t), []);
}

#[test]
fn a_flow_without_packets_is_stopped_and_resolved_again() {
    let net = peer_network();
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    let h = handle(0, 5);
    m.answered(r[0].0, Answer::Granted(h), 10 * MS);
    // Nothing comes: stopped 6 s after the request, never before.
    for t in 1..60 {
        assert_eq!(m.tick(t * 100 * MS, &NONE, &net), [], "at {t}");
    }
    let out = m.tick(6 * S, &NONE, &net);
    assert_eq!(
        out,
        [Action::Stop {
            to: SocketAddrV4::new(PEER_IP, 4455),
            handle: h,
        }]
    );
    assert_eq!(m.status(0), Some(SubStatus::Unresolved));
    assert_eq!(m.rx_plan(0), RxPlan::default());
    assert_eq!(m.rx_route(0), None);
    // Resolved again, asked again only after the wait (9 s from the last
    // request), in another flow slot.
    for t in 61..90 {
        assert_eq!(m.tick(t * 100 * MS, &NONE, &net), [], "at {t}");
    }
    let r = requests(&m.tick(9 * S, &NONE, &net));
    assert_eq!(r.len(), 1);
    assert_eq!(
        r[0].0,
        FlowId {
            slot: 1,
            generation: 2
        }
    );
    // This time packets come, then stop: the flow is stopped 2 s after the
    // last one (its transmitter's failures ended with the audio).
    let h = handle(1, 6);
    m.answered(r[0].0, Answer::Granted(h), 9 * S + 10 * MS);
    let mut heard = NONE;
    let mut t = 9 * S;
    while t < 20 * S {
        t += 100 * MS;
        heard[1] += 1;
        assert_eq!(m.tick(t, &heard, &net), []);
        assert_eq!(m.status(0), Some(SubStatus::Receiving));
    }
    let last = t;
    while t < last + 2 * S - 100 * MS {
        t += 100 * MS;
        assert_eq!(m.tick(t, &heard, &net), [], "at {t}");
        assert_eq!(m.status(0), Some(SubStatus::Receiving));
    }
    t += 100 * MS;
    let out = m.tick(t, &heard, &net);
    assert_eq!(stops(&out), [(SocketAddrV4::new(PEER_IP, 4455), h)]);
    // Resolved again at once, and asked at once: the last request was 13 s
    // ago, past the wait after one failure (9 s).
    let r = requests(&out);
    assert_eq!(r.len(), 1, "{out:?}");
    assert_eq!(r[0].0.slot, 2);
    assert_eq!(m.status(0), Some(SubStatus::InProgress));
}

#[test]
fn removing_the_last_channel_stops_its_flow() {
    let net = peer_network();
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    m.set(1, Some(sub("TX 1", "peer-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    let h = handle(0, 3);
    m.answered(r[0].0, Answer::Granted(h), MS);
    let mut heard = [1; MAX_FLOWS];
    assert_eq!(m.tick(100 * MS, &heard, &net), []);
    // One channel goes: the flow stays for the other, its slot unrouted.
    m.set(0, None);
    heard[0] += 1;
    assert_eq!(m.tick(200 * MS, &heard, &net), []);
    assert_eq!(m.rx_route(0), None);
    assert_eq!(m.status(0), None);
    assert_eq!(m.rx_route(1), Some(RxRoute { flow: 0, slot: 1 }));
    // The last goes: stopped, once.
    m.set(1, None);
    heard[0] += 1;
    assert_eq!(
        m.tick(300 * MS, &heard, &net),
        [Action::Stop {
            to: SocketAddrV4::new(PEER_IP, 4455),
            handle: h,
        }]
    );
    assert_eq!(m.tick(400 * MS, &heard, &net), []);
    assert_eq!(m.rx_plan(0), RxPlan::default());
    assert!(!m.subscribed());
}

#[test]
fn a_changed_subscription_leaves_its_flow_for_a_new_one() {
    let net = peer_network();
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    let h = handle(0, 3);
    m.answered(r[0].0, Answer::Granted(h), MS);
    let mut heard = NONE;
    heard[0] = 1;
    m.tick(S, &heard, &net);
    assert_eq!(m.status(0), Some(SubStatus::Receiving));
    // The same channel set to another TX channel of the same transmitter.
    m.set(0, Some(sub("TX 1", "peer-device")));
    heard[0] += 1;
    let out = m.tick(2 * S, &heard, &net);
    assert_eq!(stops(&out), [(SocketAddrV4::new(PEER_IP, 4455), h)]);
    assert_eq!(requests(&out), []);
    assert_eq!(m.status(0), Some(SubStatus::Unresolved));
    let all = run(&mut m, &net, 2 * S + 100 * MS, 12 * S, None);
    assert_eq!(request_times(&all), [9]);
    let Action::Request { req, .. } = &all[0].1 else {
        panic!("{all:?}");
    };
    assert_eq!(req.channels, [Some(1), None, None, None]);
}

#[test]
fn statuses_move_unresolved_in_progress_receiving() {
    let net = Fake::default();
    let mut m = manager();
    m.set(4, Some(sub("TX 3", "peer-device")));
    assert_eq!(m.changed(), [4]);
    assert_eq!(m.status(4), Some(SubStatus::Unresolved));
    assert_eq!(SubStatus::Unresolved.code(), 1);
    // No record: nothing asked, still unresolved.
    assert_eq!(m.tick(0, &NONE, &net), []);
    assert_eq!(m.changed(), Vec::<usize>::new());
    net.add("peer-device", "TX 3", adv(PEER_IP, 3));
    let r = requests(&m.tick(100 * MS, &NONE, &net));
    assert_eq!(m.status(4), Some(SubStatus::InProgress));
    assert_eq!(SubStatus::InProgress.code(), 8);
    assert_eq!(m.changed(), [4]);
    m.answered(r[0].0, Answer::Granted(handle(0, 1)), 200 * MS);
    assert_eq!(m.status(4), Some(SubStatus::InProgress));
    let mut heard = NONE;
    heard[0] = 3;
    m.tick(300 * MS, &heard, &net);
    assert_eq!(m.status(4), Some(SubStatus::Receiving));
    assert_eq!(SubStatus::Receiving.code(), 0x0101_0009);
    assert_eq!(m.changed(), [4]);
    assert_eq!(m.changed(), Vec::<usize>::new());
    // Quiet: in progress again; then stopped and unresolved.
    m.tick(2 * S + 300 * MS, &heard, &net);
    assert_eq!(m.status(4), Some(SubStatus::InProgress));
    m.tick(6 * S + 100 * MS, &heard, &net);
    assert_eq!(m.status(4), Some(SubStatus::Unresolved));
    // Unsubscribed: no status.
    m.set(4, None);
    assert_eq!(m.status(4), None);
    assert_eq!(m.changed(), [4]);
    assert_eq!(SubStatus::TooManyTxFlows.code(), 0x14);
    assert_eq!(SubStatus::TxFail.code(), 0x15);
}

#[test]
fn a_changed_subscription_reads_unresolved_before_the_next_tick() {
    // ARC 0x3010 sets a subscription and Dante Controller reads 0x3000
    // right after (plan Task 6): until the next tick the channel's route
    // still points at the flow of its old subscription, whose status is
    // not the new one's.
    let net = peer_network();
    let mut m = manager();
    m.set(4, Some(sub("TX 3", "peer-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    m.answered(r[0].0, Answer::Granted(handle(0, 1)), 100 * MS);
    let mut heard = NONE;
    heard[0] = 3;
    m.tick(200 * MS, &heard, &net);
    assert_eq!(m.status(4), Some(SubStatus::Receiving));
    assert_eq!(m.changed(), [4]);
    // Another TX channel of the same transmitter: not received yet.
    m.set(4, Some(sub("TX 5", "peer-device")));
    assert_eq!(m.status(4), Some(SubStatus::Unresolved));
    assert_eq!(m.changed(), [4]);
    // The same subscription again changes nothing.
    m.set(4, Some(sub("TX 5", "peer-device")));
    assert_eq!(m.changed(), Vec::<usize>::new());
}

#[test]
fn a_transmitter_we_cannot_receive_is_never_asked() {
    let net = Fake::default();
    // Another sample rate.
    net.add(
        "peer-device",
        "TX 1",
        Advertised {
            rate: 48_000,
            ..adv(PEER_IP, 1)
        },
    );
    // Records of one transmitter that disagree on the width.
    net.add("other-device", "TX 1", adv(OTHER_IP, 1));
    net.add(
        "other-device",
        "TX 2",
        Advertised {
            bits: 32,
            ..adv(OTHER_IP, 2)
        },
    );
    // No frame count fits one datagram above its least.
    net.add(
        "third-device",
        "TX 1",
        Advertised {
            fpp_min: 200,
            fpp_max: 256,
            bits: 32,
            nchan: 8,
            ..adv(Ipv4Addr::new(10, 0, 0, 13), 1)
        },
    );
    let mut m = manager();
    m.set(0, Some(sub("TX 1", "peer-device")));
    m.set(1, Some(sub("TX 1", "other-device")));
    m.set(2, Some(sub("TX 2", "other-device")));
    m.set(3, Some(sub("TX 1", "third-device")));
    assert_eq!(run(&mut m, &net, 0, 60 * S, None), []);
    // Another rate is a format mismatch, as Dante Controller names it.
    assert_eq!(m.status(0), Some(SubStatus::ChannelFormat));
    assert_eq!(m.status(1), Some(SubStatus::Unresolved));
    assert_eq!(m.status(2), Some(SubStatus::Unresolved));
    assert_eq!(m.status(3), Some(SubStatus::TxFail));
    // A record that goes away leaves the channel unresolved, its status
    // kept until it is asked again.
    net.remove("other-device", "TX 2");
    let r = requests(&m.tick(61 * S, &NONE, &net));
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].1.ip(), &OTHER_IP);
}

#[test]
fn fpp_is_the_transmitter_s_most_within_one_datagram() {
    let a = adv(PEER_IP, 1);
    assert_eq!(fpp_for(&a, 4), Some(16));
    // 8 slots of 4 bytes: (1472 − 9) / 32 = 45 frames.
    let wide = Advertised {
        fpp_max: 256,
        bits: 32,
        ..a
    };
    assert_eq!(fpp_for(&wide, 8), Some(45));
    // One slot of 2 bytes: our FPP_MAX (256) bounds it, not the datagram.
    let narrow = Advertised {
        fpp_max: 1000,
        bits: 16,
        ..a
    };
    assert_eq!(fpp_for(&narrow, 1), Some(256));
    // The least is above what fits; no slot; no width.
    assert_eq!(
        fpp_for(
            &Advertised {
                fpp_min: 46,
                ..wide
            },
            8
        ),
        None
    );
    assert_eq!(
        fpp_for(
            &Advertised {
                fpp_min: 45,
                ..wide
            },
            8
        ),
        Some(45)
    );
    assert_eq!(fpp_for(&a, 0), None);
    assert_eq!(fpp_for(&Advertised { bits: 0, ..a }, 4), None);
    assert_eq!(
        fpp_for(
            &Advertised {
                fpp_max: 0,
                fpp_min: 0,
                ..a
            },
            4
        ),
        None
    );
}

#[test]
fn the_latency_is_the_larger_of_the_transmitter_s_and_ours() {
    let net = Fake::default();
    net.add(
        "peer-device",
        "TX 1",
        Advertised {
            latency_ns: 500_000,
            ..adv(PEER_IP, 1)
        },
    );
    let mut m = manager();
    m.set(0, Some(sub("TX 1", "peer-device")));
    m.tick(0, &NONE, &net);
    // Ours: 1 ms, 96 samples.
    assert_eq!(m.rx_plan(0).latency, 96);
    assert_eq!(m.flow(0).unwrap().latency_ns, 1_000_000);
}

#[test]
fn stop_all_stops_every_granted_flow_once() {
    let net = peer_network();
    net.add("other-device", "TX 1", adv(OTHER_IP, 1));
    let mut m = manager();
    m.set(0, Some(sub("TX 1", "peer-device")));
    m.set(1, Some(sub("TX 1", "other-device")));
    m.set(2, Some(sub("TX 9", "peer-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    assert_eq!(r.len(), 2);
    // One granted, one still asked for.
    m.answered(r[0].0, Answer::Granted(handle(0, 4)), MS);
    assert_eq!(
        m.stop_all(),
        [Action::Stop {
            to: SocketAddrV4::new(PEER_IP, 4455),
            handle: handle(0, 4),
        }]
    );
    assert_eq!(m.stop_all(), []);
    for s in 0..MAX_FLOWS {
        assert_eq!(m.rx_plan(s), RxPlan::default());
    }
    assert!((0..32).all(|rx| m.rx_route(rx).is_none()));
    // The one still asked for: a grant that comes after all is released.
    assert_eq!(
        m.answered(r[1].0, Answer::Granted(handle(0, 5)), 2 * MS),
        [Action::Stop {
            to: SocketAddrV4::new(OTHER_IP, 4455),
            handle: handle(0, 5),
        }]
    );
}

/// A flow of a transmitter no test asks, holding a slot (the slot
/// choice's tests).
fn held() -> Option<Flow> {
    Some(Flow {
        generation: 1,
        to: SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 99), 4455),
        slots: vec![Some(1)],
        bits: 24,
        fpp: 16,
        latency_ns: 1_000_000,
        device: "held-device".to_string(),
        name: "held-device".to_string(),
        advertised_ns: 1_000_000,
        advert: adv(Ipv4Addr::new(10, 0, 0, 99), 1),
        since: 0,
        handle: None,
        group: None,
        heard: None,
        packets: 0,
        upgrade: false,
        resend: None,
        resend_known: false,
        resend_multicast_noted: false,
    })
}

#[test]
fn a_new_flow_takes_the_slot_freed_longest_ago() {
    let mut m = manager();
    assert_eq!(m.free_slot(), Some(0));
    // Never used first, lowest first.
    m.freed[0] = Some(5);
    assert_eq!(m.free_slot(), Some(1));
    // Then the one freed longest ago.
    for s in 0..MAX_FLOWS {
        m.freed[s] = Some(100 - s as u64);
    }
    assert_eq!(m.free_slot(), Some(31));
    m.flows[31] = held();
    assert_eq!(m.free_slot(), Some(30));
    m.freed[3] = Some(1);
    assert_eq!(m.free_slot(), Some(3));
    for s in 0..MAX_FLOWS {
        m.flows[s] = held();
    }
    assert_eq!(m.free_slot(), None);
    // Every slot taken: a subscription waits, unresolved, nothing asked.
    let net = peer_network();
    m.set(0, Some(sub("TX 1", "peer-device")));
    assert_eq!(m.tick(0, &NONE, &net), []);
    assert_eq!(m.status(0), Some(SubStatus::Unresolved));
    // In use: a failed request's slot is not the next one's.
    let mut m = manager();
    m.set(0, Some(sub("TX 1", "peer-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    assert_eq!(r[0].0.slot, 0);
    m.answered(r[0].0, Answer::Failed, 0);
    let r = requests(&m.tick(9 * S, &NONE, &net));
    assert_eq!(r[0].0.slot, 1, "not the slot just freed");
}

#[test]
fn an_answer_maps_the_client_s_result() {
    assert_eq!(Answer::of(&Ok(handle(1, 2))), Answer::Granted(handle(1, 2)));
    assert_eq!(
        Answer::of(&Err(ClientError::Refused(0x0315))),
        Answer::Refused(0x0315)
    );
    assert_eq!(Answer::of(&Err(ClientError::Timeout)), Answer::Failed);
    assert_eq!(Answer::of(&Err(ClientError::NoHandle)), Answer::Failed);
}

#[test]
fn a_loaded_state_subscribes_every_channel_it_lists() {
    let net = peer_network();
    let mut subs = vec![None; 32];
    subs[2] = Some(sub("TX 2", "peer-device"));
    subs[31] = Some(sub("TX 2", "peer-device"));
    let mut m = manager();
    m.load(&subs);
    assert_eq!(m.subscription(2), Some(&sub("TX 2", "peer-device")));
    assert_eq!(m.subscription(0), None);
    let r = requests(&m.tick(0, &NONE, &net));
    assert_eq!(r[0].2.channels, [Some(2), None, None, None]);
    assert_eq!(m.rx_route(31), Some(RxRoute { flow: 0, slot: 0 }));
    // Setting the same subscription again changes nothing.
    assert!(m.set(2, Some(sub("TX 2", "peer-device"))));
    assert_eq!(m.tick(100 * MS, &NONE, &net), []);
    assert_eq!(m.rx_route(2), Some(RxRoute { flow: 0, slot: 0 }));
}

#[test]
fn transmitters_with_nothing_pending_are_forgotten_after_their_wait() {
    let net = peer_network();
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    m.answered(r[0].0, Answer::Granted(handle(0, 1)), MS);
    let mut heard = NONE;
    heard[0] = 1;
    m.tick(S, &heard, &net);
    m.set(0, None);
    heard[0] = 2;
    assert_eq!(stops(&m.tick(2 * S, &heard, &net)).len(), 1);
    assert!(
        m.peers.contains_key(&SocketAddrV4::new(PEER_IP, 4455)),
        "kept until its wait is over"
    );
    m.tick(9 * S - 1, &heard, &net);
    assert!(m.peers.contains_key(&SocketAddrV4::new(PEER_IP, 4455)));
    m.tick(9 * S, &heard, &net);
    assert!(!m.peers.contains_key(&SocketAddrV4::new(PEER_IP, 4455)));
    // A new subscription asks at once.
    m.set(0, Some(sub("TX 3", "peer-device")));
    assert_eq!(requests(&m.tick(9 * S + 1, &heard, &net)).len(), 1);
}

#[test]
fn a_transmitter_is_kept_while_it_has_a_flow_or_failures() {
    let net = peer_network();
    net.add("other-device", "TX 1", adv(OTHER_IP, 1));
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    m.set(1, Some(sub("TX 1", "other-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    assert_eq!(r.len(), 2);
    // The peer's flow runs; the other refuses, then is unsubscribed.
    m.answered(r[0].0, Answer::Granted(handle(0, 1)), MS);
    m.answered(r[1].0, Answer::Refused(0x0302), MS);
    m.set(1, None);
    let mut heard = NONE;
    for t in 1..=60u64 {
        heard[0] = t;
        assert_eq!(m.tick(t * S, &heard, &net), [], "at {t} s");
    }
    // A minute on: the peer for its flow, the other for its failure (its
    // wait grows if it is asked again).
    assert!(m.peers.contains_key(&SocketAddrV4::new(PEER_IP, 4455)));
    assert_eq!(m.peers[&SocketAddrV4::new(OTHER_IP, 4455)].failures, 1);
    // Another transmitter's flow never keeps one that has nothing.
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    m.set(1, Some(sub("TX 1", "other-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    m.answered(r[0].0, Answer::Granted(handle(0, 1)), MS);
    m.answered(r[1].0, Answer::Granted(handle(0, 2)), MS);
    let mut heard = [1; MAX_FLOWS];
    m.tick(S, &heard, &net);
    m.set(1, None);
    heard = [2; MAX_FLOWS];
    assert_eq!(stops(&m.tick(2 * S, &heard, &net)).len(), 1);
    heard = [3; MAX_FLOWS];
    m.tick(10 * S, &heard, &net);
    assert!(m.peers.contains_key(&SocketAddrV4::new(PEER_IP, 4455)));
    assert!(!m.peers.contains_key(&SocketAddrV4::new(OTHER_IP, 4455)));
}

#[test]
fn an_answer_for_another_flow_of_the_slot_changes_nothing() {
    let net = peer_network();
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    let id = r[0].0;
    let other = FlowId {
        slot: id.slot,
        generation: id.generation + 1,
    };
    assert_eq!(m.answered(other, Answer::Granted(handle(0, 1)), MS), []);
    assert!(!m.rx_plan(0).live);
    assert_eq!(m.answered(other, Answer::Refused(0x0315), MS), []);
    assert_eq!(m.status(0), Some(SubStatus::InProgress));
    // Its own answer counts, once.
    m.answered(id, Answer::Granted(handle(0, 2)), MS);
    assert!(m.rx_plan(0).live);
    assert_eq!(m.answered(id, Answer::Granted(handle(0, 3)), MS), []);
    assert_eq!(m.flow(0).unwrap().handle, Some(handle(0, 2)));
}

#[test]
fn flows_that_stay_silent_twice_double_the_wait() {
    let net = peer_network();
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    // Granted at once, silent every time: stopped 6 s after each request.
    let mut asked = Vec::new();
    let mut stopped = Vec::new();
    let mut t = 0;
    while t <= 60 * S {
        for a in m.tick(t, &NONE, &net) {
            match a {
                Action::Request { flow, .. } => {
                    asked.push(t / S);
                    m.answered(flow, Answer::Granted(handle(0, 1)), t);
                }
                Action::Stop { .. } => stopped.push(t / S),
            }
        }
        t += 100 * MS;
    }
    // 9 s after one failure, 18 s after two, 36 s after three.
    assert_eq!(asked, [0, 9, 27]);
    assert_eq!(stopped, [6, 15, 33]);
}

#[test]
fn a_status_code_reads_back_as_its_status_and_others_as_none() {
    for s in [
        SubStatus::Unresolved,
        SubStatus::InProgress,
        SubStatus::TooManyTxFlows,
        SubStatus::TxFail,
        SubStatus::Receiving,
    ] {
        assert_eq!(SubStatus::from_code(s.code()), Some(s));
    }
    assert_eq!(SubStatus::from_code(0), None);
    // The low half decides, whatever the receiver detail (dstack #44).
    assert_eq!(SubStatus::from_code(9), Some(SubStatus::Receiving));
    assert_eq!(SubStatus::from_code(6), None);
}

/// A wireless mic as the ARC directory offers it: 2 slots, fpp 4 only.
fn mic(id: u16) -> Advertised {
    Advertised {
        control: SocketAddrV4::new(MIC_IP, 4455),
        tx_channel_id: id,
        nchan: 2,
        bits: 24,
        rate: 96_000,
        dbcp1: 0x1102,
        fpp_min: 4,
        fpp_max: 4,
        latency_ns: 0,
    }
}

const MIC_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 12);

/// `seconds` of ticks; each request to the mic is answered by `mic_answer`
/// for its fpp, every other request is granted. The requests (time in s,
/// transmitter, fpp).
fn run_with_mic(
    m: &mut Manager,
    net: &Fake,
    seconds: u64,
    mic_answer: impl Fn(u16) -> Answer,
) -> Vec<(u64, Ipv4Addr, u16)> {
    let mut asked = Vec::new();
    let mut t = 0;
    let mut cookie = 0u8;
    while t <= seconds * S {
        for a in m.tick(t, &NONE, net) {
            if let Action::Request { flow, to, req } = &a {
                asked.push((t / S, *to.ip(), req.fpp));
                cookie = cookie.wrapping_add(1);
                let answer = if *to.ip() == MIC_IP {
                    mic_answer(req.fpp)
                } else {
                    Answer::Granted([0, 0, 0, 1, 0, cookie])
                };
                m.answered(*flow, answer, t);
            }
        }
        t += 100 * MS;
    }
    asked
}

#[test]
fn a_transmitter_refusing_the_fpp_with_0x0314_is_asked_again_with_a_larger_one() {
    // iemmixer, 31.10.2026: a 2-channel wireless mic with a free flow
    // answered our fpp-4 request with 0x0314 every 72 s (dstack #1).
    let net = peer_network();
    net.add("mic", "Vox", mic(1));
    let mut m = manager();
    m.set(0, Some(sub("Vox", "mic")));
    m.set(1, Some(sub("TX 1", "peer-device")));
    let asked = run_with_mic(&mut m, &net, 60, |fpp| {
        if fpp < 16 {
            Answer::Refused(0x0314)
        } else {
            Answer::Granted([0, 0, 0, 9, 0, 9])
        }
    });
    let to_mic: Vec<u16> = asked
        .iter()
        .filter(|(_, ip, _)| *ip == MIC_IP)
        .map(|&(_, _, fpp)| fpp)
        .collect();
    // The test sends no audio, so a granted flow expires and is asked for
    // again: at 16, the step it was granted.
    assert_eq!(&to_mic[..3], [4, 8, 16], "{asked:?}");
    assert!(to_mic[3..].iter().all(|&f| f == 16), "{asked:?}");
    // The other transmitter keeps its own fpp (its most, 16).
    let to_peer: Vec<u16> = asked
        .iter()
        .filter(|(_, ip, _)| *ip == PEER_IP)
        .map(|&(_, _, fpp)| fpp)
        .collect();
    assert!(
        !to_peer.is_empty() && to_peer.iter().all(|&f| f == 16),
        "{asked:?}"
    );
    // The step is kept: a new subscription to the mic asks 16 at once.
    m.set(2, Some(sub("Vox", "mic")));
    m.set(0, None);
    let again = run_with_mic(&mut m, &net, 30, |_| Answer::Granted([0, 0, 0, 9, 0, 7]));
    assert!(
        again
            .iter()
            .filter(|(_, ip, _)| *ip == MIC_IP)
            .all(|&(_, _, fpp)| fpp == 16),
        "{again:?}"
    );
}

#[test]
fn the_fpp_steps_stop_at_32_and_the_refusal_then_counts_as_a_failure() {
    let net = Fake::default();
    net.add("mic", "Vox", mic(1));
    let mut m = manager();
    m.set(0, Some(sub("Vox", "mic")));
    let asked = run_with_mic(&mut m, &net, 200, |_| Answer::Refused(0x0314));
    let fpps: Vec<u16> = asked.iter().map(|&(_, _, fpp)| fpp).collect();
    assert_eq!(&fpps[..4], [4, 8, 16, 32], "{asked:?}");
    assert!(fpps[4..].iter().all(|&f| f == 32), "{asked:?}");
    // After the last step the transmitter's failures back off as any
    // refusal does (9, 18, 36, 72 s), never faster than 9 s.
    let times: Vec<u64> = asked.iter().map(|&(t, _, _)| t).collect();
    assert!(times.windows(2).all(|w| w[1] - w[0] >= 9), "{times:?}");
    assert!(times.len() <= 3 + 1 + 200 / 9, "{times:?}");
    assert_eq!(m.status(0), Some(SubStatus::TxFail));
}

#[test]
fn the_fpp_steps_are_kept_for_at_most_64_transmitters() {
    // One RX channel per transmitter, each a mic that refuses fpp 4.
    let net = Fake::default();
    let mut cfg = cfg();
    cfg.rx = (1..=65).map(|i| format!("RX {i}")).collect();
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    for i in 0..65u8 {
        let mut a = mic(1);
        a.control = SocketAddrV4::new(Ipv4Addr::new(10, 0, 1, i), 4455);
        net.add(&format!("mic-{i}"), "Vox", a);
        m.set(usize::from(i), Some(sub("Vox", &format!("mic-{i}"))));
    }
    let asked = run_with_mic_all(&mut m, &net, 400, |fpp| {
        if fpp < 8 {
            Answer::Refused(0x0314)
        } else {
            Answer::Granted([0, 0, 0, 9, 0, 9])
        }
    });
    let stepped = (0..65u8)
        .filter(|&i| {
            let ip = Ipv4Addr::new(10, 0, 1, i);
            asked.iter().any(|&(_, to, fpp)| to == ip && fpp == 8)
        })
        .count();
    assert_eq!(stepped, 64, "{asked:?}");
}

/// [`run_with_mic`] for transmitters on 10.0.1.x: each answered by
/// `answer` for its fpp.
fn run_with_mic_all(
    m: &mut Manager,
    net: &Fake,
    seconds: u64,
    answer: impl Fn(u16) -> Answer,
) -> Vec<(u64, Ipv4Addr, u16)> {
    let mut asked = Vec::new();
    let mut t = 0;
    while t <= seconds * S {
        for a in m.tick(t, &NONE, net) {
            if let Action::Request { flow, to, req } = &a {
                asked.push((t / S, *to.ip(), req.fpp));
                m.answered(*flow, answer(req.fpp), t);
            }
        }
        t += 100 * MS;
    }
    asked
}

#[test]
fn an_fpp_step_leaves_other_transmitters_channels_alone() {
    let net = peer_network();
    net.add("mic", "Vox", mic(1));
    let mut m = manager();
    m.set(0, Some(sub("Vox", "mic")));
    m.set(1, Some(sub("TX 1", "peer-device")));
    let actions = m.tick(0, &NONE, &net);
    let reqs = requests(&actions);
    assert_eq!(reqs.len(), 2, "{actions:?}");
    for (flow, to, _) in &reqs {
        if *to.ip() == PEER_IP {
            m.answered(*flow, Answer::Granted([0, 0, 0, 1, 0, 1]), 0);
        }
    }
    let before = m.status(1);
    for (flow, to, _) in &reqs {
        if *to.ip() == MIC_IP {
            m.answered(*flow, Answer::Refused(0x0314), 0);
        }
    }
    assert_ne!(before, Some(SubStatus::Unresolved), "granted: routed");
    assert_eq!(m.status(1), before, "the peer's channel keeps its flow");
    assert_ne!(
        m.status(0),
        Some(SubStatus::TxFail),
        "a step is no failure: the mic's channel waits for its next request"
    );
}

#[test]
fn a_flow_needing_a_later_playout_delays_only_its_own_channels() {
    // iemmixer's box, 31.10.2026: device latency 24 samples (250 us at
    // 96 kHz), the mic granted only at fpp 32. Its flow plays out at 32,
    // 8 samples after the device latency; the stage rack's flow stays at
    // 24 (owner: a slow source must not raise the others' latency).
    let mut cfg = cfg();
    cfg.latency_ns = 250_000;
    cfg.block = 16;
    let net = Fake::default();
    net.add("mic", "Vox", mic(1));
    let mut rack = adv(PEER_IP, 1);
    rack.latency_ns = 0;
    net.add("rack", "TX 1", rack);
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("Vox", "mic")));
    m.set(1, Some(sub("TX 1", "rack")));
    run_with_mic(&mut m, &net, 30, |fpp| {
        if fpp < 32 {
            Answer::Refused(0x0314)
        } else {
            Answer::Granted([0, 0, 0, 9, 0, 9])
        }
    });
    let mic_plan = m.rx_plan(m.rx_route(0).expect("the mic routed").flow);
    // P_flow 32 needs a delay of 8, read in whole blocks of 16: 16, so
    // it plays out at 40 (the value that played clean on the box).
    assert_eq!(
        (mic_plan.latency, mic_plan.delay, mic_plan.block),
        (40, 16, 16)
    );
    let rack_plan = m.rx_plan(m.rx_route(1).expect("the rack routed").flow);
    assert_eq!((rack_plan.latency, rack_plan.delay), (24, 0));
}

#[test]
fn a_latency_in_ns_is_its_nearest_whole_samples() {
    // dasio, 1.11.2026: P = 333 333 ns is 31.99997 samples at 96 kHz.
    // Cut down to 31, the 1 ms source (96) needs a delay of 65, two
    // blocks of 64: a round trip of 351 samples where 32 gives 288.
    let mut cfg = cfg();
    cfg.latency_ns = 333_333;
    cfg.block = 64;
    let net = Fake::default();
    net.add("Mics-01", "Vox", advertised_mic());
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("Vox", "Mics-01")));
    run_with_mic(&mut m, &net, 1, |_| Answer::Granted([0, 0, 0, 9, 0, 9]));
    let slot = m.rx_route(0).expect("routed").flow;
    assert_eq!((m.rx_plan(slot).latency, m.rx_plan(slot).delay), (96, 64));
}

/// The mic as its channel record advertises it: 1 ms, fpp 32 only.
fn advertised_mic() -> Advertised {
    Advertised {
        latency_ns: 1_000_000,
        fpp_min: 32,
        fpp_max: 32,
        ..mic(1)
    }
}

#[test]
fn an_advertised_latency_is_honoured_and_an_override_goes_below_it_marked() {
    let mut cfg = cfg();
    cfg.latency_ns = 250_000;
    cfg.block = 16;
    let net = Fake::default();
    net.add("Mics-01", "Vox", advertised_mic());
    // By default the advertised 1 ms (96 samples at 96 kHz) is honoured.
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("Vox", "Mics-01")));
    run_with_mic(&mut m, &net, 1, |_| Answer::Granted([0, 0, 0, 9, 0, 9]));
    let slot = m.rx_route(0).expect("routed").flow;
    // 96 needs 72 more than our 24: 80 in whole blocks of 16.
    assert_eq!((m.rx_plan(slot).latency, m.rx_plan(slot).delay), (104, 80));
    let v = m.flow(slot).unwrap();
    assert_eq!((v.advertised_ns, v.below_advertised), (1_000_000, false));
    // The owner's approval for this device: 32 samples, marked below.
    cfg.playout_override.insert("mics-01".to_string(), 32);
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("Vox", "Mics-01")));
    run_with_mic(&mut m, &net, 1, |_| Answer::Granted([0, 0, 0, 9, 0, 9]));
    let slot = m.rx_route(0).expect("routed").flow;
    assert_eq!((m.rx_plan(slot).latency, m.rx_plan(slot).delay), (40, 16));
    assert!(m.flow(slot).unwrap().below_advertised);
    // Never below the flow's fpp, nor our own latency.
    cfg.playout_override.insert("mics-01".to_string(), 8);
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("Vox", "Mics-01")));
    run_with_mic(&mut m, &net, 1, |_| Answer::Granted([0, 0, 0, 9, 0, 9]));
    let slot = m.rx_route(0).expect("routed").flow;
    assert_eq!(
        m.rx_plan(slot).latency,
        40,
        "at least its fpp, in whole blocks"
    );
    cfg.latency_ns = 1_000_000;
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("Vox", "Mics-01")));
    run_with_mic(&mut m, &net, 1, |_| Answer::Granted([0, 0, 0, 9, 0, 9]));
    let slot = m.rx_route(0).expect("routed").flow;
    assert_eq!(m.rx_plan(slot).latency, 96, "at least our latency");
    assert!(!m.flow(slot).unwrap().below_advertised);
}

#[test]
fn a_changed_record_restarts_the_flow_from_it() {
    // iemmixer, 31.10.2026: the mic's flow went up from its ARC read (fpp
    // 4, no latency); its channel record (1 ms, fpp 32) came later and
    // never replaced it.
    let net = Fake::default();
    let arc = Advertised {
        latency_ns: 0,
        ..mic(1)
    };
    net.add("mic", "Vox", arc);
    let mut m = manager();
    m.set(0, Some(sub("Vox", "mic")));
    let r = requests(&m.tick(0, &NONE, &net));
    assert_eq!(r[0].2.fpp, 4);
    let h = handle(0, 5);
    m.answered(r[0].0, Answer::Granted(h), MS);
    let mut heard = [1; MAX_FLOWS];
    assert_eq!(
        m.tick(100 * MS, &heard, &net),
        [],
        "the same record: nothing"
    );
    // A lookup that finds nothing for a moment changes nothing.
    let empty = Fake::default();
    heard[0] += 1;
    assert_eq!(m.tick(200 * MS, &heard, &empty), []);
    assert!(m.rx_route(0).is_some());
    // The record changes: the flow stops, and is asked for again from it.
    net.add("mic", "Vox", advertised_mic());
    heard[0] += 1;
    let out = m.tick(300 * MS, &heard, &net);
    assert!(
        out.contains(&Action::Stop {
            to: SocketAddrV4::new(MIC_IP, 4455),
            handle: h
        }),
        "{out:?}"
    );
    let mut asked = requests(&out);
    let mut t = 400 * MS;
    while asked.is_empty() && t < 20 * S {
        asked = requests(&m.tick(t, &heard, &net));
        t += 100 * MS;
    }
    assert_eq!(asked.len(), 1, "asked again");
    assert_eq!(asked[0].2.fpp, 32, "from the record");
    let v = m.flow(asked[0].0.slot).unwrap();
    assert_eq!(v.advertised_ns, 1_000_000);
}

#[test]
fn a_changed_record_gives_up_a_flow_still_asked_for() {
    let net = Fake::default();
    net.add(
        "mic",
        "Vox",
        Advertised {
            latency_ns: 0,
            ..mic(1)
        },
    );
    let mut m = manager();
    m.set(0, Some(sub("Vox", "mic")));
    let r = requests(&m.tick(0, &NONE, &net));
    net.add("mic", "Vox", advertised_mic());
    m.tick(100 * MS, &NONE, &net);
    assert_eq!(m.flow(r[0].0.slot), None, "given up");
    // Its grant, late, is stopped at once.
    assert_eq!(
        m.answered(r[0].0, Answer::Granted(handle(0, 6)), 200 * MS),
        [Action::Stop {
            to: SocketAddrV4::new(MIC_IP, 4455),
            handle: handle(0, 6)
        }]
    );
}

#[test]
fn a_changed_record_gives_up_its_own_flow_whatever_other_flows_carry() {
    let net = peer_network();
    net.add(
        "mic",
        "Vox",
        Advertised {
            latency_ns: 0,
            ..mic(1)
        },
    );
    let mut m = manager();
    m.set(0, Some(sub("Vox", "mic")));
    m.set(1, Some(sub("TX 1", "peer-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    assert_eq!(r.len(), 2, "one flow each");
    let mic_flow = r.iter().find(|(_, to, _)| *to.ip() == MIC_IP).unwrap().0;
    let peer_flow = r.iter().find(|(_, to, _)| *to.ip() == PEER_IP).unwrap().0;
    m.answered(peer_flow, Answer::Granted(handle(0, 1)), MS);
    net.add("mic", "Vox", advertised_mic());
    m.tick(100 * MS, &[1; MAX_FLOWS], &net);
    assert_eq!(m.flow(mic_flow.slot), None, "the mic's flow is given up");
    assert!(m.flow(peer_flow.slot).is_some(), "the other flow stays");
    assert!(m.rx_route(1).is_some());
}

#[test]
fn our_flow_names_carry_our_process_id() {
    let mut cfg = cfg();
    cfg.process_id = 3;
    let net = peer_network();
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("TX 3", "peer-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    assert_eq!(r[0].2.rx_flow_name, "1_3");
}

#[test]
fn a_latency_set_live_moves_every_flow_s_playout() {
    // Dante Controller sets the device latency while a flow runs: the next
    // plan reads it. Our 250 us (24) under the mic's 1 ms (96): 104 with
    // the block delay of 80; at our new 2 ms (192), the mic's flow plays
    // at ours with no delay.
    let mut cfg = cfg();
    cfg.latency_ns = 250_000;
    cfg.block = 16;
    let net = Fake::default();
    net.add("Mics-01", "Vox", advertised_mic());
    let mut m = Manager::new(&cfg, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("Vox", "Mics-01")));
    run_with_mic(&mut m, &net, 1, |_| Answer::Granted([0, 0, 0, 9, 0, 9]));
    let slot = m.rx_route(0).expect("routed").flow;
    assert_eq!((m.rx_plan(slot).latency, m.rx_plan(slot).delay), (104, 80));
    m.set_latency(2_000_000);
    assert_eq!((m.rx_plan(slot).latency, m.rx_plan(slot).delay), (192, 0));
}

/// `flow_slots` (dstack #1): with one slot, a second transmitter waits for
/// it; no flow ever takes a slot past the device's sockets.
#[test]
fn flows_take_only_the_device_s_flow_slots() {
    let net = peer_network();
    let other = std::net::Ipv4Addr::new(10, 0, 0, 12);
    net.add("other-device", "TX 1", adv(other, 1));
    let mut one = cfg();
    one.flow_slots = 1;
    let mut m = Manager::new(&one, "test-device", OUR_IP, ports());
    m.set(0, Some(sub("TX 1", "peer-device")));
    m.set(1, Some(sub("TX 1", "other-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!(r[0].0.slot, 0);
    assert!((1..MAX_FLOWS).all(|s| m.flow(s).is_none()));
    // The default opens every slot: both transmitters at once.
    let mut m = Manager::new(&cfg(), "test-device", OUR_IP, ports());
    m.set(0, Some(sub("TX 1", "peer-device")));
    m.set(1, Some(sub("TX 1", "other-device")));
    assert_eq!(requests(&m.tick(0, &NONE, &net)).len(), 2);
}

/// Collects the WARN lines `f` logs on this thread.
fn warnings(f: impl FnOnce()) -> String {
    #[derive(Clone)]
    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let sink = Sink(Default::default());
    let out = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || out.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    crate::test_log::undecided();
    tracing::subscriber::with_default(subscriber, f);
    String::from_utf8(sink.0.lock().unwrap().clone()).unwrap()
}

/// dstack #20: the intercom's 48 kHz device subscribed to a 96 kHz card
/// showed TX_FAIL and logged nothing. A transmitter at another rate is a
/// format mismatch, said once, with both rates.
#[test]
fn a_transmitter_at_another_rate_is_a_format_mismatch_said_once() {
    let net = Fake::default();
    net.add(
        "peer-device",
        "TX 1",
        Advertised {
            rate: 48_000,
            ..adv(PEER_IP, 1)
        },
    );
    let mut m = manager();
    m.set(0, Some(sub("TX 1", "peer-device")));
    let log = warnings(|| {
        assert_eq!(run(&mut m, &net, 0, 60 * S, None), []);
    });
    assert_eq!(m.status(0), Some(SubStatus::ChannelFormat));
    assert_eq!(log.lines().count(), 1, "{log}");
    for part in ["rx=1", "TX 1", "peer-device", "48000", "96000"] {
        assert!(log.contains(part), "{part} missing: {log}");
    }
}

/// FOH 3.11.2026: dasio runs two Dante devices on one PC address
/// (master-asio-dante on flow control 4455, band-asio-dante on 4456). The
/// intercom subscribed two channels of each; dstack keyed its transmitters
/// by address, put all four channels into one request to one of them, and
/// asked again every 250 ms for the other's channels ("its transmitter's
/// record changed"). Each transmitter is its flow-control address.
#[test]
fn two_transmitters_on_one_address_get_a_flow_each() {
    let net = Fake::default();
    let shared = Ipv4Addr::new(10, 0, 0, 30);
    let at = |port: u16, id: u16| Advertised {
        control: SocketAddrV4::new(shared, port),
        ..adv(shared, id)
    };
    net.add("master", "Repro L", at(4455, 1));
    net.add("master", "Repro R", at(4455, 2));
    net.add("band", "Click", at(4456, 7));
    net.add("band", "Guide", at(4456, 9));
    let mut m = manager();
    m.set(0, Some(sub("Repro L", "master")));
    m.set(1, Some(sub("Repro R", "master")));
    m.set(2, Some(sub("Click", "band")));
    m.set(3, Some(sub("Guide", "band")));
    let all = run(
        &mut m,
        &net,
        0,
        3 * S,
        Some(Answer::Granted([1, 2, 3, 4, 5, 6])),
    );
    let requests: Vec<(SocketAddrV4, Vec<Option<u16>>)> = all
        .iter()
        .filter_map(|(_, a)| match a {
            Action::Request { to, req, .. } => Some((*to, req.channels.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        requests.len(),
        2,
        "one request each, never again: {requests:?}"
    );
    let to_master = requests
        .iter()
        .find(|(to, _)| to.port() == 4455)
        .expect("master asked");
    let to_band = requests
        .iter()
        .find(|(to, _)| to.port() == 4456)
        .expect("band asked");
    let ids = |ch: &[Option<u16>]| ch.iter().flatten().copied().collect::<Vec<_>>();
    assert_eq!(ids(&to_master.1), vec![1, 2]);
    assert_eq!(ids(&to_band.1), vec![7, 9]);
    // Both granted: every channel waits for its flow's packets (no test
    // packets are heard here), none failed.
    for rx in 0..4 {
        assert_eq!(m.status(rx), Some(SubStatus::InProgress), "rx {rx}");
    }
}

/// A network whose transmitters list multicast flows (dstack #148): the
/// records of [`Fake`] and, per device, what its flow list says.
#[derive(Default)]
struct Shared {
    records: Fake,
    multicast: RefCell<HashMap<String, MulticastLookup>>,
}

impl Shared {
    fn set(&self, device: &str, m: MulticastLookup) {
        self.multicast.borrow_mut().insert(device.to_string(), m);
    }
}

impl Resolver for Shared {
    fn lookup(&self, tx_device: &str, tx_channel: &str) -> Option<Advertised> {
        self.records.lookup(tx_device, tx_channel)
    }

    fn multicast(&self, tx_device: &str, _: &str, a: &Advertised) -> MulticastLookup {
        match self.multicast.borrow().get(tx_device) {
            Some(MulticastLookup::Found(m)) if !m.channels.contains(&a.tx_channel_id) => {
                MulticastLookup::None
            }
            Some(m) => m.clone(),
            None => MulticastLookup::None,
        }
    }
}

const GROUP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 0, 1), 4321);

/// The peer's multicast flow of its TX 1 and 2, fpp 32.
fn mics() -> MulticastLookup {
    MulticastLookup::Found(Multicast {
        group: GROUP,
        channels: vec![1, 2],
        fpp: 32,
        bits: 24,
        free_slots: Some(1),
    })
}

/// The peer's records (16 frames a packet at most) and its multicast flow
/// of 32 ([`mics`]). [`manager`]'s config leaves `arc_rx_fpp` out, so the
/// coarser multicast flow is preferred as before dstack #297.
fn shared_network() -> Shared {
    let n = Shared::default();
    for id in 1..=8 {
        n.records
            .add("peer-device", &format!("TX {id}"), adv(PEER_IP, id));
    }
    n.set("peer-device", mics());
    n
}

#[test]
fn a_channel_a_multicast_flow_carries_joins_it_and_asks_nothing() {
    let net = shared_network();
    let mut m = manager();
    m.set(0, Some(sub("TX 2", "peer-device")));
    m.set(1, Some(sub("TX 1", "peer-device")));
    let out = m.tick(0, &NONE, &net);
    assert_eq!(out, [], "no request for a multicast flow");
    // One flow for both: the group's slots in its order.
    let plan = m.rx_plan(0);
    assert_eq!(plan.group, Some(GROUP));
    assert_eq!(plan.src, Some(PEER_IP));
    assert_eq!((plan.nslots, plan.bps, plan.live), (2, 3, false));
    assert_eq!(m.rx_route(0), Some(RxRoute { flow: 0, slot: 1 }));
    assert_eq!(m.rx_route(1), Some(RxRoute { flow: 0, slot: 0 }));
    assert_eq!(m.rx_plan(1), RxPlan::default());
    let v = m.flow(0).unwrap();
    assert_eq!((v.group, v.handle, v.fpp), (Some(GROUP), None, 32));
    assert_eq!(v.channels, vec![Some(1), Some(2)]);
    // Before audio: in progress; with audio: receiving, multicast.
    assert_eq!(m.status(0), Some(SubStatus::InProgress));
    let mut heard = NONE;
    heard[0] = 5;
    assert_eq!(m.tick(S / 4, &heard, &net), []);
    assert_eq!(m.status(0), Some(SubStatus::ReceivingMulticast));
    assert_eq!(m.status(1), Some(SubStatus::ReceivingMulticast));
    // It is never given up as a request with no answer.
    heard[0] = 6;
    assert_eq!(m.tick(GIVE_UP_NS + S, &heard, &net), []);
    assert_eq!(m.rx_plan(0).group, Some(GROUP));
    // Shutdown stops nothing: the flow is the transmitter's.
    assert_eq!(m.stop_all(), []);
}

#[test]
fn a_channel_waits_while_its_transmitter_s_flows_are_read() {
    let net = shared_network();
    net.set("peer-device", MulticastLookup::Unknown);
    let mut m = manager();
    m.set(0, Some(sub("TX 1", "peer-device")));
    assert_eq!(m.tick(0, &NONE, &net), []);
    assert_eq!(m.rx_plan(0), RxPlan::default());
    // Read: none carries it, so it gets a unicast flow.
    net.set("peer-device", MulticastLookup::None);
    let r = requests(&m.tick(S / 4, &NONE, &net));
    assert_eq!(r.len(), 1);
    assert_eq!(m.rx_plan(0).group, None);
}

#[test]
fn a_unicast_flow_moves_to_a_multicast_flow_that_appears_and_frees_its_slot() {
    let net = shared_network();
    net.set("peer-device", MulticastLookup::None);
    let mut m = manager();
    m.set(0, Some(sub("TX 1", "peer-device")));
    let r = requests(&m.tick(0, &NONE, &net));
    let (flow, to, _) = r[0].clone();
    let h = handle(0, 9);
    m.answered(flow, Answer::Granted(h), MS);
    let mut heard = NONE;
    heard[0] = 1;
    assert_eq!(m.tick(S / 4, &heard, &net), []);
    assert_eq!(m.status(0), Some(SubStatus::Receiving));
    // The transmitter now lists a multicast flow of TX 1: our unicast flow
    // is stopped (its slot at the transmitter freed) and the group joined.
    net.set("peer-device", mics());
    let out = m.tick(S / 2, &heard, &net);
    assert_eq!(stops(&out), [(to, h)]);
    assert_eq!(requests(&out), []);
    let plan = (0..MAX_FLOWS)
        .map(|s| m.rx_plan(s))
        .find(|p| p.group.is_some())
        .expect("a slot joins the group");
    assert_eq!(plan.group, Some(GROUP));
    assert!(!plan.live);
    // Its flow ends: the channel goes back to a unicast flow.
    net.set("peer-device", MulticastLookup::None);
    let out = m.tick(S, &heard, &net);
    assert_eq!(stops(&out), []);
    assert!((0..MAX_FLOWS).all(|s| m.rx_plan(s).group.is_none()));
    let r = requests(&m.tick(S + RETRY_NS, &heard, &net));
    assert_eq!(r.len(), 1, "a unicast flow again");
}

#[test]
fn a_silent_multicast_flow_is_left_and_resolved_again() {
    let net = shared_network();
    let mut m = manager();
    m.set(0, Some(sub("TX 1", "peer-device")));
    m.tick(0, &NONE, &net);
    assert_eq!(m.rx_plan(0).group, Some(GROUP));
    let generation = m.rx_plan(0).generation;
    // Nothing came by YOUNG_NS: left (no stop), joined again at once.
    let out = m.tick(YOUNG_NS, &NONE, &net);
    assert_eq!(out, []);
    let again = (0..MAX_FLOWS)
        .map(|s| m.rx_plan(s))
        .find(|p| p.group.is_some())
        .unwrap();
    assert_ne!(again.generation, generation);
    // A multicast flow no channel uses is left too.
    m.set(0, None);
    assert_eq!(m.tick(YOUNG_NS + S / 4, &NONE, &net), []);
    assert!((0..MAX_FLOWS).all(|s| m.rx_plan(s).group.is_none()));
}

#[test]
fn a_multicast_flow_we_cannot_read_is_not_joined() {
    // Other bits, no frames, too many slots: a unicast flow instead.
    for bad in [
        Multicast {
            group: GROUP,
            channels: vec![1, 2],
            fpp: 32,
            bits: 16,
            free_slots: Some(1),
        },
        Multicast {
            group: GROUP,
            channels: vec![1, 2],
            fpp: 0,
            bits: 24,
            free_slots: Some(1),
        },
        Multicast {
            group: GROUP,
            channels: (1..=MAX_CHANNELS as u16 + 1).collect(),
            fpp: 32,
            bits: 24,
            free_slots: Some(1),
        },
        Multicast {
            group: GROUP,
            channels: vec![1, 2],
            fpp: 1000,
            bits: 24,
            free_slots: Some(1),
        },
    ] {
        let net = shared_network();
        net.set("peer-device", MulticastLookup::Found(bad.clone()));
        let mut m = manager();
        m.set(0, Some(sub("TX 1", "peer-device")));
        let r = requests(&m.tick(0, &NONE, &net));
        assert_eq!(r.len(), 1, "{bad:?}");
        assert_eq!(m.rx_plan(0).group, None, "{bad:?}");
    }
}

#[test]
fn a_moved_group_is_joined_anew() {
    let net = shared_network();
    let mut m = manager();
    m.set(0, Some(sub("TX 1", "peer-device")));
    m.tick(0, &NONE, &net);
    let other = SocketAddrV4::new(Ipv4Addr::new(239, 255, 0, 2), 4321);
    net.set(
        "peer-device",
        MulticastLookup::Found(Multicast {
            group: other,
            channels: vec![1, 2],
            fpp: 32,
            bits: 24,
            free_slots: Some(1),
        }),
    );
    let mut heard = NONE;
    heard[0] = 1;
    assert_eq!(m.tick(S / 4, &heard, &net), []);
    let groups: Vec<_> = (0..MAX_FLOWS).filter_map(|s| m.rx_plan(s).group).collect();
    assert_eq!(groups, [other]);
}

#[test]
fn two_groups_of_one_transmitter_on_one_port_are_joined_only_where_the_socket_tells_them_apart() {
    let net = shared_network();
    // Its TX 3 in a second group on the same port.
    let other = SocketAddrV4::new(Ipv4Addr::new(239, 255, 0, 2), GROUP.port());
    net.multicast.borrow_mut().clear();
    let first = Multicast {
        group: GROUP,
        channels: vec![1, 2],
        fpp: 32,
        bits: 24,
        free_slots: Some(1),
    };
    let second = Multicast {
        group: other,
        channels: vec![3],
        fpp: 32,
        bits: 24,
        free_slots: Some(1),
    };
    // A resolver that answers by channel.
    struct Two(Shared, Multicast, Multicast);
    impl Resolver for Two {
        fn lookup(&self, d: &str, c: &str) -> Option<Advertised> {
            self.0.lookup(d, c)
        }
        fn multicast(&self, _: &str, _: &str, a: &Advertised) -> MulticastLookup {
            let m = if self.1.channels.contains(&a.tx_channel_id) {
                &self.1
            } else {
                &self.2
            };
            MulticastLookup::Found(m.clone())
        }
    }
    let two = Two(net, first, second);
    for port_only in [false, true] {
        let mut m = manager();
        m.port_only = port_only;
        m.set(0, Some(sub("TX 1", "peer-device")));
        m.tick(0, &NONE, &two);
        m.set(1, Some(sub("TX 3", "peer-device")));
        let out = m.tick(S / 4, &NONE, &two);
        let groups: Vec<_> = (0..MAX_FLOWS).filter_map(|s| m.rx_plan(s).group).collect();
        if port_only {
            assert_eq!(groups, [GROUP]);
            assert_eq!(requests(&out).len(), 1, "TX 3 asked for as unicast");
        } else {
            assert_eq!(groups, [GROUP, other]);
            assert_eq!(requests(&out), []);
        }
    }
    // Another port, or the same group: no clash.
    let mut m = manager();
    m.port_only = true;
    m.set(0, Some(sub("TX 1", "peer-device")));
    m.set(1, Some(sub("TX 2", "peer-device")));
    assert_eq!(m.tick(0, &NONE, &two), []);
    let groups: Vec<_> = (0..MAX_FLOWS).filter_map(|s| m.rx_plan(s).group).collect();
    assert_eq!(groups, [GROUP], "one flow carries both");
    let elsewhere = Multicast {
        group: SocketAddrV4::new(Ipv4Addr::new(239, 255, 0, 2), GROUP.port() + 1),
        ..two.2.clone()
    };
    let two = Two(two.0, two.1, elsewhere);
    m.set(2, Some(sub("TX 3", "peer-device")));
    assert_eq!(m.tick(S / 4, &NONE, &two), []);
    assert_eq!((0..MAX_FLOWS).filter_map(|s| m.rx_plan(s).group).count(), 2);
}

/// dstack #20: an answer ends the quick retries; a refusal waits the full
/// 9 s (a refusing transmitter is never asked faster).
#[test]
fn a_refusal_after_unanswered_requests_waits_the_full_backoff() {
    let net = peer_network();
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    let first = requests(&m.tick(0, &NONE, &net))[0].0;
    // Unanswered: given up at 4 s, asked again at 6 s.
    assert_eq!(m.tick(4 * S, &NONE, &net), []);
    let second = requests(&m.tick(6 * S, &NONE, &net));
    assert_eq!(second.len(), 1);
    let _ = first;
    // That one is refused: the next waits retry_after(2) = 18 s from it.
    m.answered(
        second[0].0,
        Answer::Refused(status::BAD_REQUEST),
        6 * S + MS,
    );
    let mut t = 6 * S;
    let mut next = None;
    while t <= 30 * S {
        t += 100 * MS;
        if !requests(&m.tick(t, &NONE, &net)).is_empty() {
            next = Some(t);
            break;
        }
    }
    assert_eq!(next, Some(24 * S));
}

/// dstack #20 (camera-box and dasio, 10.11.2026): mbc-snv's NIC restarted;
/// stream-obs asked for its flow at 08:32:04.2Z, the flow client gave up
/// with no reply (`Answer::Failed`) and the next request went out only at
/// 22.4Z, a full 18 s backoff, while mbc was back at 10.6Z. No reply is an
/// unanswered request, asked again [`QUICK_RETRY_NS`] after it.
#[test]
fn a_request_the_client_got_no_reply_to_is_asked_again_quickly() {
    let net = peer_network();
    let mut m = manager();
    m.set(0, Some(sub("TX 3", "peer-device")));
    let first = requests(&m.tick(0, &NONE, &net))[0].0;
    // The flow client waits 3 s and reports no reply.
    m.answered(first, Answer::Failed, 3 * S);
    let mut t = 3 * S;
    let mut next = None;
    while t <= 30 * S {
        t += 100 * MS;
        if !requests(&m.tick(t, &NONE, &net)).is_empty() {
            next = Some(t);
            break;
        }
    }
    assert_eq!(next, Some(QUICK_RETRY_NS));
}

/// dstack #20 (iemmixer, 10.11.2026): band's restart left both of its
/// flows to iem-mixer silent and then unanswered; each flow counted a
/// failure of its own, so one round counted twice and the re-request
/// waited 72 s instead of 9-18 s (band silent in the in-ears 73 s). A
/// round of flows to one transmitter counts one failure, however many
/// flows it holds.
#[test]
fn two_flows_that_stay_silent_count_one_failure_per_round() {
    let net = peer_network();
    let mut m = manager();
    // Eight channels of 4-channel flows: two flows to one transmitter.
    for rx in 0..8 {
        m.set(rx, Some(sub(&format!("TX {}", rx + 1), "peer-device")));
    }
    let mut rounds = Vec::new();
    let mut t = 0;
    while t <= 60 * S {
        let out = m.tick(t, &NONE, &net);
        let asked = requests(&out);
        if !asked.is_empty() {
            rounds.push((t / S, asked.len()));
            for (flow, _, _) in asked {
                m.answered(flow, Answer::Granted(handle(0, flow.slot as u16 + 1)), t);
            }
        }
        t += 100 * MS;
    }
    // As one flow: 9 s after one failure, 18 s after two.
    assert_eq!(rounds, [(0, 2), (9, 2), (27, 2)]);
}

mod coarse_multicast;
mod handoff_lead;
mod latency_write_352;
mod record_fpp_656;
mod resend;
mod rx_fpp_override_670;
