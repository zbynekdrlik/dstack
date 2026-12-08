// SPDX-License-Identifier: MIT OR Apache-2.0

//! The soak's path (dstack #304), shared by the simulated cases
//! (`tests/soak.rs`) and the real-time one (`tests/soak_real_time.rs`):
//! dlink's real app path in OBS's shape, the app's ends of its bridges and
//! the counts a case reads.

// Each test binary uses its own part of the harness.
#![allow(dead_code)]

use std::f64::consts::TAU;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use dlink::bridge::{self, AppBuffer, Fifo, Player, Stats};
use dlink::{Block, Config, Map, Process, Rated};
use dstack::clock::to_samples;
use dstack::media::ring::Ring;
use dstack::media::rx::RxShared;
use dstack::media::tx::{Scheduling, TxFill, TxShared};
use dstack::peer::tone::ToneCheck;
use dstack::stream::{Pump, PumpStats, Timing};

/// The app's rate and the device's (stream-snv: OBS at 48 kHz, the site's
/// 96 kHz network).
pub(crate) const APP_RATE: u32 = 48_000;
pub(crate) const DEVICE_RATE: u32 = 96_000;
/// The device's block (dlink's default) and the app block it makes.
pub(crate) const BLOCK: u64 = 128;
pub(crate) const APP_BLOCK: u64 = 64;
/// OBS's audio tick, app frames.
pub(crate) const CHUNK: usize = 1024;
/// The channels each way (OBS's program L/R; the RX pair).
pub(crate) const CHANNELS: usize = 2;
/// W: inside it the 8 ms late wakes the owner named (#304).
pub(crate) const W_NS: u64 = 9_000_000;
/// The media clock's start (1000 s) and the app clock's reading there.
pub(crate) const T0: u64 = 1_000_000_000_000;
pub(crate) const APP0: i64 = 7_000_000_000;
pub(crate) const SECOND: u64 = 1_000_000_000;
pub(crate) const MS: u64 = 1_000_000;

/// One app block as the app saw it: its start (app frames) and play time.
pub(crate) type Mark = (Option<u64>, Option<i64>);

/// The app's processor at its own rate (inside [`Rated`]): OBS's
/// dante-input shape. Its TX side is [`TxSide`], run inside it on the
/// pump's path, or apart by the TX thread on the pulled path (dstack
/// #363: `tx` is `None` then).
pub(crate) struct App {
    pub(crate) tx: Option<TxSide>,
    /// The RX bridge's FIFO (the app's own player reads it).
    pub(crate) rx: Arc<Fifo>,
    /// Each block's start and play time, for the test.
    pub(crate) marks: Arc<Mutex<Vec<Mark>>>,
}

/// The app's TX side: the TX bridge (the app's own writes, converted to
/// the device's clock) and the check of what it sends.
pub(crate) struct TxSide {
    pub(crate) tx: Player,
    /// Interleaved TX frames of one block.
    pub(crate) out: Vec<f64>,
    /// The TX output's left channel, checked for continuity as a receiver
    /// hears it (the peer's tone check, dstack #305): any discontinuity,
    /// counted by the player or not.
    pub(crate) tx_tone: ToneCheck,
    pub(crate) tx_left: Vec<f64>,
    pub(crate) tx_tone_gaps: Arc<std::sync::atomic::AtomicU64>,
    /// The tone check has locked on the TX tone ([`ToneCheck::fit`]).
    pub(crate) tx_tone_locked: Arc<std::sync::atomic::AtomicBool>,
}

impl TxSide {
    /// Fills `block`'s outputs from the TX bridge and checks the tone.
    fn fill(&mut self, block: &mut Block<'_>) {
        let frames = block.frames();
        let out = &mut self.out[..frames * CHANNELS];
        self.tx.fill_at(block.start(), out, CHANNELS, |x| x);
        for (f, y) in self.tx_left[..frames].iter_mut().enumerate() {
            *y = out[f * CHANNELS];
        }
        self.tx_tone.block(&self.tx_left[..frames]);
        self.tx_tone_gaps
            .store(self.tx_tone.gaps(), std::sync::atomic::Ordering::Relaxed);
        self.tx_tone_locked.store(
            self.tx_tone.fit().is_some(),
            std::sync::atomic::Ordering::Relaxed,
        );
        for c in 0..CHANNELS {
            for (f, y) in block.output(c).iter_mut().enumerate() {
                *y = out[f * CHANNELS + c];
            }
        }
    }
}

