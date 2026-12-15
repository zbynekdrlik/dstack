//! The port mode (dstack #607, for dcontroller#268): Dante Controller's
//! Switch Configuration, redundant or switched, read from the network info
//! and written with netaudio-core's frame.

use super::*;

/// A TEAC ML-32D's network info (Brooklyn II 4.2.0.28), read at the site
/// on 15.12.2026 (addresses and MACs replaced by documentation ones, every
/// other byte as captured): a primary at 1 Gbit/s, a secondary without a
/// link, the mode word 3 (redundant now and after the next reboot), no
/// configured addressing.
const TEAC: [u8; 116] = [
    0x00, 0x02, 0x00, 0x01, 0x00, 0x00, 0x03, 0xe8, 0x00, 0x01, 0x02, 0x00, 0x00, 0x00, 0x00, 0x11,
    0xc0, 0x00, 0x02, 0x6a, 0xff, 0xff, 0xff, 0x00, 0xc0, 0x00, 0x02, 0x01, 0xc0, 0x00, 0x02, 0x01,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x12, 0xc6, 0x33, 0x64, 0x12,
    0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x00, 0x4c,
    0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00,
];

/// The TEAC's mode word's place: the descriptor (0x04 + 28 n) + 4.
const MODE_AT: usize = 0x40;

/// [`TEAC`] with its mode word set to `word`.
fn teac_with(word: u16) -> Vec<u8> {
    let mut b = TEAC.to_vec();
    b[MODE_AT..MODE_AT + 2].copy_from_slice(&word.to_be_bytes());
    b
}

#[test]
fn the_site_s_replies_read_their_port_mode() {
    // The parse of the interfaces is unchanged by the mode word.
    let n = parse_network(&TEAC).unwrap();
    assert_eq!(n.len(), 2);
    assert_eq!(n[0].link_mbit, 1000);
    assert_eq!(n[0].ip, Ipv4Addr::new(192, 0, 2, 106));
    assert_eq!(n[1].link_mbit, 0);
    assert_eq!(
        parse_port_mode(&TEAC),
        Some(PortModes {
            current: PortMode::Redundant,
            configured: PortMode::Redundant
        })
    );
    // The AIC128-D does not report its mode (the word at 0x02 is 0): no
    // mode read. Its mode word is 0, yet Dante Controller shows it
    // Redundant (15.12.2026); v0.6.294 read it Switched.
    assert_eq!(parse_port_mode(&AIC128), None);
    assert!(!parse_port_mode(&TEAC).unwrap().reboot_needed());
}

