// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A device kept running by dlink (dstack #537): [`Kept`].
//!
//! [`crate::Link::start`] fails at once on a place not there yet (#230),
//! and nothing starts a device again once it runs. An app started before
//! its Dante VLAN's DHCP lease (OBS at a venue's power-up, 5.12.2026) then
//! had no device until someone restarted it. A [`Kept`] device is the
//! stack's answer, one for every app:
//!
//! - [`Kept::spawn`] returns at once (never blocks the app's thread, an
//!   OBS source's creation); a thread of its own (`dlink-kept`) looks the
//!   place up every [`Periods::wait`] and calls the app's start closure
//!   once it is there. A failed start is logged and tried again after
//!   [`Periods::retry`], never given up.
//! - While the device runs the thread looks every [`Periods::watch`]: a
//!   device that ended by itself ([`crate::Link::ended`]), or an interface
//!   that now holds ANOTHER IPv4 address (a new DHCP lease: the device is
//!   bound to the old one), stops the device and starts it again. An
//!   address that is only gone (a cable out, a NIC reset) is left to the
//!   running device's own watches, which follow the same address back
//!   (#282, #409, #411, #414, #451; CI's `recreate` job).
//! - [`Kept::stop`] ends a wait or a pause at once and stops the device.
//!
//! The lines name the kind of place, never the address or the interface
//! (P6), as the start's own waits (`dstack::daemon::place`).

use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use dstack::daemon::IfAddr;
use tracing::{info, warn};

use crate::{HostError, Link, Place, Stopped};

/// A device the app keeps (see the module): started by the app's closure
/// once its place is there, and again when it ended by itself or its
/// interface holds another address.
pub struct Kept(Keeper<Link>);

/// Where a kept device is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Its place is not there yet (an interface with no IPv4 address, an
    /// address no interface holds), or it is about to start.
    Waiting,
    /// Running.
    Running,
    /// Its last start failed; it is tried again after a pause.
    Retrying,
}

/// A kept device's state, for the app's status line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptState {
    pub phase: Phase,
    /// The device's successful starts so far (1 after the first).
    pub starts: u64,
    /// The last failed start (`setup: ...` or `run: ...`) or the last end
    /// by itself (`the device ended: ...`), kept after a later success.
    pub last_error: Option<String>,
    /// The keeper's looks at the place so far (waiting and watching): a
    /// count that rises shows the keeper alive.
    pub looks: u64,
}

impl Kept {
    /// Keeps the device `start` starts on `place` (the app's own form:
    /// [`Link::start`], [`Link::start_tx_pulling`], ...): returns at once,
    /// and a thread of its own waits for the place, starts the device and
    /// starts it again when needed (see the module). `start` is called on
    /// that thread, never two at once; it builds the processor anew for each
    /// start. Only a thread that cannot be spawned is an error.
    pub fn spawn(
        place: Place,
        start: impl FnMut(&Place) -> Result<Link, HostError> + Send + 'static,
    ) -> Result<Kept, HostError> {
        Keeper::spawn(place, Box::new(look_up), start, PERIODS)
            .map(Kept)
            .map_err(|e| HostError::Run(format!("the kept device's thread: {e}")))
    }

    /// `f` on the running device (its status, its RX channels), `None`
    /// while there is none. The keeper waits while `f` runs: answer at once,
    /// and never call this `Kept`'s methods from `f` (they wait for it).
    pub fn with<R>(&self, f: impl FnOnce(&Link) -> R) -> Option<R> {
        self.0.with(f)
    }

    /// The device's phase, its starts and its last error.
    pub fn state(&self) -> KeptState {
        self.0.state()
    }

    /// TEST ONLY: the running device ends as if by itself, so the keeper
    /// starts it again at its next look (at most 2 s). Nothing without one.
    pub fn end_device(&self) {
        self.0.end_device();
    }

    /// Ends a wait at once, stops the running device and its keeper:
    /// the device's stop, `None` when none was running.
    pub fn stop(self) -> Option<Stopped> {
        self.0.stop()
    }
}

/// The place looked up once: a test run's loopback place as it serves it
/// (#366), else [`dstack::daemon::find_interface`] on the box's interfaces.
fn look_up(place: &Place) -> Result<Option<IfAddr>, String> {
    if let Some(lo) = dstack::host::test_run::TestRun::from_env().loopback(place) {
        return Ok(Some(lo));
    }
    let addrs = dstack::host::interfaces().map_err(|e| format!("the box's interfaces: {e}"))?;
    dstack::daemon::find_interface(place, &addrs)
}

