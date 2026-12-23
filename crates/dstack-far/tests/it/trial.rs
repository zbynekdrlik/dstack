// SPDX-License-Identifier: MIT OR Apache-2.0

//! The SNV trial's whole runs on loopback (dstack #524): the binary's two
//! sides with a deterministic drop, and the library's sides through a
//! relay that holds every NACK 30 ms (the round trip), at a deadline
//! above it (every drop recovered) and below it (resends too late); and
//! the sender's NACK reader alone, with no send loop at all: it answers
//! each NACK at once and stops on its wake.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dstack_far::send::Packets;
use dstack_far::trial::cli::{Rx, Tx};
use dstack_far::trial::run::{NackReader, RxRun, TxTotals, run_tx};
use dstack_far::trial::{FRAMES, RATE};
use dstack_far::wire::{self, Packet, Range};

use crate::one_device;

const MS: u64 = 1_000_000;
/// The sender's seconds: 6000 datagrams; with every 7th dropped, 857
/// drops (the 5999th the last; the 6000th is sent).
const TX_SECONDS: u64 = 2;
const DROP_EVERY: u64 = 7;
const DROPS: u64 = 857;
/// The receiver runs past the sender's 2 s and its 1 s of answers.
const RX_SECONDS: u64 = 4;
/// What the relay holds each NACK.
const NACK_DELAY: Duration = Duration::from_millis(30);

fn localhost() -> SocketAddr {
    SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0)
}

