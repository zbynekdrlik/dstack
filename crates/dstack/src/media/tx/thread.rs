// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The TX thread (moved out of `tx.rs`, dstack #360): its state and pass
//! ([`Transmitter`]), its start ([`spawn`]) and loops (`run_passes`, the
//! bounded escape through the relay thread, `run_relay`).

use std::io;
use std::net::{SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::Instant;

use tracing::{info, warn};

use super::{
    DSCP_EF, EVENTS_EVERY_NS, FPP_MAX, KEEPALIVE_DRAIN, MAX_CHANNELS, MAX_FLOWS, MediaThread,
    PassClock, Plan, SEND_BUFFER_BYTES, Schedule, Scheduling, TxShared, account, host, place_media,
    receiver_lag, relay, send_clock, send_timed, shift, source_from, split, take_priority,
};
use crate::clock::{self, PtpClock};
use crate::media::bypass::{self, Direct, HEADROOM};
use crate::media::packet;
use crate::media::ring::Ring;
use crate::media::source::Source;
use crate::wire::MAX_DATAGRAM;

/// One slot as the TX thread sees it.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Lane {
    /// The plan cell's version read last.
    seen: Option<u32>,
    plan: Plan,
    /// `None` until the clock is ready, and after the plan restarted.
    pub(super) schedule: Option<Schedule>,
}

/// The TX thread's state: everything it needs, allocated before its loop.
#[derive(Debug)]
pub struct Transmitter {
    pub(super) shared: Arc<TxShared>,
    pub(super) lanes: Vec<Lane>,
    sources: Vec<Source>,
    sources_seen: Vec<Option<u32>>,
    /// One packet's samples, slot by slot.
    frames: Box<[[i32; FPP_MAX as usize]; MAX_CHANNELS]>,
    /// One packet after [`HEADROOM`] bytes for a direct send's headers.
    packet: Box<[u8; HEADROOM + MAX_DATAGRAM]>,
    /// The IPv4 ID of the next direct packet.
    ip_id: u16,
    /// The host sender's frames of a pass (dstack #1); `None` without a
    /// host sender.
    batch: Option<host::Batch>,
    /// The clock's epoch at the last pass.
    pub(super) epoch: Option<u32>,
    /// The engine shift at that epoch ([`shift::EngineLine`]).
    pub(super) engine_shift: i64,
    /// When the next read of the plans, sources and keepalives is due.
    next_events: Option<u64>,
    pub(super) rate: u32,
    pub(super) max_lag: u64,
    /// The device's `tx_margin_ns`.
    margin_ns: u64,
    /// The device's advertised latency, ns: a packet older than this past
    /// its stamp is late at a receiver.
    latency_ns: u64,
    /// Whether the relay thread holds it, covering a bounded escape.
    relayed: bool,
    /// When the last bounded escape began, PTP ns.
    pub(super) escaped_ns: Option<u64>,
    /// What the TX thread measured of the time before this pass (dstack
    /// #359): the restart line's cause.
    pub(super) before: split::Before,
    /// The app's TX pull (dstack #363, [`super::TxFill`]): filled each
    /// pass before the sends; `None` without one.
    pub(super) fill: Option<super::TxFill>,
}

impl Transmitter {
    /// The thread's state for `shared` (every allocation it will need).
    pub fn new(shared: Arc<TxShared>) -> Self {
        let rate = shared.cfg.sample_rate;
        let channels = shared.sources.len();
        Transmitter {
            lanes: vec![Lane::default(); MAX_FLOWS],
            sources: vec![Source::Silence; channels],
            sources_seen: vec![None; channels],
            frames: Box::new([[0; FPP_MAX as usize]; MAX_CHANNELS]),
            packet: Box::new([0; HEADROOM + MAX_DATAGRAM]),
            ip_id: 0,
            batch: shared.host_for_tx().map(host::Batch::new),
            // After the host's: the claims are closed now.
            fill: shared.fill_for_tx(),
            epoch: None,
            engine_shift: 0,
            next_events: None,
            rate,
            max_lag: clock::latency_samples(shared.advertised_latency_ns(), rate),
            margin_ns: shared.cfg.tx_margin_ns,
            latency_ns: shared.advertised_latency_ns(),
            relayed: false,
            escaped_ns: None,
            before: split::Before::default(),
            shared,
        }
    }

