use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::super::{Ask, InfoError, NetInterface, parse_network, request};
use super::*;

/// A Yamaha AIC128-D's network info, read at the site on 9.12.2026
/// (addresses and MACs replaced by documentation ones, every other byte
/// as captured): a DHCP primary, a static secondary (/23, no gateway or
/// DNS in its running record) whose configured record holds the same
/// address with a gateway and DNS server.
const AIC128: [u8; 118] = [
    0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x03, 0xe8, 0x00, 0x01, 0x02, 0x00, 0x00, 0x00, 0x00, 0x01,
    0xc0, 0x00, 0x02, 0x68, 0xff, 0xff, 0xff, 0x00, 0xc0, 0x00, 0x02, 0x01, 0xc0, 0x00, 0x02, 0x01,
    0x00, 0x00, 0x03, 0xe8, 0x00, 0x03, 0x02, 0x00, 0x00, 0x00, 0x00, 0x02, 0xc6, 0x33, 0x64, 0xe6,
    0xff, 0xff, 0xfe, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x00, 0x4c,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x7d, 0x00, 0x06, 0x00, 0x00,
    0xc6, 0x33, 0x64, 0xe6, 0xff, 0xff, 0xfe, 0x00, 0xc6, 0x33, 0x64, 0x01, 0xc6, 0x33, 0x64, 0x01,
    0x00, 0x7c, 0x00, 0x00, 0x00, 0x00,
];

/// A Sennheiser receiver's, read at the site on 9.12.2026 (replaced the
/// same way): one DHCP interface whose word is 0x29, nothing configured.
const RECEIVER: [u8; 64] = [
    0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x03, 0xe8, 0x00, 0x29, 0x02, 0x00, 0x00, 0x00, 0x00, 0x03,
    0xc0, 0x00, 0x02, 0x65, 0xff, 0xff, 0xff, 0x00, 0xc0, 0x00, 0x02, 0x01, 0xc0, 0x00, 0x02, 0x01,
    0x00, 0x18, 0x00, 0x30, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

const AIC_MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];
const WAIT: Duration = Duration::from_secs(2);
/// The asking PC, in the AIC128-D primary's subnet.
const ASKER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 9);
/// The asking interface's MAC: netaudio and Dante Controller put the
/// sender's own MAC in a settings request's header (#588).
const ASKER_MAC: [u8; 6] = [2, 0, 0, 0, 0, 7];
const ME: Asker = Asker {
    ip: ASKER,
    mac: ASKER_MAC,
};

fn ip(a: u8, b: u8, c: u8, d: u8) -> Ipv4Addr {
    Ipv4Addr::new(a, b, c, d)
}

fn fixed(addr: Ipv4Addr, mask: Ipv4Addr, gateway: Ipv4Addr, dns: Ipv4Addr) -> Addressing {
    Addressing::Static {
        ip: addr,
        netmask: mask,
        gateway,
        dns,
    }
}

#[test]
fn the_site_s_replies_read_their_modes_and_configured_addressing() {
    let n = parse_network(&AIC128).unwrap();
    assert_eq!(n.len(), 2);
    assert!(!n[0].is_static());
    assert_eq!(n[0].running(), Addressing::Dhcp);
    assert_eq!(n[0].configured, None);
    assert!(!n[0].reboot_needed());
    assert!(n[0].shows(Addressing::Dhcp));
    let secondary = fixed(
        ip(198, 51, 100, 230),
        ip(255, 255, 254, 0),
        ip(198, 51, 100, 1),
        ip(198, 51, 100, 1),
    );
    assert!(n[1].is_static());
    assert_eq!(n[1].configured, Some(secondary));
    assert_eq!(
        n[1].running(),
        fixed(
            ip(198, 51, 100, 230),
            ip(255, 255, 254, 0),
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::UNSPECIFIED
        )
    );
    // The running record gives no gateway or DNS: what is configured runs.
    assert!(n[1].runs(secondary));
    assert!(!n[1].reboot_needed());
    assert!(!n[1].shows(Addressing::Dhcp));

    let r = parse_network(&RECEIVER).unwrap();
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].flags, 0x29);
    assert!(!r[0].is_static());
    assert_eq!(r[0].configured, None);
    assert!(r[0].shows(Addressing::Dhcp));
    assert!(!r[0].shows(fixed(
        ip(192, 0, 2, 101),
        ip(255, 255, 255, 0),
        ip(192, 0, 2, 1),
        ip(192, 0, 2, 1)
    )));
}

