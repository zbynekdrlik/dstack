// SPDX-License-Identifier: MIT OR Apache-2.0

//! The resend server's thread (dstack #524): thin glue around
//! [`super::server::Server`], out of the mutation gate (as the far
//! bridge's `bridge/run.rs`); every decision it applies is the server's.
//!
//! Two sockets on the device's address: the resend port's, which reads
//! (through [`crate::recv`], waiting [`READ_WAIT`] at a time so the stop
//! flag is seen), and one on an OS port that sends the WELCOMEs and
//! RESENDs: on Windows the read leaves its socket non-blocking, where a
//! burst of sends could fail with would-block (`.claude/rules/udp-reads.md`).
//! Neither is ever a flow's socket.
//!
//! The thread asks the RX thread's priority ([`RESEND_PRIORITY`]), below
//! the TX thread's: the 8.12.2026 trial on a Windows dasio PC measured a
//! sender thread at BelowNormal held 5-38 ms, 57-74 times a minute, and
//! every resend that came too late fell in such a hold.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use super::history::History;
use super::server::{Event, Flow, ResendCounts, ResendStats, Server};
use crate::media::tx::{MAX_FLOWS, TxShared};

/// How long one read waits before the thread looks at its stop flag and
/// its leases again.
pub const READ_WAIT: Duration = Duration::from_millis(200);

/// The server's counts are logged this often while they move.
pub const LINE_EVERY: Duration = Duration::from_secs(60);

/// The resend thread's priority: the RX thread's (SCHED_FIFO 44 when the
/// profile asks real time; THREAD_PRIORITY_HIGHEST on Windows), below the
/// TX thread's 47.
pub const RESEND_PRIORITY: i32 = crate::media::rx::RX_PRIORITY;

/// Each TX slot's flow as the server reads it: a unicast or multicast
/// destination with its frames, `None` for a slot that sends nothing.
pub fn flows_of(tx: &TxShared) -> [Option<Flow>; MAX_FLOWS] {
    std::array::from_fn(|slot| {
        let plan = tx.sent_plan(slot);
        plan.dest.map(|dest| Flow {
            dest,
            fpp: plan.fpp,
        })
    })
}

/// A running resend server (module doc).
#[derive(Debug)]
pub struct ResendServer {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    port: u16,
    stats: Arc<ResendStats>,
}

impl ResendServer {
    /// Binds `ip`:`port` and starts serving `tx`'s flows: from now on the
    /// TX pass keeps a leased flow's packets. A bind that fails is the
    /// caller's to report (the device runs on without resends).
    pub fn start(tx: Arc<TxShared>, ip: Ipv4Addr, port: u16) -> io::Result<ResendServer> {
        let socket = UdpSocket::bind(SocketAddrV4::new(ip, port))?;
        crate::winsock::no_connreset(&socket)?;
        let sender = UdpSocket::bind(SocketAddrV4::new(ip, 0))?;
        crate::winsock::no_connreset(&sender)?;
        let port = socket.local_addr()?.port();
        let history = tx.serve_resends();
        let server = Server::new(tx.cfg.sample_rate);
        let stats = server.stats();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("dstack-resend".into())
                .spawn(move || serve(&tx, &history, server, &socket, &sender, &stop))?
        };
        info!(
            address = %ip,
            port,
            "resend server: answering HELLOs and NACKs of our unicast flows (dstack #524)"
        );
        Ok(ResendServer {
            stop,
            thread: Some(thread),
            port,
            stats,
        })
    }

    /// The port it reads on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Its counts.
    pub fn stats(&self) -> Arc<ResendStats> {
        Arc::clone(&self.stats)
    }

    /// Asks the thread to end (within [`READ_WAIT`]).
    pub fn ask_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// Whether the thread has ended.
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Asks the thread to end and leaves it to end on its own (never
    /// waited for: a bounded stop that already gave up on another thread).
    pub fn leave(mut self) {
        self.ask_stop();
        drop(self.thread.take());
    }

    /// Asks the thread to end and waits for it.
    pub fn stop(mut self) {
        self.ask_stop();
        if let Some(t) = self.thread.take() {
            let _ended = t.join();
        }
    }
}

