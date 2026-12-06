// SPDX-License-Identifier: MIT OR Apache-2.0

//! A running dsend: the captured output, its FIFO, and what sends it (thin
//! glue, run by hand: it needs a sound card and the network). `main.rs`
//! drives it. It has two shapes ([`Sink`]): a Dante device (the player and
//! the dlink device), or in far mode (`--bridge`, dstack #543) the far
//! thread ([`dsend::far::Far`]) with no Dante device. Its decisions are the
//! library's, each tested: the output's choice
//! ([`dstack_endpoint::outputs::choose`]), the settings, the processor and
//! its switch ([`dsend::source`]), the status and the app command
//! ([`dsend::status`]), and far mode's packing, counts and status
//! ([`dsend::far`]).
//!
//! dtray's Output menu sends `app output <n>`: the command hook runs on the
//! device's control task, so it only checks the number and hands it to the
//! main thread, which owns the streams (cpal's streams stay on the thread
//! that made them) and hands the new player to the TX thread. A far
//! dsend has no device for dtray to find: it writes its status to
//! `<state file>.far.json` once a second (`watch`), which dtray reads, and
//! its output is chosen by `--output` or the saved choice.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use dlink::bridge::{AppBuffer, Idle};
use dlink::{Link, Map, Place};
use dsend::cli::{self, Options};
use dsend::far::{self, Counts, Far, FarView, Feed};
use dsend::source::{self, Switch, TX_CHANNELS};
use dsend::status::{self, AppView};
use dstack_endpoint::fifo::Fifo;
use dstack_endpoint::host;
use dstack_endpoint::outputs::{self, Output, Refind};
use dstack_endpoint::player::{Player, Stats, fifo_for};
use dstack_endpoint::settings::{self, Settings};
use dstack_endpoint::status::Snapshot;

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

/// The device name of a run: `--name`, else `<host>-dsend`.
pub fn name_of(o: &Options) -> String {
    o.name
        .clone()
        .unwrap_or_else(|| cli::default_name(&host::host_name()))
}

/// The app buffer of a run (dstack #247): the WASAPI period and one pump
/// block, or `--app-buffer-ms`, as the device logs it at its start.
fn buffer_of(o: &Options, name: &str, state: &Path) -> Result<AppBuffer, String> {
    cli::link_config(o, name, state.to_path_buf())
        .bridge_buffer()
        .ok_or_else(|| "dsend: the device config states no app buffer".to_string())
}

/// What the status thread and the command hook read: the outputs, the one
/// captured, its FIFO and rate.
struct Shown {
    names: Vec<String>,
    current: usize,
    fifo: Arc<Fifo>,
    in_rate: u32,
    /// The FIFO's `arrived` at the status's last reading (0 for a new
    /// FIFO), for [`status::capturing`].
    seen: u64,
}

/// What sends the capture: a Dante device, or the far thread (module
/// doc).
enum Sink {
    Dante(Dante),
    Far(FarSink),
}

/// A Dante run's device and its player's switch.
struct Dante {
    link: Link,
    switch: Switch,
    stats: Arc<Stats>,
    rate: u32,
    /// The app buffer the players keep (dstack #247).
    buffer: AppBuffer,
}

/// A far run's thread and its status file (dstack #543).
struct FarSink {
    far: Far,
    name: String,
    /// `--bridge` as given, and the address it was found at.
    bridge: String,
    to: SocketAddr,
    /// `<state file>.far.json`.
    status: PathBuf,
    /// The counts at the last status, for what grew since.
    last: Counts,
    /// A status write failed (logged once until one works again).
    unwritten: bool,
}

/// A running dsend (module doc).
pub struct Session {
    sink: Sink,
    devices: Vec<cpal::Device>,
    outputs: Vec<Output>,
    current: usize,
    capturing: Option<audio::Capturing>,
    /// A stream of the capture reported an error ([`audio::start`]).
    failed: Arc<AtomicBool>,
    /// The FIFO's `arrived` at the last wake, the wakes since it grew and
    /// the wakes since the output was last opened.
    arrived: u64,
    stalled: u32,
    since_open: u32,
    /// No output is left (logged once until one comes back).
    waiting: bool,
    shown: Arc<Mutex<Shown>>,
    settings_file: PathBuf,
}