/// [`AIC128`] with its configured record of interface `i` set to `rec`.
fn aic_with(i: usize, rec: &[u8]) -> Vec<u8> {
    let mut b = AIC128.to_vec();
    let at = 0x44 + 24 * i;
    b[at..at + rec.len()].copy_from_slice(rec);
    b
}

#[test]
fn a_configured_record_is_read_by_its_mode_and_its_descriptor() {
    // 4: DHCP configured on the static secondary, which needs a reboot.
    let n = parse_network(&aic_with(1, &[0x00, 0x04])).unwrap();
    assert_eq!(n[1].configured, Some(Addressing::Dhcp));
    assert!(n[1].reboot_needed());
    // 6 on the DHCP primary: a static address, DNS before the gateway.
    let rec = [
        0x00, 0x06, 0x00, 0x00, 192, 0, 2, 50, 255, 255, 255, 0, 192, 0, 2, 53, 192, 0, 2, 1,
    ];
    let n = parse_network(&aic_with(0, &rec)).unwrap();
    let want = fixed(
        ip(192, 0, 2, 50),
        ip(255, 255, 255, 0),
        ip(192, 0, 2, 1),
        ip(192, 0, 2, 53),
    );
    assert_eq!(n[0].configured, Some(want));
    assert!(n[0].reboot_needed());
    assert!(n[0].shows(want));
    assert!(!n[0].shows(Addressing::Dhcp));
    // Another address configured on the static secondary needs one too.
    let mut moved = AIC128.to_vec();
    moved[0x5c + 7] = 0xe7;
    assert!(parse_network(&moved).unwrap()[1].reboot_needed());
    // A mode not known, a descriptor of another size or pointer, a body
    // cut inside a record: nothing configured, the records still read.
    let n = parse_network(&aic_with(1, &[0x00, 0x05])).unwrap();
    assert_eq!(n[1].configured, None);
    for (at, byte) in [(0x3d, 0x14), (0x3f, 0x48)] {
        let mut b = AIC128.to_vec();
        b[at] = byte;
        let n = parse_network(&b).unwrap();
        assert_eq!(
            (n[0].configured, n[1].configured),
            (None, None),
            "byte {at:#x}"
        );
    }
    let n = parse_network(&AIC128[..0x6f]).unwrap();
    assert_eq!(n[1].configured, None);
    assert_eq!(parse_network(&AIC128[..0x3c]).unwrap()[1].configured, None);
}

#[test]
fn an_addressing_that_would_lose_the_device_is_refused() {
    let mask = ip(255, 255, 255, 0);
    let gw = ip(192, 0, 2, 1);
    assert_eq!(Addressing::Dhcp.check(), Ok(()));
    assert_eq!(fixed(ip(192, 0, 2, 50), mask, gw, gw).check(), Ok(()));
    let none = Ipv4Addr::UNSPECIFIED;
    assert_eq!(fixed(ip(192, 0, 2, 50), mask, none, none).check(), Ok(()));
    assert_eq!(
        fixed(
            ip(198, 51, 100, 230),
            ip(255, 255, 254, 0),
            ip(198, 51, 101, 1),
            none
        )
        .check(),
        Ok(())
    );
    assert_eq!(
        fixed(ip(192, 0, 2, 2), ip(255, 255, 255, 252), gw, none).check(),
        Ok(())
    );
    let bad = [
        fixed(ip(192, 0, 2, 50), Ipv4Addr::UNSPECIFIED, gw, gw),
        fixed(ip(192, 0, 2, 50), ip(255, 0, 255, 0), gw, gw),
        fixed(ip(192, 0, 2, 50), ip(255, 255, 255, 254), none, none),
        fixed(ip(192, 0, 2, 50), Ipv4Addr::BROADCAST, none, none),
        fixed(none, mask, gw, gw),
        fixed(ip(127, 0, 0, 5), mask, none, none),
        fixed(ip(169, 254, 1, 5), mask, none, none),
        fixed(ip(224, 0, 0, 5), mask, none, none),
        fixed(ip(192, 0, 2, 0), mask, gw, gw),
        fixed(ip(192, 0, 2, 255), mask, gw, gw),
        fixed(ip(192, 0, 2, 50), mask, ip(192, 0, 3, 1), gw),
        fixed(ip(192, 0, 2, 50), mask, ip(192, 0, 2, 50), gw),
        fixed(ip(192, 0, 2, 50), mask, ip(192, 0, 2, 255), gw),
        fixed(ip(192, 0, 2, 50), mask, ip(192, 0, 2, 0), gw),
        fixed(ip(192, 0, 2, 50), mask, gw, ip(239, 1, 1, 1)),
        fixed(ip(192, 0, 2, 50), mask, gw, Ipv4Addr::BROADCAST),
    ];
    for a in bad {
        assert!(a.check().is_err(), "{a:?}");
    }
    assert_eq!(
        fixed(ip(192, 0, 2, 50), mask, ip(192, 0, 3, 1), gw).check(),
        Err("the gateway is not another host in the address's subnet")
    );
    // Refused before any socket opens.
    let a = fixed(ip(192, 0, 2, 0), mask, gw, gw);
    let write = Ask::SetAddressing {
        port: NetPort::Primary,
        addressing: a,
    };
    assert!(matches!(
        set_addressing(ip(192, 0, 2, 9), ip(192, 0, 2, 10), AIC_MAC, NetPort::Primary, a, WAIT),
        Err(InfoError::Invalid { ask, .. }) if ask == write
    ));
}

