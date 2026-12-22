// SPDX-License-Identifier: MIT OR Apache-2.0

//! The trial's running sides (thin glue: the sockets, the threads, the
//! loops and the JSON lines; every decision is the trial module's or
//! `send`'s, each unit-tested). Proven by `tests/it/trial.rs` (loopback runs
//! of the binary and of a relay that delays the NACKs, and the sender's
//! NACK reader alone) and left out of the mutation gate, which runs no
//! socket loop.

use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::cli::{Rx, Tx};
use super::{
    Dropper, FRAMES, MAX_READ_ERRORS, PACKETS_PER_S, RATE, ReadFailure, Schedule, Trial,
    read_failure, settings, wake_to,
};
use crate::send::{self, Packets, history_len, stream_id};
use crate::wire;

/// The sender answers NACKs this long after its last datagram.
pub const TAIL: Duration = Duration::from_secs(1);
/// [`NackReader::stop`] sends its wake again after this while the reader
/// has not ended (a wake lost on the way), at most [`WAKE_TRIES`] times.
const WAKE_AGAIN: Duration = Duration::from_millis(1);
const WAKE_TRIES: u32 = 2000;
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
    /// Overdue datagrams never sent: a backlog past the history after a
    /// stall ([`Schedule`]).
    pub skipped: u64,
    /// Send-loop gaps above [`super::GAP_WARN_NS`], and the longest, ns.
    pub send_gaps: u64,
    pub max_send_gap_ns: u64,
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
            "skipped": self.skipped,
            "send_gaps": self.send_gaps,
            "max_send_gap_ns": self.max_send_gap_ns,
        })
    }
}

fn unspecified(to: SocketAddr) -> IpAddr {
    match to {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    }
}

/// The sender's history, shared by its send thread and its NACK reader.
fn lock(packets: &Mutex<Packets>) -> MutexGuard<'_, Packets> {
    packets.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The sender's NACK reader: a thread of its own blocked in `recv_from`
/// on the sender's socket with NO read timeout, so it wakes only when a
/// datagram comes and answers a NACK at once from the shared history
/// ([`send::answer`]). A sender that looked for NACKs between its sends
/// woke ~9000 times a second (a 50 us sleep, measured), each a high-resolution
/// timer, on Windows all on one CPU (`.claude/rules/windows-waits.md`).
/// A blocking read with no timeout has none of a timed read's ends either
/// (#454: on Windows a read ending on `SO_RCVTIMEO` can lose a datagram).
pub struct NackReader {
    socket: Arc<UdpSocket>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<io::Result<()>>,
}

impl NackReader {
    /// Starts reading `socket` (read by nothing else) for the NACKs of
    /// `bridge`, answering them from `packets`. It makes the socket
    /// blocking with no read timeout first: the reader never wakes but
    /// for a datagram.
    pub fn start(
        socket: Arc<UdpSocket>,
        packets: Arc<Mutex<Packets>>,
        bridge: SocketAddr,
    ) -> io::Result<NackReader> {
        socket.set_nonblocking(false)?;
        socket.set_read_timeout(None)?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread = thread::Builder::new().name("trial-nacks".into()).spawn({
            let (socket, stop) = (Arc::clone(&socket), Arc::clone(&stop));
            move || read_nacks(&socket, &packets, bridge, &stop)
        })?;
        Ok(NackReader {
            socket,
            stop,
            thread,
        })
    }

    /// Stops the reader: sets its flag and sends a datagram to the
    /// socket's own address ([`wake_to`]), which ends its read; again
    /// every millisecond until the thread ended. Its error, if its
    /// reads failed [`MAX_READ_ERRORS`] times in a row.
    pub fn stop(self) -> io::Result<()> {
        self.stop.store(true, Ordering::Release);
        let wake = wake_to(self.socket.local_addr()?);
        let mut tries = 0;
        while !self.thread.is_finished() {
            if tries == WAKE_TRIES {
                return Err(io::Error::other(format!(
                    "the NACK reader did not stop after {WAKE_TRIES} wakes"
                )));
            }
            self.socket.send_to(&[0], wake)?;
            tries += 1;
            thread::sleep(WAKE_AGAIN);
        }
        self.thread
            .join()
            .map_err(|_| io::Error::other("the NACK reader panicked"))?
    }
}