/// The TX side alone: the TX pull's processor (dstack #363).
impl Process for TxSide {
    fn process(&mut self, block: &mut Block<'_>) {
        self.fill(block);
    }
}

impl Process for App {
    fn process(&mut self, block: &mut Block<'_>) {
        if let Some(tx) = self.tx.as_mut() {
            tx.fill(block);
        }
        let frames = block.frames();
        let input = [block.input(0), block.input(1)];
        self.rx.push_with(frames, |f, c| input[c][f]);
        self.marks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((block.start(), block.play_at()));
    }
}

/// The device's config: stream-snv's shape (#303).
pub(crate) fn config(dir: &std::path::Path) -> Config {
    Config::new("soak", dir.join("state.toml"))
        .rx(["In L", "In R"])
        .tx(["Out L", "Out R"])
        .sample_rate(APP_RATE)
        .network_rate(DEVICE_RATE)
        .work_margin_ns(W_NS)
        .flow_slots(1)
        .app_buffer(bridge::chunk_ns(CHUNK as u64, APP_RATE), None)
}

/// The path, built as dlink builds it: the pump, the TX pull on the pulled
/// path, and the app's ends of its bridges.
pub(crate) struct Path {
    pub(crate) pump: Pump<Rated<App>>,
    pub(crate) fill: Option<Pulled>,
    pub(crate) ends: Ends,
}

/// The pulled TX path (dstack #363): the TX thread's fill of the TX side
/// (behind its own `Rated`, no RX side), the engine rings it writes and
/// the flows' lag bound it catches up within.
pub(crate) struct Pulled {
    pub(crate) fill: TxFill,
    pub(crate) engine: Vec<Option<Ring>>,
    pub(crate) max_lag: u64,
}

impl Pulled {
    /// The TX thread's pass at media time `now_ns`: every block due.
    pub(crate) fn pass(&mut self, now_ns: u64) {
        self.fill.fill_due(
            to_samples(now_ns, DEVICE_RATE),
            self.max_lag,
            &self.engine,
            0,
        );
    }

    /// When the fill's next block is due, ns.
    pub(crate) fn wake_ns(&self) -> u64 {
        self.fill.wake_ns(DEVICE_RATE).expect("a started fill")
    }
}

/// The app's ends of the bridges and the counts the test reads.
pub(crate) struct Ends {
    pub(crate) pump_stats: Arc<PumpStats>,
    pub(crate) timing: Timing,
    /// The app's TX writes.
    pub(crate) tx_fifo: Arc<Fifo>,
    pub(crate) tx_stats: Arc<Stats>,
    /// The app's RX reads.
    pub(crate) rx_player: Player,
    pub(crate) rx_stats: Arc<Stats>,
    /// The RX bridge's FIFO, which the pump writes and the app's
    /// `rx_player` reads (its depth before a read, dstack #339).
    pub(crate) rx_fifo: Arc<Fifo>,
    /// Both bridges' target and the app's chunk (dstack #339: what a TX
    /// re-centre takes).
    pub(crate) buffer: AppBuffer,
    pub(crate) marks: Arc<Mutex<Vec<Mark>>>,
    /// The TX output's tone gaps ([`App::tx_tone`]).
    pub(crate) tx_tone_gaps: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) tx_tone_locked: Arc<std::sync::atomic::AtomicBool>,
    /// The app's clock the TX FIFO stamps its writes on and its player
    /// reads ([`Fifo::with_clock`], dstack #303), ns: set by a simulation
    /// before each event ([`simulated_path`]); unused on the real clock.
    pub(crate) app_ns: Arc<AtomicI64>,
    /// The media threads' scheduling record (the pump's priority outcome,
    /// dstack #567: what the profile gave the real thread).
    pub(crate) scheduling: Arc<Scheduling>,
    pub(crate) _dir: tempfile::TempDir,
}

impl Ends {
    /// The app's clock reads `ns` from now on (a simulated path).
    pub(crate) fn set_app_ns(&self, ns: i64) {
        self.app_ns.store(ns, Ordering::Relaxed);
    }
}

/// The path on the box's real clocks (the real-time case), in dlink's
/// timing profile (set for the process here, as a dlink start does).
pub(crate) fn path() -> Path {
    path_on(false, false)
}