    /// One pass at PTP time `now_ns` (`None`: the clock is not ready) and
    /// the clock's `anchor` (its epoch and latest known re-anchor; a bare
    /// epoch knows no step): the plans, sources and keepalives when due
    /// (every pass while the clock is not ready, and at once when the clock
    /// went back), every flow shifted by a re-anchor's known step or else
    /// realigned ([`shift`]), then every packet due sent. Nothing is sent
    /// before the clock is ready.
    pub fn step(&mut self, now_ns: Option<u64>, anchor: impl Into<clock::Anchor>) {
        self.shared.set_clock_ready(now_ns.is_some());
        let anchor = anchor.into();
        // Taken with the clock read (the caller's), so a slow events pass
        // counts in the lateness of the packets after it.
        let pass = Instant::now();
        let events_due = match (now_ns, self.next_events) {
            // Past the next read, or the clock went back before the last.
            (Some(now), Some(at)) => now >= at || at - now > EVENTS_EVERY_NS,
            _ => true,
        };
        if events_due {
            self.events();
            self.next_events = now_ns.map(|now| now.saturating_add(EVENTS_EVERY_NS));
        }
        let Some(now_ns) = now_ns else {
            if let Some(fill) = self.fill.as_mut() {
                fill.idle();
            }
            // A pass all the same: the lanes' clock-back marks go.
            self.unmark();
            return;
        };
        let now = send_clock(now_ns, self.rate, self.margin_ns);
        if self.epoch != Some(anchor.epoch) {
            self.re_anchored(now, clock::to_samples(now_ns, self.rate), anchor);
        } else {
            self.unmark();
        }
        self.epoch = Some(anchor.epoch);
        self.fill_due(now_ns);
        self.send_due(now, now_ns, pass, true);
    }

    /// Before the TX thread's wait (after a pass): whether the wait makes a
    /// bounded escape (dstack #1, `spin_escape_ms`), whose block the relay
    /// thread covers ([`relay`], dstack #141). `ask` says whether one is due
    /// (`clock::ask_escape`). A last pass at a fresh clock `read` (PTP ns
    /// and the clock's epoch) sends what is due by then, never anything
    /// ahead of its time; a clock that is not ready or re-anchored since
    /// the pass puts the escape off (`defer`, `clock::defer_escape`;
    /// `false` when it is overdue and escapes anyway), so a re-anchor is
    /// always the TX thread's own pass.
    pub fn before_wait(
        &mut self,
        read: impl FnOnce() -> (Option<u64>, u32),
        ask: impl FnOnce() -> bool,
        defer: impl FnOnce() -> bool,
    ) -> bool {
        if !ask() {
            return false;
        }
        let (now_ns, epoch) = read();
        let escapes = match now_ns {
            Some(now_ns) if self.epoch == Some(epoch) => {
                let now = send_clock(now_ns, self.rate, self.margin_ns);
                self.fill_due(now_ns);
                // The relay thread takes this pass's socket packets after
                // the escape: it is not inside a send at the offer.
                self.send_due(now, now_ns, Instant::now(), false);
                true
            }
            _ => !defer(),
        };
        if escapes && now_ns.is_some() {
            self.escaped_ns = now_ns;
        }
        if escapes {
            // The relay thread's passes come next: nothing measured.
            self.before = split::Before::default();
        }
        escapes
    }

    /// When the next pass is due, PTP ns: the next packet of any flow or
    /// the next read of the plans; 0 (at once: a clock that is not ready
    /// naps) when the clock is not ready.
    pub fn wake_ns(&self, now_ns: Option<u64>) -> u64 {
        if now_ns.is_none() {
            return 0;
        }
        // A lane has a schedule only while its plan sends; the TX pull's
        // next block is due at the pump's own time (dstack #363).
        self.lanes
            .iter()
            .filter_map(|l| l.schedule.map(|s| s.wake_ns(self.rate, self.margin_ns)))
            .chain(self.fill.as_ref().and_then(|f| f.wake_ns(self.rate)))
            .fold(self.next_events.unwrap_or(0), u64::min)
    }