/// A device a [`Keeper`] keeps ([`Link`]; a fake in the tests).
pub(crate) trait Device: Send + 'static {
    fn ended(&self) -> Option<String>;
    fn stop(self) -> Stopped;
}

impl Device for Link {
    fn ended(&self) -> Option<String> {
        Link::ended(self)
    }
    fn stop(self) -> Stopped {
        Link::stop(self)
    }
}

/// A keeper's periods.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Periods {
    /// Between two looks while the place is not there.
    pub wait: Duration,
    /// Between two looks while the device runs.
    pub watch: Duration,
    /// After a failed start.
    pub retry: Duration,
}

/// The production periods: the start waits' 1 s look (`PLACE_RETRY`), the
/// interface watches' 2 s (`membership::EVERY`).
pub(crate) const PERIODS: Periods = Periods {
    wait: Duration::from_secs(1),
    watch: Duration::from_secs(2),
    retry: Duration::from_secs(5),
};

/// How often a repeating line is logged again.
const LOG_EVERY: Duration = Duration::from_secs(60);

/// One look at the place: `None` while it is not there.
pub(crate) type Look = Box<dyn FnMut(&Place) -> Result<Option<IfAddr>, String> + Send>;

/// What the keeper and the app share.
struct Shared<D> {
    /// The device and its state under ONE lock: an app that sees the
    /// device sees it running, and no two locks can be taken in two orders.
    inner: Mutex<Inner<D>>,
    stop: Mutex<bool>,
    woken: Condvar,
}

/// The running device and the state.
struct Inner<D> {
    device: Option<D>,
    state: KeptState,
    /// A test ended the running device ([`Kept::end_device`]).
    ended: bool,
}

impl<D: Device> Inner<D> {
    /// Why the running device ended, if it did.
    fn why_ended(&self) -> Option<String> {
        let device = self.device.as_ref()?;
        match self.ended {
            true => Some("a test ended it".to_string()),
            false => device.ended(),
        }
    }
}

impl<D> Shared<D> {
    fn inner(&self) -> MutexGuard<'_, Inner<D>> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    /// The app's stop was asked.
    fn stopped(&self) -> bool {
        *self
            .stop
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    /// One more look at the place.
    fn looked(&self) {
        self.inner().state.looks += 1;
    }
    /// Sleeps `d` or until the stop: true when stopped.
    fn nap(&self, d: Duration) -> bool {
        let stop = self
            .stop
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (stop, _) = self
            .woken
            .wait_timeout_while(stop, d, |stopped| !*stopped)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *stop
    }
}

/// The keeper of a [`Device`] (see the module; [`Kept`] is its [`Link`]
/// form).
pub(crate) struct Keeper<D: Device> {
    shared: Arc<Shared<D>>,
    thread: Option<JoinHandle<Option<Stopped>>>,
}

impl<D: Device> Keeper<D> {
    pub(crate) fn spawn(
        place: Place,
        look: Look,
        start: impl FnMut(&Place) -> Result<D, HostError> + Send + 'static,
        periods: Periods,
    ) -> io::Result<Keeper<D>> {
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                device: None,
                state: KeptState {
                    phase: Phase::Waiting,
                    starts: 0,
                    last_error: None,
                    looks: 0,
                },
                ended: false,
            }),
            stop: Mutex::new(false),
            woken: Condvar::new(),
        });
        let run = Run {
            place,
            look,
            start,
            periods,
            shared: Arc::clone(&shared),
        };
        // The keeper logs to the subscriber of the thread that spawned it
        // (an app's scoped one too), as a call on that thread would.
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let thread = std::thread::Builder::new()
            .name("dlink-kept".into())
            .spawn(move || tracing::dispatcher::with_default(&dispatch, || run.run()))?;
        Ok(Keeper {
            shared,
            thread: Some(thread),
        })
    }

    pub(crate) fn with<R>(&self, f: impl FnOnce(&D) -> R) -> Option<R> {
        self.shared.inner().device.as_ref().map(f)
    }

    fn end_device(&self) {
        let mut inner = self.shared.inner();
        inner.ended = inner.device.is_some();
    }

    pub(crate) fn state(&self) -> KeptState {
        self.shared.inner().state.clone()
    }

    pub(crate) fn stop(mut self) -> Option<Stopped> {
        self.end()
    }

    /// Asks the stop and joins the keeper: the device's stop.
    fn end(&mut self) -> Option<Stopped> {
        *self
            .shared
            .stop
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.shared.woken.notify_all();
        let thread = self.thread.take()?;
        match thread.join() {
            Ok(stopped) => stopped,
            Err(_) => {
                warn!("dlink kept: the keeper's thread panicked");
                None
            }
        }
    }
}

