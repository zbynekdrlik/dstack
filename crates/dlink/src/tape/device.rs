// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A kept device whose sound goes on a tape ([`Taped`]).

use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dstack::media::rx::RxShared;

use super::counts::{self, Counts, Tally};
use super::stylus::Stylus;
use super::{Tape, held};
use crate::bridge::{Idle, RxPull};
use crate::{Clock, Config, HostError, Kept, Link, Map, Place, Stopped};

/// How often the sound is taken from the device. A thread held up takes all
/// that waits the next time, up to 32,768 samples of the network.
const TURN: Duration = Duration::from_millis(5);
/// How often the counts are looked at.
const LOOK: Duration = Duration::from_millis(100);

/// A Dante device whose two RX channels go on a [`Tape`] by their time (see
/// [`crate::tape`]). It starts again by itself, also when its network comes
/// only later ([`Kept`]). Dropped, it stops.
pub struct Taped {
    // In this order: the device stops, and then the thread lets go of it.
    kept: Kept,
    shared: Cleared,
}

/// [`Shared`] in the app's hand. Dropped, it waits for the thread's turn
/// and takes the deck away, so the ports are free and nothing is written any
/// more.
struct Cleared(Arc<Shared>);

impl Drop for Cleared {
    fn drop(&mut self) {
        *held(&self.0.deck) = None;
    }
}

/// What the device's start, the thread and the app share.
#[derive(Default)]
struct Shared {
    /// What takes the sound out of the device, while there is one.
    deck: Mutex<Option<Deck>>,
    /// The counts as of the last look, and whether the sound comes.
    told: Mutex<(Counts, bool)>,
}

struct Deck {
    pull: RxPull,
    rx: Arc<RxShared>,
    stylus: Stylus,
    /// Which start of the device it is of.
    start: u64,
}

impl Deck {
    /// Takes what came to the tape, by the clock `wall`. Whether the sound
    /// jumped.
    fn turn(&mut self, tape: &Tape, wall: impl FnMut() -> i64) -> bool {
        self.pull.pull();
        let Some(heard) = self.pull.heard_at(wall) else {
            self.stylus.skip();
            return false;
        };
        self.stylus.write(tape, heard, self.pull.latency())
    }
}

impl Taped {
    /// The device `config` says, with exactly two RX channels (left, right)
    /// and no TX channel, on `place`; its sound goes on `tape`. Set
    /// [`Config::network_rate`], the rate the device runs at; the tape has
    /// 48 kHz whatever [`Config::sample_rate`] says.
    ///
    /// It returns at once. An error is a config no device can start with.
    pub fn start(config: Config, place: Place, tape: Arc<Tape>) -> Result<Self, HostError> {
        let clock = config.clock(Clock::Linked);
        Self::start_on(config, place, tape, clock)
    }

    /// [`Taped::start`] on the clock `source` (as [`Link::start_on`]).
    pub fn start_on(
        config: Config,
        place: Place,
        tape: Arc<Tape>,
        source: Clock,
    ) -> Result<Self, HostError> {
        if (config.rx.len(), config.tx.len()) != (2, 0) {
            return Err(HostError::Setup(format!(
                "a taped device has 2 RX channels and no TX channel, not {} and {}",
                config.rx.len(),
                config.tx.len()
            )));
        }
        config
            .device()
            .map_err(|problems| HostError::Setup(problems.join("; ")))?;
        let rate = config.device_rate();
        let stylus = move || Stylus::new(rate).map_err(|why| HostError::Setup(why.to_string()));
        stylus()?;
        let shared = Arc::<Shared>::default();
        thread::Builder::new()
            .name("dlink-tape".into())
            .spawn({
                let shared = Arc::downgrade(&shared);
                // The spawner's subscriber, as `Kept`'s own thread.
                let lines = tracing::dispatcher::get_default(Clone::clone);
                move || {
                    tracing::dispatcher::with_default(&lines, || record(&shared, &tape, rate));
                }
            })
            .map_err(|why| HostError::Run(format!("the tape's thread: {why}")))?;
        let decks = Arc::clone(&shared);
        let mut starts = 0;
        let kept = Kept::spawn(place, move |place| {
            // The one before may still hold the ports.
            *held(&decks.deck) = None;
            let stylus = stylus()?;
            let map = Map {
                rx: vec![0, 1],
                tx: Vec::new(),
            };
            let fifo = Arc::clone(stylus.fifo());
            let (link, pull) = Link::start_pulling_on(&config, place, map, Idle, fifo, source)?;
            let rx = Arc::clone(&link.media().rx);
            starts += 1;
            *held(&decks.deck) = Some(Deck {
                pull,
                rx,
                stylus,
                start: starts,
            });
            Ok(link)
        })?;
        let shared = Cleared(shared);
        Ok(Self { kept, shared })
    }

    /// Whether sound comes on both channels: `false` once one of them has
    /// brought nothing for two seconds.
    pub fn comes(&self) -> bool {
        held(&self.shared.0.told).1
    }

    /// The counts since this device was made, at most 0.1 s old.
    pub fn counts(&self) -> Counts {
        held(&self.shared.0.told).0
    }

    /// The device: its state, and itself while it runs ([`Kept::with`]).
    pub fn kept(&self) -> &Kept {
        &self.kept
    }

    /// Stops the device ([`Kept::stop`]). Afterwards its ports are free
    /// and the tape keeps what is on it.
    pub fn stop(self) -> Option<Stopped> {
        let Self { kept, shared } = self;
        let stopped = kept.stop();
        drop(shared);
        stopped
    }
}

/// Takes the sound from the device to the tape until nobody has the
/// [`Taped`] any more.
fn record(shared: &Weak<Shared>, tape: &Tape, rate: u32) {
    let mut tally = Tally::default();
    let mut jumps = 0;
    let mut looked: Option<Instant> = None;
    let mut start = 0;
    while let Some(shared) = shared.upgrade() {
        let mut deck = held(&shared.deck);
        if let Some(deck) = &mut *deck {
            jumps += u64::from(deck.turn(tape, unix_ns));
        }
        let now = Instant::now();
        if let Some(deck) = deck.as_ref().filter(|deck| deck.start != start) {
            // Also when it came between two looks.
            start = deck.start;
            tally.look(None, rate, now);
        }
        if looked.is_none_or(|then| now.duration_since(then) >= LOOK) {
            looked = Some(now);
            let device = deck.as_ref().map(|deck| counts::of(&deck.rx));
            let (counts, comes) = tally.look(device, rate, now);
            *held(&shared.told) = (Counts { jumps, ..counts }, comes);
        }
        drop(deck);
        drop(shared);
        thread::sleep(TURN);
    }
}

/// The computer's clock, ns since 1970.
fn unix_ns() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(since) => since.as_nanos() as i64,
        Err(before) => -(before.duration().as_nanos() as i64),
    }
}

#[cfg(test)]
mod tests;
