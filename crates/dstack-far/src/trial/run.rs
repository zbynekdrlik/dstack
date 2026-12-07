// SPDX-License-Identifier: MIT OR Apache-2.0

//! The trial's running sides (thin glue: the sockets, the loops and the
//! JSON lines; every decision is the trial module's, each unit-tested).
//! Proven by `tests/trial.rs` (loopback runs of the binary and of a relay
//! that delays the NACKs) and left out of the mutation gate, which runs no
//! socket loop.

use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::cli::{Rx, Tx};
use super::{
    Dropper, FRAMES, MAX_READ_ERRORS, PACKETS_PER_S, RATE, ReadFailure, Trial, due_ns, due_packets,
    read_failure, settings,
};
use crate::send::Sender;

/// The sender's longest sleep between its looks for a NACK: its answer
/// waits at most this (and the OS's timer slack, ~50 us on Linux) past
/// the NACK's arrival. A socket read timeout cannot wait this short: on
/// Linux it waits whole jiffies (a 300 us `SO_RCVTIMEO` took ~2 ms on
/// dev1), which would also send the stream in bursts.
pub const NACK_LOOK: Duration = Duration::from_micros(50);
/// The sender answers NACKs this long after its last datagram.
pub const TAIL: Duration = Duration::from_secs(1);
/// The receiver's wait for a datagram before it releases and asks again.
/// A datagram wakes it at once (its arrival time is exact); with nothing
/// coming the wait is the socket's read timeout, whole jiffies on Linux
/// (1-2 ms at HZ 1000), so the release and the asks move in such steps
/// only while the stream is silent (a gap is seen at the next arrival
/// anyway, and the stream sends every 333 us).
pub const READ_WAIT: Duration = Duration::from_millis(1);
/// The tone: 1 kHz at half scale (sine left, cosine right).
const TONE_HZ: f64 = 1000.0;
const LEVEL: f64 = 0.5;

/// What the sender did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TxTotals {
    pub packets: u64,
    pub dropped: u64,
    pub nacks: u64,
    pub resent: u64,
    pub unavailable: u64,
    pub send_errors: u64,
}

impl TxTotals {
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "totals": true,
            "packets": self.packets,
            "dropped": self.dropped,
            "nacks": self.nacks,
            "resent": self.resent,
            "unavailable": self.unavailable,
            "send_errors": self.send_errors,
        })
    }
}

fn unspecified(to: SocketAddr) -> IpAddr {
    match to {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    }
}

/// Runs the sender (`tx`): `seconds` x [`PACKETS_PER_S`] datagrams of
/// the tone on their own schedule, then [`TAIL`] of NACK answers. The
/// totals line goes to `out`.
pub fn run_tx(o: &Tx, out: &mut impl Write) -> io::Result<TxTotals> {
    let bind = SocketAddr::new(o.bind.unwrap_or_else(|| unspecified(o.to)), 0);
    let mut s = Sender::with_frames(bind, o.to, RATE, FRAMES)?;
    let total = o.seconds * PACKETS_PER_S;
    let mut dropper = Dropper::new(o.drop_every, total);
    tracing::info!(
        to = %o.to,
        from = %s.local_addr()?,
        stream = s.stream(),
        packets = total,
        drop_every = o.drop_every,
        "trial tx: sending"
    );
    let start = Instant::now();
    let mut made: u64 = 0;
    let mut buf: Vec<f32> = Vec::new();
    while made < total {
        let due = due_packets(start.elapsed().as_nanos() as u64, total);
        if due > made {
            let first = made * FRAMES as u64;
            let n = ((due - made) as usize) * FRAMES;
            buf.clear();
            for f in 0..n {
                let ph =
                    std::f64::consts::TAU * TONE_HZ * (first + f as u64) as f64 / f64::from(RATE);
                buf.push((LEVEL * ph.sin()) as f32);
                buf.push((LEVEL * ph.cos()) as f32);
            }
            s.send_dropping(&buf, || dropper.drop_next());
            made = due;
        } else {
            s.serve_nacks();
        }
        let wait =
            Duration::from_nanos(due_ns(made).saturating_sub(start.elapsed().as_nanos() as u64));
        std::thread::sleep(wait.min(NACK_LOOK));
    }
    let tail = Instant::now();
    while tail.elapsed() < TAIL {
        s.serve_nacks();
        std::thread::sleep(NACK_LOOK);
    }
    let st = s.stats();
    let r = |c: &std::sync::atomic::AtomicU64| c.load(Ordering::Relaxed);
    let totals = TxTotals {
        packets: r(&st.packets),
        dropped: dropper.dropped(),
        nacks: r(&st.nacks),
        resent: r(&st.resent),
        unavailable: r(&st.unavailable),
        send_errors: r(&st.send_errors),
    };
    writeln!(out, "{}", totals.json())?;
    Ok(totals)
}

