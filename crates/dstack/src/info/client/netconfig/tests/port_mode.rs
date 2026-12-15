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

/// What a stand-in device got: the port-mode writes, whole, and how many
/// board and network reads.
struct Writes {
    writes: Vec<Vec<u8>>,
    boards: usize,
    networks: usize,
}

/// A TEAC ML-32D's board info (Brooklyn II), read from dev1 on 15.12.2026
/// (no address or MAC in it): primary capabilities 0x6e78f6da, the switch
/// redundancy bit 0x2000 set. Dante Controller offers its port mode.
const TEAC_BOARD: &str = "040200000400000204020001426b6c796e3200006e78f6da00000000000000000000001c0000000b0103004700000001000003000000000042726f6f6b6c796e2049490000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001b000000410000000700000007";

/// An ESI planet 22's board info (an UltimoX card), read the same way
/// (a TiGHT AV AU-X2O-DA's differs in two version bytes): 0x0d5050db, the
/// bit clear. Dante Controller: "This feature cannot be configured".
const ESI_BOARD: &str = "040200090402000901000000556c74696d6f58000d5050db00000064000000000000000a0000000902010000000000010000030000000000556c74696d6f58320000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001f000000250000000300000003000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000";

/// A stand-in device on loopback answering network-info reads with `body`
/// and board-info reads with the TEAC's; a port-mode write sets the
/// configured bit when `takes`.
fn mode_device(body: Vec<u8>, takes: bool) -> (SocketAddrV4, JoinHandle<Writes>) {
    mode_device_then(body, hex(TEAC_BOARD), takes, false)
}

/// [`mode_device`] answering board-info reads with `board`, and whose
/// network replies after a write do not read (cut to 3 bytes), when
/// `garbled`.
fn mode_device_then(
    body: Vec<u8>,
    board: Vec<u8>,
    takes: bool,
    garbled: bool,
) -> (SocketAddrV4, JoinHandle<Writes>) {
    mode_stand_in(
        body,
        Shape {
            board,
            takes,
            garbled,
            board_delay: Duration::ZERO,
            network_silent: false,
        },
    )
}

/// How a [`mode_stand_in`] answers.
struct Shape {
    /// Its board info.
    board: Vec<u8>,
    /// A port-mode write sets the configured bit.
    takes: bool,
    /// Network replies after a write do not read (cut to 3 bytes).
    garbled: bool,
    /// The board info's reply comes this late.
    board_delay: Duration,
    /// No network read is answered.
    network_silent: bool,
}