/// The TEAC ML-32D switched (dcontroller's read on 15.12.2026 after its
/// write and reboot, dstack #607; addresses and MAC replaced by
/// documentation ones, every other byte as captured): one interface, the
/// word at 0x02 1, the mode word 0. Dante Controller: Current Switched,
/// configurable.
const TEAC_SWITCHED: [u8; 64] = [
    0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x03, 0xe8, 0x00, 0x01, 0x02, 0x00, 0x00, 0x00, 0x00, 0x11,
    0xc0, 0x00, 0x02, 0x6a, 0xff, 0xff, 0xff, 0x00, 0xc0, 0x00, 0x02, 0x01, 0xc0, 0x00, 0x02, 0x01,
    0x00, 0x18, 0x00, 0x30, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// An ESI planet 22's network info (an UltimoX card, read on 15.12.2026,
/// replaced the same way; a TiGHT AV AU-X2O-DA's differs only in its
/// address and MAC): one static interface at 100 Mbit/s, the word at 0x02
/// 0, the mode word 0. Dante Controller: Current blank, not configurable.
const ONE_PORT: [u8; 64] = [
    0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x64, 0x00, 0x03, 0x02, 0x00, 0x00, 0x00, 0x00, 0x21,
    0xc0, 0x00, 0x02, 0x0b, 0xff, 0xff, 0xff, 0x00, 0xc0, 0x00, 0x02, 0x01, 0xc0, 0x00, 0x02, 0x01,
    0x00, 0x18, 0x00, 0x30, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// dcontroller#268: a mode word reads only where the device reports it
/// (bit 0 of the word at body 0x02), as Dante Controller shows it
/// (15.12.2026): the switched TEAC and the Sennheiser (1) read Switched;
/// the ESI and TiGHT (0, one interface) show none, the AIC128-D (0, two
/// interfaces) Redundant whatever its mode word says.
#[test]
fn a_mode_reads_only_where_the_device_reports_it() {
    let switched = Some(PortModes {
        current: PortMode::Switched,
        configured: PortMode::Switched,
    });
    assert_eq!(parse_port_mode(&TEAC_SWITCHED), switched);
    assert_eq!(parse_port_mode(&RECEIVER), switched);
    assert_eq!(parse_port_mode(&ONE_PORT), None);
    // The word at 0x02 alone decides: the TEAC's bodies with it cleared
    // read nothing, whatever the mode word holds.
    let mut unreported = TEAC.to_vec();
    unreported[0x03] = 0;
    assert_eq!(parse_port_mode(&unreported), None);
    let mut unreported = TEAC_SWITCHED.to_vec();
    unreported[0x03] = 0;
    assert_eq!(parse_port_mode(&unreported), None);
    // Reported on the one-port body: its mode word reads.
    let mut reported = ONE_PORT.to_vec();
    reported[0x03] = 1;
    assert_eq!(parse_port_mode(&reported), switched);
    // A body too short for the word at 0x02 reads nothing.
    assert_eq!(parse_port_mode(&TEAC_SWITCHED[..3]), None);
}

#[test]
fn each_bit_is_its_own_mode_and_an_unknown_bit_is_no_mode() {
    let modes = |current, configured| {
        Some(PortModes {
            current,
            configured,
        })
    };
    use PortMode::{Redundant, Switched};
    assert_eq!(parse_port_mode(&teac_with(0)), modes(Switched, Switched));
    // Bit 0 is what runs, bit 1 what the next reboot takes.
    assert_eq!(parse_port_mode(&teac_with(1)), modes(Redundant, Switched));
    assert_eq!(parse_port_mode(&teac_with(2)), modes(Switched, Redundant));
    assert!(parse_port_mode(&teac_with(1)).unwrap().reboot_needed());
    assert!(parse_port_mode(&teac_with(2)).unwrap().reboot_needed());
    // A bit nobody knows: no mode read, so no write is based on it.
    assert_eq!(parse_port_mode(&teac_with(4)), None);
    assert_eq!(parse_port_mode(&teac_with(0x8003)), None);
    // No descriptor (a body cut before it, a size that is not 24): none.
    assert_eq!(parse_port_mode(&TEAC[..MODE_AT]), None);
    let mut size = TEAC.to_vec();
    size[0x3d] = 0x19;
    assert_eq!(parse_port_mode(&size), None);
    let mut pointer = TEAC.to_vec();
    pointer[0x3f] = 0x4d;
    assert_eq!(parse_port_mode(&pointer), None);
    // A one-interface body (the Sennheiser's) has its word at 0x08 + 28.
    let mut one = RECEIVER.to_vec();
    one[0x24..0x26].copy_from_slice(&[0x00, 0x01]);
    assert_eq!(parse_port_mode(&one), modes(Redundant, Switched));
}

#[test]
fn the_port_mode_write_is_netaudio_s() {
    let id = [2, 0, 0, 0, 0, 7, 0, 0];
    let w = request(5, id, Ask::SetPortMode(PortMode::Switched));
    assert_eq!(w.len(), 40);
    assert_eq!(w[0..8], [0xff, 0xff, 0x00, 0x28, 0x00, 0x05, 0x00, 0x00]);
    assert_eq!(w[8..16], id);
    assert_eq!(&w[16..24], b"Audinate");
    assert_eq!(w[24..32], [0x07, 0x3a, 0x00, 0x13, 0x00, 0x00, 0x00, 0x64]);
    assert_eq!(w[32..], [0, 0, 0, 0, 0, 1, 0, 0]);
    let r = request(6, id, Ask::SetPortMode(PortMode::Redundant));
    assert_eq!(r[32..], [0, 0, 0, 0, 0, 1, 0, 1]);
}

/// What a stand-in device got: the port-mode writes, whole.
struct Writes(Vec<Vec<u8>>);

/// A stand-in device on loopback answering network-info reads with `body`;
/// a port-mode write sets the configured bit when `takes`.
fn mode_device(body: Vec<u8>, takes: bool) -> (SocketAddrV4, JoinHandle<Writes>) {
    mode_device_then(body, takes, false)
}

/// [`mode_device`] whose network replies after a write do not read
/// (cut to 3 bytes), when `garbled`.
fn mode_device_then(
    body: Vec<u8>,
    takes: bool,
    garbled: bool,
) -> (SocketAddrV4, JoinHandle<Writes>) {
    let dev = UdpSocket::bind("127.0.0.1:0").unwrap();
    let SocketAddr::V4(at) = dev.local_addr().unwrap() else {
        unreachable!()
    };
    let t = std::thread::spawn(move || {
        dev.set_read_timeout(Some(Duration::from_millis(1500)))
            .unwrap();
        let mut body = body;
        let mut writes = vec![];
        let mut buf = [0u8; 256];
        while let Ok((n, from)) = dev.recv_from(&mut buf) {
            let d = buf[..n].to_vec();
            match (d[25], d[27]) {
                (0x31, 0x13) => {
                    let mut out = vec![0xff, 0xff, 0, 0, 0, 1, 0, 0];
                    out.extend_from_slice(&[2, 0, 0, 0, 0, 0x11, 0, 0]);
                    out.extend_from_slice(b"Audinate");
                    out.extend_from_slice(&[0x07, 0x2e, 0x00, 0x11, 0, 0, 0, 0]);
                    if garbled && !writes.is_empty() {
                        out.extend_from_slice(&body[..3]);
                    } else {
                        out.extend_from_slice(&body);
                    }
                    dev.send_to(&out, from).unwrap();
                }
                (0x3a, 0x13) => {
                    if takes {
                        let configured = if d[39] == 1 { 2 } else { 0 };
                        body[MODE_AT + 1] = (body[MODE_AT + 1] & 1) | configured;
                    }
                    writes.push(d);
                }
                other => panic!("the stand-in got {other:?}"),
            }
        }
        Writes(writes)
    });
    (at, t)
}

const TEAC_MAC: [u8; 6] = [2, 0, 0, 0, 0, 0x11];

#[test]
fn a_port_mode_write_is_sent_once_and_confirmed_by_the_configured_bit() {
    let (at, t) = mode_device(TEAC.to_vec(), true);
    let got = mode_write_and_confirm(&client(), at, ASKER_MAC, TEAC_MAC, PortMode::Switched, WAIT)
        .unwrap();
    // Configured switched, still redundant until the reboot.
    assert_eq!(
        got,
        PortModes {
            current: PortMode::Redundant,
            configured: PortMode::Switched
        }
    );
    assert!(got.reboot_needed());
    let w = t.join().unwrap().0;
    assert_eq!(w.len(), 1, "one write");
    assert_eq!(w[0][8..14], ASKER_MAC, "the asker's MAC in the header");
    assert_eq!(w[0][32..], [0, 0, 0, 0, 0, 1, 0, 0]);
}

#[test]
fn a_port_mode_write_the_device_ignores_is_not_confirmed() {
    let (at, t) = mode_device(TEAC.to_vec(), false);
    let started = Instant::now();
    let got = mode_write_and_confirm(
        &client(),
        at,
        ASKER_MAC,
        TEAC_MAC,
        PortMode::Switched,
        Duration::from_millis(900),
    );
    assert!(
        matches!(
            got,
            Err(InfoError::NotConfirmed {
                ask: Ask::SetPortMode(PortMode::Switched)
            })
        ),
        "{got:?}"
    );
    assert!(started.elapsed() >= Duration::from_millis(900));
    assert_eq!(t.join().unwrap().0.len(), 1, "never sent again");
}

#[test]
fn no_port_mode_write_goes_to_another_device_or_an_unknown_word() {
    // Another primary MAC at the address: refused, nothing sent.
    let (at, t) = mode_device(TEAC.to_vec(), true);
    let got = mode_write_and_confirm(&client(), at, ASKER_MAC, AIC_MAC, PortMode::Switched, WAIT);
    assert!(
        matches!(
            got,
            Err(InfoError::Invalid {
                ask: Ask::SetPortMode(_),
                ..
            })
        ),
        "{got:?}"
    );
    assert!(t.join().unwrap().0.is_empty());
    // A mode word with a bit nobody knows: refused, nothing sent.
    let (at, t) = mode_device(teac_with(4), true);
    let got = mode_write_and_confirm(&client(), at, ASKER_MAC, TEAC_MAC, PortMode::Switched, WAIT);
    assert!(
        matches!(
            got,
            Err(InfoError::Invalid {
                ask: Ask::SetPortMode(_),
                ..
            })
        ),
        "{got:?}"
    );
    assert!(t.join().unwrap().0.is_empty());
    // Already configured as asked: no write, the modes as they are.
    let (at, t) = mode_device(TEAC.to_vec(), true);
    let got = mode_write_and_confirm(
        &client(),
        at,
        ASKER_MAC,
        TEAC_MAC,
        PortMode::Redundant,
        WAIT,
    );
    assert_eq!(
        got,
        Ok(PortModes {
            current: PortMode::Redundant,
            configured: PortMode::Redundant
        })
    );
    assert!(t.join().unwrap().0.is_empty());
    // A MAC no device has: refused before any socket.
    assert!(matches!(
        set_port_mode(ASKER, ASKER, [0; 6], PortMode::Switched, WAIT),
        Err(InfoError::Invalid { .. })
    ));
}

#[test]
fn no_port_mode_write_goes_out_without_time_to_read_it_back() {
    let (at, t) = mode_device(TEAC.to_vec(), true);
    let got = mode_write_and_confirm(
        &client(),
        at,
        ASKER_MAC,
        TEAC_MAC,
        PortMode::Switched,
        RESEND / 2,
    );
    assert!(matches!(got, Err(InfoError::Timeout { .. })), "{got:?}");
    assert!(t.join().unwrap().0.is_empty());
}

/// The read alone (the review of #608): the port mode of the device at an
/// address, from its network info; a device whose word does not read is
/// `Malformed`, never a mode.
#[test]
fn the_port_mode_is_read_from_the_device_at_the_address() {
    let (at, t) = mode_device(teac_with(2), false);
    assert_eq!(
        port_mode_on(&client(), at, WAIT),
        Ok(PortModes {
            current: PortMode::Switched,
            configured: PortMode::Redundant
        })
    );
    assert!(t.join().unwrap().0.is_empty(), "a read writes nothing");
    let (at, t) = mode_device(teac_with(4), false);
    assert!(matches!(
        port_mode_on(&client(), at, WAIT),
        Err(InfoError::Malformed { ask: Ask::Network })
    ));
    t.join().unwrap();
}

/// After the write is out, a read-back that fails (here a reply that does
/// not read) counts as "not shown yet": the call ends `NotConfirmed`, never
/// an error a caller could take for "not sent". Each failed read logs one
/// line, and the reads come one [`RESEND`] apart (the reviews of #608). The
/// wait (2 s) leaves a starved runner's first read room before the write.
#[test]
fn a_read_back_that_fails_after_the_write_ends_not_confirmed() {
    let (at, t) = mode_device_then(TEAC.to_vec(), true, true);
    let wait = Duration::from_secs(2);
    let mut got = None;
    crate::test_log::undecided();
    let warned = crate::test_log::capture_warnings(|| {
        got = Some(mode_write_and_confirm(
            &client(),
            at,
            ASKER_MAC,
            TEAC_MAC,
            PortMode::Switched,
            wait,
        ));
    });
    let got = got.unwrap();
    assert!(
        matches!(
            got,
            Err(InfoError::NotConfirmed {
                ask: Ask::SetPortMode(PortMode::Switched)
            })
        ),
        "{got:?}"
    );
    assert_eq!(t.join().unwrap().0.len(), 1, "one write");
    // One line a failed read, a read once a RESEND: 2 s holds 9 at most.
    let lines = warned.matches("the read-back did not confirm it").count();
    let most = usize::try_from(wait.as_millis() / RESEND.as_millis()).unwrap() + 1;
    assert!((1..=most).contains(&lines), "{lines} lines: {warned}");
}