/// The path whose TX FIFO stamps on the simulated app clock
/// ([`Ends::set_app_ns`]); its TX side pulled by the TX thread when
/// `pulled` (dstack #363), else run by the pump.
pub(crate) fn simulated_path(pulled: bool) -> Path {
    path_on(true, pulled)
}

fn path_on(simulated: bool, pulled: bool) -> Path {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path());
    let cfg = config.device().expect("the soak's config");
    let buffer: AppBuffer = config.bridge_buffer().expect("an app buffer");
    // On the box's real clocks the process runs dlink's timing profile, as
    // a dlink start sets it (`host::prepare_on`; dstack #567): the pump's
    // priority and wait read it. Left at the default (low latency), the
    // pump on Windows spun every wait whole at a raised priority, yielding
    // each turn: a shape no dlink app runs, and the likely cause of the
    // app thread's tick-long holds on windows-2025 (inferred, not A/B
    // proven). The start's other process switches (the spin tail, the
    // escape, the no-yield tail) are read only by a spun wait, which the
    // normal profile never makes, so the profile alone is a dlink start's.
    if !simulated {
        assert!(
            dstack::clock::set_profile(cfg.timing),
            "the process runs the {:?} profile, the device asks {:?}",
            dstack::clock::profile(),
            cfg.timing
        );
    }
    let timing = Timing::of(&cfg);
    assert_eq!(timing.block, BLOCK);
    assert_eq!(timing.margin, to_samples(W_NS, DEVICE_RATE));

    let app_ns = Arc::new(AtomicI64::new(APP0));
    let tx_fifo = bridge::fifo_for(CHANNELS, APP_RATE);
    let tx_fifo = Arc::new(if simulated {
        let app_ns = Arc::clone(&app_ns);
        tx_fifo.with_clock(Arc::new(move || app_ns.load(Ordering::Relaxed)))
    } else {
        tx_fifo
    });
    let tx_stats = Arc::new(Stats::default());
    let tx = Player::new(
        Arc::clone(&tx_fifo),
        APP_RATE,
        APP_RATE,
        buffer,
        // The app writes the TX FIFO, its tick at a time.
        buffer.chunk_ns(),
        Arc::clone(&tx_stats),
    )
    .unwrap();
    let rx_fifo = Arc::new(bridge::fifo_for(CHANNELS, APP_RATE));
    let rx_stats = Arc::new(Stats::default());
    let rx_player = Player::new(
        Arc::clone(&rx_fifo),
        APP_RATE,
        APP_RATE,
        buffer,
        // The pump writes the RX FIFO, a block at a time (dstack #317).
        buffer.block_ns(),
        Arc::clone(&rx_stats),
    )
    .unwrap();
    let marks = Arc::new(Mutex::new(Vec::new()));
    let tx_tone_gaps = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let tx_tone_locked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let side = TxSide {
        tx_tone_locked: Arc::clone(&tx_tone_locked),
        tx_tone: ToneCheck::default(),
        tx_left: vec![0.0; 4 * CHUNK],
        tx_tone_gaps: Arc::clone(&tx_tone_gaps),
        tx,
        out: vec![0.0; 4 * CHUNK * CHANNELS],
    };
    let (pumped, pulled_side) = if pulled {
        (None, Some(side))
    } else {
        (Some(side), None)
    };
    let app = App {
        tx: pumped,
        rx: Arc::clone(&rx_fifo),
        marks: Arc::clone(&marks),
    };
    let pump_tx: Vec<usize> = if pulled { Vec::new() } else { vec![0, 1] };
    let rated = Rated::new(
        app,
        DEVICE_RATE,
        APP_RATE,
        BLOCK as usize,
        CHANNELS,
        pump_tx.len(),
    )
    .unwrap();

    let rings: Arc<[Ring]> = (0..cfg.rx.len()).map(|_| Ring::new()).collect();
    let rx = Arc::new(
        RxShared::with_slots(
            DEVICE_RATE,
            std::net::Ipv4Addr::LOCALHOST,
            Arc::clone(&rings),
            None,
            1,
        )
        .unwrap(),
    );
    let tx_shared = Arc::new(
        TxShared::new(
            cfg.clone(),
            std::net::Ipv4Addr::LOCALHOST,
            rings,
            1,
            &[0, 1],
        )
        .unwrap(),
    );
    // dlink's `Link::start_tx_pulling`: the TX side behind its own TX
    // converter, no RX side, on the TX thread.
    let fill = pulled_side.map(|side| Pulled {
        fill: TxFill::new(
            Box::new(Rated::new(side, DEVICE_RATE, APP_RATE, BLOCK as usize, 0, CHANNELS).unwrap()),
            vec![0, 1],
            timing,
            24,
            Arc::clone(&rx),
        ),
        engine: vec![Some(Ring::new()), Some(Ring::new())],
        max_lag: dstack::clock::latency_samples(cfg.advertised_latency_ns(), DEVICE_RATE),
    });
    let pump_stats = Arc::new(PumpStats::new(timing, DEVICE_RATE));
    let scheduling = Arc::clone(tx_shared.scheduling());
    let pump = Pump::new(
        rated,
        Map {
            rx: vec![0, 1],
            tx: pump_tx,
        },
        timing,
        24,
        rx,
        tx_shared,
        Arc::clone(&pump_stats),
    );
    Path {
        pump,
        fill,
        ends: Ends {
            pump_stats,
            timing,
            tx_fifo,
            tx_stats,
            rx_player,
            rx_stats,
            rx_fifo,
            buffer,
            marks,
            tx_tone_gaps,
            tx_tone_locked,
            app_ns,
            scheduling,
            _dir: dir,
        },
    }
}