fn read_nacks(
    socket: &UdpSocket,
    packets: &Mutex<Packets>,
    bridge: SocketAddr,
    stop: &AtomicBool,
) -> io::Result<()> {
    let stats = lock(packets).stats();
    let mut buf = vec![0u8; wire::MAX_DATAGRAM];
    let mut failed_in_a_row = 0;
    loop {
        let read = socket.recv_from(&mut buf);
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        match read {
            Ok((n, from)) => {
                failed_in_a_row = 0;
                send::answer(&mut lock(packets), &buf[..n], from, bridge, |b| {
                    send::send_to(socket, b, bridge, &stats)
                });
            }
            // A refused send's ICMP that some OSes return as a read error
            // (the receiver went away): the next read goes on.
            Err(e) => {
                failed_in_a_row += 1;
                match read_failure(failed_in_a_row) {
                    ReadFailure::Warn => {
                        tracing::warn!(error = %e, "trial tx: a NACK read failed");
                    }
                    ReadFailure::Quiet => {}
                    ReadFailure::End => {
                        // NACKs go unanswered from here: said now, not
                        // only at the run's end.
                        tracing::error!(
                            error = %e,
                            "trial tx: {MAX_READ_ERRORS} NACK reads failed in a row, no more NACKs are answered"
                        );
                        return Err(io::Error::other(format!(
                            "{MAX_READ_ERRORS} NACK reads failed in a row, the last: {e}"
                        )));
                    }
                }
            }
        }
    }
}

/// Runs the sender (`tx`): `seconds` x [`PACKETS_PER_S`] datagrams of
/// the tone on their own schedule ([`Schedule`]: the send thread sleeps
/// until the next is due; after a stall it skips the backlog older than
/// its history and logs the gap), its [`NackReader`] answering NACKs
/// meanwhile and [`TAIL`] more. The totals line goes to `out`.
pub fn run_tx(o: &Tx, out: &mut impl Write) -> io::Result<TxTotals> {
    let bind = SocketAddr::new(o.bind.unwrap_or_else(|| unspecified(o.to)), 0);
    // Blocking (the reader's read waits in it); the sends are a datagram
    // every 333 us, far below the send buffer.
    let socket = UdpSocket::bind(bind)?;
    // A receiver not yet listening must not end the NACK reads in a
    // connection reset (Windows).
    dstack::winsock::no_connreset(&socket)?;
    let socket = Arc::new(socket);
    let packets = Arc::new(Mutex::new(Packets::new(stream_id(), RATE, FRAMES)));
    let (stats, stream) = {
        let p = lock(&packets);
        (p.stats(), p.stream())
    };
    let total = o.seconds * PACKETS_PER_S;
    let mut dropper = Dropper::new(o.drop_every, total);
    let mut schedule = Schedule::new(total, history_len(RATE, FRAMES) as u64);
    tracing::info!(
        to = %o.to,
        from = %socket.local_addr()?,
        stream,
        packets = total,
        drop_every = o.drop_every,
        "trial tx: sending"
    );
    let reader = NackReader::start(Arc::clone(&socket), Arc::clone(&packets), o.to)?;
    let start = Instant::now();
    let mut buf: Vec<f32> = Vec::new();
    loop {
        let w = schedule.wake(start.elapsed().as_nanos() as u64);
        // The wall clock only at a gap's end, for its log line.
        let woke_unix_ns = w.gap_ns.map(|_| dstack::clock::realtime_ns());
        // The tone of what is sent, made before the history's lock (the
        // NACK reader answers under it).
        let first = (schedule.made() - w.send) * FRAMES as u64;
        buf.clear();
        for f in 0..w.send as usize * FRAMES {
            let ph = std::f64::consts::TAU * TONE_HZ * (first + f as u64) as f64 / f64::from(RATE);
            buf.push((LEVEL * ph.sin()) as f32);
            buf.push((LEVEL * ph.cos()) as f32);
        }
        {
            let mut p = lock(&packets);
            if w.skip > 0 {
                p.skip(w.skip);
                dropper.skip(w.skip);
            }
            p.push(&buf, |b| {
                if !dropper.drop_next() {
                    send::send_to(&socket, b, o.to, &stats);
                }
            });
        }
        if let (Some(gap_ns), Some(woke_unix_ns)) = (w.gap_ns, woke_unix_ns) {
            // Logged after the catch-up went out (the write must not delay
            // it): the gap ended at this wake, `gap_ns` after its start.
            let now_ms = woke_unix_ns / 1_000_000;
            tracing::warn!(
                gap_ms = gap_ns as f64 / 1e6,
                from_unix_ms = now_ms - (gap_ns / 1_000_000) as i64,
                to_unix_ms = now_ms,
                skipped = w.skip,
                backlog_sent = w.send,
                "trial tx: the send thread was held (no new datagram in the gap)"
            );
        }
        let Some(due) = schedule.next_due_ns() else {
            break;
        };
        let wait = due.saturating_sub(start.elapsed().as_nanos() as u64);
        if wait > 0 {
            thread::sleep(Duration::from_nanos(wait));
        }
    }
    thread::sleep(TAIL);
    reader.stop()?;
    let r = |c: &AtomicU64| c.load(Ordering::Relaxed);
    let (send_gaps, max_send_gap_ns) = schedule.gaps();
    let totals = TxTotals {
        packets: r(&stats.packets),
        dropped: dropper.dropped(),
        nacks: r(&stats.nacks),
        resent: r(&stats.resent),
        unavailable: r(&stats.unavailable),
        send_errors: r(&stats.send_errors),
        skipped: schedule.skipped(),
        send_gaps,
        max_send_gap_ns,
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
