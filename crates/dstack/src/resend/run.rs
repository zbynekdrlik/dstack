// SPDX-License-Identifier: MIT OR Apache-2.0

//! The device's resend endpoint thread (dstack #524): thin glue around
//! [`super::server::Server`] (the sender's half) and
//! [`super::client::Client`] (the receiver's), out of the mutation gate (as
//! the far bridge's `bridge/run.rs`); every decision it applies is theirs.
//!
//! One socket on the device's address and resend port, both roles: it
//! reads (through [`crate::recv`], waiting [`READ_WAIT`] at a time so the
//! stop flag and the HELLOs due are seen) and sends. As a server it answers
//! HELLOs and NACKs with WELCOMEs and RESENDs from this port, so a reply
//! comes from the port the receiver asked. As a receiver with a link on it
//! sends HELLOs from this port, reads the WELCOMEs, hands the RESENDs to
//! the RX rings' writer ([`super::asking::Asking::push`]), and gives the
//! writer a clone of the socket for its NACKs, so every datagram of a
//! lease leaves from the port the lease was taken on. On Windows the read
//! leaves it non-blocking (and the start makes it so for the writer's
//! sends), so its send buffer is asked [`SEND_BUFFER_BYTES`]: a whole burst
//! of the budget (256 packets of at most 1472 bytes) fits, and a send that
//! still would block is counted a send error, never waited for. It is
//! never a flow's socket.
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

use super::asking::{AskCounts, AskStats};
use super::client::{Client, State};
use super::history::History;
use super::server::{Event, ResendCounts, ResendStats, Server, flows_of};
use super::wire::{self, Datagram, Welcome};
use crate::clock::ThreadPriority;
use crate::media::dscp::Marks;
use crate::media::rx::{MAX_FLOWS, RxShared};
use crate::media::tx::{SEND_BUFFER_BYTES, TX_PRIORITY, TxShared};

/// How long one read waits before the thread looks at its stop flag, its
/// leases and its HELLOs due again.
pub const READ_WAIT: Duration = Duration::from_millis(200);

/// The counts are logged this often while they move.
pub const LINE_EVERY: Duration = Duration::from_secs(60);

/// The resend thread's priority: the RX thread's (SCHED_FIFO 44 when the
/// profile asks real time; THREAD_PRIORITY_HIGHEST on Windows), below the
/// TX thread's 47.
pub const RESEND_PRIORITY: i32 = crate::media::rx::RX_PRIORITY;

/// A running resend endpoint (module doc).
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
        ResendServer::start_with(tx, None, ip, port, true)
    }

    /// Binds `ip`:`port` and starts the endpoint: serving `tx`'s flows when
    /// `serve`, and asking for `rx`'s linked flows when given (dstack
    /// #524). A bind that fails is the caller's to report.
    pub fn start_with(
        tx: Arc<TxShared>,
        rx: Option<Arc<RxShared>>,
        ip: Ipv4Addr,
        port: u16,
        serve: bool,
    ) -> io::Result<ResendServer> {
        let socket = open_socket(ip, port)?;
        let sock = socket2::SockRef::from(&socket);
        let _refused = sock.set_send_buffer_size(SEND_BUFFER_BYTES);
        let send_buffer = sock.send_buffer_size().unwrap_or(0);
        let port = socket.local_addr()?.port();
        let history = serve.then(|| tx.serve_resends());
        let server = Server::new(tx.cfg.sample_rate);
        let stats = server.stats();
        let asker = rx.map(Asker::new).transpose()?;
        let asks = asker.is_some();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("dstack-resend".into())
                .spawn(move || {
                    endpoint(&tx, history.as_deref(), server, asker, &socket, &stop);
                })?
        };
        info!(
            address = %ip,
            port,
            send_buffer,
            serves = serve,
            asks,
            "resend endpoint: answering HELLOs and NACKs of our unicast flows when it serves, \
             asking for the linked flows' lost packets when it asks (dstack #524)"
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

    /// Its server's counts.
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

    /// Asks the thread to end and waits for it.
    pub fn stop(mut self) {
        self.ask_stop();
        if let Some(t) = self.thread.take() {
            let _ended = t.join();
        }
    }
}

