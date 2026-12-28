// SPDX-License-Identifier: MIT OR Apache-2.0

//! A running dlisten: the dlink device, the FIFO, the output and its
//! choice (thin glue, run by hand: it needs a sound card and the network).
//! `main.rs` drives it. Its decisions are the library's, each tested: the
//! output's choice ([`outputs::choose`]), the settings ([`settings`]), the
//! status and the app command ([`status`]).
//!
//! A run with `--output` plays on that output only ([`follow`], dstack
//! #506): while none matches it plays nothing and waits (a WARN, then a
//! line a minute), and it opens the output when a read of the list finds
//! it; it never falls back to another output.
//!
//! dtray shows it: the app status carries the outputs, and dtray's Output
//! menu sends `app output <n>`. The command hook runs on the device's
//! control task, so it only checks the number and hands it to the main
//! thread ([`Session::start`]'s receiver), which owns the output stream
//! (cpal's stream stays on the thread that made it).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use cpal::traits::DeviceTrait;
use dlink::bridge::pull::{IdleWatch, PullStats};
use dlink::bridge::{AppBuffer, SharedPull};
use dlink::{Block, Link, Map, Process};
use dlisten::cli::{self, Options};
use dlisten::fifo::Fifo;
use dlisten::follow::{self, Line, MissingLog, Step, Want};
use dlisten::outputs::{self, Choice, Fallback, Output};
use dlisten::player::{Player, Stats, fifo_for};
use dlisten::settings::{self, Settings};
use dlisten::status::{self, AppView, Snapshot};
use dstack_endpoint::host;

use crate::audio;

/// The state file of a run: `--state`, else the user's state folder.
pub fn state_of(o: &Options, name: &str) -> PathBuf {
    o.state.clone().unwrap_or_else(|| {
        cli::state_path(
            cfg!(windows),
            name,
            std::env::var_os("LOCALAPPDATA"),
            std::env::var_os("XDG_STATE_HOME"),
            std::env::var_os("HOME"),
            std::env::temp_dir(),
        )
    })
}

/// The device name of a run: `--name`, else `<host>-dlisten`.
pub fn name_of(o: &Options) -> String {
    o.name
        .clone()
        .unwrap_or_else(|| cli::default_name(&host::host_name()))
}

/// The device's processor: the pump has nothing to do for dlisten, whose
/// output callback pulls the RX channels itself ([`dlink::bridge::RxPull`], dstack #307).
struct Idle;