impl<D: Device> Drop for Keeper<D> {
    /// A keeper dropped without its stop still stops its device.
    fn drop(&mut self) {
        drop(self.end());
    }
}

/// Why a running device's watch ended.
enum Watched {
    /// The app's stop.
    Stop,
    /// The device must start again; the error to keep, if any.
    Again(Option<String>),
}

/// The keeper's thread.
struct Run<D, S> {
    place: Place,
    look: Look,
    start: S,
    periods: Periods,
    shared: Arc<Shared<D>>,
}

impl<D: Device, S: FnMut(&Place) -> Result<D, HostError>> Run<D, S> {
    fn run(mut self) -> Option<Stopped> {
        let mut failures: u32 = 0;
        loop {
            let Some(at) = self.wait_for_place() else {
                info!("dlink kept: stopped while waiting for the device's place");
                return None;
            };
            if self.shared.stopped() {
                info!("dlink kept: stopped before the device's start");
                return None;
            }
            // A start that panics is a failed start, tried again: the
            // keeper never dies with the app's closure.
            let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (self.start)(&self.place)
            }));
            let device = match started {
                Ok(Ok(device)) => device,
                Ok(Err(_)) | Err(_) => {
                    let why = match started {
                        Ok(Err(HostError::Setup(m))) => format!("setup: {m}"),
                        Ok(Err(HostError::Run(m))) => format!("run: {m}"),
                        _ => "the start panicked".to_string(),
                    };
                    if failures.is_multiple_of(per_minute(self.periods.retry)) {
                        warn!(
                            failures = failures + 1,
                            error = %why,
                            retry_s = self.periods.retry.as_secs_f64(),
                            "dlink kept: the device did not start; it is tried again"
                        );
                    }
                    failures = failures.saturating_add(1);
                    self.set(Phase::Retrying, |s| s.last_error = Some(why));
                    if self.shared.nap(self.periods.retry) {
                        info!("dlink kept: stopped while a failed start waited to be tried again");
                        return None;
                    }
                    continue;
                }
            };
            // The app's stop came while the start ran (a start takes a
            // while: sockets, the state file, mDNS): the new device stops at
            // once, never left running past the stop.
            if self.shared.stopped() {
                let stopped = device.stop();
                info!(
                    ?stopped,
                    "dlink kept: the device stopped (the app's stop came during its start)"
                );
                return Some(stopped);
            }
            let starts = {
                let mut i = self.shared.inner();
                i.device = Some(device);
                i.ended = false;
                i.state.phase = Phase::Running;
                i.state.starts += 1;
                i.state.starts
            };
            info!(
                starts,
                failed_tries = failures,
                "dlink kept: the device runs"
            );
            failures = 0;
            let watched = self.watch(at);
            let device = {
                let mut i = self.shared.inner();
                i.state.phase = Phase::Waiting;
                i.device.take()
            };
            let stopped = device.map(Device::stop);
            match watched {
                Watched::Stop => {
                    info!(?stopped, "dlink kept: the device stopped (the app's stop)");
                    return stopped;
                }
                Watched::Again(error) => {
                    info!(
                        ?stopped,
                        "dlink kept: the old device stopped; the device starts again"
                    );
                    self.set(Phase::Waiting, |s| {
                        if error.is_some() {
                            s.last_error = error;
                        }
                    });
                }
            }
        }
    }

    /// The place once it is there, `None` on the app's stop. Logged at
    /// the wait's start, once a minute and when the place is there
    /// ([`wait_note`]).
    fn wait_for_place(&mut self) -> Option<IfAddr> {
        let every = per_minute(self.periods.wait);
        let mut looks: u32 = 0;
        loop {
            let looked = (self.look)(&self.place);
            self.shared.looked();
            match (wait_note(looks, every, &looked), &looked) {
                (WaitNote::There, _) => {
                    info!(looks, "dlink kept: the device's place is there now");
                }
                (WaitNote::Waiting, _) => info!(
                    looks,
                    "dlink kept: waiting for the device's place (an interface with its \
                     IPv4 address, or the address on an interface)"
                ),
                (WaitNote::Unread, Err(e)) => {
                    warn!(looks, error = %e, "dlink kept: the device's place cannot be looked up");
                }
                _ => {}
            }
            if let Ok(Some(at)) = looked {
                return Some(at);
            }
            looks = looks.saturating_add(1);
            if self.shared.nap(self.periods.wait) {
                return None;
            }
        }
    }

    /// Watches the running device on `at`: [`Watched::Stop`] on the app's
    /// stop, [`Watched::Again`] when it ended by itself or its interface
    /// holds another address ([`Seen::look`]).
    fn watch(&mut self, at: IfAddr) -> Watched {
        let mut seen = Seen::default();
        loop {
            if self.shared.nap(self.periods.watch) {
                return Watched::Stop;
            }
            let ended = self.shared.inner().why_ended();
            if let Some(why) = ended {
                warn!(why = %why, "dlink kept: the device ended by itself; it starts again");
                return Watched::Again(Some(format!("the device ended: {why}")));
            }
            let looked = (self.look)(&self.place);
            self.shared.looked();
            let (read, place) = seen.look(&looked, at.ip);
            match (read, &looked) {
                (Some(ReadNote::Unread), Err(e)) => {
                    warn!(error = %e, "dlink kept: the device's place cannot be looked up");
                }
                (Some(ReadNote::ReadAgain), _) => {
                    info!("dlink kept: the device's place is read again");
                }
                _ => {}
            }
            match place {
                PlaceNote::Moved => {
                    info!(
                        "dlink kept: the device's interface holds another IPv4 address now; \
                         the device starts again on it"
                    );
                    return Watched::Again(None);
                }
                PlaceNote::Back => {
                    info!("dlink kept: the device's address is back; the device kept running");
                }
                PlaceNote::Gone => info!(
                    "dlink kept: the device's address is gone; the device keeps running \
                     and follows it when it comes back"
                ),
                PlaceNote::Same => {}
            }
        }
    }

    fn set(&self, phase: Phase, f: impl FnOnce(&mut KeptState)) {
        let mut i = self.shared.inner();
        i.state.phase = phase;
        f(&mut i.state);
    }
}