impl Drop for ResendServer {
    /// Asks the thread to end and leaves it (it ends within [`READ_WAIT`]):
    /// a drop never blocks its caller, which may be an async task. Wait for
    /// it with [`ResendServer::stop`] or [`ResendServer::is_finished`].
    fn drop(&mut self) {
        self.ask_stop();
    }
}

/// The endpoint's socket on `ip`:`port`, its packets marked as the TX
/// flows' are (on Windows [`endpoint`]'s `marks` do it, dstack #753).
fn open_socket(ip: Ipv4Addr, port: u16) -> io::Result<UdpSocket> {
    let socket = UdpSocket::bind(SocketAddrV4::new(ip, port))?;
    crate::winsock::no_connreset(&socket)?;
    // The writer's NACKs share it: on Windows they must never wait.
    #[cfg(windows)]
    socket.set_nonblocking(true)?;
    crate::media::tx::mark(&socket)?;
    Ok(socket)
}

/// The receiver's half on the thread (dstack #524): the leases of the
/// RX slots whose link has a target.
struct Asker {
    rx: Arc<RxShared>,
    client: Client,
    /// Our RX slots' flow ports.
    ports: [u16; MAX_FLOWS],
    hello: Vec<u8>,
    /// The endpoint's socket was handed to the writer.
    lent: bool,
    line_at: Instant,
    lined: [AskCounts; MAX_FLOWS],
    /// The last asker and port a stray RESEND came from (logged once).
    stray: Option<(SocketAddr, u16)>,
}

impl Asker {
    fn new(rx: Arc<RxShared>) -> io::Result<Asker> {
        Ok(Asker {
            ports: rx.ports()?,
            rx,
            client: Client::default(),
            hello: Vec::with_capacity(wire::HEAD),
            lent: false,
            line_at: Instant::now(),
            lined: [AskCounts::default(); MAX_FLOWS],
            stray: None,
        })
    }

    /// Follows the control side's targets, sends the HELLOs due, publishes
    /// the leases' ends, and logs the minute's counts.
    fn step(&mut self, socket: &UdpSocket) {
        let Asker {
            rx,
            client,
            ports,
            hello,
            lent,
            ..
        } = self;
        let Some(asking) = rx.asking() else {
            return;
        };
        if !*lent {
            match super::asking::lend(socket) {
                Ok(s) => asking.set_socket(s),
                Err(e) => {
                    warn!(error = %e, "resend: the socket cannot be lent to the RX writer; no NACKs (dstack #524)")
                }
            }
            *lent = true;
        }
        let now = rx.now_ns();
        for slot in 0..MAX_FLOWS {
            let to = asking.target(slot);
            if client.follow(slot, to, now) {
                asking.set_lease(slot, to, 0);
                match to {
                    Some(to) => {
                        info!(slot = slot + 1, source = %to, "resend: asking a source for a lease (dstack #524)")
                    }
                    None => info!(
                        slot = slot + 1,
                        "resend: no target, the slot asks nothing (dstack #524)"
                    ),
                }
            }
        }
        client.due(
            now,
            |slot, to| {
                wire::write_hello(hello, ports[slot]);
                let s = asking.stats(slot);
                match socket.send_to(hello, to) {
                    Ok(_) => AskStats::add(&s.hellos, 1),
                    Err(e) => {
                        AskStats::add(&s.nack_errors, 1);
                        debug!(slot = slot + 1, error = %e, "resend: a HELLO send failed");
                    }
                }
            },
            |slot, to| {
                warn!(
                    slot = slot + 1,
                    source = %to,
                    "resend: no WELCOME within a lease time (or the lease ran out): no resends, \
                     normal audio goes on; still asking (dstack #524)"
                );
            },
        );
        for slot in 0..MAX_FLOWS {
            asking.set_lease(slot, client.target(slot), client.until(slot));
            asking.set_state(slot, client.state(slot));
        }
        if self.line_at.elapsed() >= LINE_EVERY {
            self.line_at = Instant::now();
            for slot in 0..MAX_FLOWS {
                let now = asking.counts(slot);
                let d = now.since(&self.lined[slot]);
                self.lined[slot] = now;
                if d.is_zero() {
                    continue;
                }
                info!(
                    slot = slot + 1,
                    source = ?self.client.target(slot),
                    state = ?self.client.state(slot),
                    asked = d.asked,
                    lost = d.lost,
                    recovered = d.recovered,
                    duplicated = d.duplicated,
                    too_late = d.too_late,
                    nacks = d.nacks,
                    nack_errors = d.nack_errors,
                    dropped = d.dropped,
                    hellos = d.hellos,
                    granted = d.granted,
                    refused = d.refused,
                    given_up = d.given_up,
                    "resend: a link's last minute (dstack #524)"
                );
                if d.nack_errors + d.dropped > 0 {
                    warn!(
                        slot = slot + 1,
                        nack_errors = d.nack_errors,
                        dropped = d.dropped,
                        "resend: sends failed or resends were dropped in the last minute (dstack #524)"
                    );
                }
            }
        }
    }

