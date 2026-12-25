// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The watches that read the PC's network state from the kernel, off the
//! device's control loop (dstack #686).
//!
//! The interface list, the NIC's counters, the leg filter's check: each
//! waits for the kernel as long as the kernel makes it wait. On strih-snv
//! (25.12.2026) that was over three minutes. The audio ran on, but the
//! control loop stood in such a read, so a flow lost meanwhile was asked
//! for 78 s later than by every other receiver.
//!
//! - [`PcWatch`]: the watches and their reads. They act through the shared
//!   [`Media`] only.
//! - [`Place`]: where they run. [`Place::apart`] moves them to the thread
//!   `dstack-pc-watch`, one tick every [`TICK`]; before that (a test's
//!   driver) the control tick runs them itself.
//! - [`Hang`]: the control tick reads when the thread's tick began, warns
//!   once when it lasts longer than [`LONG_NS`] and tells its end.
//! - The stop asks the thread to end and waits [`WAIT`]: a thread in a
//!   hanging read is left to end, and holds the [`Media`] (its sockets, so
//!   a device's fixed ports) until the read returns.
//! - A panic in a watch ends the thread, not the device: an ERROR says so.

use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tracing::{error, info, warn};

use super::Media;
use crate::host::{leg_filter, leg_load};
use crate::membership::{Lister, Membership};
use crate::subscribe::TICK;
use crate::traffic::{self, neighbours::Neighbours, recorder};

/// The watches (see the module); the `fn` fields are the OS's reads, a
/// test's its own.
pub struct PcWatch {
    media: Arc<Media>,
    /// Other traffic on our NIC, logged once a minute.
    traffic: traffic::TrafficWatch,
    /// Our other devices on the PC, whose audio is not other traffic
    /// (dstack #203).
    pub(super) neighbours: Neighbours,
    /// The NIC's sent bytes on an address ([`traffic::nic_sent_bytes`]).
    pub(super) nic: fn(Ipv4Addr) -> Option<u64>,
    /// The last 30 s of the NIC's traffic and the CPU, dumped once a burst
    /// of send refusals (dstack #195).
    recorder: recorder::Recorder,
    /// The CPU times the recorder samples ([`traffic::cpu::times`]).
    pub(super) cpu: fn() -> Option<recorder::CpuTimes>,
    /// The processes on our address a dump names
    /// ([`traffic::processes::on_address`]).
    pub(super) processes: fn(Ipv4Addr) -> String,
    /// The leg's parent NIC's other traffic (dstack #425), once a minute.
    leg: leg_load::LegWatch,
    pub(super) leg_read: fn(Ipv4Addr) -> Option<leg_load::Reading>,
    /// The leg's filter watch (dstack #609) and its check
    /// ([`leg_filter::check`]: Linux's probe, Windows' read of the
    /// firewall's store).
    pub(super) filter: leg_filter::FilterWatch,
    pub(super) filter_check: fn(Ipv4Addr) -> leg_filter::Look,
    /// Our address's interface, for the RX multicast flows' groups: joined
    /// again after a change (dstack #282).
    membership: Membership,
    /// Our address's interface, for the TX flow sockets' multicast send
    /// interface: named again after a change (dstack #411). A watch of its
    /// own, so a failure of one act never asks the other again.
    send_if: Membership,
    /// The interface list both watches read ([`crate::membership::links`]
    /// every [`crate::membership::EVERY`]).
    lister: Lister,
}

impl PcWatch {
    /// The watches of `media`'s address with the OS's reads.
    pub fn new(media: Arc<Media>) -> Self {
        let lister = Lister::default();
        PcWatch {
            traffic: traffic::TrafficWatch::new(),
            neighbours: Neighbours::default(),
            nic: traffic::nic_sent_bytes,
            recorder: recorder::Recorder::new(),
            cpu: traffic::cpu::times,
            processes: traffic::processes::on_address,
            leg: leg_load::LegWatch::new(),
            leg_read: leg_load::read,
            filter: leg_filter::FilterWatch::new(),
            filter_check: leg_filter::check,
            membership: lister.watch(media.ip),
            send_if: lister.watch(media.ip),
            lister,
            media,
        }
    }

    /// The interface list both interface watches read, each started again
    /// on it.
    #[cfg(test)]
    pub(super) fn set_lister(&mut self, lister: Lister) {
        self.membership = lister.watch(self.media.ip);
        self.send_if = lister.watch(self.media.ip);
        self.lister = lister;
    }

