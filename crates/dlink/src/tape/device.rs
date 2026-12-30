// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! A kept device whose sound goes on a tape ([`Taped`]).

use std::sync::{Arc, Mutex, Weak};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dstack::media::rx::RxShared;
use dstack_resample::ConvertError;

use super::counts::{self, Counts, Sent, Tally};
use super::head::Head;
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
/// [`crate::tape`]), and whose two TX channels, if it has them, come from
/// another one. It starts again by itself, also when its network comes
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
    /// What could not be sent.
    sent: Mutex<Sent>,
}

struct Deck {
    pull: RxPull,
    rx: Arc<RxShared>,
    stylus: Stylus,
    /// The way out and the app's tape, on a device that also sends.
    out: Option<(Head, Arc<Tape>)>,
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

    /// Lays down what the app wrote, by the clock `wall`.
    fn send(&mut self, wall: impl FnMut() -> i64, sent: &mut Sent) {
        if let Some((head, tape)) = &mut self.out {
            head.turn(tape, self.pull.clocks(wall), sent);
        }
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
        Self::begin(config, place, tape, None, source)
    }

    /// [`Taped::start`] for a device that also sends (dstack #728): exactly
    /// two RX and two TX channels (left, right). What it hears goes on
    /// `rx`; what the app writes on `tx` is sent, each sample at its place
    /// ([`crate::tape`]). What was not in time is in [`Taped::sent`].
    pub fn start_both(
        config: Config,
        place: Place,
        rx: Arc<Tape>,
        tx: Arc<Tape>,
    ) -> Result<Self, HostError> {
        let clock = config.clock(Clock::Linked);
        Self::start_both_on(config, place, rx, tx, clock)
    }

    /// [`Taped::start_both`] on the clock `source` (as [`Link::start_on`]).
    pub fn start_both_on(
        config: Config,
        place: Place,
        rx: Arc<Tape>,
        tx: Arc<Tape>,
        source: Clock,
    ) -> Result<Self, HostError> {
        // The tape's thread converts, so the device has nothing to.
        let rate = config.device_rate();
        Self::begin(config.sample_rate(rate), place, rx, Some(tx), source)
    }

    fn begin(
        config: Config,
        place: Place,
        tape: Arc<Tape>,
        app: Option<Arc<Tape>>,
        source: Clock,
    ) -> Result<Self, HostError> {
        let sends = if app.is_some() { 2 } else { 0 };
        if (config.rx.len(), config.tx.len()) != (2, sends) {
            return Err(HostError::Setup(format!(
                "this taped device has 2 RX channels and {sends} TX channels, not {} and {}",
                config.rx.len(),
                config.tx.len()
            )));
        }
        let device = config
            .device()
            .map_err(|problems| HostError::Setup(problems.join("; ")))?;
        let rate = config.device_rate();
        let refused = |why: ConvertError| HostError::Setup(why.to_string());
        let stylus = move || Stylus::new(rate).map_err(refused);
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
                tx: (0..sends).collect(),
            };
            let fifo = Arc::clone(stylus.fifo());
            let (link, pull, out) = match &app {
                None => {
                    let (link, pull) =
                        Link::start_pulling_on(&config, place, map, Idle, fifo, source)?;
                    (link, pull, None)
                }
                Some(app) => {
                    let (head, lane) = Head::new(&device).map_err(refused)?;
                    let runs = lane.device();
                    let (link, pull) = Link::start_pulling_with_tx_on(
                        &config, place, map, Idle, fifo, lane, source,
                    )?;
                    // It is new with every start.
                    let _ = runs.set(Arc::clone(&link.media().rx));
                    (link, pull, Some((head, Arc::clone(app))))
                }
            };
            let rx = Arc::clone(&link.media().rx);
            starts += 1;
            *held(&decks.deck) = Some(Deck {
                pull,
                rx,
                stylus,
                out,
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

    /// What a device that also sends ([`Taped::start_both`]) sent as
    /// silence, and its jumps, since it was made.
    pub fn sent(&self) -> Sent {
        *held(&self.shared.0.sent)
    }

    /// Whether a receiver takes the device's sound now, in a flow of its
    /// own: who hears a multicast flow, the sender does not know.
    pub fn taken(&self) -> bool {
        let takes = |link: &Link| !link.media().tx.receiver_flows().is_empty();
        self.kept.with(takes).unwrap_or(false)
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
            deck.send(unix_ns, &mut held(&shared.sent));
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