    /// The TX pull's blocks due at PTP `now_ns` into the engine rings
    /// (dstack #363), before the pass's sends, with the flows' largest lag
    /// bound ([`Transmitter::reach_lag`], read only for a device with a
    /// pull: the lanes' latency reads are no cost to any other).
    fn fill_due(&mut self, now_ns: u64) {
        if self.fill.is_none() {
            return;
        }
        let reach_lag = self.reach_lag();
        if let Some(fill) = self.fill.as_mut() {
            fill.fill_due(
                clock::to_samples(now_ns, self.rate),
                reach_lag,
                &self.shared.engine,
                self.engine_shift,
            );
        }
    }

    /// The largest lag bound of the flows that send now (dstack #426):
    /// our latency, or a receiver's when it states a longer one (each
    /// lane's [`Schedule::bound`]), so the TX pull reaches as far back as
    /// any flow still sends and never restarts before it.
    pub(super) fn reach_lag(&self) -> u64 {
        self.lanes
            .iter()
            .enumerate()
            .filter_map(|(slot, lane)| {
                let dest = lane.plan.dest?;
                Some(receiver_lag(
                    self.shared.receiver_latency_ns(slot, dest),
                    self.rate,
                ))
            })
            .fold(self.max_lag, u64::max)
    }

    /// The plans and sources that changed, and the keepalives of every
    /// flow that sends.
    fn events(&mut self) {
        let shared = &*self.shared;
        // The advertised latency, which Dante Controller may have set: the
        // lag bound and the over-latency count follow it.
        let advertised = shared.advertised_latency_ns();
        if advertised != self.latency_ns {
            self.latency_ns = advertised;
            self.max_lag = clock::latency_samples(advertised, self.rate);
        }
        for (slot, lane) in self.lanes.iter_mut().enumerate() {
            let cell = &shared.plans[slot];
            if lane.seen != Some(cell.version())
                && let Some((version, w)) = cell.read()
            {
                let plan = Plan::from_words(w);
                if plan.restarts(&lane.plan) {
                    lane.schedule = None;
                }
                lane.plan = plan;
                lane.seen = Some(version);
            }
            let Some(dest) = lane.plan.dest else {
                continue;
            };
            let mut heard = 0;
            for _ in 0..KEEPALIVE_DRAIN {
                match shared.sockets[slot].recv_from(&mut self.packet[..]) {
                    Ok((_, SocketAddr::V4(from))) if from == dest => heard += 1,
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            shared.lanes[slot]
                .keepalives
                .fetch_add(heard, Ordering::Relaxed);
        }
        for (tx, (source, seen)) in self
            .sources
            .iter_mut()
            .zip(self.sources_seen.iter_mut())
            .enumerate()
        {
            let cell = &shared.sources[tx];
            if *seen != Some(cell.version())
                && let Some((version, w)) = cell.read()
            {
                *source = source_from(w);
                *seen = Some(version);
            }
        }
    }

    /// Every packet due at media time `now` (PTP `now_ns`, read at `pass`),
    /// each flow in turn (the hot path: no allocation, no lock, no log; the
    /// send is its one system call). Never a packet before its due time
    /// (dstack #141). With a host sender, the packets to resolved
    /// neighbours are gathered as frames and sent in one call at the end of
    /// the pass ([`host::Batch`]); the rest go to the relay thread's queue
    /// after it (dstack #485, `super::outbox`), or out at once while no
    /// relay thread serves it or it is full. Without a host sender every
    /// packet goes out at once (its send is the pass's own: no NIC batch
    /// waits behind it).
    /// `publish`: hand the pass's queued socket packets to the relay thread
    /// at its end (`false` only for the last pass before an escape: the
    /// next pass publishes them).
    fn send_due(&mut self, now: u64, now_ns: u64, pass: Instant, publish: bool) {
        let Transmitter {
            shared,
            lanes,
            sources,
            frames,
            packet,
            rate,
            max_lag,
            margin_ns,
            latency_ns,
            ip_id,
            batch,
            engine_shift,
            relayed,
            escaped_ns,
            before,
            ..
        } = self;
        let clock = PassClock {
            now_ns,
            pass,
            rate: *rate,
            margin_ns: *margin_ns,
            latency_ns: *latency_ns,
            relayed: *relayed,
            escaped_ns: *escaped_ns,
        };
        let rings: &[Ring] = &shared.rings;
        // The relay thread's queue of socket sends (dstack #485): only on
        // a frame-sender host, and only while a relay thread serves it.
        let outbox = batch
            .as_ref()
            .and_then(|_| shared.outbox())
            .filter(|o| o.serving());
        for (slot, lane) in lanes.iter_mut().enumerate() {
            let Some(dest) = lane.plan.dest else {
                continue;
            };
            let plan = lane.plan;
            let stats = &shared.lanes[slot];
            let receiver_ns = shared.receiver_latency_ns(slot, dest);
            let socket = &shared.sockets[slot];
            let direct = shared.direct_mac(slot);
            // The host sender, when the slot's receiver is resolved and
            // none of its packets wait in the queue (a flow never passes
            // its own packets).
            let host_mac = batch
                .as_ref()
                .and_then(|_| shared.host_mac(slot))
                .filter(|_| outbox.is_none_or(|o| !o.pending(slot)));
            let src = SocketAddrV4::new(shared.ip, shared.ports[slot]);
            // The slot's ring while a receiver holds a resend lease on it
            // (dstack #524): each packet is kept as written, before its
            // send. None: one atomic read a pass, nothing kept.
            let kept = shared.resend.get().and_then(|h| h.keeping(slot));
            let schedule = lane.schedule.get_or_insert_with(|| Schedule {
                slot,
                block: shared.cfg.block,
                ..Schedule::bootstrap(now, plan.fpp, *max_lag)
            });
            // The receiver's latency, read each pass as the late count reads
            // it: the schedule holds on as long as the receiver plays.
            schedule.receiver_lag = receiver_lag(receiver_ns, *rate);
            let fpp = usize::from(plan.fpp);
            let nch = usize::from(plan.nch);
            let mut holes = 0;
            while let Some(stamp) = schedule.due_after(now, before) {
                for (frame, &id) in frames.iter_mut().zip(&plan.channels).take(nch) {
                    let out = &mut frame[..fpp];
                    match usize::from(id).checked_sub(1).and_then(|i| {
                        let own = shared.engine.get(i).and_then(Option::as_ref);
                        Some((sources.get_mut(i)?, shared.peaks.get(i)?, own))
                    }) {
                        Some((source, peak, own)) => {
                            let at = shift::source_position(source, stamp, *engine_shift);
                            holes += source.fill(at, *rate, out, rings, own).holes;
                            let loudest = out.iter().fold(0, |m: u32, s| m.max(s.unsigned_abs()));
                            peak.fetch_max(loudest, Ordering::Relaxed);
                        }
                        None => out.fill(0),
                    }
                }
                let (secs, sub) = clock::stamp(stamp, *rate);
                let samples = |f: usize, s: usize| frames[s][f];
                if let (Some(batch), Some(mac)) = (batch.as_mut(), host_mac) {
                    let queued = host::Queued {
                        slot,
                        stamp,
                        fpp: plan.fpp,
                        src,
                        dest,
                        mac,
                    };
                    // The plan is sendable (TxTable::plan), so the packet
                    // is whole and fits the frame.
                    batch.push(&clock, shared, queued, ip_id, |buf| {
                        let n =
                            packet::write(buf, secs, sub, nch, usize::from(plan.bps), fpp, samples);
                        keep_for_resend(kept, stamp, plan.fpp, dest, &buf[..n]);
                        n
                    });
                    continue;
                }
                // The relay thread sends it, after the NIC batch's call; a
                // full queue sends it here (counted). A socket past the
                // qdisc (Linux) stays the pass's own.
                if let Some(outbox) = outbox.filter(|_| direct.is_none()) {
                    if outbox.push(&clock, slot, stamp, plan.fpp, dest, |buf| {
                        let n =
                            packet::write(buf, secs, sub, nch, usize::from(plan.bps), fpp, samples);
                        keep_for_resend(kept, stamp, plan.fpp, dest, &buf[..n]);
                        n
                    }) {
                        continue;
                    }
                    outbox.count_full();
                }
                // The plan is sendable (TxTable::plan), so the packet is
                // whole and fits the buffer.
                let n = packet::write(
                    &mut packet[HEADROOM..],
                    secs,
                    sub,
                    nch,
                    usize::from(plan.bps),
                    fpp,
                    samples,
                );
                let sent = send_timed(&clock, stamp, plan.fpp, || {
                    shared.serve_socket_stall();
                    send_one(direct, socket, &mut packet[..], src, dest, ip_id, n)
                });
                // Kept after its send, so a leased flow's packet is not later
                // for it; the send leaves the packet's bytes as they were.
                keep_for_resend(kept, stamp, plan.fpp, dest, &packet[HEADROOM..HEADROOM + n]);
                account(stats, &clock, stamp, plan.fpp, &sent, n, receiver_ns);
            }
            stats.holes.fetch_add(holes as u64, Ordering::Relaxed);
            stats
                .rebootstraps
                .fetch_add(schedule.take_rebootstraps(), Ordering::Relaxed);
        }
        if let Some(batch) = batch.as_mut() {
            batch.flush(&clock, shared);
        }
        if let Some(outbox) = outbox.filter(|_| publish) {
            outbox.publish();
        }
    }
}

/// Keeps the packet just written for resends when its slot is leased
/// (`kept`, dstack #524): the TX pass's only part in resending.
fn keep_for_resend(
    kept: Option<&crate::resend::history::Kept>,
    stamp: u64,
    fpp: u16,
    dest: SocketAddrV4,
    packet: &[u8],
) {
    if let Some(kept) = kept {
        kept.keep(stamp, fpp, dest, packet);
    }
}

/// Sends the media packet of `n` bytes at `buf[HEADROOM..]` from `src` to
/// `dest`: past the qdisc when `direct` holds the socket and the MAC (the
/// headers written in front, the IPv4 ID taken from `ip_id`), else through
/// the slot's UDP `socket`. `Ok(true)`: it went direct. Thin glue: the
/// direct socket needs `CAP_NET_RAW`, which no test has; the headers are
/// [`bypass::write_headers`]'s, tested.
pub(super) fn send_one(
    direct: Option<(&Direct, [u8; 6])>,
    socket: &UdpSocket,
    buf: &mut [u8],
    src: SocketAddrV4,
    dest: SocketAddrV4,
    ip_id: &mut u16,
    n: usize,
) -> io::Result<bool> {
    match direct {
        Some((d, mac)) => {
            let len = bypass::write_headers(buf, src, dest, DSCP_EF << 2, *ip_id, n);
            *ip_id = ip_id.wrapping_add(1);
            d.send(&buf[..len], mac).map(|()| true)
        }
        // A datagram socket sends the datagram whole or not at all (the
        // packet fits one: `wire::MAX_DATAGRAM`), so the byte count says
        // nothing more than `Ok`.
        None => socket
            .send_to(&buf[HEADROOM..HEADROOM + n], dest)
            .map(|_| false),
    }
}

/// Starts the TX thread: it sends `shared`'s flows on `clock` until
/// [`TxShared::stop`].
pub fn spawn(clock: Arc<dyn PtpClock>, shared: Arc<TxShared>) -> io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("dstack-tx".to_string())
        .spawn(move || run(clock.as_ref(), shared))
}

/// How long the TX thread waits for its relay thread to take over before
/// it puts its escape off (dstack #141): its packets due meanwhile wait
/// that long.
pub const RELAY_TAKE_MAX: std::time::Duration = std::time::Duration::from_micros(200);

/// The TX thread's loop (glue: every decision is [`Transmitter`]'s). With
/// the bounded escape on, a relay thread covers the TX thread's blocks
/// ([`relay`], dstack #141).
fn run(clock: &dyn PtpClock, shared: Arc<TxShared>) {
    run_with(clock, shared, crate::clock::escape_on());
}

/// [`run`] with the bounded escape on (`escape`, `clock::escape_on`) or
/// off: only with it on does a relay thread start.
pub(super) fn run_with(clock: &dyn PtpClock, shared: Arc<TxShared>, escape: bool) {
    let priority = shared.cfg.tx_thread_priority();
    take_priority(MediaThread::Tx, priority, &shared.scheduling);
    place_media(MediaThread::Tx, shared.cfg.io_cpu, &shared.scheduling);
    info!(
        bytes = shared.send_buffer(),
        asked = SEND_BUFFER_BYTES,
        "TX flow sockets' send buffer"
    );
    info!("{}", host::path_line(shared.tx_path(), &shared.tx_nic()));
    // Held while the thread runs: deep idle states delay every packet
    // after its send (`super::qos`).
    #[cfg(target_os = "linux")]
    let _wake = crate::clock::realtime_for(crate::clock::profile())
        .then(|| crate::media::qos::hold(std::path::Path::new(crate::media::qos::CPU_DMA_LATENCY)))
        .flatten();
    let tx = Transmitter::new(Arc::clone(&shared));
    // A frame-sender host's socket sends go to the relay thread (#485).
    let sends = shared.outbox().is_some();
    if !escape && !sends {
        return run_passes(clock, &shared, tx, None);
    }
    let relay = relay::Relay::new();
    std::thread::scope(|scope| {
        let started = std::thread::Builder::new()
            .name("dstack-tx-relay".to_string())
            .spawn_scoped(scope, || {
                let sends = sends.then_some(&*shared);
                run_relay(clock, &relay, priority, &shared.scheduling, sends);
            });
        match started {
            Ok(_) => {
                info!(
                    escape,
                    socket_sends = sends,
                    "{}",
                    relay_line(escape, sends)
                );
                run_passes(clock, &shared, tx, escape.then_some(&relay));
            }
            Err(e) => {
                warn!(error = %e, "the TX relay thread did not start: the TX thread makes no bounded escape and sends its socket packets itself");
                run_passes(clock, &shared, tx, None);
            }
        }
        relay.stop();
    });
}

/// The relay thread's start line: what it does for the TX thread (the
/// bounded escape's passes, a frame-sender host's socket sends, or both).
pub(super) fn relay_line(escape: bool, sends: bool) -> &'static str {
    match (escape, sends) {
        (true, true) => {
            "TX relay thread started: it sends TX's packets while the TX thread blocks its bounded escape, and the socket packets of every pass after the host sender's batch"
        }
        (true, false) => {
            "TX relay thread started: it sends TX's packets while the TX thread blocks its bounded escape"
        }
        (false, _) => {
            "TX relay thread started: it sends the socket packets of every pass after the host sender's batch"
        }
    }
}

