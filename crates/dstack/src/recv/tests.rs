// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

use std::io;
use std::io::Write as _;
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

use super::*;

fn loopback() -> UdpSocket {
    UdpSocket::bind("127.0.0.1:0").unwrap()
}

#[test]
fn a_read_is_a_datagram_nothing_yet_or_a_failure() {
    assert!(matches!(read_of(Ok(3)), Read::Got(3)));
    for kind in [io::ErrorKind::WouldBlock, io::ErrorKind::TimedOut] {
        assert!(
            matches!(read_of::<()>(Err(kind.into())), Read::Nothing),
            "{kind:?}"
        );
    }
    let Read::Failed(e) = read_of::<()>(Err(io::ErrorKind::ConnectionReset.into())) else {
        panic!("a reset is a failure");
    };
    assert_eq!(e.kind(), io::ErrorKind::ConnectionReset);
}

#[test]
fn a_judged_read_gives_its_datagram_none_or_its_error() {
    assert_eq!(result_of(Read::Got(7)).unwrap(), Some(7));
    assert_eq!(result_of::<u8>(Read::Nothing).unwrap(), None);
    let e = result_of::<u8>(Read::Failed(io::ErrorKind::PermissionDenied.into())).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn a_zero_wait_reads_nothing() {
    let sock = loopback();
    let got = within(&sock, Duration::ZERO, |_| -> io::Result<()> {
        panic!("no read for a zero wait")
    });
    assert_eq!(got.unwrap(), None);
}

#[test]
fn a_datagram_waiting_is_read_with_its_sender() {
    let (sock, peer) = (loopback(), loopback());
    peer.send_to(b"hello", sock.local_addr().unwrap()).unwrap();
    let mut buf = [0u8; 16];
    let (n, from) = recv_from_within(&sock, &mut buf, Duration::from_secs(2))
        .unwrap()
        .expect("the datagram");
    assert_eq!(
        (&buf[..n], from),
        (&b"hello"[..], peer.local_addr().unwrap())
    );
}

#[test]
fn a_datagram_sent_during_the_wait_is_read() {
    let (sock, peer) = (loopback(), loopback());
    let to = sock.local_addr().unwrap();
    let sender = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        peer.send_to(b"late", to).unwrap();
    });
    let mut buf = [0u8; 16];
    let got = recv_from_within(&sock, &mut buf, Duration::from_secs(5)).unwrap();
    sender.join().unwrap();
    assert_eq!(got.map(|(n, _)| n), Some(4));
}