impl Drop for ResendServer {
    fn drop(&mut self) {
        self.ask_stop();
        if let Some(t) = self.thread.take() {
            let _ended = t.join();
        }
    }
}

/// The thread (module doc).
fn serve(
    tx: &TxShared,
    history: &History,
    mut server: Server,
    socket: &UdpSocket,
    sender: &UdpSocket,
    stop: &AtomicBool,
) {
    let asked =
        crate::clock::thread_priority_for(crate::clock::profile(), crate::clock::Os::current());
    let granted = crate::media::tx::ask_media_priority(asked, RESEND_PRIORITY);
    info!(asked = ?asked, granted, priority = RESEND_PRIORITY, "resend server: thread priority");
    let base = Instant::now();
    let now_ns = || u64::try_from(base.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let stats = server.stats();
    let mut buf = vec![0u8; 2048];
    let mut line_at = Instant::now();
    let mut lined = ResendCounts::default();
    let mut no_flow_last: Option<(SocketAddr, u16)> = None;
    let mut refused_last: Option<(SocketAddr, u16)> = None;
    let mut read_failed = false;
    while !stop.load(Ordering::Acquire) {
        server.expire(now_ns(), &flows_of(tx), history, |slot, lease, why| {
            info!(
                slot,
                asker = %lease.asker,
                flow = %lease.dest,
                why = ?why,
                "resend server: lease ended, the flow's packets are no longer kept"
            );
        });
        match crate::recv::recv_from_within(socket, &mut buf, READ_WAIT) {
            Ok(Some((n, from))) => {
                read_failed = false;
                let event = server.on_datagram(
                    now_ns(),
                    from,
                    &buf[..n],
                    &flows_of(tx),
                    history,
                    |bytes, to| sender.send_to(bytes, to).is_ok(),
                );
                log_event(event, &mut no_flow_last, &mut refused_last);
            }
            Ok(None) => {}
            Err(e) => {
                if !read_failed {
                    warn!(error = %e, "resend server: a read failed; reading on");
                }
                read_failed = true;
                // A read that fails at once must not spin the thread.
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        if line_at.elapsed() >= LINE_EVERY {
            line_at = Instant::now();
            let now = stats.counts();
            let d = now.since(&lined);
            lined = now;
            if !d.is_zero() {
                let leases = server.leases().iter().flatten().count();
                info!(
                    leases,
                    hellos = d.hellos,
                    granted = d.granted,
                    ended = d.ended,
                    no_flow = d.no_flow,
                    nacks = d.nacks,
                    resent = d.resent,
                    unavailable = d.unavailable,
                    capped = d.capped,
                    refused = d.refused,
                    malformed = d.malformed,
                    send_errors = d.send_errors,
                    "resend server: the last minute"
                );
                if d.send_errors > 0 {
                    warn!(
                        send_errors = d.send_errors,
                        "resend server: sends failed in the last minute"
                    );
                }
            }
        }
    }
    info!("resend server: stopped");
}

/// Logs one datagram's event: a lease at once, the first NoFlow and
/// refusal of each asker and port, the rest at debug (the minute line
/// counts them).
fn log_event(
    event: Event,
    no_flow_last: &mut Option<(SocketAddr, u16)>,
    refused_last: &mut Option<(SocketAddr, u16)>,
) {
    match event {
        Event::Granted { slot, asker, dest } => info!(
            slot,
            asker = %asker,
            flow = %dest,
            "resend server: lease granted, the flow's packets are kept for resends"
        ),
        Event::NoFlow { asker, flow_port } => {
            if super::server::first_of(no_flow_last, (asker, flow_port)) {
                info!(asker = %asker, flow_port, "resend server: a HELLO for no flow of ours");
            }
        }
        Event::Refused { asker, flow_port } => {
            if super::server::first_of(refused_last, (asker, flow_port)) {
                warn!(
                    asker = %asker,
                    flow_port,
                    "resend server: a NACK without a lease of its asker's on that flow, not answered"
                );
            }
        }
        Event::Nack {
            slot,
            resent,
            unavailable,
            capped,
        } => debug!(
            slot,
            resent, unavailable, capped, "resend server: NACK answered"
        ),
        Event::Renewed { .. } | Event::Ignored => {}
    }
}

#[cfg(test)]
mod tests;