impl Process for Idle {
    fn process(&mut self, _block: &mut Block<'_>) {}
}

/// A running dlisten (module doc).
pub struct Session {
    link: Link,
    fifo: Arc<Fifo>,
    /// The RX pull (dstack #307): the playing output's callback calls it
    /// before each read of the FIFO. Shared so the next stream of an output
    /// switch takes it over; a callback only tries the lock, so the old
    /// stream's last callback beside the new one's skips a pull, never
    /// waits ([`SharedPull`]).
    pull: Arc<SharedPull>,
    /// The pull's counts, and the main thread's watch over them
    /// ([`Session::keep_pulled`]).
    pull_stats: Arc<PullStats>,
    watch: IdleWatch,
    /// Which counter rose when (dstack #600, [`dlisten::trouble`]), and
    /// the clock its looks are timed on.
    trouble: dlisten::trouble::Watch,
    started: Instant,
    stats: Arc<Stats>,
    rate: u32,
    /// The app buffer the players keep (dstack #247).
    buffer: AppBuffer,
    /// `--mono` ([`dlisten::map::source_mono`]).
    mono: bool,
    devices: Vec<cpal::Device>,
    outputs: Vec<Output>,
    /// What the run plays on (`--output`, [`follow::Want`]).
    want: Want,
    /// The command line's `--output` text, kept after a choice in dtray
    /// named the run after another output (dstack #507: its status says
    /// so, dtray warns).
    pinned: Option<String>,
    /// The output in use: `None` while a named run waits for its output
    /// (dstack #506). A free run keeps the last one played here even while
    /// no output is left (`waiting`).
    current: Option<usize>,
    playing: Option<audio::Playing>,
    /// What the app status's thread and the command hook show.
    shown: Arc<Mutex<Shown>>,
    settings_file: PathBuf,
    /// The output must be opened again (its format changed, or the
    /// default took over) and the last try failed: tried each refresh.
    replay: bool,
    /// A free run: no output is left (logged once until one comes back).
    waiting: bool,
    /// A named run with no output that matches: since when, and its log
    /// (a WARN, then a line a minute).
    missing: Option<(Instant, MissingLog)>,
    /// A stream reported an error ([`audio::open`]): opened again at the
    /// next refresh.
    failed: Arc<AtomicBool>,
    /// The contract API's own look (dstack #602): the underruns and the
    /// samples written at its last reading (dtray's hook keeps its own).
    api_seen: u64,
    api_written: Vec<u64>,
}

/// The outputs' names, the one playing and the `--output` text waited for,
/// for the app status's thread and the command hook.
#[derive(Default)]
struct Shown {
    names: Vec<String>,
    current: Option<usize>,
    waiting_for: Option<String>,
    unopened: bool,
    pinned: Option<String>,
}

/// What the main thread is asked.
pub enum Event {
    /// Ctrl+C.
    Stop,
    /// dtray's Output menu: play on output `n`.
    Output(usize),
    /// The contract API (dstack #602): switch on (`true`) or off, asked
    /// by `caller`; the outcome goes back on `reply`. Applied only when
    /// `ticket` is taken up (the API gave up otherwise).
    State {
        on: bool,
        caller: String,
        ticket: dlisten::contract::Ticket,
        reply: Sender<Result<(), String>>,
    },
    /// The contract API: play on the output named `output` (a config's),
    /// found in the live list.
    Config {
        output: String,
        caller: String,
        ticket: dlisten::contract::Ticket,
        reply: Sender<Result<(), String>>,
    },
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Session {
    /// Picks the output (`--output`, the saved one, the default), starts
    /// the device and plays; a named output that is not there is waited
    /// for, the device running (dstack #506). dtray's output choices come
    /// to `events`.
    pub fn start(o: &Options, events: Sender<Event>) -> Result<Session, String> {
        let name = name_of(o);
        let state = state_of(o, &name);
        if let Some(dir) = state.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("the state folder {}: {e}", dir.display()))?;
        }
        let settings_file = settings::path_for(&state);
        let saved = settings::load(&settings_file).unwrap_or_else(|e| {
            tracing::warn!("dlisten: {e}; starting without it");
            Settings::default()
        });
        let want = Want::of(o.output.as_deref());
        // At logon Windows' audio may not be up yet (dstack #661). A named
        // run starts without its output and waits for it itself (#506). A
        // run with the contract API must answer it meanwhile, and the main
        // loop starts it again (#713): its start fails at once.
        let (devices, outputs) = if want == Want::Free && o.api.is_none() {
            let choice = Choice {
                wanted: None,
                saved: saved.output.as_deref(),
                fallback: Fallback::Default,
            };
            outputs::await_choice("dlisten", &choice, audio::outputs, std::thread::sleep)
        } else {
            audio::outputs()?
        };
        let (current, note) = follow::start(&outputs, &want, saved.output.as_deref())?;
        if let Some(note) = note {
            tracing::warn!("dlisten: {note}");
        }
        let place = match &o.place {
            Some(p) => p.clone(),
            None => {
                let p = if o.api.is_some() {
                    dlink::default_route_place_now().map_err(|e| e.to_string())?
                } else {
                    host::routed_ipv4()?
                };
                tracing::info!(
                    place = ?p,
                    "dlisten: no --ip or --iface, so the default route's address (name the Dante NIC with --ip)"
                );
                p
            }
        };
        // The FIFO the output callback fills from the RX rings, at the
        // device's rate (dstack #307).
        let rate = cli::link_config(o, &name, state.clone()).device_rate();
        let fifo = Arc::new(fifo_for(o.channels, rate));
        // The app buffer (dstack #247): the output's WASAPI period and one
        // pump block, or `--app-buffer-ms`, as the device logs it.
        let buffer = cli::link_config(o, &name, state.clone())
            .bridge_buffer()
            .ok_or_else(|| "dlisten: the device config states no app buffer".to_string())?;
        let free = with_free_ports(o, &place, &state)
            .map_err(|e| format!("the Dante device {name} did not start: {e}"))?;
        // The place is there now (`with_free_ports` waited for it, dstack
        // #225), so `Link::start`, which fails at once on a place not
        // there (#230), takes it.
        // The output callback pulls the RX channels (dstack #307): it drains
        // the flow sockets and reads the rings by position itself, so a late
        // pump cannot empty the FIFO. While no output plays nothing drains:
        // the flow reads silent and is asked again once one plays
        // (`Link::start_pulling`).
        let (link, pull) = Link::start_pulling(
            &cli::link_config(&free, &name, state.clone()),
            &place,
            Map {
                rx: (0..o.channels).collect(),
                tx: vec![],
            },
            Idle,
            Arc::clone(&fifo),
        )
        .map_err(|e| format!("the Dante device {name} did not start: {e}"))?;
        tracing::info!(name, state = %state.display(), "dlisten: the Dante device runs");
        let mut session = Session {
            link,
            fifo,
            pull_stats: pull.stats(),
            pull: Arc::new(SharedPull::new(pull)),
            watch: IdleWatch::default(),
            trouble: dlisten::trouble::Watch::new(dlisten::trouble::Counts::default()),
            started: Instant::now(),
            stats: Arc::default(),
            rate,
            buffer,
            mono: o.mono,
            devices,
            outputs,
            want,
            pinned: o.output.clone(),
            current,
            playing: None,
            shown: Arc::default(),
            settings_file,
            replay: false,
            waiting: false,
            missing: None,
            failed: Arc::default(),
            api_seen: 0,
            api_written: Vec::new(),
        };
        match current {
            Some(index) => {
                if let Err(e) = session.play(index) {
                    // With the contract API the device stays and only the
                    // output is tried again: a new start each 5 s would
                    // bring the device up and down without end (#713).
                    if session.named().is_none() && o.api.is_none() {
                        session.stop();
                        return Err(e);
                    }
                    // A named output that is listed but did not open (an
                    // endpoint that just came, at boot): tried again at each
                    // read of the list, never another output.
                    tracing::warn!(
                        output = %session.outputs[index].name,
                        "dlisten: the output did not open (tried again in 5 s): {e}"
                    );
                    session.replay = true;
                    // The wait's log too (WARN once, a line a minute) until
                    // the output really plays.
                    session.missing = session
                        .named()
                        .map(|t| (Instant::now(), MissingLog::new(t)));
                    session.show();
                    session.log_missing();
                }
            }
            None => session.go_missing(),
        }
        session.hooks(events);
        Ok(session)
    }