#[test]
fn nothing_within_the_wait_is_none_after_the_wait() {
    let sock = loopback();
    let mut buf = [0u8; 16];
    let wait = Duration::from_millis(60);
    let start = Instant::now();
    assert_eq!(recv_from_within(&sock, &mut buf, wait).unwrap(), None);
    assert!(
        start.elapsed() >= wait - Duration::from_millis(5),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn a_connected_socket_reads_its_peer_s_datagram() {
    let (sock, peer) = (loopback(), loopback());
    sock.connect(peer.local_addr().unwrap()).unwrap();
    peer.send_to(b"reply", sock.local_addr().unwrap()).unwrap();
    let mut buf = [0u8; 16];
    let n = recv_within(&sock, &mut buf, Duration::from_secs(2))
        .unwrap()
        .expect("the reply");
    assert_eq!(&buf[..n], b"reply");
    assert_eq!(
        recv_within(&sock, &mut buf, Duration::from_millis(20)).unwrap(),
        None
    );
}

#[test]
fn a_failed_read_is_an_error() {
    let sock = loopback();
    let e = within(&sock, Duration::from_millis(20), |_| -> io::Result<()> {
        Err(io::ErrorKind::ConnectionRefused.into())
    })
    .unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::ConnectionRefused);
}

#[test]
fn a_wait_ends_its_length_after_now_at_most_the_longest_wait() {
    let now = Instant::now();
    let s = Duration::from_secs(1);
    assert_eq!(until_of(now, s), now + s);
    assert_eq!(until_of(now, MAX_WAIT), now + MAX_WAIT);
    let past = MAX_WAIT + Duration::from_millis(1);
    assert_eq!(until_of(now, past), now + MAX_WAIT);
    assert_eq!(until_of(now, Duration::MAX), now + MAX_WAIT);
    assert_eq!(poll_ms(MAX_WAIT), i32::MAX);
}

#[test]
fn a_poll_waits_whole_milliseconds_rounded_up_and_capped() {
    let us = Duration::from_micros;
    assert_eq!(poll_ms(Duration::ZERO), 0);
    assert_eq!(poll_ms(us(1)), 1);
    assert_eq!(poll_ms(us(999)), 1);
    assert_eq!(poll_ms(us(1000)), 1);
    assert_eq!(poll_ms(us(1001)), 2);
    assert_eq!(poll_ms(Duration::from_millis(50)), 50);
    let max = Duration::from_millis(u64::try_from(i32::MAX).unwrap());
    assert_eq!(poll_ms(max), i32::MAX);
    assert_eq!(poll_ms(max + Duration::from_millis(1)), i32::MAX);
    assert_eq!(poll_ms(Duration::MAX), i32::MAX);
}

/// A non-blocking read's script: each call takes the next result.
fn script(results: Vec<io::Result<u8>>) -> impl FnMut() -> io::Result<u8> {
    let mut results = results.into_iter();
    move || results.next().expect("no read past the script")
}

fn nothing() -> io::Result<u8> {
    Err(io::ErrorKind::WouldBlock.into())
}

#[test]
fn a_datagram_already_there_is_read_without_a_wait() {
    let until = Instant::now() + Duration::from_secs(1);
    let got = read_when_ready(until, script(vec![Ok(5)]), |_| -> io::Result<bool> {
        panic!("no wait")
    });
    assert_eq!(got.unwrap(), Some(5));
}

#[test]
fn a_failed_read_ends_without_a_wait() {
    let until = Instant::now() + Duration::from_secs(1);
    let got = read_when_ready(
        until,
        script(vec![Err(io::ErrorKind::ConnectionReset.into())]),
        |_| -> io::Result<bool> { panic!("no wait") },
    );
    assert_eq!(got.unwrap_err().kind(), io::ErrorKind::ConnectionReset);
}

#[test]
fn nothing_yet_waits_for_the_time_left_then_reads_again() {
    let wait = Duration::from_secs(1);
    let until = Instant::now() + wait;
    let mut waits = Vec::new();
    let got = read_when_ready(until, script(vec![nothing(), Ok(9)]), |left| {
        waits.push(left);
        Ok(true)
    });
    assert_eq!(got.unwrap(), Some(9));
    assert_eq!(waits.len(), 1);
    assert!(waits[0] > Duration::ZERO && waits[0] <= wait, "{waits:?}");
}

#[test]
fn a_wait_to_the_end_with_nothing_reads_no_more() {
    let until = Instant::now() + Duration::from_millis(30);
    let mut waits = 0;
    let got = read_when_ready(until, script(vec![nothing()]), |left| {
        waits += 1;
        std::thread::sleep(left);
        Ok(false)
    });
    assert_eq!((got.unwrap(), waits), (None, 1));
}

#[test]
fn a_wait_that_ends_early_with_nothing_waits_again_until_the_end() {
    // WSAPoll can end a wait with nothing before its timeout: on
    // windows-2025 a 10 ms wait after 9.28 ms, a 50 ms one after 49.58 ms
    // (#454, run 44666301837). Nothing is given before `until`, and a wait
    // that ended with nothing is not read after.
    let wait = Duration::from_millis(30);
    let start = Instant::now();
    let (mut reads, mut waits) = (0, 0);
    let read = || {
        reads += 1;
        nothing()
    };
    let got = read_when_ready(start + wait, read, |left| {
        waits += 1;
        std::thread::sleep(left.min(Duration::from_millis(2)));
        Ok(false)
    });
    assert_eq!(got.unwrap(), None);
    assert!(start.elapsed() >= wait, "{:?}", start.elapsed());
    assert!(waits >= 2, "{waits}");
    assert_eq!(reads, 1);
}

#[test]
fn a_read_after_the_wait_can_fail() {
    let until = Instant::now() + Duration::from_secs(1);
    let reads = vec![nothing(), Err(io::ErrorKind::PermissionDenied.into())];
    let got = read_when_ready(until, script(reads), |_| Ok(true));
    assert_eq!(got.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn a_failed_wait_is_an_error() {
    let until = Instant::now() + Duration::from_secs(1);
    let got = read_when_ready(until, script(vec![nothing()]), |_| {
        Err(io::ErrorKind::InvalidInput.into())
    });
    assert_eq!(got.unwrap_err().kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn past_its_end_it_reads_once_and_never_waits() {
    let until = Instant::now();
    std::thread::sleep(Duration::from_millis(2));
    let got = read_when_ready(until, script(vec![nothing()]), |_| -> io::Result<bool> {
        panic!("no wait past the end")
    });
    assert_eq!(got.unwrap(), None);
}

#[test]
fn a_readiness_with_nothing_to_read_waits_again_until_the_end() {
    // A readiness the read then finds empty (another reader took the
    // datagram): wait again for what is left, never past the end.
    let wait = Duration::from_millis(40);
    let start = Instant::now();
    let mut waits = Vec::new();
    let got = read_when_ready(start + wait, nothing, |left| {
        waits.push(left);
        std::thread::sleep(left.min(Duration::from_millis(5)));
        Ok(true)
    });
    assert_eq!(got.unwrap(), None);
    assert!(start.elapsed() >= wait, "{:?}", start.elapsed());
    assert!(waits.len() >= 2, "{waits:?}");
    assert!(waits.windows(2).all(|w| w[1] < w[0]), "{waits:?}");
}

/// A timeout read that comes back with nothing before its time (Linux's
/// `SO_RCVTIMEO` did: a 10 ms wait after 9.98 ms in v0.6.199's coverage
/// run 44676560919) is read again for what is left, so an empty read never
/// ends before its wait.
#[cfg(not(windows))]
#[test]
fn a_timeout_read_that_ends_early_is_read_again_until_its_time() {
    let wait = Duration::from_millis(30);
    let mut tries = 0;
    let start = Instant::now();
    let got: io::Result<Option<()>> = timeout_reads(until_of(start, wait), |left| {
        tries += 1;
        // Each read comes back with nothing after half its timeout.
        std::thread::sleep(left / 2);
        Err(io::Error::from(io::ErrorKind::WouldBlock))
    });
    assert!(matches!(got, Ok(None)), "{got:?}");
    assert!(start.elapsed() >= wait, "{:?} < {wait:?}", start.elapsed());
    assert!(tries > 1, "{tries}");
}

/// A datagram is given at once; a failure is the read's error.
#[cfg(not(windows))]
#[test]
fn a_timeout_read_gives_its_datagram_or_its_error_at_once() {
    let until = until_of(Instant::now(), Duration::from_secs(5));
    let got = timeout_reads(until, |_| Ok(7));
    assert_eq!(got.unwrap(), Some(7));
    let got: io::Result<Option<u8>> = timeout_reads(until, |_| {
        Err(io::Error::from(io::ErrorKind::ConnectionRefused))
    });
    assert_eq!(got.unwrap_err().kind(), io::ErrorKind::ConnectionRefused);
}

/// Two ends of a stream on loopback.
fn stream() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ours = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    (ours, listener.accept().unwrap().0)
}

/// dstack #730: a stream's read begins only when something is there, so
/// none is under way when the wait ends.
#[test]
fn a_stream_is_read_only_when_something_is_there() {
    let never = || -> io::Result<()> { panic!("nothing is there to read") };
    let e = read_if_ready(|| Ok(false), never).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
    let failed = || Err(io::ErrorKind::NotConnected.into());
    let e = read_if_ready(failed, never).unwrap_err();
    assert_eq!(e.kind(), io::ErrorKind::NotConnected);
    assert_eq!(read_if_ready(|| Ok(true), || Ok(5)).unwrap(), 5);
}

#[test]
fn a_stream_gives_its_bytes_nothing_yet_and_its_end() {
    let (ours, mut theirs) = stream();
    let mut buf = [0u8; 16];
    let wait = Duration::from_millis(30);
    let begun = Instant::now();
    assert_eq!(stream_within(&ours, &mut buf, wait).unwrap(), None);
    assert!(begun.elapsed() >= wait, "{:?}", begun.elapsed());
    assert_eq!(
        stream_within(&ours, &mut buf, Duration::ZERO).unwrap(),
        None
    );
    // It comes while the wait runs.
    let writes = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        theirs.write_all(b"frame").unwrap();
        theirs
    });
    let long = Duration::from_secs(5);
    assert_eq!(stream_within(&ours, &mut buf, long).unwrap(), Some(5));
    assert_eq!(&buf[..5], b"frame");
    drop(writes.join().unwrap());
    assert_eq!(stream_within(&ours, &mut buf, long).unwrap(), Some(0));
}

/// The writing side is the same socket: a write must still wait for room,
/// and no receive on Windows may end by a timeout.
#[test]
fn a_stream_stays_a_blocking_one() {
    let (mut ours, theirs) = stream();
    let mut buf = [0u8; 16];
    let wait = Duration::from_millis(5);
    assert_eq!(stream_within(&ours, &mut buf, wait).unwrap(), None);
    #[cfg(windows)]
    assert_eq!(ours.read_timeout().unwrap(), None);
    // More than the buffers of both ends hold.
    let sent = vec![7u8; 16 << 20];
    let all = sent.len();
    let reads = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        let (mut n, mut buf) = (0, vec![0u8; 65_536]);
        while n < all {
            n += stream_within(&theirs, &mut buf, Duration::from_secs(10))
                .unwrap()
                .expect("the rest comes");
        }
        n
    });
    // In pieces: Windows takes one write whole, however long it is.
    for piece in sent.chunks(65_536) {
        ours.write_all(piece).unwrap();
    }
    assert_eq!(reads.join().unwrap(), all);
}

/// A link's writing side shuts the stream when a write fails, while the
/// reader waits and the other side says nothing: the wait ends then.
#[test]
fn a_stream_shut_by_its_writing_side_ends_the_wait() {
    let (ours, _theirs) = stream();
    let writer = crate::winsock::ClonePrivate::clone_private(&ours).unwrap();
    let shuts = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        writer.shutdown(std::net::Shutdown::Both).unwrap();
    });
    let begun = Instant::now();
    let read = stream_within(&ours, &mut [0u8; 16], Duration::from_secs(5));
    assert!(!matches!(read, Ok(None)), "{read:?}");
    assert!(begun.elapsed() < Duration::from_secs(2), "{read:?}");
    shuts.join().unwrap();
}
