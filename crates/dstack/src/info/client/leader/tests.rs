use std::net::SocketAddr;
use std::thread::JoinHandle;

use super::super::tests::FOLLOWER_CLOCK;
use super::super::{HEADER_LEN, request};
use super::*;

const WAIT: Duration = Duration::from_secs(5);
/// [`FOLLOWER_CLOCK`]'s clock id.
const CLOCK: [u8; 6] = [2, 0, 0, 0, 0, 2];
const ME: [u8; 6] = [2, 0, 0, 0, 0, 9];
/// The capabilities' place in a one-port status.
const CAPABILITIES: usize = 0x2c;

/// The frame two cards took on 23.12.2026 (the asker's MAC a synthetic one).
#[test]
fn the_write_is_the_frame_the_cards_took() {
    for (on, value) in [(true, 1), (false, 0)] {
        let r = request(7, id_of(ME), Ask::SetPreferredLeader(on));
        let mut want = vec![0xff, 0xff, 0, 92, 0, 7, 0, 0, 2, 0, 0, 0, 0, 9, 0, 0];
        want.extend_from_slice(b"Audinate");
        want.extend_from_slice(&[0x07, 0x3a, 0x00, 0x21, 0, 0, 0, 0x64]);
        want.extend_from_slice(&[0, 2, 0, 0, value]);
        want.resize(HEADER_LEN + 60, 0);
        assert_eq!(r, want);
    }
}

#[test]
fn the_setting_is_the_byte_unless_the_capabilities_deny_it() {
    for capabilities in [0x0294, 0x02b4] {
        assert_eq!(preferred(0, capabilities), Some(false));
        assert_eq!(preferred(1, capabilities), Some(true));
        assert_eq!(preferred(2, capabilities), None);
    }
    assert_eq!(preferred(0, 0x03b4), None);
    assert_eq!(preferred(1, 0x03b4), None);
}

/// A device on loopback with the clock status `body`; it takes a write
/// when `takes`. Its thread ends 1.5 s after the last datagram and gives
/// the writes it got.
fn device(mut body: Vec<u8>, takes: bool) -> (SocketAddrV4, JoinHandle<Vec<Vec<u8>>>) {
    let dev = UdpSocket::bind("127.0.0.1:0").unwrap();
    let SocketAddr::V4(at) = dev.local_addr().unwrap() else {
        unreachable!()
    };
    let t = std::thread::spawn(move || {
        dev.set_read_timeout(Some(Duration::from_millis(1500)))
            .unwrap();
        let mut writes = vec![];
        let mut buf = [0u8; 256];
        while let Ok((n, from)) = dev.recv_from(&mut buf) {
            let d = buf[..n].to_vec();
            match (d[25], d[27]) {
                (0x31, 0x21) => {
                    let mut out = vec![0xff, 0xff, 0, 0, 0, 1, 0, 0];
                    out.extend_from_slice(&[2, 0, 0, 0, 0, 2, 0, 0]);
                    out.extend_from_slice(b"Audinate");
                    out.extend_from_slice(&[0x07, 0x2a, 0x00, 0x20, 0, 0, 0, 0]);
                    out.extend_from_slice(&body);
                    dev.send_to(&out, from).unwrap();
                }
                (0x3a, 0x21) => {
                    if takes && d[33] & 2 != 0 {
                        body[0x06] = d[36];
                    }
                    writes.push(d);
                }
                other => panic!("the stand-in got {other:?}"),
            }
        }
        writes
    });
    (at, t)
}

fn set(
    at: SocketAddrV4,
    clock: [u8; 6],
    on: bool,
    wait: Duration,
) -> Result<ClockStatus, InfoError> {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    write_and_confirm(&sock, at, ME, clock, on, wait)
}

#[test]
fn it_is_set_and_cleared_with_one_write_each_and_read_back() {
    let (at, t) = device(FOLLOWER_CLOCK.to_vec(), true);
    let s = set(at, CLOCK, true, WAIT).unwrap();
    assert_eq!((s.preferred_leader, s.device), (Some(true), CLOCK));
    // Already so: no write.
    assert_eq!(
        set(at, CLOCK, true, WAIT).unwrap().preferred_leader,
        Some(true)
    );
    assert_eq!(
        set(at, CLOCK, false, WAIT).unwrap().preferred_leader,
        Some(false)
    );
    let writes = t.join().unwrap();
    assert_eq!(writes.len(), 2);
    assert_eq!((writes[0][36], writes[1][36]), (1, 0));
    assert_eq!(writes[0][8..14], ME);
}

#[test]
fn a_device_that_ignores_the_write_is_not_confirmed() {
    let (at, t) = device(FOLLOWER_CLOCK.to_vec(), false);
    assert_eq!(
        set(at, CLOCK, true, Duration::from_secs(1)),
        Err(InfoError::NotConfirmed {
            ask: Ask::SetPreferredLeader(true)
        })
    );
    assert_eq!(t.join().unwrap().len(), 1, "sent once");
}

#[test]
fn another_device_or_one_without_the_setting_gets_no_write() {
    let mut without = FOLLOWER_CLOCK.to_vec();
    without[CAPABILITIES] |= 0x01;
    for (body, clock) in [(FOLLOWER_CLOCK.to_vec(), ME), (without, CLOCK)] {
        let (at, t) = device(body, true);
        let r = set(at, clock, true, WAIT);
        assert!(matches!(r, Err(InfoError::Invalid { .. })), "{r:?}");
        assert!(t.join().unwrap().is_empty());
    }
}

/// Too little time to read it back: nothing is sent.
#[test]
fn a_wait_too_short_to_read_back_sends_nothing() {
    let (at, t) = device(FOLLOWER_CLOCK.to_vec(), true);
    assert_eq!(
        set(at, CLOCK, true, RESEND),
        Err(InfoError::Timeout { ask: Ask::Clock })
    );
    assert!(t.join().unwrap().is_empty());
}

/// No interface of this host, or no device's id: refused before a socket.
#[test]
fn an_unknown_interface_or_clock_id_is_refused() {
    let here = Ipv4Addr::new(192, 0, 2, 1);
    for clock in [CLOCK, [0; 6]] {
        let r = set_preferred_leader(here, here, clock, true, WAIT);
        assert!(matches!(r, Err(InfoError::Invalid { .. })), "{r:?}");
    }
}