    /// The `--output` text of a named run.
    fn named(&self) -> Option<&str> {
        match &self.want {
            Want::Named(t) => Some(t),
            Want::Free => None,
        }
    }

    /// A named run's output is not there: nothing plays, the wait begins
    /// (its WARN logged now) unless it already runs.
    fn go_missing(&mut self) {
        self.playing = None;
        self.current = None;
        self.replay = false;
        if self.missing.is_none()
            && let Some(text) = self.named()
        {
            self.missing = Some((Instant::now(), MissingLog::new(text)));
        }
        self.show();
        self.log_missing();
    }

    /// The time since trouble, for [`follow::look_due`] (dstack #598): 0
    /// when a stream reported an error not yet handled, else the time the
    /// named run's output has been missing; `None` while all is well.
    pub fn trouble_ms(&self) -> Option<u64> {
        if self.failed.load(Ordering::Relaxed) {
            return Some(0);
        }
        self.missing
            .as_ref()
            .map(|(since, _)| u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX))
    }

    /// The wait's line due now, if any (asked at each read of the list).
    fn log_missing(&mut self) {
        let Some((since, log)) = &mut self.missing else {
            return;
        };
        match log.due(since.elapsed().as_secs()) {
            Some(Line::Warn(text)) => tracing::warn!("{text}"),
            Some(Line::Info(text)) => tracing::info!("{text}"),
            None => {}
        }
    }

    /// Plays on output `index` of the list (the old stream stopped first:
    /// the FIFO has one reader).
    fn play(&mut self, index: usize) -> Result<(), String> {
        let device = self
            .devices
            .get(index)
            .ok_or_else(|| format!("no output {index}"))?;
        let config = audio::config_of(device)?;
        let out_rate = config.sample_rate();
        let player = || {
            Player::new(
                Arc::clone(&self.fifo),
                self.rate,
                out_rate,
                self.buffer,
                // The output callback writes the FIFO (its RX pull, dstack
                // #307), a period at a time: the app buffer's chunk.
                self.buffer.chunk_ns(),
                Arc::clone(&self.stats),
            )
            .map(|p| p.with_mono(self.mono))
            .map_err(|e| format!("the rate conversion {} to {out_rate} Hz: {e}", self.rate))
        };
        // Off Windows the callback's period is the app buffer's chunk: an
        // ALSA PCM's own default was 16384 frames on HDMI (0.34 s), an
        // underrun a second against the 11 ms FIFO (#539). WASAPI shared
        // keeps its own (its gap logic, `fill_pulled`, is tuned to it).
        let period = (!cfg!(windows)).then(|| {
            let range = match config.buffer_size() {
                cpal::SupportedBufferSize::Range { min, max } => Some((*min, *max)),
                cpal::SupportedBufferSize::Unknown => None,
            };
            dstack_endpoint::stream::period_frames(self.buffer.chunk_ns(), out_rate, range)
        });
        // The new stream is opened while the old one plays (a failure
        // leaves the old one playing); the old one stops before the new
        // one starts: the FIFO has one reader.
        let (stream, period) =
            match audio::open(device, &config, player()?, &self.pull, &self.failed, period) {
                Ok(stream) => (stream, period),
                Err(e) if period.is_some() => {
                    tracing::warn!(
                        period,
                        "dlisten: the output refused the period: opening it with its own ({e})"
                    );
                    let stream =
                        audio::open(device, &config, player()?, &self.pull, &self.failed, None)?;
                    (stream, None)
                }
                Err(e) => return Err(e),
            };
        let was = self.playing.take().and(self.current);
        match audio::start(stream) {
            Ok(p) => self.playing = Some(p),
            Err(e) => {
                if let Some(old) = was.filter(|&old| old != index)
                    && let Err(back) = self.play(old)
                {
                    tracing::warn!("dlisten: the output before did not start again: {back}");
                }
                return Err(e);
            }
        }
        self.current = Some(index);
        self.replay = false;
        if let Some((since, log)) = self.missing.take() {
            tracing::info!(
                "{}",
                log.found(&self.outputs[index].name, since.elapsed().as_secs())
            );
        }
        // The endpoint's id beside its name: two endpoints can carry one
        // name (Windows keeps a not-present duplicate of each), dstack #506.
        let id = self.devices[index]
            .id()
            .map_or_else(|e| format!("unknown ({e})"), |id| id.to_string());
        tracing::info!(
            output = %self.outputs[index].name,
            id,
            out_rate,
            out_channels = config.channels(),
            format = %config.sample_format(),
            period = period.map_or_else(|| "its own".to_string(), |f| f.to_string()),
            "dlisten: playing on the output (its own default config)"
        );
        self.show();
        Ok(())
    }

    /// The outputs, the one playing and the text waited for, for the hooks.
    fn show(&self) {
        let shown = Shown {
            names: outputs::labels(&self.outputs),
            current: self.current,
            waiting_for: self
                .missing
                .as_ref()
                .and_then(|_| self.named().map(str::to_string)),
            unopened: self.playing.is_none() && self.current.is_some() && self.missing.is_none(),
            pinned: self.pinned.clone(),
        };
        *lock(&self.shown) = shown;
    }

    /// dtray's choice: plays on output `index` and remembers it. A named
    /// run is named after it from now on (its exact name: the user's
    /// newest choice, still never left for another output).
    pub fn choose_output(&mut self, index: usize) -> Result<(), String> {
        // A named run pins the choice by what matches it again; an output
        // with no id whose name another carries has no such text, so the
        // run refuses it rather than keep a pin to another output (#539).
        let label = outputs::labels(&self.outputs)
            .get(index)
            .cloned()
            .ok_or_else(|| format!("no output {index}"))?;
        let pin = match self.named() {
            Some(_) => Some(outputs::pin_of(&self.outputs, index).ok_or_else(|| {
                format!("{label:?} shares its name and has no id: a named run cannot pin it")
            })?),
            None => None,
        };
        // A choice ends a wait by itself: no "is there again" line for it.
        let missing = self.missing.take();
        if let Err(e) = self.play(index) {
            self.missing = missing;
            return Err(e);
        }
        // The label (a name, with its id when another output carries the
        // name: ALSA, #539) is what is saved.
        if let Some(pin) = pin {
            tracing::info!(output = %label, pin, "dlisten: dtray's choice: this run now waits for this output only");
            self.want = Want::Named(pin);
        }
        let s = Settings {
            output: Some(label),
            ..Settings::default()
        };
        settings::save(&self.settings_file, &s)
    }

    /// The app's hooks: its status for dtray ([`status::app_status`]: the
    /// numbers, whether audio flows, the outputs) and its command
    /// (`output <n> [<name>]`, [`status::parse_command`]), handed to
    /// `events`.
    fn hooks(&self, events: Sender<Event>) {
        let (fifo, stats, shown, media) = (
            Arc::clone(&self.fifo),
            Arc::clone(&self.stats),
            Arc::clone(&self.shown),
            Arc::clone(self.link.media()),
        );
        let (seen, rate) = (AtomicU64::new(0), self.rate);
        let written = Mutex::new(Vec::new());
        self.link.set_app_status(move || {
            let s = Snapshot::read(&fifo, &stats, rate);
            let before = seen.swap(s.underruns, Ordering::Relaxed);
            let channels = media.rx_channels();
            let flowing = {
                let mut w = lock(&written);
                let f = status::flowing(&w, &channels);
                *w = status::written(&channels);
                f
            };
            let shown = lock(&shown);
            status::app_status(&AppView {
                snap: &s,
                underruns_before: before,
                flowing,
                outputs: &shown.names,
                current: shown.current,
                waiting_for: shown.waiting_for.as_deref(),
                unopened: shown.unopened,
                pinned: shown.pinned.as_deref(),
            })
        });
        let (shown, events) = (Arc::clone(&self.shown), Mutex::new(events));
        self.link.set_app_command(move |words| {
            let n = status::parse_command(words, &lock(&shown).names)?;
            lock(&events)
                .send(Event::Output(n))
                .map_err(|_| "dlisten is stopping".to_string())?;
            Ok(String::new())
        });
    }

    /// dtray's app status (the same JSON its hook gives) read for the
    /// contract API (dstack #602), with the API's own look at the
    /// underruns and the samples written.
    pub fn app_json(&mut self) -> String {
        let s = Snapshot::read(&self.fifo, &self.stats, self.rate);
        let before = std::mem::replace(&mut self.api_seen, s.underruns);
        let channels = self.link.media().rx_channels();
        let flowing = status::flowing(&self.api_written, &channels);
        self.api_written = status::written(&channels);
        let shown = lock(&self.shown);
        status::app_status(&AppView {
            snap: &s,
            underruns_before: before,
            flowing,
            outputs: &shown.names,
            current: shown.current,
            waiting_for: shown.waiting_for.as_deref(),
            unopened: shown.unopened,
            pinned: shown.pinned.as_deref(),
        })
    }

    /// The contract API's choice: plays on the output named exactly `name`
    /// in the live list, as dtray's choice does.
    pub fn choose_output_named(&mut self, name: &str) -> Result<(), String> {
        let index = dlisten::contract::output_index(name, &self.output_names())?;
        self.choose_output(index)
    }

    /// The outputs' labels (names, with the id where a name repeats:
    /// [`outputs::labels`]), in the order an index counts them.
    pub fn output_names(&self) -> Vec<String> {
        outputs::labels(&self.outputs)
    }

    /// The output playing's label (`None` while a named run waits for its
    /// output).
    pub fn output_name(&self) -> Option<String> {
        self.current
            .and_then(|i| outputs::labels(&self.outputs).get(i).cloned())
    }

    /// Reads the output devices again (one plugged in or out, a format
    /// changed); true when the list changed. What plays then is
    /// [`follow::next`]'s: the one playing keeps playing, found again by
    /// name, and is opened again when its format changed or a stream
    /// reported an error. A named run (`--output`) whose output is gone
    /// plays nothing and waits, and opens it when it is back (dstack #506);
    /// a free run falls back to the default (else the first), and with no
    /// output left keeps the old list.
    pub fn refresh_outputs(&mut self) -> bool {
        if self.failed.swap(false, Ordering::Relaxed) {
            self.replay = true;
        }
        let Ok((devices, outputs)) = audio::outputs() else {
            self.log_missing();
            return false;
        };
        if outputs == self.outputs {
            // A replay owed (a stream error, a failed opening) takes the
            // devices just read: a device handle may have been re-created.
            if self.replay && !self.waiting && self.current.is_some() {
                self.devices = devices;
                self.replay = self.replay_current();
            }
            self.log_missing();
            return false;
        }
        let playing = self.current.map(|i| self.outputs[i].clone());
        let named = self.named().is_some();
        let step = follow::next(&self.want, playing.as_ref(), &outputs);
        if step == Step::Wait && !named {
            if !self.waiting
                && let Some(p) = &playing
            {
                tracing::warn!(output = %p.name, "dlisten: no output is left: waiting for one");
            }
            self.waiting = true;
            return true;
        }
        self.waiting = false;
        self.devices = devices;
        self.outputs = outputs;
        match step {
            Step::Keep { index, reopen } => {
                // The index of the output now in use in the new list (its
                // stream is the old one until it opens again).
                self.current = Some(index);
                self.show();
                if reopen {
                    self.replay = self.replay_current();
                }
            }
            Step::Open(index) => {
                if !named && let Some(p) = &playing {
                    tracing::warn!(
                        output = %p.name,
                        default = %self.outputs[index].name,
                        "dlisten: the output playing is gone: playing on the default (else the first)"
                    );
                }
                self.current = Some(index);
                self.show();
                self.replay = self.replay_current();
            }
            Step::Wait => {
                if let Some(p) = &playing {
                    tracing::warn!(output = %p.name, "dlisten: the output playing is gone: playing nothing");
                }
                self.go_missing();
            }
        }
        true
    }

    /// Opens the current output again; true when it failed (to try again).
    fn replay_current(&mut self) -> bool {
        let Some(current) = self.current else {
            return false;
        };
        match self.play(current) {
            Ok(()) => false,
            Err(e) => {
                tracing::warn!(
                    output = %self.outputs[current].name,
                    "dlisten: the output did not open (tried again in 5 s): {e}"
                );
                true
            }
        }
    }

    /// The main thread's look at the RX pull, every 250 ms (dstack #307).
    /// While no output pulls (none open, a stream that stopped calling
    /// back), it drains the flow sockets itself, so the flow stays heard
    /// and the device keeps it ([`SharedPull::keep`]); a callback that
    /// pulls again takes over at once. Logs the change both ways, and each
    /// rise of the pull's restarts (a callback gap past the FIFO, a clock
    /// step).
    pub fn keep_pulled(&mut self) {
        if self.pull.clear_poison() {
            // A panic inside a pull (its message went to stderr): the
            // callbacks pull on through the poison, its state being read
            // positions; reported and cleared here, off the audio thread.
            tracing::warn!("dlisten: an RX pull panicked; pulling on");
        }
        // The counts read just before the look, so the log carries what it
        // saw (a callback can pull in between: the look reads them again).
        let (pulls, restarts) = (self.pull_stats.pulls(), self.pull_stats.restarts());
        let look = self.pull.keep(&mut self.watch);
        if look.changed && look.idle {
            tracing::warn!(
                pulls,
                "dlisten: no output pulls the audio: draining it from the main thread"
            );
        } else if look.changed {
            tracing::info!(pulls, "dlisten: the output pulls the audio again");
        }
        if look.restarts_rose > 0 {
            tracing::warn!(
                restarts,
                rose = look.restarts_rose,
                frames = self.pull_stats.frames(),
                "dlisten: the RX pull started again at now (a gap past the FIFO or a clock step)"
            );
        }
        self.log_trouble();
    }

    /// One line with each counter's rise since the last such line, at most
    /// once a second ([`dlisten::trouble`], dstack #600): what came with an
    /// underrun, an excess skip or an output gap, and when.
    fn log_trouble(&mut self) {
        let s = Snapshot::read(&self.fifo, &self.stats, self.rate);
        let now = dlisten::trouble::Counts {
            underruns: s.underruns,
            recentres: s.recentres,
            resyncs: s.resyncs,
            overflows: s.overflows,
            convert_errors: s.convert_errors,
            output_gaps: s.output_gaps,
            pull_restarts: self.pull_stats.restarts(),
        };
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        if let Some(rise) = self.trouble.look(now, ms) {
            tracing::warn!(
                underruns = rise.underruns,
                recentres = rise.recentres,
                resyncs = rise.resyncs,
                overflows = rise.overflows,
                convert_errors = rise.convert_errors,
                output_gaps = rise.output_gaps,
                pull_restarts = rise.pull_restarts,
                depth_ms = format!("{:.2}", s.depth_ms),
                target_ms = format!("{:.2}", s.target_ms),
                ppm = format!("{:.1}", s.ppm),
                priming = s.priming,
                output_lost_ms_total = format!("{:.1}", s.output_lost_ms),
                underruns_total = s.underruns,
                pulls = self.pull_stats.pulls(),
                "dlisten: playback trouble since the last such line (counts are the rise)"
            );
        }
    }

    /// The status line (the console run's log).
    pub fn line(&self) -> String {
        status::line(&Snapshot::read(&self.fifo, &self.stats, self.rate).with_peak(&self.fifo))
    }

    /// Why the device ended by itself, if it did.
    pub fn ended(&self) -> Option<String> {
        self.link.ended()
    }

    /// Stops the output, then the device (its goodbyes sent).
    pub fn stop(mut self) {
        self.playing = None;
        let stopped = self.link.stop();
        tracing::info!(?stopped, "dlisten: stopped");
    }
}

/// `o` with the control ports and process id [`dstack_endpoint::slots::pick`]
/// gives on `place` (its set of last time, kept beside `state`, dstack
/// #713; else a free one when another Dante device on the address holds the
/// defaults; dasio, FOH, 10.11.2026), once `place` is there
/// (`pick_when_there`, dstack #225).
fn with_free_ports(
    o: &cli::Options,
    place: &dlink::Place,
    state: &std::path::Path,
) -> Result<cli::Options, String> {
    let mut o = o.clone();
    (o.ports, o.process_id) =
        dstack_endpoint::slots::pick_when_there(place, state, o.ports, o.process_id, |p| {
            // With the contract API the main loop is the wait (it tries
            // the start again every 5 s): a place not there is said in the
            // status, and an off or a stop is heard meanwhile (#713).
            if o.api.is_some() {
                dlink::place_there(p)
            } else {
                dlink::wait_for_place(p)
            }
            .map_err(|e| e.to_string())
        })?;
    Ok(o)
}