    /// A WELCOME from `from`.
    fn welcome(&mut self, from: SocketAddr, w: &Welcome) {
        let Some(asking) = self.rx.asking() else {
            return;
        };
        let now = self.rx.now_ns();
        let Some((slot, changed)) = self.client.welcome(now, from, w, &self.ports) else {
            return;
        };
        let s = asking.stats(slot);
        AskStats::add(
            if w.status == wire::Status::Granted {
                &s.granted
            } else {
                &s.refused
            },
            1,
        );
        asking.set_lease(slot, self.client.target(slot), self.client.until(slot));
        asking.set_state(slot, self.client.state(slot));
        match changed {
            Some(State::Granted) => info!(
                slot = slot + 1,
                source = %from,
                lease_ms = w.lease_ms,
                history = w.history,
                "resend: lease granted, lost packets of the flow are asked again (dstack #524)"
            ),
            Some(State::Refused(why)) => info!(
                slot = slot + 1,
                source = %from,
                why = ?why,
                "resend: the source does not serve this flow, no resends (dstack #524)"
            ),
            Some(_) | None => {}
        }
    }

    /// A RESEND from `from` for our flow port `flow_port`.
    fn resend(&mut self, from: SocketAddr, flow_port: u16, packet: &[u8]) {
        let Some(asking) = self.rx.asking() else {
            return;
        };
        let now = self.rx.now_ns();
        match (
            self.client.resend_slot(now, from, flow_port, &self.ports),
            from,
        ) {
            (Some(slot), SocketAddr::V4(source)) => {
                if !asking.push(slot, source, packet) {
                    AskStats::add(&asking.stats(slot).dropped, 1);
                }
            }
            _ => {
                if super::server::first_of(&mut self.stray, (from, flow_port)) {
                    warn!(
                        source = %from,
                        flow_port,
                        "resend: a RESEND of no live lease of ours, dropped (dstack #524)"
                    );
                }
            }
        }
    }
}