/// What one look of the wait logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitNote {
    /// The place is there after at least one look that missed it.
    There,
    /// Not there: the wait's first look, and once every `every` looks.
    Waiting,
    /// The list could not be read: as often as [`WaitNote::Waiting`].
    Unread,
    /// Nothing to log.
    Quiet,
}

/// The note of the wait's look number `looks` (from 0) that found
/// `looked`, a line repeated once every `every` looks.
fn wait_note<T, E>(looks: u32, every: u32, looked: &Result<Option<T>, E>) -> WaitNote {
    let due = looks.is_multiple_of(every);
    match looked {
        Ok(Some(_)) if looks > 0 => WaitNote::There,
        Ok(None) if due => WaitNote::Waiting,
        Err(_) if due => WaitNote::Unread,
        _ => WaitNote::Quiet,
    }
}

/// What a running device's watch has seen of its place.
#[derive(Debug, Default)]
struct Seen {
    /// The last look found no address.
    gone: bool,
    /// The last look could not read the list.
    unread: bool,
}

/// A watch look's note on reading the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadNote {
    /// The first look that could not read it.
    Unread,
    /// The first look that read it after one that could not.
    ReadAgain,
}

/// A watch look's note on the place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlaceNote {
    /// Another address: the device starts again.
    Moved,
    /// The address is gone (first look without it).
    Gone,
    /// The same address after looks without it.
    Back,
    /// Nothing new (also a list not read).
    Same,
}

impl Seen {
    /// One look's notes, `at` the address the device runs on; each note
    /// once per change, never every look.
    fn look<E>(
        &mut self,
        looked: &Result<Option<IfAddr>, E>,
        at: std::net::Ipv4Addr,
    ) -> (Option<ReadNote>, PlaceNote) {
        let read = match (looked.is_err(), self.unread) {
            (true, false) => Some(ReadNote::Unread),
            (false, true) => Some(ReadNote::ReadAgain),
            _ => None,
        };
        self.unread = looked.is_err();
        let place = match looked {
            Ok(Some(now)) if now.ip != at => PlaceNote::Moved,
            Ok(Some(_)) if self.gone => {
                self.gone = false;
                PlaceNote::Back
            }
            Ok(None) if !self.gone => {
                self.gone = true;
                PlaceNote::Gone
            }
            _ => PlaceNote::Same,
        };
        (read, place)
    }
}

/// Every how many repeats of `period` a line is logged again: once a
/// minute, at least every repeat.
fn per_minute(period: Duration) -> u32 {
    let n = LOG_EVERY.as_nanos() / period.as_nanos().max(1);
    u32::try_from(n).unwrap_or(u32::MAX).max(1)
}

#[cfg(test)]
mod tests;