/// The requests byte by byte, from netaudio-core's builders (3e802dc):
/// `build_set_interface_static`, `build_set_interface_dhcp`, `build_reboot`.
#[test]
fn the_write_and_the_reboot_are_netaudio_s() {
    let a = fixed(
        ip(192, 0, 2, 50),
        ip(255, 255, 255, 0),
        ip(192, 0, 2, 1),
        ip(192, 0, 2, 53),
    );
    let id = [2, 0, 0, 0, 0, 1, 0, 0];
    let w = request(
        7,
        id,
        Ask::SetAddressing {
            port: NetPort::Secondary,
            addressing: a,
        },
    );
    assert_eq!(w.len(), 68);
    assert_eq!(w[0..8], [0xff, 0xff, 0x00, 0x44, 0x00, 0x07, 0x00, 0x00]);
    assert_eq!(w[8..16], id);
    assert_eq!(&w[16..24], b"Audinate");
    assert_eq!(w[24..32], [0x07, 0x3a, 0x00, 0x13, 0x00, 0x00, 0x00, 0x64]);
    assert_eq!(
        w[32..],
        [
            0x01, 0x1c, 0x0f, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x02, 192, 0, 2, 50,
            255, 255, 255, 0, 192, 0, 2, 53, 192, 0, 2, 1, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00,
        ]
    );
    let d = request(
        8,
        id,
        Ask::SetAddressing {
            port: NetPort::Primary,
            addressing: Addressing::Dhcp,
        },
    );
    assert_eq!(d.len(), 68);
    assert_eq!(d[24..32], [0x07, 0x3a, 0x00, 0x13, 0x00, 0x00, 0x00, 0x64]);
    let mut dhcp = [0u8; 36];
    dhcp[..4].copy_from_slice(&[0x01, 0x1c, 0x00, 0x10]);
    dhcp[28..30].copy_from_slice(&[0x00, 0x02]);
    assert_eq!(d[32..], dhcp);
    let r = request(9, id, Ask::Reboot);
    assert_eq!(r.len(), 36);
    assert_eq!(r[2..4], [0x00, 0x24]);
    assert_eq!(
        r[24..36],
        [
            0x07, 0x3e, 0x00, 0x90, 0x00, 0x00, 0x00, 0x64, 0x00, 0x01, 0x00, 0x00
        ]
    );
    // The reads keep their own group byte.
    assert_eq!(request(1, [0; 8], Ask::Network)[25], 0x31);
    assert_eq!(id_of(AIC_MAC), id);
}

/// What a stand-in device received: the writes and the reboots, whole.
struct Got {
    writes: Vec<Vec<u8>>,
    reboots: Vec<Vec<u8>>,
}

/// A stand-in device on loopback answering network-info reads with `body`
/// (a configured record updated by each write when `takes`); its address.
fn device(body: Vec<u8>, takes: bool) -> (SocketAddrV4, JoinHandle<Got>) {
    device_then(body, takes, None)
}

/// [`device`] that stops answering once a reboot came, when `goes_down`
/// (a device that takes the reboot), or keeps answering (one that ignores
/// it).
fn rebooting(goes_down: bool) -> (SocketAddrV4, JoinHandle<Got>) {
    stand_in(AIC128.to_vec(), true, None, goes_down)
}

/// [`device`], its primary MAC turned to `then` once a write came.
fn device_then(
    body: Vec<u8>,
    takes: bool,
    then: Option<[u8; 6]>,
) -> (SocketAddrV4, JoinHandle<Got>) {
    stand_in(body, takes, then, false)
}

