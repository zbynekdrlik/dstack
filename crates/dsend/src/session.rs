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
//! `<state file>.far.json` once a second (`watch`), which dtray reads,
//! with the outputs it offers; dtray's pick comes as `<state
//! file>.far.pick`, which the main thread takes at its next wake and
//! applies as a Dante run's choice (dstack #543).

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
    /// `--ip`/`--iface` (None: the route to the bridge's address), looked
    /// up again every wake once the address sent from is gone.
    place: Option<Place>,
    /// The status's last second (the log line's too).
    second: far::Second,
    /// The address the thread was asked to move to, while it still tries.
    requested: Option<IpAddr>,
    /// The address lookup's error logged last (logged once until it
    /// changes or a lookup works).
    lookup_error: Option<String>,
    /// The route-moved line logged last ([`far::route_moved`], once until
    /// it changes).
    route_note: Option<String>,
    /// A status write failed (logged once until one works again).
    unwritten: bool,
    /// The bridge's Dante name for this sender as last heard (dstack #543;
    /// each new one logged).
    dante_name: Option<String>,
    /// dtray's pick file, `<state file>.far.pick` (dstack #543).
    pick: PathBuf,
    /// A pick that could not be taken (logged once until one is taken).
    pick_failed: bool,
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
    /// The capture handed over frames in the last wake
    /// ([`status::capturing`]).
    fresh: bool,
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

/// A started capture of one output and what reads it (`P`: a Dante
/// device's player, nothing for the far thread).
struct Opened<P> {
    capturing: audio::Capturing,
    reader: P,
    fifo: Arc<Fifo>,
    in_rate: u32,
    channels: u16,
}

/// A Dante device's player for a capture's `fifo` at `in_rate`: the
/// network's rate `rate` at the app buffer `buffer` (dstack #247), counting
/// on in `stats`.
fn player_for(
    fifo: &Arc<Fifo>,
    in_rate: u32,
    rate: u32,
    buffer: AppBuffer,
    stats: &Arc<Stats>,
) -> Result<Player, String> {
    Player::new(
        Arc::clone(fifo),
        in_rate,
        rate,
        buffer,
        // The capture writes the FIFO, its packet at a time.
        buffer.chunk_ns(),
        Arc::clone(stats),
    )
    .map_err(|e| format!("the rate conversion {in_rate} to {rate} Hz: {e}"))
}

/// Starts the capture of `device`, after `reader` made what reads its FIFO
/// (a refused reader starts no capture).
fn open<P>(
    device: &cpal::Device,
    failed: &Arc<AtomicBool>,
    reader: impl FnOnce(&Arc<Fifo>, u32) -> Result<P, String>,
) -> Result<Opened<P>, String> {
    let config = audio::config_of(device)?;
    let in_rate = config.sample_rate();
    let channels = config.channels();
    let fifo = Arc::new(fifo_for(usize::from(channels), in_rate));
    let reader = reader(&fifo, in_rate)?;
    let capturing = audio::start(device, &config, Arc::clone(&fifo), failed)?;
    tracing::info!(
        in_rate,
        channels,
        format = %config.sample_format(),
        "dsend: capturing the output (its mix format) with a silent keep-alive stream"
    );
    Ok(Opened {
        capturing,
        reader,
        fifo,
        in_rate,
        channels,
    })
}

/// The bridge's address of `--bridge`'s `host` and `port`, looked up until
/// found (at logon the network or its name service may not be up yet): a
/// failure is logged at once, then once a minute.
fn bridge_addr(host: &str, port: u16, mut waiting: impl FnMut()) -> SocketAddr {
    let mut tries: u32 = 0;
    // A lookup with no name service can take seconds: the status says
    // what the start waits for before the first one.
    waiting();
    loop {
        match far::resolve(host, port) {
            Ok(a) => return a,
            Err(e) => {
                if tries.is_multiple_of(RESOLVE_LOG_EVERY) {
                    tracing::warn!("dsend: {e}; trying again");
                }
                tries = tries.wrapping_add(1);
                waiting();
                std::thread::sleep(RESOLVE_RETRY);
            }
        }
    }
}

/// The far bridge's lookup is tried again after this (the waiting status
/// is written as often, under dtray's 5 s).
const RESOLVE_RETRY: std::time::Duration = std::time::Duration::from_secs(1);
/// Every how many tries a failing lookup is logged (1 min).
const RESOLVE_LOG_EVERY: u32 = 60;

/// The output a start captures first, and the flag its streams set on an
/// error.
struct First<'a> {
    device: &'a cpal::Device,
    output: &'a str,
    failed: &'a Arc<AtomicBool>,
}