/// What the main thread is asked.
pub enum Event {
    /// Ctrl+C.
    Stop,
    /// dtray's Output menu: capture output `n`.
    Output(usize),
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A started capture of one output and, for a Dante device, the player
/// that reads it.
struct Opened {
    capturing: audio::Capturing,
    player: Option<Player>,
    fifo: Arc<Fifo>,
    in_rate: u32,
    channels: u16,
}

/// A Dante device's player: the network's rate, the app buffer (dstack
/// #247) and the counts it keeps.
struct PlayerFor<'a> {
    rate: u32,
    buffer: AppBuffer,
    stats: &'a Arc<Stats>,
}

/// Starts the capture of `device` and, for a Dante device (`player`), makes
/// its player for the network's rate at the device's app buffer; a far run
/// sends the FIFO as it is.
fn open(
    device: &cpal::Device,
    player: Option<PlayerFor<'_>>,
    failed: &Arc<AtomicBool>,
) -> Result<Opened, String> {
    let config = audio::config_of(device)?;
    let in_rate = config.sample_rate();
    let channels = config.channels();
    let fifo = Arc::new(fifo_for(usize::from(channels), in_rate));
    let player = match player {
        Some(p) => Some(
            Player::new(
                Arc::clone(&fifo),
                in_rate,
                p.rate,
                p.buffer,
                // The capture writes the FIFO, its packet at a time.
                p.buffer.chunk_ns(),
                Arc::clone(p.stats),
            )
            .map_err(|e| format!("the rate conversion {in_rate} to {} Hz: {e}", p.rate))?,
        ),
        None => None,
    };
    let capturing = audio::start(device, &config, Arc::clone(&fifo), failed)?;
    tracing::info!(
        in_rate,
        channels,
        format = %config.sample_format(),
        "dsend: capturing the output (its mix format) with a silent keep-alive stream"
    );
    Ok(Opened {
        capturing,
        player,
        fifo,
        in_rate,
        channels,
    })
}