    /// One round: the traffic watch, the traffic recorder and its dump at a
    /// refusal (dstack #195), the leg's load (#425) and filter (#609), and
    /// the interface watches that join the RX multicast flows' groups again
    /// after a change (#282) and name the TX flow sockets' multicast send
    /// interface again (#411).
    pub fn tick(&mut self) {
        let now = self.media.rx.now_ns();
        let ip = self.media.ip;
        let nic = self.nic;
        let ours = self.media.tx.bytes_sent();
        let window = self
            .neighbours
            .tick(&mut self.traffic, now, ip, || nic(ip), ours);
        self.record(now, window.as_ref(), ours);
        let leg_read = self.leg_read;
        self.leg.watch(now, || leg_read(ip), &self.media.leg_load);
        let filter_check = self.filter_check;
        self.filter
            .watch(now, || filter_check(ip), &self.media.leg_filter);
        let rx = &self.media.rx;
        // A rejoin the RX thread could not complete is asked again.
        if rx.take_groups_missing() {
            self.membership.failed();
        }
        self.membership.keep(
            Instant::now(),
            &mut self.lister.read,
            "every RX multicast flow (joined by the RX thread)",
            || {
                rx.rejoin_groups();
                Ok(())
            },
        );
        // Linux keeps IP_MULTICAST_IF as the interface's index: after a
        // re-create our multicast flows send nothing until it is named
        // again (dstack #411).
        self.media
            .tx
            .keep_send_interface(&mut self.send_if, Instant::now(), &mut self.lister.read);
    }

    /// The traffic recorder's step at `now`, this device's audio bytes
    /// `ours` (dstack #195): the traffic watch's last `window` gives the
    /// neighbours' audio; a sample once a second; and at the first refusal
    /// of a burst (the TX slots' flags,
    /// [`crate::media::tx::TxShared::take_refused`]) a sample of the part
    /// second that held it, then one WARN with the refused slots, the
    /// record ([`recorder::Recorder::report`]: per second the NIC's sent
    /// bytes, this device's audio, the other traffic, this process's and
    /// the machine's CPU) and the processes holding the most endpoints on
    /// our address (Windows).
    fn record(&mut self, now: u64, window: Option<&traffic::Traffic>, ours: u64) {
        self.recorder.after_window(window);
        let ip = self.media.ip;
        let (nic, cpu) = (self.nic, self.cpu);
        self.recorder.record(now, || nic(ip), ours, cpu);
        let slots = self.media.tx.take_refused();
        if self.recorder.refused(now, !slots.is_empty()) {
            // The part second that held the refusal ends the record.
            self.recorder.record_now(now, || nic(ip), ours, cpu);
            warn!(
                slots = ?slots,
                seconds = %self.recorder.report(),
                processes = %(self.processes)(ip),
                "NIC refused sends: the last 30 s of traffic"
            );
        }
    }
}

/// How long the stop waits for the thread: a tick without a hanging read is
/// far shorter.
pub const WAIT: Duration = Duration::from_millis(500);

/// A tick longer than this is told: a read hangs.
pub const LONG_NS: u64 = 5_000_000_000;

/// What the control tick has to tell of the thread's tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tell {
    /// It lasts longer than [`LONG_NS`].
    Hangs { for_ns: u64 },
    /// The one told as hanging ended, about this long after it began.
    Ended { after_ns: u64 },
}

fn tell(what: Tell) {
    match what {
        Tell::Hangs { for_ns } => warn!(
            for_ms = for_ns / 1_000_000,
            "a read of this PC's network state (the interface list, the NIC's counters or the leg's filter) hangs in the system: the audio and the control go on, a changed interface is not followed meanwhile"
        ),
        Tell::Ended { after_ns } => info!(
            after_ms = after_ns / 1_000_000,
            "the hanging read of this PC's network state ended"
        ),
    }
}

/// The one tick told as hanging, by when it began.
#[derive(Debug, Default)]
pub struct Hang(Option<u64>);

impl Hang {
    /// A look at `now_ns`: the thread's tick began at `began_ns` (0: none
    /// runs). Each hang is told once, and its end once.
    pub fn look(&mut self, now_ns: u64, began_ns: u64) -> Option<Tell> {
        if let Some(told) = self.0 {
            if told == began_ns {
                return None;
            }
            self.0 = None;
            return Some(Tell::Ended {
                after_ns: now_ns.saturating_sub(told),
            });
        }
        let for_ns = now_ns.saturating_sub(began_ns);
        if began_ns == 0 || for_ns <= LONG_NS {
            return None;
        }
        self.0 = Some(began_ns);
        Some(Tell::Hangs { for_ns })
    }
}

/// What the control loop shares with the thread.
#[derive(Debug, Default)]
struct Shared {
    stop: AtomicBool,
    /// When the running tick began, on the media's clock; 0 between ticks.
    began_ns: AtomicU64,
}

/// The thread, as the control loop holds it.
struct Apart {
    shared: Arc<Shared>,
    thread: JoinHandle<()>,
    hang: Hang,
    media: Arc<Media>,
}

impl Apart {
    fn ask_stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        self.thread.thread().unpark();
    }
}

/// A driver dropped without its stop leaves no thread behind.
impl Drop for Apart {
    fn drop(&mut self) {
        self.ask_stop();
    }
}