/// The TX thread's passes until [`TxShared::stop`]; with a `relay`, its
/// bounded escapes hand the passes to the relay thread (dstack #141),
/// without one its waits never escape.
fn run_passes(
    clock: &dyn PtpClock,
    shared: &TxShared,
    mut tx: Transmitter,
    relay: Option<&relay::Relay<Transmitter>>,
) {
    #[cfg(any(target_os = "linux", windows))]
    crate::clock::allow_escape(relay.is_some());
    let mut pin = crate::media::repin::RePin::new(shared.cfg.io_cpu);
    let mut misses = 0u64;
    // The base of the passes' wall times ([`split`], dstack #359).
    let base = Instant::now();
    while !shared.stopping() {
        let found = pin.keep(shared.now_ns());
        shared.scheduling.repinned(MediaThread::Tx, pin.cpu, found);
        let (anchor, now) = split::timed_pass(clock, &mut tx, base);
        // The bounded escape (dstack #1, `spin_escape_ms`, Windows): the
        // relay thread sends while this thread blocks one timer tick.
        #[cfg(any(target_os = "linux", windows))]
        if let Some(relay) = relay
            && tx.before_wait(
                || (clock.now_ns(), clock.epoch()),
                crate::clock::ask_escape,
                crate::clock::defer_escape,
            )
        {
            tx = escape_through(
                relay,
                tx,
                &mut misses,
                RELAY_TAKE_MAX,
                || {
                    crate::clock::block_escape();
                },
                crate::clock::defer_escape,
            );
            continue;
        }
        // How late the sleep returns (dstack #359).
        let target = tx.wake_ns(now);
        split::timed_sleep(clock, &mut tx, target, now, anchor.epoch);
    }
}

