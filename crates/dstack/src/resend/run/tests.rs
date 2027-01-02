// SPDX-License-Identifier: MIT OR Apache-2.0
//! The resend server's thread on loopback (dstack #524): a real TX device
//! sends a flow, a receiver of ours takes a lease and asks some of its
//! packets again, and gets them byte for byte; a stranger gets nothing.
use super::*;
use crate::device::DeviceConfig;
use crate::flows::control::FlowRequest;
use crate::media::packet::read_header;
use crate::media::source::Source;
use crate::media::tx::{EVENTS_EVERY_NS, Transmitter};
use crate::resend::server::Flow;
use crate::resend::wire::{self, Datagram, Range, Status};

const TEST_DEVICE: &str = include_str!("../../../../../config/test-device.toml");
const RATE: u32 = 96_000;
/// Ten years of a grandmaster's uptime, ns.
const T: u64 = 10 * 365 * 86_400 * 1_000_000_000;
const WAIT: Duration = Duration::from_secs(2);

fn socket() -> UdpSocket {
    let s = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    s.set_read_timeout(Some(WAIT)).unwrap();
    s
}

fn v4(s: &UdpSocket) -> SocketAddrV4 {
    match s.local_addr().unwrap() {
        SocketAddr::V4(a) => a,
        SocketAddr::V6(_) => panic!("an IPv4 socket"),
    }
}

/// The datagrams on `s` until none comes within 100 ms.
fn read_all(s: &UdpSocket) -> Vec<Vec<u8>> {
    read_all_from(s).into_iter().map(|(d, _)| d).collect()
}

/// [`read_all`] with each datagram's source.
fn read_all_from(s: &UdpSocket) -> Vec<(Vec<u8>, SocketAddr)> {
    s.set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut out = Vec::new();
    let mut buf = [0u8; 2048];
    while let Ok((n, from)) = s.recv_from(&mut buf) {
        out.push((buf[..n].to_vec(), from));
    }
    s.set_read_timeout(Some(WAIT)).unwrap();
    out
}

fn shared() -> Arc<TxShared> {
    let cfg = DeviceConfig::from_toml(TEST_DEVICE).unwrap();
    Arc::new(TxShared::new(cfg, Ipv4Addr::LOCALHOST, Vec::new().into(), 1, &[]).unwrap())
}

/// A flow of TX 1 in `fpp`-frame packets to `rx`; its slot.
fn flow(tx: &TxShared, rx: SocketAddrV4, fpp: u16) -> usize {
    let mut c = tx.lock();
    let req = FlowRequest {
        rx_host: "peer-device".to_string(),
        rx_flow_name: "flow-1".to_string(),
        sample_rate: RATE,
        bits: 24,
        channels: vec![Some(1)],
        fpp,
        rx,
    };
    let (slot, _) = c.table.add(&req, tx.now_ns()).unwrap();
    tx.publish(&c);
    slot
}

/// The server's address in the test that checks its port is freed.
const SERVER_IP: Ipv4Addr = Ipv4Addr::new(127, 0, 67, 1);
/// Its ports: below every OS's range of chosen ports, so no other test's
/// socket takes the freed one before the check; a few, for a second run of
/// the tests beside this one.
const SERVER_PORTS: std::ops::Range<u16> = 27_100..27_116;