fn stand_in(
    body: Vec<u8>,
    takes: bool,
    then: Option<[u8; 6]>,
    goes_down: bool,
) -> (SocketAddrV4, JoinHandle<Got>) {
    let dev = UdpSocket::bind("127.0.0.1:0").unwrap();
    let SocketAddr::V4(at) = dev.local_addr().unwrap() else {
        unreachable!()
    };
    let t = std::thread::spawn(move || {
        dev.set_read_timeout(Some(Duration::from_millis(1500)))
            .unwrap();
        let mut body = body;
        let mut got = Got {
            writes: vec![],
            reboots: vec![],
        };
        let mut buf = [0u8; 256];
        while let Ok((n, from)) = dev.recv_from(&mut buf) {
            let d = buf[..n].to_vec();
            match (d[25], d[27]) {
                (0x31, 0x13) if goes_down && !got.reboots.is_empty() => {}
                (0x31, 0x13) => {
                    let mut out = vec![0xff, 0xff, 0, 0, 0, 1, 0, 0];
                    out.extend_from_slice(&[2, 0, 0, 0, 0, 1, 0, 0]);
                    out.extend_from_slice(b"Audinate");
                    out.extend_from_slice(&[0x07, 0x2e, 0x00, 0x11, 0, 0, 0, 0]);
                    out.extend_from_slice(&body);
                    dev.send_to(&out, from).unwrap();
                }
                (0x3a, 0x13) => {
                    if takes {
                        let w = &d[32..];
                        let port = usize::from(w[9]);
                        let at = 0x44 + 24 * port;
                        let mode = if w[2..4] == [0x0f, 0x10] { 6 } else { 4 };
                        body[at..at + 4].copy_from_slice(&[0, mode, 0, 0]);
                        body[at + 4..at + 20].copy_from_slice(&w[12..28]);
                    }
                    if let Some(mac) = then {
                        body[0x0a..0x10].copy_from_slice(&mac);
                    }
                    got.writes.push(d);
                }
                (0x3e, 0x90) => got.reboots.push(d),
                other => panic!("the stand-in got {other:?}"),
            }
        }
        got
    });
    (at, t)
}

fn client() -> UdpSocket {
    UdpSocket::bind("127.0.0.1:0").unwrap()
}

#[test]
fn a_static_write_is_sent_once_and_confirmed_by_its_configured_record() {
    let (at, t) = device(AIC128.to_vec(), true);
    let a = fixed(
        ip(192, 0, 2, 50),
        ip(255, 255, 255, 0),
        ip(192, 0, 2, 1),
        ip(192, 0, 2, 1),
    );
    let got = write_and_confirm(&client(), at, ME, AIC_MAC, NetPort::Primary, a, WAIT).unwrap();
    assert_eq!(got.configured, Some(a));
    assert!(got.reboot_needed());
    assert_eq!(got.ip, ip(192, 0, 2, 104));
    let got = t.join().unwrap();
    assert_eq!(got.writes.len(), 1);
    assert_eq!(got.writes[0][8..16], [2, 0, 0, 0, 0, 7, 0, 0]);
    assert_eq!(got.writes[0][41], 0);
    assert!(got.reboots.is_empty());
}

#[test]
fn a_dhcp_write_on_the_secondary_is_confirmed() {
    let (at, t) = device(AIC128.to_vec(), true);
    let got = write_and_confirm(
        &client(),
        at,
        ME,
        AIC_MAC,
        NetPort::Secondary,
        Addressing::Dhcp,
        WAIT,
    )
    .unwrap();
    assert_eq!(got.configured, Some(Addressing::Dhcp));
    assert!(got.reboot_needed());
    let got = t.join().unwrap();
    assert_eq!(got.writes.len(), 1);
    assert_eq!(got.writes[0][41], 1);
}

#[test]
fn a_write_the_device_ignores_is_not_confirmed() {
    let (at, t) = device(AIC128.to_vec(), false);
    let a = fixed(
        ip(192, 0, 2, 50),
        ip(255, 255, 255, 0),
        ip(192, 0, 2, 1),
        ip(192, 0, 2, 1),
    );
    let started = Instant::now();
    let got = write_and_confirm(
        &client(),
        at,
        ME,
        AIC_MAC,
        NetPort::Primary,
        a,
        Duration::from_millis(600),
    );
    assert_eq!(
        got,
        Err(InfoError::NotConfirmed {
            ask: Ask::SetAddressing {
                port: NetPort::Primary,
                addressing: a
            }
        })
    );
    assert!(started.elapsed() >= Duration::from_millis(600));
    assert_eq!(t.join().unwrap().writes.len(), 1);
}