fn mode_stand_in(body: Vec<u8>, shape: Shape) -> (SocketAddrV4, JoinHandle<Writes>) {
    let Shape {
        board,
        takes,
        garbled,
        board_delay,
        network_silent,
    } = shape;
    let dev = UdpSocket::bind("127.0.0.1:0").unwrap();
    let SocketAddr::V4(at) = dev.local_addr().unwrap() else {
        unreachable!()
    };
    // The mode word: after the descriptor (0x04 + 28 n), + 4.
    let mode_at = 0x08 + 28 * usize::from(body[1]);
    let t = std::thread::spawn(move || {
        dev.set_read_timeout(Some(Duration::from_millis(1500)))
            .unwrap();
        let mut body = body;
        let mut got = Writes {
            writes: vec![],
            boards: 0,
            networks: 0,
        };
        let mut buf = [0u8; 256];
        while let Ok((n, from)) = dev.recv_from(&mut buf) {
            let d = buf[..n].to_vec();
            let mut out = vec![0xff, 0xff, 0, 0, 0, 1, 0, 0];
            out.extend_from_slice(&[2, 0, 0, 0, 0, 0x11, 0, 0]);
            out.extend_from_slice(b"Audinate");
            match (d[25], d[27]) {
                (0x31, 0x13) if network_silent => got.networks += 1,
                (0x31, 0x13) => {
                    got.networks += 1;
                    out.extend_from_slice(&[0x07, 0x2e, 0x00, 0x11, 0, 0, 0, 0]);
                    if garbled && !got.writes.is_empty() {
                        out.extend_from_slice(&body[..3]);
                    } else {
                        out.extend_from_slice(&body);
                    }
                    dev.send_to(&out, from).unwrap();
                }
                (0x31, 0x61) => {
                    got.boards += 1;
                    std::thread::sleep(board_delay);
                    out.extend_from_slice(&[0x07, 0x2e, 0x00, 0x60, 0, 0, 0, 0]);
                    out.extend_from_slice(&board);
                    dev.send_to(&out, from).unwrap();
                }
                (0x3a, 0x13) => {
                    if takes {
                        let configured = if d[39] == 1 { 2 } else { 0 };
                        body[mode_at + 1] = (body[mode_at + 1] & 1) | configured;
                    }
                    got.writes.push(d);
                }
                other => panic!("the stand-in got {other:?}"),
            }
        }
        got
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
    let w = t.join().unwrap().writes;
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
    assert_eq!(t.join().unwrap().writes.len(), 1, "never sent again");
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
    assert!(t.join().unwrap().writes.is_empty());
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
    assert!(t.join().unwrap().writes.is_empty());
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
    assert!(t.join().unwrap().writes.is_empty());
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
    assert!(t.join().unwrap().writes.is_empty());
}

/// The read alone (the review of #608): the port mode of the device at an
/// address, from its board info then its network info; a device that
/// offers the choice but whose word does not read is `Malformed`, never a
/// mode.
#[test]
fn the_port_mode_is_read_from_the_device_at_the_address() {
    let (at, t) = mode_device(teac_with(2), false);
    assert_eq!(
        port_mode_on(&client(), at, WAIT),
        Ok(Some(PortModes {
            current: PortMode::Switched,
            configured: PortMode::Redundant
        }))
    );
    let got = t.join().unwrap();
    assert!(got.writes.is_empty(), "a read writes nothing");
    assert_eq!((got.boards, got.networks), (1, 1));
    let (at, t) = mode_device(teac_with(4), false);
    assert!(matches!(
        port_mode_on(&client(), at, WAIT),
        Err(InfoError::Malformed { ask: Ask::Network })
    ));
    t.join().unwrap();
    // Offered, the mode not reported (the word at 0x02 clear): unreadable.
    let mut unreported = TEAC_SWITCHED.to_vec();
    unreported[0x03] = 0;
    let (at, t) = mode_device(unreported, false);
    assert!(matches!(
        port_mode_on(&client(), at, WAIT),
        Err(InfoError::Malformed { ask: Ask::Network })
    ));
    t.join().unwrap();
}

/// dcontroller#268: the three answers. The switched TEAC offers the choice
/// (its board's 0x2000) and reads Switched; the ESI planet 22 does not
/// offer it and reads `None` without its network info being asked; so does
/// the Sennheiser EW-DX EM 2, whose network info DOES report a mode
/// (Dante Controller: "Current: Switched", "cannot be configured"), and the
/// AIC128-D. A board info that does not read is an error, never `None`.
#[test]
fn only_a_device_whose_board_offers_the_choice_reads_a_port_mode() {
    let (at, t) = mode_device(TEAC_SWITCHED.to_vec(), false);
    assert_eq!(
        port_mode_on(&client(), at, WAIT),
        Ok(Some(PortModes {
            current: PortMode::Switched,
            configured: PortMode::Switched
        }))
    );
    t.join().unwrap();
    for (body, board) in [
        (ONE_PORT.to_vec(), ESI_BOARD),
        (RECEIVER.to_vec(), EWDX_BOARD),
        (AIC128.to_vec(), AIC_BOARD),
    ] {
        let (at, t) = mode_device_then(body, hex(board), false, false);
        assert_eq!(port_mode_on(&client(), at, WAIT), Ok(None));
        let got = t.join().unwrap();
        assert_eq!((got.boards, got.networks), (1, 0), "the board info only");
    }
    // A board info too short for its capabilities: Malformed.
    let (at, t) = mode_device_then(
        TEAC_SWITCHED.to_vec(),
        hex(TEAC_BOARD)[..0x17].to_vec(),
        false,
        false,
    );
    assert_eq!(
        port_mode_on(&client(), at, WAIT),
        Err(InfoError::Malformed { ask: Ask::Board })
    );
    assert_eq!(t.join().unwrap().networks, 0);
    // A device that does not answer: a timeout, never `None`.
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let SocketAddr::V4(at) = silent.local_addr().unwrap() else {
        unreachable!()
    };
    assert!(matches!(
        port_mode_on(&client(), at, Duration::from_millis(300)),
        Err(InfoError::Timeout { ask: Ask::Board })
    ));
}

/// The board info's switch redundancy bit (0x2000) decides alone; the
/// static bit beside it (0x4000) does not.
#[test]
fn the_board_info_says_whether_the_device_offers_the_port_mode() {
    let caps = |s: &str| crate::info::client::parse_capabilities(&hex(s)).unwrap();
    assert_eq!(caps(TEAC_BOARD).primary, 0x6e78_f6da);
    assert!(caps(TEAC_BOARD).switch_redundancy());
    assert_eq!(caps(ESI_BOARD).primary, 0x0d50_50db);
    for clear in [ESI_BOARD, EWDX_BOARD, AIC_BOARD] {
        assert!(!caps(clear).switch_redundancy(), "{clear}");
    }
    let with = |word: u32| {
        let mut b = hex(EWDX_BOARD);
        b[0x14..0x18].copy_from_slice(&word.to_be_bytes());
        crate::info::client::parse_capabilities(&b).unwrap()
    };
    assert!(with(0x2000).switch_redundancy());
    assert!(!with(0x2000).static_ipv4());
    assert!(!with(0x4000).switch_redundancy());
    assert!(!with(0xffff_dfff).switch_redundancy());
}

/// A port-mode write to a device that does not offer the choice is refused
/// unsent, after the board read alone (the network info is not asked); one
/// that offers it goes on to the write.
#[test]
fn a_port_mode_write_to_a_device_without_the_choice_is_refused_unsent() {
    for (body, board) in [
        (ONE_PORT.to_vec(), ESI_BOARD),
        (RECEIVER.to_vec(), EWDX_BOARD),
    ] {
        let (at, t) = mode_device_then(body, hex(board), true, false);
        let got = checked_mode_write(
            &client(),
            at,
            ASKER_MAC,
            TEAC_MAC,
            PortMode::Redundant,
            WAIT,
        );
        let Err(InfoError::Invalid { ask, why }) = got else {
            panic!("{got:?}")
        };
        assert_eq!(ask, Ask::SetPortMode(PortMode::Redundant));
        assert!(why.contains("does not offer the port mode"), "{why}");
        let got = t.join().unwrap();
        assert!(got.writes.is_empty(), "nothing sent");
        assert_eq!((got.boards, got.networks), (1, 0));
    }
    let (at, t) = mode_device(TEAC_SWITCHED.to_vec(), true);
    let got = checked_mode_write(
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
            current: PortMode::Switched,
            configured: PortMode::Redundant
        })
    );
    let got = t.join().unwrap();
    assert_eq!(got.writes.len(), 1, "one write");
    assert_eq!(got.writes[0][32..], [0, 0, 0, 0, 0, 1, 0, 1]);
    assert_eq!(got.boards, 1);
}