#[test]
fn a_receiver_of_ours_gets_its_lost_packets_again_and_a_stranger_nothing() {
    let tx = shared();
    assert!(tx.set_source(0, Source::Counter));
    let flow_rx = socket();
    let asker = socket();
    let stranger = socket();
    let slot = flow(&tx, v4(&flow_rx), 32);
    // On an address and a port of its own: the port check at the end must
    // not meet another test's socket.
    let server = SERVER_PORTS
        .into_iter()
        .find_map(|port| ResendServer::start(Arc::clone(&tx), SERVER_IP, port).ok())
        .expect("a free port");
    let to_server = SocketAddr::from((SERVER_IP, server.port()));
    let flow_port = v4(&flow_rx).port();

    // A HELLO from our receiver's address: the lease.
    let mut b = Vec::new();
    wire::write_hello(&mut b, flow_port);
    asker.send_to(&b, to_server).unwrap();
    let mut buf = [0u8; 2048];
    let (n, from) = asker.recv_from(&mut buf).expect("a WELCOME");
    assert_eq!(from, to_server, "the answer comes from the resend port");
    match wire::parse(&buf[..n]) {
        Ok(Datagram::Welcome(w)) => {
            assert_eq!((w.flow_port, w.status), (flow_port, Status::Granted));
        }
        other => panic!("not a WELCOME: {other:?}"),
    }
    assert!(tx.resend_history().unwrap().leased(slot));

    // The flow's packets, sent and kept.
    let mut sender = Transmitter::new(Arc::clone(&tx));
    let mut t = T;
    sender.step(Some(t), 0);
    t += EVENTS_EVERY_NS;
    for _ in 0..40 {
        sender.step(Some(t), 0);
        t = sender.wake_ns(Some(t)).max(t + 1);
    }
    let sent = read_all(&flow_rx);
    assert!(sent.len() >= 10, "{} packets", sent.len());
    let lost = [&sent[3], &sent[4], &sent[8]];
    let range_of = |p: &[u8], count: u16| {
        let (secs, sub) = read_header(p).unwrap();
        Range { secs, sub, count }
    };
    wire::write_nack(
        &mut b,
        flow_port,
        &[range_of(lost[0], 2), range_of(lost[2], 1)],
    );

    // A stranger's NACK of the same flow: nothing.
    stranger.send_to(&b, to_server).unwrap();
    assert!(read_all(&stranger).is_empty());

    // Our receiver's: the three packets, byte for byte, to it only.
    asker.send_to(&b, to_server).unwrap();
    let got = read_all_from(&asker);
    let resent: Vec<&[u8]> = got
        .iter()
        .map(|(d, from)| match wire::parse(d) {
            Ok(Datagram::Resend {
                flow_port: p,
                packet,
            }) => {
                assert_eq!(p, flow_port);
                assert_eq!(*from, to_server, "a RESEND comes from the resend port");
                packet
            }
            other => panic!("not a RESEND: {other:?}"),
        })
        .collect();
    assert_eq!(resent, lost.map(|p| &p[..]));
    assert!(
        read_all(&flow_rx).is_empty(),
        "nothing extra on the flow's socket"
    );
    let c = server.stats().counts();
    assert_eq!(
        (c.hellos, c.granted, c.nacks, c.resent, c.refused),
        (1, 1, 2, 3, 1)
    );

    server.stop();
    // The port is free again.
    assert!(
        crate::winsock::comes_free(to_server),
        "the resend port released"
    );
}

#[test]
fn flows_of_reads_each_slot_s_destination_and_frames() {
    let tx = shared();
    assert!(flows_of(&tx).iter().all(Option::is_none));
    let dest = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 9), 29_801);
    let slot = flow(&tx, dest, 16);
    let flows = flows_of(&tx);
    // One 24-bit channel, 16 frames: the header and 48 bytes.
    assert_eq!(
        flows[slot],
        Some(Flow {
            dest,
            fpp: 16,
            bytes: 9 + 48
        })
    );
    assert_eq!(flows.iter().flatten().count(), 1);
}

#[test]
fn a_lease_without_hellos_ends_and_the_tx_pass_stops_keeping() {
    let tx = shared();
    let flow_rx = socket();
    let asker = socket();
    let slot = flow(&tx, v4(&flow_rx), 32);
    let server = ResendServer::start(Arc::clone(&tx), Ipv4Addr::LOCALHOST, 0).unwrap();
    let mut b = Vec::new();
    wire::write_hello(&mut b, v4(&flow_rx).port());
    asker
        .send_to(&b, (Ipv4Addr::LOCALHOST, server.port()))
        .unwrap();
    let mut buf = [0u8; 64];
    asker.recv(&mut buf).expect("a WELCOME");
    let history = tx.resend_history().unwrap();
    assert!(history.leased(slot));
    // The lease's 3 s and a read's wait: the thread ends it on its own.
    let start = Instant::now();
    while history.leased(slot) {
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "the lease never ended"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(start.elapsed() >= Duration::from_millis(2_500));
    assert_eq!(server.stats().counts().ended, 1);
}

/// Found by dasio, 2.1.2027 (dstack #753): asks and replies left with DSCP
/// 0 and waited in a network filter behind another program's traffic. The
/// endpoint's socket is marked as the TX flow sockets are.
#[cfg(target_os = "linux")]
#[test]
fn the_endpoint_s_socket_marks_its_packets_ef() {
    use crate::media::tx::{DSCP_EF, SOCKET_PRIORITY};
    let s = open_socket(Ipv4Addr::LOCALHOST, 0).unwrap();
    let r = socket2::SockRef::from(&s);
    assert_eq!(r.tos_v4().unwrap(), u32::from(DSCP_EF) << 2);
    assert_eq!(r.priority().unwrap(), SOCKET_PRIORITY);
}