#[test]
fn nothing_is_sent_to_another_device_or_a_missing_interface() {
    let a = Addressing::Dhcp;
    let (at, t) = device(AIC128.to_vec(), true);
    let other = write_and_confirm(
        &client(),
        at,
        ME,
        [2, 0, 0, 0, 0, 9],
        NetPort::Primary,
        a,
        WAIT,
    );
    assert!(matches!(other, Err(InfoError::Invalid { why, .. }) if why.contains("another device")));
    assert!(matches!(
        reboot_from(&client(), at, [2, 0, 0, 0, 0, 9], ASKER_MAC, WAIT),
        Err(InfoError::Invalid {
            ask: Ask::Reboot,
            ..
        })
    ));
    let got = t.join().unwrap();
    assert!(got.writes.is_empty() && got.reboots.is_empty());

    let (at, t) = device(RECEIVER.to_vec(), true);
    let missing = write_and_confirm(
        &client(),
        at,
        ME,
        [2, 0, 0, 0, 0, 3],
        NetPort::Secondary,
        a,
        WAIT,
    );
    assert!(
        matches!(missing, Err(InfoError::Invalid { why, .. }) if why.contains("no such interface"))
    );
    assert!(t.join().unwrap().writes.is_empty());
}

#[test]
fn a_reboot_goes_once_to_the_device_named_and_waits_until_it_is_down() {
    let (at, t) = rebooting(true);
    let started = Instant::now();
    reboot_from(&client(), at, AIC_MAC, ASKER_MAC, WAIT).unwrap();
    // Down = two reads in a row unanswered, a RESEND apart.
    assert!(started.elapsed() >= 2 * RESEND, "{:?}", started.elapsed());
    let got = t.join().unwrap();
    assert_eq!(got.reboots.len(), 1);
    assert_eq!(got.reboots[0][8..16], [2, 0, 0, 0, 0, 7, 0, 0]);
    assert_eq!(got.reboots[0][32..], [0x00, 0x01, 0x00, 0x00]);
    assert!(got.writes.is_empty());
}

/// #588: an AIC128-D kept answering after the reboot; the call said "sent".
#[test]
fn a_reboot_the_device_ignores_is_not_confirmed_and_never_sent_again() {
    let (at, t) = rebooting(false);
    let started = Instant::now();
    let got = reboot_from(
        &client(),
        at,
        AIC_MAC,
        ASKER_MAC,
        Duration::from_millis(900),
    );
    assert_eq!(got, Err(InfoError::NotConfirmed { ask: Ask::Reboot }));
    assert!(started.elapsed() >= Duration::from_millis(900));
    assert_eq!(t.join().unwrap().reboots.len(), 1);
}

#[test]
fn no_reboot_goes_out_without_time_to_see_the_device_go_down() {
    let (at, t) = rebooting(true);
    let got = reboot_from(
        &client(),
        at,
        AIC_MAC,
        ASKER_MAC,
        Duration::from_millis(400),
    );
    assert_eq!(got, Err(InfoError::Timeout { ask: Ask::Network }));
    assert!(t.join().unwrap().reboots.is_empty());
}

#[test]
fn the_asker_s_mac_is_its_interface_s_or_nothing_is_sent() {
    // 192.0.2.9 is no interface of this host: refused before any socket.
    assert!(matches!(
        reboot(ip(192, 0, 2, 9), ip(192, 0, 2, 10), AIC_MAC, WAIT),
        Err(InfoError::Invalid { ask: Ask::Reboot, why }) if why.contains("asking interface")
    ));
    assert!(matches!(
        set_addressing(ip(192, 0, 2, 9), ip(192, 0, 2, 10), AIC_MAC, NetPort::Secondary, Addressing::Dhcp, WAIT),
        Err(InfoError::Invalid { why, .. }) if why.contains("asking interface")
    ));
    assert_eq!(
        asker_of(ip(192, 0, 2, 9), Ask::Reboot).map(|a| a.ip).ok(),
        None
    );
}

#[test]
fn a_device_that_does_not_answer_gets_no_write() {
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let SocketAddr::V4(at) = silent.local_addr().unwrap() else {
        unreachable!()
    };
    let got = write_and_confirm(
        &client(),
        at,
        ME,
        AIC_MAC,
        NetPort::Primary,
        Addressing::Dhcp,
        Duration::from_millis(300),
    );
    assert!(matches!(got, Err(InfoError::Timeout { ask: Ask::Network })));
    silent
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let mut buf = [0u8; 128];
    let mut seen = vec![];
    while let Ok((_, _)) = silent.recv_from(&mut buf) {
        seen.push(buf[25]);
    }
    assert!(
        !seen.is_empty() && seen.iter().all(|&g| g == 0x31),
        "{seen:?}"
    );
}