fn json_lines(text: &str) -> Vec<serde_json::Value> {
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

/// The `<ip>:<port>` in a log line that starts with `ip` (`<ip>:`),
/// colour codes around it or not.
fn address_after(line: &str, ip: &str) -> String {
    let rest = line.split_once(ip).expect("the address in the line").1;
    let port: String = rest.chars().take_while(char::is_ascii_digit).collect();
    assert_ne!(port, "0", "{line}");
    format!("{ip}{port}")
}

#[test]
fn the_binary_recovers_every_dropped_datagram_on_loopback() {
    let _one = one_device::hold();
    let bin = env!("CARGO_BIN_EXE_dstack-far-trial");
    // The receiver takes a free port itself and names it in its log: one
    // picked here and closed again was another test's by then (22.12.2026,
    // windows-2025).
    let mut rx = Command::new(bin)
        .args([
            "rx",
            "--listen",
            "127.0.0.1:0",
            "--from",
            "127.0.0.1",
            "--buffer-ms",
            "200",
            "--seconds",
            &RX_SECONDS.to_string(),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The sender starts once the receiver listens (its log line).
    let mut log = BufReader::new(rx.stderr.take().unwrap());
    let (mut line, mut before) = (String::new(), String::new());
    let end = Instant::now() + Duration::from_secs(20);
    while !line.contains("trial rx: listening") {
        before.push_str(&line);
        line.clear();
        assert!(log.read_line(&mut line).unwrap() > 0, "rx ended: {before}");
        assert!(Instant::now() < end, "rx never listened: {before}");
    }
    let listen = address_after(&line, "127.0.0.1:");
    let rest_of_log = thread::spawn(move || {
        let mut rest = String::new();
        for l in log.lines() {
            rest.push_str(&l.unwrap());
            rest.push('\n');
        }
        rest
    });
    let tx = Command::new(bin)
        .args([
            "tx",
            "--to",
            &listen,
            "--bind",
            "127.0.0.1",
            "--drop-every",
            &DROP_EVERY.to_string(),
            "--seconds",
            &TX_SECONDS.to_string(),
        ])
        .output()
        .unwrap();
    assert!(tx.status.success(), "{tx:?}");
    let tx_lines = json_lines(&String::from_utf8(tx.stdout).unwrap());
    assert_eq!(tx_lines.len(), 1);
    let sent = &tx_lines[0];
    assert_eq!(sent["totals"], true);
    assert_eq!(sent["packets"], TX_SECONDS * 3000);
    assert_eq!(sent["dropped"], DROPS);
    assert!(sent["resent"].as_u64().unwrap() >= DROPS, "{sent}");
    // No stall past the history on loopback: nothing skipped; the gap
    // count and the longest gap are there (a busy runner may hold the
    // thread a few ms).
    assert_eq!(sent["skipped"], 0, "{sent}");
    assert!(sent["send_gaps"].is_u64(), "{sent}");
    assert!(sent["max_send_gap_ns"].is_u64(), "{sent}");
    let rx_out = rx.wait_with_output().unwrap();
    let rx_log = rest_of_log.join().unwrap();
    assert!(rx_out.status.success(), "{rx_out:?}\n{rx_log}");
    let lines = json_lines(&String::from_utf8(rx_out.stdout).unwrap());
    // One line a second, then the totals.
    assert_eq!(lines.len() as u64, RX_SECONDS + 1, "{lines:?}");
    for (k, l) in lines[..RX_SECONDS as usize].iter().enumerate() {
        assert_eq!(l["second"], k as u64 + 1);
    }
    let totals = &lines[RX_SECONDS as usize];
    assert_eq!(totals["totals"], true);
    let c = &totals["counts"];
    assert_eq!(c["lost"], DROPS, "{totals}\n{rx_log}");
    assert_eq!(c["recovered"], DROPS, "{totals}\n{rx_log}");
    assert_eq!(c["too_late"], 0, "{totals}");
    assert_eq!(c["concealed"], 0, "{totals}");
    assert_eq!(totals["reply_ns"]["count"], DROPS, "{totals}");
    assert!(
        totals["reply_ns"]["max"].as_u64().unwrap() < 200 * MS,
        "{totals}"
    );
    // The seconds' lines add up to the counts (the run's last second
    // holds the stream's tail, which the totals keep apart).
    let recovered: u64 = lines[..RX_SECONDS as usize]
        .iter()
        .map(|l| l["counts"]["recovered"].as_u64().unwrap())
        .sum();
    assert_eq!(recovered, DROPS);
}

/// A relay between the sender and the receiver: the audio at once, each
/// NACK after [`NACK_DELAY`].
fn relay(sock: UdpSocket, rx: SocketAddr, stop: Arc<AtomicBool>) {
    let mut tx: Option<SocketAddr> = None;
    let mut held: VecDeque<(Instant, Vec<u8>)> = VecDeque::new();
    let mut buf = [0u8; 2048];
    while !stop.load(Ordering::Relaxed) {
        if let Ok(Some((n, from))) =
            dstack::recv::recv_from_within(&sock, &mut buf, Duration::from_millis(1))
        {
            if from == rx {
                held.push_back((Instant::now() + NACK_DELAY, buf[..n].to_vec()));
            } else {
                tx = Some(from);
                let _ = sock.send_to(&buf[..n], rx);
            }
        }
        while held.front().is_some_and(|(at, _)| *at <= Instant::now()) {
            let (_, nack) = held.pop_front().unwrap();
            if let Some(to) = tx {
                let _ = sock.send_to(&nack, to);
            }
        }
    }
}

/// A run through the relay at a deadline of `buffer_ms`: the sender's and
/// the receiver's totals lines.
fn through_the_relay(buffer_ms: u64) -> (TxTotals, serde_json::Value) {
    let rx = RxRun::bind(&Rx {
        listen: localhost(),
        from: Ipv4Addr::LOCALHOST.into(),
        buffer_ns: buffer_ms * MS,
        grace_ns: None,
        retry_ns: None,
        seconds: RX_SECONDS,
    })
    .unwrap();
    let rx_addr = rx.local_addr().unwrap();
    let receiving = thread::spawn(move || {
        let mut out = Vec::new();
        rx.run(&mut out).unwrap();
        out
    });
    let relay_sock = UdpSocket::bind(localhost()).unwrap();
    let relay_addr = relay_sock.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let relaying = {
        let stop = Arc::clone(&stop);
        thread::spawn(move || relay(relay_sock, rx_addr, stop))
    };
    let sent = run_tx(
        &Tx {
            to: relay_addr,
            bind: Some(Ipv4Addr::LOCALHOST.into()),
            drop_every: DROP_EVERY,
            seconds: TX_SECONDS,
        },
        &mut Vec::new(),
    )
    .unwrap();
    let out = receiving.join().unwrap();
    stop.store(true, Ordering::Relaxed);
    relaying.join().unwrap();
    let lines = json_lines(&String::from_utf8(out).unwrap());
    (sent, lines.last().unwrap().clone())
}

#[test]
fn a_deadline_above_the_round_trip_recovers_every_drop() {
    let _one = one_device::hold();
    let (sent, totals) = through_the_relay(150);
    assert_eq!(sent.dropped, DROPS);
    let c = &totals["counts"];
    assert_eq!(c["recovered"], DROPS, "{totals}");
    assert_eq!(c["too_late"], 0, "{totals}");
    assert_eq!(c["concealed"], 0, "{totals}");
    // Each reply took the relay's hold at least.
    let reply = &totals["reply_ns"];
    assert_eq!(reply["count"], DROPS, "{totals}");
    assert!(reply["min"].as_u64().unwrap() >= 30 * MS, "{totals}");
}

#[test]
fn a_deadline_below_the_round_trip_finds_the_resends_too_late() {
    let _one = one_device::hold();
    let (sent, totals) = through_the_relay(5);
    assert_eq!(sent.dropped, DROPS);
    let c = &totals["counts"];
    let too_late = c["too_late"].as_u64().unwrap();
    let recovered = c["recovered"].as_u64().unwrap();
    // Asked within the 5 ms, answered 30 ms later: too late. (A receiver
    // the runner stalls past the hold could still read one in time.)
    assert!(too_late > DROPS / 2, "{totals}");
    assert!(recovered < DROPS / 10, "{totals}");
    assert!(
        c["concealed"].as_u64().unwrap() >= too_late * 32,
        "{totals}"
    );
    assert!(
        totals["reply_ns"]["min"].as_u64().unwrap() >= 30 * MS,
        "{totals}"
    );
}

/// A sender's history of `n` datagrams (none sent) behind the lock its
/// NACK reader shares.
fn history(stream: u32, n: usize) -> Arc<Mutex<Packets>> {
    let mut p = Packets::new(stream, RATE, FRAMES);
    p.push(&vec![0.25f32; n * FRAMES * 2], |_| {});
    Arc::new(Mutex::new(p))
}

fn sender_socket(bind: SocketAddr) -> Arc<UdpSocket> {
    let s = UdpSocket::bind(bind).unwrap();
    dstack::winsock::no_connreset(&s).unwrap();
    Arc::new(s)
}

#[test]
fn the_nack_reader_alone_answers_each_nack_at_once() {
    let _one = one_device::hold();
    // No send loop runs at all (the next datagram is never due): only the
    // reader's blocked read can answer, so a reply proves it woke on the
    // NACK itself, not on a look between sends.
    const STREAM: u32 = 0x524;
    const NACKS: u32 = 50;
    let packets = history(STREAM, NACKS as usize);
    let sender = sender_socket(localhost());
    // Given a timed, non-blocking socket, the reader makes it block with
    // no timeout (it may never wake to look).
    sender
        .set_read_timeout(Some(Duration::from_millis(1)))
        .unwrap();
    sender.set_nonblocking(true).unwrap();
    let at = sender.local_addr().unwrap();
    let bridge = UdpSocket::bind(localhost()).unwrap();
    bridge
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let reader = NackReader::start(
        Arc::clone(&sender),
        Arc::clone(&packets),
        bridge.local_addr().unwrap(),
    )
    .unwrap();
    assert_eq!(sender.read_timeout().unwrap(), None);
    let mut buf = [0u8; 2048];
    let mut nack = Vec::new();
    let mut took = Vec::new();
    for seq in 0..NACKS {
        // The reader idles in its read between the NACKs.
        thread::sleep(Duration::from_millis(5));
        wire::write_nack(
            &mut nack,
            STREAM,
            &[Range {
                first: seq,
                count: 1,
            }],
        );
        let asked = Instant::now();
        bridge.send_to(&nack, at).unwrap();
        let (n, from) = bridge.recv_from(&mut buf).unwrap();
        took.push(asked.elapsed());
        assert_eq!(from, at);
        match wire::parse(&buf[..n]) {
            Ok(Packet::Audio(h, _)) => assert_eq!((h.seq, h.resend), (seq, true)),
            other => panic!("{other:?}"),
        }
    }
    let stopping = Instant::now();
    reader.stop().unwrap();
    assert!(stopping.elapsed() < Duration::from_secs(1), "{stopping:?}");
    let stats = packets.lock().unwrap().stats();
    assert_eq!(stats.nacks.load(Ordering::Relaxed), u64::from(NACKS));
    assert_eq!(stats.resent.load(Ordering::Relaxed), u64::from(NACKS));
    took.sort();
    // Loopback both ways and one thread wake: tens of microseconds. A
    // reader that looked every timer tick (15.6 ms on Windows by default)
    // would miss the median bound; the max allows a busy runner.
    let median = took[took.len() / 2];
    let max = took[took.len() - 1];
    assert!(median < Duration::from_millis(2), "{took:?}");
    assert!(max < Duration::from_millis(250), "{took:?}");
}

#[test]
fn a_nack_reader_stops_on_its_wake_whatever_its_bind() {
    let _one = one_device::hold();
    // A specific address is woken there, the unspecified one at loopback
    // (Windows refuses a send to 0.0.0.0).
    for bind in [
        localhost(),
        SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0),
    ] {
        let reader = NackReader::start(
            sender_socket(bind),
            history(1, 1),
            "127.0.0.1:9".parse().unwrap(),
        )
        .unwrap();
        // Blocked in its read by now.
        thread::sleep(Duration::from_millis(20));
        let stopping = Instant::now();
        reader.stop().unwrap_or_else(|e| panic!("{bind}: {e}"));
        assert!(stopping.elapsed() < Duration::from_secs(1), "{bind}");
    }
}