/// The thread (module doc).
fn endpoint(
    tx: &TxShared,
    history: Option<&History>,
    mut server: Server,
    mut asker: Option<Asker>,
    socket: &UdpSocket,
    stop: &AtomicBool,
) {
    let asked =
        crate::clock::thread_priority_for(crate::clock::profile(), crate::clock::Os::current());
    let granted = crate::media::tx::ask_media_priority(asked, RESEND_PRIORITY);
    info!(asked = ?asked, granted, priority = RESEND_PRIORITY, "resend endpoint: thread priority");
    let base = Instant::now();
    let now_ns = || u64::try_from(base.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let stats = server.stats();
    let mut buf = vec![0u8; 2048];
    let mut line_at = Instant::now();
    let mut lined = ResendCounts::default();
    let mut once = Once::default();
    let mut read_failed = false;
    let ended = |slot: usize, lease: super::server::Lease, why: super::server::Ended| {
        info!(
            slot,
            asker = %lease.asker,
            flow = %lease.dest,
            why = ?why,
            "resend server: lease ended, the flow's packets are no longer kept"
        );
    };
    let mut marks = Marks::resend();
    let mut above = false;
    while !stop.load(Ordering::Acquire) {
        // The main audio with MMCSS off (dstack #694): the media threads
        // tell once they ran, about when this one starts.
        if !above && tx.scheduling().asked_above() {
            above = true;
            let (asked, priority) = (ThreadPriority::Realtime, TX_PRIORITY);
            let granted = crate::media::tx::ask_media_priority(asked, priority);
            // Above the level Windows lends a starved program (dstack #696).
            let lifted = granted.then(crate::media::tx::lift_above_lent);
            if let Some(Err(error)) = &lifted {
                crate::media::tx::warn_not_lifted("resend endpoint", error);
            }
            let level = lifted.and_then(Result::ok);
            info!(asked = ?asked, granted, priority, level = ?level, "resend endpoint: thread priority, as the media threads of the computer's main audio");
        }
        if let Some(history) = history {
            server.expire(now_ns(), &flows_of(tx), history, ended);
        }
        if let Some(a) = asker.as_mut() {
            a.step(socket);
        }
        let asked_by = server.leases().iter().flatten().map(|l| l.asker);
        let asking = (0..MAX_FLOWS).filter_map(|s| asker.as_ref()?.client.target(s));
        marks.follow_one(
            socket,
            asked_by
                .filter_map(|a| match a {
                    SocketAddr::V4(a) => Some(a),
                    SocketAddr::V6(_) => None,
                })
                .chain(asking),
        );
        match crate::recv::recv_from_within(socket, &mut buf, READ_WAIT) {
            Ok(Some((n, from))) => {
                read_failed = false;
                match (wire::parse(&buf[..n]), asker.as_mut()) {
                    (Ok(Datagram::Welcome(w)), Some(a)) => a.welcome(from, &w),
                    (Ok(Datagram::Resend { flow_port, packet }), Some(a)) => {
                        a.resend(from, flow_port, packet);
                    }
                    _ => {
                        if let Some(history) = history {
                            let event = server.on_datagram(
                                now_ns(),
                                from,
                                &buf[..n],
                                &flows_of(tx),
                                history,
                                |bytes, to| socket.send_to(bytes, to).is_ok(),
                                ended,
                            );
                            log_event(event, &mut once);
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(e) => {
                if !read_failed {
                    warn!(error = %e, "resend endpoint: a read failed; reading on");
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
                    strangers = d.strangers,
                    too_wide = d.too_wide,
                    held = d.held,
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
    info!("resend endpoint: stopped");
}

/// The last asker and port each once-only line named.
#[derive(Debug, Default)]
struct Once {
    no_flow: Option<(SocketAddr, u16)>,
    stranger: Option<(SocketAddr, u16)>,
    refused: Option<(SocketAddr, u16)>,
    held: Option<(SocketAddr, usize)>,
    too_wide: Option<usize>,
}

/// Logs one datagram's event: a lease at once, the first of each other
/// kind per asker and port (or slot), NACKs at debug (the minute line
/// counts them all).
fn log_event(event: Event, once: &mut Once) {
    use super::server::first_of;
    match event {
        Event::Granted { slot, asker, dest } => info!(
            slot,
            asker = %asker,
            flow = %dest,
            "resend server: lease granted, the flow's packets are kept for resends"
        ),
        Event::NoFlow { asker, flow_port } => {
            if first_of(&mut once.no_flow, (asker, flow_port)) {
                info!(asker = %asker, flow_port, "resend server: a HELLO for no flow of ours to it");
            }
        }
        Event::Stranger { asker, flow_port } => {
            if first_of(&mut once.stranger, (asker, flow_port)) {
                warn!(
                    asker = %asker,
                    flow_port,
                    "resend server: a HELLO from an address none of our flows goes to, not answered"
                );
            }
        }
        Event::TooWide { slot, bytes } => {
            if first_of(&mut once.too_wide, slot) {
                info!(
                    slot,
                    bytes,
                    max = super::wire::MAX_RESENT_PACKET,
                    "resend server: a HELLO for a flow too wide to resend, no lease"
                );
            }
        }
        Event::Held { slot, asker } => {
            if first_of(&mut once.held, (asker, slot)) {
                warn!(
                    slot,
                    asker = %asker,
                    "resend server: a HELLO from another port than the lease's asker, not answered until the lease ends"
                );
            }
        }
        Event::Refused { asker, flow_port } => {
            if first_of(&mut once.refused, (asker, flow_port)) {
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