/// The board read and the write share the one wait: with the board info
/// 200 ms late, a wait of `RESEND` + 100 ms leaves no time to read the
/// write back, so nothing is sent (the whole wait handed to the write
/// would send it).
#[test]
fn the_board_read_and_the_write_share_one_wait() {
    let delay = Duration::from_millis(200);
    let (at, t) = mode_stand_in(
        TEAC_SWITCHED.to_vec(),
        Shape {
            board: hex(TEAC_BOARD),
            takes: true,
            garbled: false,
            board_delay: delay,
            network_silent: false,
        },
    );
    let got = checked_mode_write(
        &client(),
        at,
        ASKER_MAC,
        TEAC_MAC,
        PortMode::Redundant,
        RESEND + delay / 2,
    );
    assert!(
        matches!(got, Err(InfoError::Timeout { ask: Ask::Network })),
        "{got:?}"
    );
    let got = t.join().unwrap();
    assert!(got.writes.is_empty(), "nothing sent");
    assert_eq!(got.boards, 1);
}

/// The read's two asks share the one wait too: a board info 300 ms late
/// and a network info never answered end at the wait (400 ms), not at the
/// board's delay plus a whole wait.
#[test]
fn the_port_mode_read_s_two_asks_share_one_wait() {
    let (at, t) = mode_stand_in(
        TEAC_SWITCHED.to_vec(),
        Shape {
            board: hex(TEAC_BOARD),
            takes: false,
            garbled: false,
            board_delay: Duration::from_millis(300),
            network_silent: true,
        },
    );
    let wait = Duration::from_millis(400);
    let started = Instant::now();
    let got = port_mode_on(&client(), at, wait);
    let took = started.elapsed();
    assert_eq!(got, Err(InfoError::Timeout { ask: Ask::Network }));
    assert!(
        took >= wait && took < wait + Duration::from_millis(250),
        "{took:?}"
    );
    assert_eq!(t.join().unwrap().networks, 1);
}

/// The public read refuses an interface this host does not have, as an
/// error (never `Ok(None)`): the socket's join fails before any ask.
#[test]
fn the_port_mode_read_on_an_interface_not_here_is_an_error() {
    let got = port_mode(
        Ipv4Addr::new(192, 0, 2, 77),
        Ipv4Addr::new(192, 0, 2, 78),
        Duration::from_millis(300),
    );
    assert!(
        matches!(
            got,
            Err(InfoError::Io {
                ask: Ask::Board,
                ..
            })
        ),
        "{got:?}"
    );
}

/// After the write is out, a read-back that fails (here a reply that does
/// not read) counts as "not shown yet": the call ends `NotConfirmed`, never
/// an error a caller could take for "not sent". Each failed read logs one
/// line, and the reads come one [`RESEND`] apart (the reviews of #608). The
/// wait (2 s) leaves a starved runner's first read room before the write.
#[test]
fn a_read_back_that_fails_after_the_write_ends_not_confirmed() {
    let (at, t) = mode_device_then(TEAC.to_vec(), hex(TEAC_BOARD), true, true);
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
    assert_eq!(t.join().unwrap().writes.len(), 1, "one write");
    // One line a failed read, a read once a RESEND: 2 s holds 9 at most.
    let lines = warned.matches("the read-back did not confirm it").count();
    let most = usize::try_from(wait.as_millis() / RESEND.as_millis()).unwrap() + 1;
    assert!((1..=most).contains(&lines), "{lines} lines: {warned}");
}