impl Session {
    /// Picks the output (`--output`, the saved one, the default), starts
    /// its capture and the Dante device, or in far mode (`--bridge`) the
    /// far thread. dtray's output choices come to `events`.
    pub fn start(o: &Options, events: Sender<Event>) -> Result<Session, String> {
        let name = name_of(o);
        let state = state_of(o, &name);
        if let Some(dir) = state.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("the state folder {}: {e}", dir.display()))?;
        }
        let settings_file = settings::path_for(&state);
        let saved = settings::load(&settings_file).unwrap_or_else(|e| {
            tracing::warn!("dsend: {e}; starting without it");
            Settings::default()
        });
        let (devices, outputs) = audio::outputs()?;
        let (current, note) = outputs::choose(
            &outputs,
            o.output.as_deref(),
            saved.output.as_deref(),
            outputs::DSEND,
        )?;
        if let Some(note) = note {
            tracing::warn!("dsend: {note}");
        }
        let place = match &o.place {
            Some(p) => p.clone(),
            None => {
                let p = host::routed_ipv4()?;
                tracing::info!(
                    place = ?p,
                    "dsend: no --ip or --iface, so the default route's address (name the NIC with --ip)"
                );
                p
            }
        };
        let failed = Arc::new(AtomicBool::new(false));
        let status = far::status_path(&state);
        let (sink, first) = match &o.bridge {
            Some(bridge) => {
                let (host, port) = cli::bridge_parts(bridge)?;
                let to = far::resolve(host, port)?;
                let bind = bind_of(&place)?;
                let first = open(&devices[current], None, &failed)?;
                tracing::info!(output = %outputs[current].name, "dsend: the output captured");
                let far = Far::start(
                    bind,
                    to,
                    Feed {
                        fifo: Arc::clone(&first.fifo),
                        in_rate: first.in_rate,
                    },
                )?;
                tracing::info!(
                    name,
                    bridge,
                    %to,
                    status = %status.display(),
                    "dsend: far mode runs (no Dante device)"
                );
                let sink = Sink::Far(FarSink {
                    far,
                    name: name.clone(),
                    bridge: bridge.clone(),
                    to,
                    status,
                    last: Counts::default(),
                    unwritten: false,
                });
                (sink, first)
            }
            None => {
                // A far run's status left by an earlier run of this state
                // file: this run is no far sender.
                if let Err(e) = far::remove_status(&status) {
                    tracing::warn!(file = %status.display(), "dsend: an old far status: {e}");
                }
                let stats: Arc<Stats> = Arc::default();
                let buffer = buffer_of(o, &name, &state)?;
                let mut first = open(
                    &devices[current],
                    Some(PlayerFor {
                        rate: o.rate,
                        buffer,
                        stats: &stats,
                    }),
                    &failed,
                )?;
                tracing::info!(output = %outputs[current].name, "dsend: the output captured");
                let player = first
                    .player
                    .take()
                    .ok_or_else(|| "dsend: no player for the Dante device".to_string())?;
                let (pull, switch) = source::source(player);
                let free = with_free_ports(o, &place)
                    .map_err(|e| format!("the Dante device {name} did not start: {e}"))?;
                // The place is there now (`with_free_ports` waited for it,
                // dstack #225), so `Link::start`, which fails at once on a
                // place not there (#230), takes it. The TX thread fills L
                // and R from the player (dstack #363); the pump has nothing
                // to do.
                let link = Link::start_tx_pulling(
                    &cli::link_config(&free, &name, state.clone()),
                    &place,
                    Map {
                        rx: vec![],
                        tx: (0..TX_CHANNELS).collect(),
                    },
                    Idle,
                    pull,
                )
                .map_err(|e| format!("the Dante device {name} did not start: {e}"))?;
                tracing::info!(name, state = %state.display(), "dsend: the Dante device runs");
                let sink = Sink::Dante(Dante {
                    link,
                    switch,
                    stats,
                    rate: o.rate,
                    buffer,
                });
                (sink, first)
            }
        };
        let shown = Arc::new(Mutex::new(Shown {
            names: outputs.iter().map(|o| o.name.clone()).collect(),
            current,
            fifo: first.fifo,
            in_rate: first.in_rate,
            seen: 0,
        }));
        let session = Session {
            sink,
            devices,
            outputs,
            current,
            capturing: Some(first.capturing),
            failed,
            arrived: 0,
            stalled: 0,
            since_open: 0,
            waiting: false,
            shown,
            settings_file,
        };
        session.hooks(events);
        Ok(session)
    }

    /// Captures output `index` of the list: its capture starts, the TX
    /// thread takes its player at the next block (the far thread starts a
    /// new stream at its next wake), then the old capture stops. On an
    /// error the old capture goes on.
    fn capture(&mut self, index: usize) -> Result<(), String> {
        let device = self
            .devices
            .get(index)
            .ok_or_else(|| format!("no output {index}"))?;
        let player = match &self.sink {
            Sink::Dante(d) => Some(PlayerFor {
                rate: d.rate,
                buffer: d.buffer,
                stats: &d.stats,
            }),
            Sink::Far(_) => None,
        };
        let opened = open(device, player, &self.failed)?;
        // Refused (the TX thread has not taken the last one, or ended; the
        // far thread ended): the new capture stops as `opened` drops.
        match (&mut self.sink, opened.player) {
            (Sink::Dante(d), Some(player)) => d.switch.send(player)?,
            (Sink::Far(f), _) => f.far.feed(Feed {
                fifo: Arc::clone(&opened.fifo),
                in_rate: opened.in_rate,
            })?,
            (Sink::Dante(_), None) => return Err("no player for the Dante device".into()),
        }
        self.capturing = Some(opened.capturing);
        self.failed.store(false, Ordering::Relaxed);
        (self.arrived, self.stalled, self.since_open) = (0, 0, 0);
        self.current = index;
        {
            let mut s = lock(&self.shown);
            s.current = index;
            s.fifo = opened.fifo;
            s.in_rate = opened.in_rate;
            s.seen = 0;
        }
        tracing::info!(
            output = %self.outputs[index].name,
            in_rate = opened.in_rate,
            channels = opened.channels,
            "dsend: now capturing this output"
        );
        Ok(())
    }

    /// Once a wake: frees the players the TX thread replaced (on this
    /// thread, not the TX thread's), opens the captured output again when a
    /// stream failed or the capture stalled ([`status::reopen_due`]), and
    /// in far mode writes the status file.
    pub fn watch(&mut self) {
        if let Sink::Dante(d) = &mut self.sink {
            d.switch.collect();
        }
        let now = lock(&self.shown).fifo.arrived();
        self.stalled = status::stalled_after(self.stalled, self.arrived, now);
        self.arrived = now;
        self.since_open = self.since_open.saturating_add(1);
        let failed = self.failed.load(Ordering::Relaxed);
        if !self.waiting && status::reopen_due(failed, self.stalled, self.since_open) {
            tracing::warn!(
                output = %self.outputs[self.current].name,
                failed,
                stalled_s = self.stalled,
                "dsend: the capture stopped: opening the output again"
            );
            self.since_open = 0;
            // The devices just read, when the list is the same: a device
            // handle may have been re-created (a driver reset).
            if let Ok((devices, outputs)) = audio::outputs()
                && outputs == self.outputs
            {
                self.devices = devices;
            }
            if let Err(e) = self.capture(self.current) {
                tracing::warn!("dsend: the output did not open again: {e}");
            }
        }
        self.write_far_status();
    }

    /// Far mode: the status to `<state file>.far.json` (dstack #543).
    fn write_far_status(&mut self) {
        let Sink::Far(f) = &self.sink else {
            return;
        };
        let reading = f.far.reading();
        let text = self.far_view(f, &reading, far::status_json);
        let Sink::Far(f) = &mut self.sink else {
            return;
        };
        f.last = reading.counts;
        match far::write_status(&f.status, &text) {
            Ok(()) => f.unwritten = false,
            Err(e) => {
                if !std::mem::replace(&mut f.unwritten, true) {
                    tracing::warn!(file = %f.status.display(), "dsend: the far status: {e}");
                }
            }
        }
    }

    /// The far status of `f`'s `reading` as `show` makes it.
    fn far_view<T>(
        &self,
        f: &FarSink,
        reading: &far::Reading,
        show: impl FnOnce(&FarView<'_>) -> T,
    ) -> T {
        let s = lock(&self.shown);
        let output = self
            .outputs
            .get(self.current)
            .map_or("no output", |o| o.name.as_str());
        show(&FarView {
            name: &f.name,
            bridge: &f.bridge,
            to: Some(f.to),
            from: reading.from,
            output,
            in_rate: s.in_rate,
            capturing: self.stalled == 0,
            stream: reading.stream,
            streams: reading.streams,
            counts: reading.counts,
            grew: reading.counts.since(f.last),
            overflows: s.fifo.overflows(),
            unix_ms: far::unix_ms_now(),
        })
    }

    /// dtray's choice: captures output `index` and remembers it.
    pub fn choose_output(&mut self, index: usize) -> Result<(), String> {
        self.capture(index)?;
        let s = Settings {
            output: Some(self.outputs[index].name.clone()),
        };
        settings::save(&self.settings_file, &s)
    }

    /// The Dante device's hooks: its status for dtray
    /// ([`status::app_status`]) and its command (`output <n> [<name>]`,
    /// [`status::parse_command`]), handed to `events`. A far run has no
    /// device: dtray reads its status file.
    fn hooks(&self, events: Sender<Event>) {
        let Sink::Dante(d) = &self.sink else {
            return;
        };
        let (stats, shown) = (Arc::clone(&d.stats), Arc::clone(&self.shown));
        let seen = AtomicU64::new(0);
        d.link.set_app_status(move || {
            let mut s = lock(&shown);
            let snap = Snapshot::read(&s.fifo, &stats, s.in_rate);
            let before = seen.swap(snap.underruns, Ordering::Relaxed);
            let now = s.fifo.arrived();
            let capturing = status::capturing(std::mem::replace(&mut s.seen, now), now);
            status::app_status(&AppView {
                snap: &snap,
                underruns_before: before,
                capturing,
                in_rate: s.in_rate,
                outputs: &s.names,
                current: s.current,
            })
        });
        let (shown, events) = (Arc::clone(&self.shown), Mutex::new(events));
        d.link.set_app_command(move |words| {
            let n = status::parse_command(words, &lock(&shown).names)?;
            lock(&events)
                .send(Event::Output(n))
                .map_err(|_| "dsend is stopping".to_string())?;
            Ok(String::new())
        });
    }

    /// Reads the output devices again (one plugged in or out, a format
    /// changed); true when the list changed. The one captured goes on,
    /// found again by name ([`outputs::refind`]) and opened again when its
    /// format changed; one that is gone falls back to the default; with no
    /// output left the old list stays (and the capture's watch retries).
    pub fn refresh_outputs(&mut self) -> bool {
        let Ok((devices, outputs)) = audio::outputs() else {
            return false;
        };
        if outputs == self.outputs {
            return false;
        }
        let captured = self.outputs[self.current].clone();
        let (index, reopen) = match outputs::refind(&captured, &outputs) {
            Refind::Same { index, changed } => (index, changed),
            Refind::Default(index) => {
                tracing::warn!(
                    output = %captured.name,
                    default = %outputs[index].name,
                    "dsend: the output captured is gone: capturing the default (else the first)"
                );
                (index, true)
            }
            Refind::Gone => {
                if !self.waiting {
                    tracing::warn!(
                        output = %captured.name,
                        "dsend: no output is left: waiting for one"
                    );
                }
                self.waiting = true;
                return true;
            }
        };
        self.waiting = false;
        self.devices = devices;
        self.outputs = outputs;
        self.current = index;
        {
            let mut s = lock(&self.shown);
            s.names = self.outputs.iter().map(|o| o.name.clone()).collect();
            s.current = index;
        }
        if reopen && let Err(e) = self.capture(index) {
            // The watch tries again (every RETRY_WAKES).
            self.failed.store(true, Ordering::Relaxed);
            tracing::warn!(output = %self.outputs[index].name, "dsend: the output: {e}");
        }
        true
    }

    /// The status line (the console run's log).
    pub fn line(&self) -> String {
        match &self.sink {
            Sink::Dante(d) => {
                let s = lock(&self.shown);
                format!(
                    "{} at {} Hz: {}",
                    self.outputs
                        .get(self.current)
                        .map_or("no output", |o| o.name.as_str()),
                    s.in_rate,
                    status::line(&Snapshot::read(&s.fifo, &d.stats, s.in_rate).with_peak(&s.fifo))
                )
            }
            Sink::Far(f) => self.far_view(f, &f.far.reading(), far::line),
        }
    }

    /// Why the run ended by itself, if it did: the Dante device, or the far
    /// thread.
    pub fn ended(&self) -> Option<String> {
        match &self.sink {
            Sink::Dante(d) => d
                .link
                .ended()
                .map(|why| format!("the Dante device ended: {why}")),
            Sink::Far(f) => f.far.ended().then(|| "the far thread ended".to_string()),
        }
    }

    /// Stops the device (its goodbyes sent) or the far thread (its status
    /// file removed: only a dsend that died leaves one), then the capture.
    pub fn stop(mut self) {
        match self.sink {
            Sink::Dante(d) => {
                let stopped = d.link.stop();
                tracing::info!(?stopped, "dsend: stopped");
            }
            Sink::Far(f) => {
                f.far.stop();
                if let Err(e) = far::remove_status(&f.status) {
                    tracing::warn!(file = %f.status.display(), "dsend: the far status: {e}");
                }
                tracing::info!("dsend: the far thread stopped");
            }
        }
        self.capturing = None;
    }
}

/// The address far mode sends from: the place's (`--ip`, or `--iface`'s
/// one IPv4 address, waited for as a Dante device waits; else the default
/// route's).
fn bind_of(place: &Place) -> Result<IpAddr, String> {
    let found =
        dstack::daemon::wait_for_interface(place, dstack::host::interfaces, std::thread::sleep)?;
    Ok(IpAddr::V4(found.ip))
}

/// `o` with the control ports and process id [`dstack_endpoint::slots::pick`]
/// gives on `place` (a free set when another Dante device on the address
/// holds the defaults; dasio, FOH, 10.11.2026), once `place` is there
/// (`pick_when_there`, dstack #225).
fn with_free_ports(o: &cli::Options, place: &dlink::Place) -> Result<cli::Options, String> {
    let mut o = o.clone();
    (o.ports, o.process_id) =
        dstack_endpoint::slots::pick_when_there(place, o.ports, o.process_id, |p| {
            dlink::wait_for_place(p).map_err(|e| e.to_string())
        })?;
    Ok(o)
}