/// What a start made: the sink, and the first capture with its FIFO and
/// rate.
type Started = (Sink, audio::Capturing, Arc<Fifo>, u32);

/// A Dante run's start: the place (`--ip`/`--iface`, else the default
/// route's), the first capture and its player, then the dlink device.
fn start_dante(
    o: &Options,
    name: &str,
    state: &Path,
    first: &First<'_>,
) -> Result<Started, String> {
    // A far run's status left by an earlier run of this state file: this
    // run is no far sender.
    let status = far::status_path(state);
    if let Err(e) = far::remove_status(&status) {
        tracing::warn!(file = %status.display(), "dsend: an old far status: {e}");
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
    let stats: Arc<Stats> = Arc::default();
    let buffer = buffer_of(o, name, state)?;
    let opened = open(first.device, first.failed, |fifo, in_rate| {
        player_for(fifo, in_rate, o.rate, buffer, &stats)
    })?;
    tracing::info!(output = %first.output, "dsend: the output captured");
    let (pull, switch) = source::source(opened.reader);
    let free = with_free_ports(o, &place)
        .map_err(|e| format!("the Dante device {name} did not start: {e}"))?;
    // The place is there now (`with_free_ports` waited for it, dstack
    // #225), so `Link::start`, which fails at once on a place not there
    // (#230), takes it. The TX thread fills L and R from the player
    // (dstack #363); the pump has nothing to do.
    let link = Link::start_tx_pulling(
        &cli::link_config(&free, name, state.to_path_buf()),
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
    Ok((sink, opened.capturing, opened.fifo, opened.in_rate))
}

/// A far run's start (dstack #543): the address to send from (waited for
/// as a Dante device waits for its place), the bridge's address (looked up
/// until found), the first capture, then the far thread. While it waits,
/// its status says so ([`write_waiting`]), so dtray shows the far sender
/// waiting, not stopped; a start that fails removes that status.
fn start_far(
    o: &Options,
    bridge: &str,
    name: &str,
    state: &Path,
    first: &First<'_>,
) -> Result<Started, String> {
    let status = far::status_path(state);
    let started = start_far_on(o, bridge, name, state, &status, first);
    if started.is_err()
        && let Err(e) = far::remove_status(&status)
    {
        tracing::warn!(file = %status.display(), "dsend: the far status: {e}");
    }
    started
}

/// [`start_far`] with its state file `state` (the pick file beside it)
/// and its status file `status`.
fn start_far_on(
    o: &Options,
    bridge: &str,
    name: &str,
    state: &Path,
    status: &Path,
    first: &First<'_>,
) -> Result<Started, String> {
    let (host, port) = cli::bridge_parts(bridge)?;
    let waiting = |what: &str| write_waiting(name, bridge, status, what);
    let to = bridge_addr(host, port, || waiting("the bridge's name"));
    let bind = match &o.place {
        Some(p) => {
            let found = dstack::daemon::wait_for_interface_as(
                far::place_words(p),
                p,
                dstack::host::interfaces,
                |d| {
                    waiting("the address to send from");
                    std::thread::sleep(d);
                },
            )?;
            IpAddr::V4(found.ip)
        }
        None => {
            let ip = dstack::daemon::wait_for_route_as(
                "the address the PC sends to the far bridge from",
                || far::route_for(to),
                |d| {
                    waiting("the route to the bridge");
                    std::thread::sleep(d);
                },
            )?;
            tracing::info!(%ip, %to, "dsend: no --ip or --iface, so the far stream goes from the address the PC sends to the bridge from");
            IpAddr::V4(ip)
        }
    };
    // A pick dtray left for an earlier run chose from that run's list.
    let pick = far::pick_path(state);
    if let Err(e) = far::remove_status(&pick) {
        tracing::warn!(file = %pick.display(), "dsend: an old output pick from dtray: {e}");
    }
    let opened = open(first.device, first.failed, |_, _| Ok(()))?;
    tracing::info!(output = %first.output, "dsend: the output captured");
    let far = Far::start(
        bind,
        to,
        Feed {
            fifo: Arc::clone(&opened.fifo),
            in_rate: opened.in_rate,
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
        name: name.to_string(),
        bridge: bridge.to_string(),
        to,
        status: status.to_path_buf(),
        place: o.place.clone(),
        second: far::Second::default(),
        requested: None,
        lookup_error: None,
        route_note: None,
        unwritten: false,
        dante_name: None,
        pick,
        pick_failed: false,
    });
    Ok((sink, opened.capturing, opened.fifo, opened.in_rate))
}

/// A far start's status while it waits for `what` (dtray shows it, in
/// orange, instead of the last run's stopped line).
fn write_waiting(name: &str, bridge: &str, status: &Path, what: &str) {
    let text = far::status_json(&FarView {
        name,
        bridge,
        to: None,
        from: None,
        output: "-",
        in_rate: 0,
        capturing: false,
        stream: 0,
        streams: 0,
        counts: Counts::default(),
        grew: Counts::default(),
        waiting: Some(what),
        overflows: 0,
        unix_ms: far::unix_ms_now(),
        dante_name: None,
        outputs: &[],
        current: None,
    });
    if let Err(e) = far::write_status(status, &text) {
        tracing::debug!(file = %status.display(), "dsend: the far status: {e}");
    }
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
        let failed = Arc::new(AtomicBool::new(false));
        let first = First {
            device: &devices[current],
            output: &outputs[current].name,
            failed: &failed,
        };
        let (sink, capturing, fifo, in_rate) = match &o.bridge {
            Some(bridge) => start_far(o, bridge, &name, &state, &first)?,
            None => start_dante(o, &name, &state, &first)?,
        };
        let shown = Arc::new(Mutex::new(Shown {
            names: outputs.iter().map(|o| o.name.clone()).collect(),
            current,
            fifo,
            in_rate,
            seen: 0,
        }));
        let session = Session {
            sink,
            devices,
            outputs,
            current,
            capturing: Some(capturing),
            failed,
            arrived: 0,
            stalled: 0,
            since_open: 0,
            fresh: true,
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
        // Refused (the TX thread has not taken the last one, or ended; the
        // far thread ended): the new capture stops as it drops.
        let (capturing, fifo, in_rate, channels) = match &mut self.sink {
            Sink::Dante(d) => {
                let (rate, buffer, stats) = (d.rate, d.buffer, &d.stats);
                let o = open(device, &self.failed, |fifo, in_rate| {
                    player_for(fifo, in_rate, rate, buffer, stats)
                })?;
                d.switch.send(o.reader)?;
                (o.capturing, o.fifo, o.in_rate, o.channels)
            }
            Sink::Far(f) => {
                let o = open(device, &self.failed, |_, _| Ok(()))?;
                f.far.feed(Feed {
                    fifo: Arc::clone(&o.fifo),
                    in_rate: o.in_rate,
                })?;
                (o.capturing, o.fifo, o.in_rate, o.channels)
            }
        };
        self.capturing = Some(capturing);
        self.failed.store(false, Ordering::Relaxed);
        (self.arrived, self.stalled, self.since_open) = (0, 0, 0);
        self.current = index;
        {
            let mut s = lock(&self.shown);
            s.current = index;
            s.fifo = fifo;
            s.in_rate = in_rate;
            s.seen = 0;
        }
        tracing::info!(
            output = %self.outputs[index].name,
            in_rate,
            channels,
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
        self.fresh = status::capturing(self.arrived, now);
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
        self.follow_address();
        self.follow_dante_name();
        self.take_pick();
        self.write_far_status();
    }

    /// Far mode: dtray's Output pick ([`far::take_pick`]), captured and
    /// saved as a Dante run's choice ([`Session::choose_output`]); a pick
    /// of the output captured already, or one the list refuses, changes
    /// nothing. Each is logged.
    fn take_pick(&mut self) {
        let Sink::Far(f) = &mut self.sink else {
            return;
        };
        let words = match far::take_pick(&f.pick) {
            Ok(Some(w)) => {
                f.pick_failed = false;
                w
            }
            Ok(None) => return,
            Err(e) => {
                if !std::mem::replace(&mut f.pick_failed, true) {
                    tracing::warn!(file = %f.pick.display(), "dsend: dtray's output pick: {e}");
                }
                return;
            }
        };
        let names = lock(&self.shown).names.clone();
        match far::pick_of(&words, &names, self.current) {
            Ok(Some(n)) => {
                tracing::info!(
                    from = %self.outputs[self.current].name,
                    to = %self.outputs[n].name,
                    "dsend: dtray picked another output"
                );
                if let Err(e) = self.choose_output(n) {
                    tracing::warn!("dsend: the output {n}: {e}");
                }
            }
            Ok(None) => tracing::info!(
                output = %self.outputs[self.current].name,
                "dsend: dtray picked the output captured already"
            ),
            Err(e) => {
                tracing::warn!(pick = %words.trim(), "dsend: dtray's output pick refused: {e}")
            }
        }
    }

    /// Far mode: the bridge's Dante name for this sender, logged when it
    /// first comes and when it changes (a rename in Dante Controller or
    /// dcontroller, dstack #543).
    fn follow_dante_name(&mut self) {
        let Sink::Far(f) = &mut self.sink else {
            return;
        };
        let heard = f.far.dante_name();
        if heard.is_some() && heard != f.dante_name {
            tracing::info!(
                name = heard.as_deref().unwrap_or("-"),
                was = f.dante_name.as_deref().unwrap_or("-"),
                bridge = %f.to,
                "dsend: the far bridge names this sender on Dante"
            );
            f.dante_name = heard;
        }
    }

    /// Far mode: once the address the stream is sent from is gone from
    /// the PC (another Wi-Fi, a new lease), the place's address (with no
    /// place, the route to the bridge's, [`far::route_for`]) is looked up
    /// again and the thread binds it ([`far::rebind_to`]: a new stream).
    /// While it is held, a route to the bridge that leaves from another
    /// address is warned once ([`far::route_moved`]), never followed. A
    /// failed lookup changes nothing and is logged once
    /// ([`far::warn_new`]).
    fn follow_address(&mut self) {
        let Sink::Far(f) = &mut self.sink else {
            return;
        };
        let Some(from) = f.far.reading().from.map(|a| a.ip()) else {
            return;
        };
        let looked = dstack::host::interfaces()
            .map_err(|e| format!("the PC's addresses: {e}"))
            .and_then(|addrs| {
                let ips: Vec<_> = addrs.iter().map(|a| a.ip).collect();
                let held = far::held(from, &ips);
                // A new address only once the held one is gone; while it
                // is held a moved route to the bridge is only said.
                let (found, note) = match (held, &f.place) {
                    (true, None) => (None, far::route_moved(from, far::route_for(f.to)?)),
                    (true, Some(_)) => (None, None),
                    (false, None) => (far::route_for(f.to)?, None),
                    (false, Some(p)) => (
                        dstack::daemon::find_interface(p, &addrs)?.map(|a| a.ip),
                        None,
                    ),
                };
                Ok((far::rebind_to(from, held, found), note))
            });
        let to = match looked {
            Ok((to, note)) => {
                far::warn_new(&mut f.lookup_error, None);
                if far::warn_new(&mut f.route_note, note.as_deref())
                    && let Some(n) = &note
                {
                    tracing::warn!(from = %from, bridge = %f.to, "dsend: {n}");
                }
                to
            }
            Err(e) => {
                if far::warn_new(&mut f.lookup_error, Some(&e)) {
                    tracing::warn!("dsend: the far stream's address: {e}");
                }
                None
            }
        };
        // Asked once: while the thread still tries it, it is not asked
        // (or logged) again.
        if let Some(ip) = far::request(&mut f.requested, from, to) {
            tracing::warn!(from = %from, to = %ip, "dsend: the address sent from is gone: the far stream goes from the new one (a new stream)");
            if let Err(e) = f.far.rebind(ip) {
                tracing::warn!("dsend: {e}");
            }
        }
    }

    /// Far mode: the status to `<state file>.far.json` (dstack #543).
    fn write_far_status(&mut self) {
        let Sink::Far(f) = &self.sink else {
            return;
        };
        let reading = f.far.reading();
        let mut second = f.second;
        let grew = second.tick(reading.counts);
        let text = self.far_view(f, &reading, grew, far::status_json);
        let Sink::Far(f) = &mut self.sink else {
            return;
        };
        f.second = second;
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
        grew: Counts,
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
            capturing: self.fresh,
            stream: reading.stream,
            streams: reading.streams,
            counts: reading.counts,
            grew,
            waiting: None,
            overflows: s.fifo.overflows(),
            unix_ms: far::unix_ms_now(),
            dante_name: f.dante_name.as_deref(),
            outputs: &s.names,
            current: Some(self.current),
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
            // The second before the last status: the same counts the status
            // file shows.
            Sink::Far(f) => self.far_view(f, &f.far.reading(), f.second.grew(), far::line),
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

    /// Stops the device (its goodbyes sent) or the far thread, then the
    /// capture. A `clean` stop (Ctrl+C) removes the far status file; a run
    /// that ended on an error leaves it, so dtray shows the far sender as
    /// stopped (red) instead of dropping its line.
    pub fn stop(mut self, clean: bool) {
        match self.sink {
            Sink::Dante(d) => {
                let stopped = d.link.stop();
                tracing::info!(?stopped, "dsend: stopped");
            }
            Sink::Far(f) => {
                f.far.stop();
                if clean && let Err(e) = far::remove_status(&f.status) {
                    tracing::warn!(file = %f.status.display(), "dsend: the far status: {e}");
                }
                tracing::info!("dsend: the far thread stopped");
            }
        }
        self.capturing = None;
    }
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