/// A bound receiver, not yet running.
pub struct RxRun {
    socket: UdpSocket,
    options: Rx,
}

impl RxRun {
    /// Binds the receiver's socket (`listen`, port 0: any free).
    pub fn bind(o: &Rx) -> io::Result<RxRun> {
        let socket = UdpSocket::bind(o.listen)?;
        // A NACK to a sender that went away must not end the reads in a
        // connection reset (Windows).
        dstack::winsock::no_connreset(&socket)?;
        Ok(RxRun {
            socket,
            options: *o,
        })
    }

    /// The address it listens on.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    /// Runs `seconds`: a line a second and the totals line to `out`.
    /// Returns the receiver for its counts.
    pub fn run(self, out: &mut impl Write) -> io::Result<Trial> {
        let o = self.options;
        let set = settings(o.buffer_ns, o.grace_ns, o.retry_ns);
        tracing::info!(
            listen = %self.local_addr()?,
            from = %o.from,
            buffer_ns = set.buffer_ns,
            nack_grace_ns = set.nack_grace_ns,
            nack_retry_ns = set.nack_retry_ns,
            seconds = o.seconds,
            "trial rx: listening"
        );
        let mut trial = Trial::new(set, o.from);
        let mut buf = vec![0u8; 2048];
        let mut nack = Vec::new();
        let start = Instant::now();
        let now = || dstack::clock::app_monotonic_ns();
        let mut second = 1;
        let mut failed_in_a_row = 0;
        while second <= o.seconds {
            match dstack::recv::recv_from_within(&self.socket, &mut buf, READ_WAIT) {
                Ok(Some((n, src))) => {
                    failed_in_a_row = 0;
                    trial.on_datagram(now(), &buf[..n], src);
                }
                Ok(None) => failed_in_a_row = 0,
                // A refused NACK's ICMP that some OSes return as a read
                // error (the sender went away): the next read goes on.
                Err(e) => {
                    failed_in_a_row += 1;
                    match read_failure(failed_in_a_row) {
                        ReadFailure::Warn => {
                            tracing::warn!(error = %e, "trial rx: a read failed");
                        }
                        ReadFailure::Quiet => {}
                        ReadFailure::End => {
                            return Err(io::Error::other(format!(
                                "{MAX_READ_ERRORS} reads failed in a row, the last: {e}"
                            )));
                        }
                    }
                }
            }
            if let Some(to) = trial.tick(now(), &mut nack)
                && let Err(e) = self.socket.send_to(&nack, to)
            {
                tracing::warn!(error = %e, to = %to, "trial rx: a NACK was not sent");
            }
            if start.elapsed() >= Duration::from_secs(second) {
                writeln!(out, "{}", trial.second(second))?;
                out.flush()?;
                second += 1;
            }
        }
        writeln!(out, "{}", trial.totals(o.seconds))?;
        out.flush()?;
        Ok(trial)
    }
}