#[test]
fn a_running_static_with_gateway_and_dns_must_match_them() {
    let mut i: NetInterface = parse_network(&AIC128).unwrap()[1];
    i.gateway = ip(198, 51, 100, 1);
    i.dns = ip(198, 51, 100, 2);
    let base = |gateway, dns| fixed(ip(198, 51, 100, 230), ip(255, 255, 254, 0), gateway, dns);
    assert!(i.runs(base(ip(198, 51, 100, 1), ip(198, 51, 100, 2))));
    assert!(!i.runs(base(ip(198, 51, 100, 9), ip(198, 51, 100, 2))));
    assert!(!i.runs(base(ip(198, 51, 100, 1), ip(198, 51, 100, 9))));
    assert!(!i.runs(fixed(
        ip(198, 51, 100, 231),
        ip(255, 255, 254, 0),
        ip(198, 51, 100, 1),
        ip(198, 51, 100, 2)
    )));
    assert!(!i.runs(fixed(
        ip(198, 51, 100, 230),
        ip(255, 255, 255, 0),
        ip(198, 51, 100, 1),
        ip(198, 51, 100, 2)
    )));
    assert!(!i.runs(Addressing::Dhcp));
    assert_eq!(NetPort::Secondary.index(), 1);
}

#[test]
fn an_addressing_that_would_cut_the_device_off_is_refused_before_the_write() {
    let list = parse_network(&AIC128).unwrap();
    let mask = ip(255, 255, 255, 0);
    let gw = ip(192, 0, 2, 1);
    let s = |a: Ipv4Addr| fixed(a, mask, Ipv4Addr::UNSPECIFIED, Ipv4Addr::UNSPECIFIED);
    assert_eq!(
        fits(&list, NetPort::Primary, Addressing::Dhcp, ASKER),
        Ok(())
    );
    assert_eq!(
        fits(&list, NetPort::Secondary, Addressing::Dhcp, ip(10, 0, 0, 1)),
        Ok(())
    );
    assert_eq!(
        fits(
            &list,
            NetPort::Primary,
            fixed(ip(192, 0, 2, 50), mask, gw, gw),
            ASKER
        ),
        Ok(())
    );
    assert_eq!(
        fits(
            &list,
            NetPort::Secondary,
            s(ip(203, 0, 113, 5)),
            ip(10, 0, 0, 1)
        ),
        Ok(())
    );
    assert_eq!(
        fits(&list, NetPort::Secondary, s(ip(192, 0, 2, 104)), ASKER),
        Err("the address is the device's other interface's")
    );
    assert_eq!(
        fits(&list, NetPort::Secondary, s(ip(192, 0, 2, 50)), ASKER),
        Err("the address's subnet is the device's other interface's")
    );
    // The other's /23 holds a new /24 inside it.
    assert_eq!(
        fits(
            &list,
            NetPort::Primary,
            s(ip(198, 51, 101, 5)),
            ip(198, 51, 101, 9)
        ),
        Err("the address's subnet is the device's other interface's")
    );
    assert_eq!(
        fits(&list, NetPort::Primary, s(ip(192, 0, 2, 9)), ASKER),
        Err("the address is the asking PC's")
    );
    assert!(
        fits(&list, NetPort::Primary, s(ip(203, 0, 113, 5)), ASKER)
            .unwrap_err()
            .contains("outside the new subnet")
    );
    // The secondary need not hold the asker.
    assert_eq!(
        fits(&list, NetPort::Secondary, s(ip(203, 0, 113, 5)), ASKER),
        Ok(())
    );

    let (at, t) = device(AIC128.to_vec(), true);
    let cut = write_and_confirm(
        &client(),
        at,
        ME,
        AIC_MAC,
        NetPort::Primary,
        s(ip(203, 0, 113, 5)),
        WAIT,
    );
    assert!(matches!(cut, Err(InfoError::Invalid { why, .. }) if why.contains("outside")));
    assert!(t.join().unwrap().writes.is_empty());
}