/// Where the watches run.
enum At {
    /// On the control tick.
    Here(Box<PcWatch>),
    Apart(Apart),
    /// The thread could not be started, was stopped or panicked.
    Ended,
}

/// Where the watches run (see the module).
pub struct Place(At);

impl Place {
    /// The watches run by the control tick.
    pub fn here(pc: PcWatch) -> Self {
        Place(At::Here(Box::new(pc)))
    }

    /// The watches while the control tick runs them; `None` once they are
    /// on their thread.
    pub fn pc(&mut self) -> Option<&mut PcWatch> {
        match &mut self.0 {
            At::Here(pc) => Some(pc),
            At::Apart(_) | At::Ended => None,
        }
    }

    /// Moves the watches to their thread; there already: nothing.
    pub fn apart(&mut self) -> io::Result<()> {
        self.0 = match std::mem::replace(&mut self.0, At::Ended) {
            At::Here(pc) => {
                let shared = Arc::new(Shared::default());
                let media = Arc::clone(&pc.media);
                let its = Arc::clone(&shared);
                let thread = std::thread::Builder::new()
                    .name("dstack-pc-watch".into())
                    .spawn(move || run(*pc, &its))?;
                At::Apart(Apart {
                    shared,
                    thread,
                    hang: Hang::default(),
                    media,
                })
            }
            other => other,
        };
        Ok(())
    }

    /// The control tick's part: runs the watches while they are here, else
    /// tells when the thread's tick hangs and when it ended.
    pub fn tick(&mut self) {
        match &mut self.0 {
            At::Here(pc) => pc.tick(),
            At::Apart(a) => {
                // The mark first: a tick that begins after the clock's
                // read is never older than it.
                let began = a.shared.began_ns.load(Ordering::Acquire);
                if a.thread.is_finished() {
                    error!(
                        "the watches of this PC's network state ended (a panic): a changed interface is not followed until the device is started again"
                    );
                    self.0 = At::Ended;
                } else if let Some(what) = a.hang.look(a.media.rx.now_ns(), began) {
                    tell(what);
                }
            }
            At::Ended => {}
        }
    }

    /// Asks the thread to end, without a wait.
    pub fn ask_stop(&self) {
        if let At::Apart(a) = &self.0 {
            a.ask_stop();
        }
    }

    /// Asks the thread to end and waits up to [`WAIT`] for it; one in a
    /// hanging read is left to end, with a warning.
    pub async fn stop(&mut self) {
        let At::Apart(a) = std::mem::replace(&mut self.0, At::Ended) else {
            return;
        };
        a.ask_stop();
        let deadline = tokio::time::Instant::now() + WAIT;
        while !a.thread.is_finished() {
            if tokio::time::Instant::now() >= deadline {
                warn!(
                    wait_ms = WAIT.as_millis(),
                    "the PC watches' thread did not end within the wait: left to end"
                );
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

/// The thread: a tick, then a rest of [`TICK`] (cut short by the stop).
fn run(mut pc: PcWatch, shared: &Shared) {
    while !shared.stop.load(Ordering::Acquire) {
        let began = pc.media.rx.now_ns().max(1);
        shared.began_ns.store(began, Ordering::Release);
        pc.tick();
        shared.began_ns.store(0, Ordering::Release);
        std::thread::park_timeout(TICK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000_000;

    #[test]
    fn a_hang_is_told_once_and_its_end_once() {
        let mut h = Hang::default();
        assert_eq!(h.look(100 * S, 0), None, "no tick runs");
        assert_eq!(h.look(100 * S, 95 * S), None, "not over the bound yet");
        assert_eq!(
            h.look(100 * S + 1, 95 * S),
            Some(Tell::Hangs { for_ns: 5 * S + 1 })
        );
        assert_eq!(h.look(200 * S, 95 * S), None, "told");
        assert_eq!(h.look(290 * S, 0), Some(Tell::Ended { after_ns: 195 * S }));
        assert_eq!(h.look(291 * S, 0), None);
        // The end may be seen while the next tick runs already.
        assert!(h.look(306 * S, 300 * S).is_some());
        assert_eq!(
            h.look(310 * S, 309 * S),
            Some(Tell::Ended { after_ns: 10 * S })
        );
        assert_eq!(h.look(311 * S, 309 * S), None);
    }

    #[test]
    fn a_hang_is_a_warning_and_its_end_an_info() {
        let log = crate::test_log::Captured::start(tracing::Level::INFO);
        tell(Tell::Hangs {
            for_ns: 5_250_000_000,
        });
        tell(Tell::Ended {
            after_ns: 213_000_000_000,
        });
        let text = log.text();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(
            lines[0].contains(" WARN ") && lines[0].contains("for_ms=5250"),
            "{text}"
        );
        assert!(
            lines[1].contains(" INFO ") && lines[1].contains("after_ms=213000"),
            "{text}"
        );
    }
}
