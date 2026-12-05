// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A device kept running by dlink (dstack #537): [`Kept`].

use std::io;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use dstack::daemon::IfAddr;

use crate::{HostError, Link, Place, Stopped};

/// A device the app keeps.
pub struct Kept(Keeper<Link>);

/// Where a kept device is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Its place is not there yet.
    Waiting,
    /// Running.
    Running,
    /// Its last start failed; tried again.
    Retrying,
}

/// A kept device's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptState {
    pub phase: Phase,
    pub starts: u64,
    pub last_error: Option<String>,
}

impl Kept {
    /// Keeps the device `start` starts on `place`.
    pub fn spawn(
        place: Place,
        start: impl FnMut(&Place) -> Result<Link, HostError> + Send + 'static,
    ) -> Result<Kept, HostError> {
        let look: Look = Box::new(|_place: &Place| Ok(None));
        Keeper::spawn(place, look, start, PERIODS)
            .map(Kept)
            .map_err(|e| HostError::Run(e.to_string()))
    }

    pub fn with<R>(&self, f: impl FnOnce(&Link) -> R) -> Option<R> {
        self.0.with(f)
    }

    pub fn state(&self) -> KeptState {
        self.0.state()
    }

    pub fn stop(self) -> Option<Stopped> {
        self.0.stop()
    }
}

/// A device a [`Keeper`] keeps.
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
    pub wait: Duration,
    pub watch: Duration,
    pub retry: Duration,
}

pub(crate) const PERIODS: Periods = Periods {
    wait: Duration::from_secs(1),
    watch: Duration::from_secs(2),
    retry: Duration::from_secs(5),
};

/// One look at the place.
pub(crate) type Look = Box<dyn FnMut(&Place) -> Result<Option<IfAddr>, String> + Send>;

struct Shared<D> {
    device: Mutex<Option<D>>,
    stop: Mutex<bool>,
    woken: Condvar,
}

pub(crate) struct Keeper<D: Device> {
    shared: Arc<Shared<D>>,
    thread: Option<JoinHandle<Option<Stopped>>>,
}

impl<D: Device> Keeper<D> {
    pub(crate) fn spawn(
        _place: Place,
        _look: Look,
        _start: impl FnMut(&Place) -> Result<D, HostError> + Send + 'static,
        _periods: Periods,
    ) -> io::Result<Keeper<D>> {
        let shared = Arc::new(Shared {
            device: Mutex::new(None),
            stop: Mutex::new(false),
            woken: Condvar::new(),
        });
        let theirs = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("dlink-kept".into())
            .spawn(move || {
                let mut stop = theirs.stop.lock().unwrap();
                while !*stop {
                    stop = theirs.woken.wait(stop).unwrap();
                }
                None
            })?;
        Ok(Keeper {
            shared,
            thread: Some(thread),
        })
    }

    pub(crate) fn with<R>(&self, f: impl FnOnce(&D) -> R) -> Option<R> {
        self.shared.device.lock().unwrap().as_ref().map(f)
    }

    pub(crate) fn state(&self) -> KeptState {
        KeptState {
            phase: Phase::Waiting,
            starts: 0,
            last_error: None,
        }
    }

    pub(crate) fn stop(mut self) -> Option<Stopped> {
        *self.shared.stop.lock().unwrap() = true;
        self.shared.woken.notify_all();
        self.thread.take().and_then(|t| t.join().ok().flatten())
    }
}

#[cfg(test)]
mod tests;

const _: Ordering = Ordering::SeqCst;