#[test]
fn a_write_sent_is_never_called_not_sent() {
    // After the write, the address answers with another primary MAC: the
    // write went out, so the wait ends NotConfirmed, never Invalid.
    let (at, t) = device_then(AIC128.to_vec(), false, Some([2, 0, 0, 0, 0, 9]));
    let a = Addressing::Dhcp;
    let got = write_and_confirm(
        &client(),
        at,
        ME,
        AIC_MAC,
        NetPort::Secondary,
        a,
        Duration::from_millis(700),
    );
    assert_eq!(
        got,
        Err(InfoError::NotConfirmed {
            ask: Ask::SetAddressing {
                port: NetPort::Secondary,
                addressing: a
            }
        })
    );
    assert_eq!(t.join().unwrap().writes.len(), 1);
}

#[test]
fn no_write_goes_out_without_time_to_read_it_back() {
    let (at, t) = device(AIC128.to_vec(), true);
    let got = write_and_confirm(
        &client(),
        at,
        ME,
        AIC_MAC,
        NetPort::Secondary,
        Addressing::Dhcp,
        Duration::from_millis(200),
    );
    assert_eq!(got, Err(InfoError::Timeout { ask: Ask::Network }));
    assert!(t.join().unwrap().writes.is_empty());
}

#[test]
fn a_mac_no_device_has_is_refused_before_any_socket() {
    let no = ip(192, 0, 2, 10);
    for mac in [[0u8; 6], [1, 0, 0x5e, 0, 0, 1], [0xff; 6]] {
        assert!(
            matches!(
                reboot(ip(192, 0, 2, 9), no, mac, WAIT),
                Err(InfoError::Invalid { ask: Ask::Reboot, why }) if why.contains("MAC")
            ),
            "{mac:?}"
        );
        assert!(matches!(
            set_addressing(ip(192, 0, 2, 9), no, mac, NetPort::Primary, Addressing::Dhcp, WAIT),
            Err(InfoError::Invalid { why, .. }) if why.contains("MAC")
        ));
    }
    assert_eq!(device_mac(AIC_MAC, Ask::Reboot), Ok(()));
    assert_eq!(device_mac([0, 0, 0, 0, 0, 1], Ask::Reboot), Ok(()));
}

#[test]
fn the_asker_is_found_by_its_interface_s_address() {
    let ip = crate::host::default_route()
        .unwrap()
        .expect("the test box has a default route");
    let ifa = crate::host::interfaces()
        .unwrap()
        .into_iter()
        .find(|i| i.ip == ip)
        .unwrap();
    let a = asker_of(ip, Ask::Reboot).unwrap();
    assert_eq!(a.ip, ip);
    assert_eq!(a.mac, crate::host::interface_info(&ifa).unwrap().mac);
    assert_ne!(a.mac, [0; 6]);
}

/// The board info bodies read from dev1 on 10.12.2026 (dstack #588): the
/// Sennheiser EW-DX EM 2, which Dante Controller says "does not support
/// static addressing", and the Yamaha AIC128-D, which takes it.
const EWDX_BOARD: &str = "01050000000000000000000044455041524d36340e501099000003e80000000000000002000000000000000000000001000003000200008044616e746520456d62656464656420506c6174666f726d0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000065f003c38200000000300000003000000000000000037636130313135372d383835312d346461612d613261342d62393139303030346261373500000000";
const AIC_BOARD: &str = "0400000d040200000400000350434965000000000e68d3d9000003e80000000000000003000000090103004000000001000003000000000044616e74652050434965204946000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001b000000010000000300000003";

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn the_board_info_says_whether_the_device_takes_static_addressing() {
    let ewdx = crate::info::client::parse_capabilities(&hex(EWDX_BOARD)).unwrap();
    assert_eq!(ewdx.primary, 0x0e50_1099);
    assert!(!ewdx.static_ipv4());
    let aic = crate::info::client::parse_capabilities(&hex(AIC_BOARD)).unwrap();
    assert_eq!(aic.primary, 0x0e68_d3d9);
    assert!(aic.static_ipv4());
    // Only the static bit (0x4000) decides.
    let mut one = hex(EWDX_BOARD);
    one[0x14..0x18].copy_from_slice(&0x4000u32.to_be_bytes());
    assert!(
        crate::info::client::parse_capabilities(&one)
            .unwrap()
            .static_ipv4()
    );
    let b = hex(AIC_BOARD);
    assert!(crate::info::client::parse_capabilities(&b[..0x18]).is_some());
    assert_eq!(crate::info::client::parse_capabilities(&b[..0x17]), None);
}

/// A device answering only the board info with `board`; what else it gets,
/// and how many board reads.
/// What a board stand-in got besides its board reads, and their count.
type BoardGot = (Vec<Vec<u8>>, usize);