/// The app's tick: `CHUNK` frames of a 1 kHz tone written to TX, `CHUNK`
/// frames read from RX.
pub(crate) struct Ticker {
    pub(crate) written: u64,
    pub(crate) rx_out: Vec<f64>,
}

impl Ticker {
    pub(crate) fn new() -> Self {
        Ticker {
            written: 0,
            rx_out: vec![0.0; CHUNK * CHANNELS],
        }
    }

    pub(crate) fn tick(&mut self, p: &mut Ends) {
        let at = self.written;
        p.tx_fifo.push_with(CHUNK, |f, _| {
            0.25 * (TAU * 1000.0 * (at + f as u64) as f64 / f64::from(APP_RATE)).sin()
        });
        self.written += CHUNK as u64;
        p.rx_player.fill_with(&mut self.rx_out, CHANNELS, |x| x);
    }
}

/// The bridges' counts at one moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Counts {
    pub(crate) at_ns: u64,
    pub(crate) tx_underruns: u64,
    pub(crate) tx_recentres: u64,
    /// The TX player's resyncs (a block start the pump skipped, dstack #303).
    pub(crate) tx_resyncs: u64,
    pub(crate) rx_underruns: u64,
    pub(crate) rx_recentres: u64,
    pub(crate) tx_ppm: f64,
    pub(crate) rx_ppm: f64,
    /// The TX output's tone gaps, counted or not ([`App::tx_tone`]).
    pub(crate) tx_tone_gaps: u64,
}

impl Counts {
    pub(crate) fn of(p: &Ends, at_ns: u64) -> Self {
        Counts {
            at_ns,
            tx_underruns: p.tx_stats.underruns(),
            tx_recentres: p.tx_stats.recentres(),
            tx_resyncs: p.tx_stats.resyncs(),
            rx_underruns: p.rx_stats.underruns(),
            rx_recentres: p.rx_stats.recentres(),
            tx_ppm: p.tx_stats.ppm(),
            rx_ppm: p.rx_stats.ppm(),
            tx_tone_gaps: p.tx_tone_gaps.load(std::sync::atomic::Ordering::Relaxed),
        }
    }

    /// The TX side's gap counters (dropouts and excess re-centres; up to
    /// v0.6.139 a floor deficit counted in both, so only a change of the
    /// sum is read, as one gap).
    pub(crate) fn tx_sum(&self) -> u64 {
        self.tx_underruns + self.tx_recentres
    }

    /// Every counted TX event a tone break may come from: the gap
    /// counters and the resyncs. Not the converter errors, on purpose: one
    /// must never happen, so its break stays unaccounted and fails the gate.
    pub(crate) fn tx_events(&self) -> u64 {
        self.tx_sum() + self.tx_resyncs
    }

    /// The RX side's.
    pub(crate) fn rx_sum(&self) -> u64 {
        self.rx_underruns + self.rx_recentres
    }
}