/// The TX thread's bounded escape with `relay` covering it: hands `tx`
/// over, `block`s (`clock::block_escape`), takes it back. A relay that
/// does not take over within `take_max` ([`RELAY_TAKE_MAX`]) puts the
/// escape off (`defer`, `clock::defer_escape`; counted in `misses`, warned
/// at the first and every 100th); one that is overdue blocks uncovered.
pub(super) fn escape_through(
    relay: &relay::Relay<Transmitter>,
    tx: Transmitter,
    misses: &mut u64,
    take_max: std::time::Duration,
    block: impl FnOnce(),
    defer: impl FnOnce() -> bool,
) -> Transmitter {
    let start = Instant::now();
    match relay.hand_over(tx, || !take_max.saturating_sub(start.elapsed()).is_zero()) {
        Ok(()) => {
            block();
            relay.take_back()
        }
        Err(tx) => {
            *misses += 1;
            let put_off = defer();
            if *misses % 100 == 1 {
                warn!(
                    misses = *misses,
                    put_off,
                    "the TX relay thread did not take over in time: the escape is put off (uncovered when overdue)"
                );
            }
            if !put_off {
                block();
            }
            tx
        }
    }
}

/// The relay thread's loop: while it covers, the TX thread's passes at
/// their times, spinning without an escape (dstack #141); with `sends` (a
/// frame-sender host's device), the socket packets the passes queued
/// (dstack #485), between escapes as they come (none while it covers: they
/// wait for the hand-back). It asks the TX thread's `priority`: it stands in
/// for it.
pub(super) fn run_relay(
    clock: &dyn PtpClock,
    relay: &relay::Relay<Transmitter>,
    priority: i32,
    scheduling: &Scheduling,
    sends: Option<&TxShared>,
) {
    take_priority(MediaThread::TxRelay, priority, scheduling);
    #[cfg(any(target_os = "linux", windows))]
    crate::clock::relay_spin();
    let outbox = sends.and_then(|s| s.outbox().filter(|o| o.serve_here()).map(|o| (s, o)));
    // The base of the passes' wall times ([`split`], dstack #359).
    let base = Instant::now();
    let cover = |tx: &mut Transmitter, back: &dyn Fn() -> bool| {
        tx.relayed = true;
        loop {
            // Timed and its sleeps read as the TX thread's (dstack #359).
            let (anchor, now) = split::timed_pass(clock, tx, base);
            // No socket send here: the queue waits for the hand-back
            // (dstack #485), so no pass waits behind one.
            if back() {
                tx.relayed = false;
                return;
            }
            // At most an escape's length, so a TX thread back from its block
            // never waits long for the handback.
            let wake = tx.wake_ns(now);
            let target = now.map_or(wake, |n| wake.min(n + crate::clock::ESCAPE_MAX_NS));
            split::timed_sleep(clock, tx, target, now, anchor.epoch);
        }
    };
    relay.serve_with(cover, || {
        outbox.is_some_and(|(shared, outbox)| outbox.send_next(shared))
    });
}