fn board_device(board: Vec<u8>) -> (SocketAddrV4, JoinHandle<BoardGot>) {
    let dev = UdpSocket::bind("127.0.0.1:0").unwrap();
    let SocketAddr::V4(at) = dev.local_addr().unwrap() else {
        unreachable!()
    };
    let t = std::thread::spawn(move || {
        dev.set_read_timeout(Some(Duration::from_millis(800)))
            .unwrap();
        let mut other = vec![];
        let mut boards = 0;
        let mut buf = [0u8; 256];
        while let Ok((n, from)) = dev.recv_from(&mut buf) {
            let d = buf[..n].to_vec();
            if d[26..28] == [0x00, 0x61] {
                boards += 1;
                let mut out = vec![0xff, 0xff, 0, 0, 0, 1, 0, 0];
                out.extend_from_slice(&[2, 0, 0, 0, 0, 1, 0, 0]);
                out.extend_from_slice(b"Audinate");
                out.extend_from_slice(&[0x07, 0x2e, 0x00, 0x60, 0, 0, 0, 0]);
                out.extend_from_slice(&board);
                dev.send_to(&out, from).unwrap();
            } else {
                other.push(d);
            }
        }
        (other, boards)
    });
    (at, t)
}

#[test]
fn a_static_write_to_a_device_without_static_addressing_is_refused_unsent() {
    let write = Ask::SetAddressing {
        port: NetPort::Primary,
        addressing: fixed(
            ip(192, 0, 2, 13),
            ip(255, 255, 255, 0),
            ip(192, 0, 2, 1),
            ip(192, 0, 2, 1),
        ),
    };
    let (at, t) = board_device(hex(EWDX_BOARD));
    let got = takes_static(&client(), at, write, Duration::from_millis(500));
    let Err(InfoError::Invalid { ask, why }) = got else {
        panic!("{got:?}")
    };
    assert_eq!(ask, write);
    assert!(why.contains("static addressing"), "{why}");
    assert_eq!(t.join().unwrap(), (vec![], 1), "nothing but the board read");
    let (at, t) = board_device(hex(AIC_BOARD));
    assert_eq!(
        takes_static(&client(), at, write, Duration::from_millis(500)),
        Ok(())
    );
    assert_eq!(t.join().unwrap(), (vec![], 1));
}

/// The gate as set_addressing runs it: a static write to the EW-DX stops
/// at the board read; a DHCP write never reads the board and goes on to the
/// device check (here unanswered: a network read, nothing written).
#[test]
fn only_a_static_write_asks_the_board_and_a_refused_one_sends_nothing() {
    let fixed_a = fixed(
        ip(192, 0, 2, 13),
        ip(255, 255, 255, 0),
        ip(192, 0, 2, 1),
        ip(192, 0, 2, 1),
    );
    let (at, t) = board_device(hex(EWDX_BOARD));
    let got = checked_write(
        &client(),
        at,
        ME,
        AIC_MAC,
        NetPort::Primary,
        fixed_a,
        Duration::from_millis(500),
    );
    assert!(matches!(got, Err(InfoError::Invalid { .. })), "{got:?}");
    assert_eq!(t.join().unwrap(), (vec![], 1));
    let (at, t) = board_device(hex(EWDX_BOARD));
    let got = checked_write(
        &client(),
        at,
        ME,
        AIC_MAC,
        NetPort::Primary,
        Addressing::Dhcp,
        Duration::from_millis(500),
    );
    assert_eq!(got, Err(InfoError::Timeout { ask: Ask::Network }));
    let (other, boards) = t.join().unwrap();
    assert_eq!(boards, 0);
    assert!(
        !other.is_empty() && other.iter().all(|d| d[25] == 0x31 && d[27] == 0x13),
        "{other:?}"
    );
}

/// Dante Controller's own reboot of a Yamaha UltimoX card (repraciky-zbor,
/// captured on mbc-snv 10.12.2026, dstack #588; the card went down ~10 s
/// later): our reboot request is the same frame but for the sequence and
/// the asker's id. Ours with netaudio's group byte 0x3a was ignored by the
/// AIC128-D and the UltimoX cards.
#[test]
fn the_reboot_is_dante_controller_s_frame() {
    let dc = hex("ffff0024013d00006c1ff766154b0000417564696e617465073e00900000006400010000");
    let ours = request(
        0x013d,
        [0x6c, 0x1f, 0xf7, 0x66, 0x15, 0x4b, 0, 0],
        Ask::Reboot,
    );
    assert_eq!(ours, dc);
}

mod port_mode;
