// SPDX-License-Identifier: MIT OR Apache-2.0

//! dlink: the Dante device an application embeds (owner, 2.11.2026,
//! dstack #68). OBS, SongPlayer, the intercom and whatever comes next
//! carry it in their own process and appear on the Dante network as a
//! device of their own, under their own name.
//!
//! Its media clock is dsync's in-process follower (dsync-ptp) when it is
//! locked, and the PC's dsync service otherwise: it works whether the
//! service runs or not, and is never worse than it (owner, 2.11.2026). On
//! Linux the follower needs port 319 (CAP_NET_BIND_SERVICE); without it
//! the device logs why and runs on the service. On Windows it needs Npcap
//! (loaded at run time, dsync v1.27); without it the device logs why and
//! runs on the service.
//!
//! It needs no low latency, and it asks the app for no real-time setup.
//! Its media threads run unpinned and wait on the high-resolution timer
//! without spinning a core. On Windows they ask THREAD_PRIORITY_HIGHEST
//! within the process's normal class, join MMCSS "Pro Audio" at
//! AVRT_PRIORITY_HIGH (so an app's own MMCSS audio threads no longer
//! outrank them; dstack #1; where MMCSS is off the status and the log
//! report the priority read back, dstack #461) and opt out of power
//! throttling, all without privilege, for our threads only, nothing
//! process-wide; elsewhere they run at normal priority. Very low latency is a different situation, for
//! iemmixer and dasio, which use `dstack` directly with its `low_latency`
//! profile.
//!
//! # The latency, in named terms
//!
//! A dlink device's latency is three named terms, each with its value and
//! who sets it (owner, ROZHODNUTÉ 12.11.2026, dstack #244; it replaces the
//! single 15 ms budget of dstack #68 and #1):
//!
//! - (a) the Dante network latency ([`Config::network_latency_ns`], per
//!   device): the subscription's latency as Dante Controller shows it (0.25,
//!   0.5, 1, 2 or 5 ms). 1 ms unless set ([`NETWORK_LATENCY_NS`]).
//! - (b) the receive buffer ([`Config::receive_buffer_ns`], per device):
//!   this PC's room for the network and the pump's wake and pass (the
//!   hand-off lead H below is taken out of it), sized from
//!   measurement (the status's `wake_delay_us`, `wake_delay_peak_us`,
//!   `wake_delay_p50/p99/p999_us`, and the measured `network_latency_*_us`;
//!   dstack #234). An app without a status socket reads the same from the
//!   once-a-minute INFO line `RX flow timing in the last minute` per RX
//!   flow (wake p50/p99/p99.9/max, network latency min/p99/max).
//! - (c) the app hand-off, computed by dlink and stated: on the RX side the
//!   pump's block B ([`Config::block`], 128 frames unless set; dstack #90)
//!   plus the rate converter's RX delay ([`Rated`], [`rated::delay_ns`]);
//!   on the TX side the pump's work margin W plus the converter's TX delay.
//!
//! The device's Dante latency P = (a) + (b), in whole samples (rounded up).
//! P is what its RX plays out at, measured from the sender's media-clock
//! stamp, and what its TX channels advertise (ARC) and Dante Controller
//! shows. The RX path (a sample's stamp to the app's block) is P + (c) RX;
//! the TX path (the app's output to a receiver's playout) is (c) TX + P.
//! [`split`] gives every term ([`Split`]), and the device logs them at its
//! start, one line each ([`Split::lines`]), never as one lump.
//!
//! The hand-off lead H (dstack #476, the owner's ROZHODNUTÉ of
//! 21.11.2026): every device with RX channels hands each block to the app
//! H before its [`Block::play_at`], H = 30 % of P rounded down to whole
//! samples ([`Split::handoff_lead`], `dstack::stream::handoff_lead`; obs's
//! P 13.041666 ms gives 3.906 ms, 5 ms gives 1.5 ms, 40 ms gives 12 ms),
//! taken out of (b) and never more than (b), so no flow is read under (a)
//! ((a) 5 ms + (b) 1 ms gives 1 ms; the start line then says "all of
//! (b)"): the pump is due at P - H past a block's last sample
//! and reads the flows there, so P, `play_at` and the RX path P + (c) stay
//! as they are. A pump that wakes late by under H still hands the block
//! before its `play_at`. A Dante Controller latency keeps the same share
//! of the new P. A transmitter that advertises more than P - H is read
//! that much later, in whole blocks (logged once at its grant, `RX flow
//! read later: ...`), and `play_at` moves with the read. The pump's D
//! (`engine.offset`) is B + P + W - H, so its TX stamps stay W after its
//! wake: the TX path does not move. An app that pulls its RX itself
//! ([`Link::start_pulling`]) gets no block from the pump and no lead.
//!
//! W is how late the pump may run and lose nothing. A pump more than W, and
//! more than 15 ms ([`RX_WORK_MARGIN_NS`], or the app's own
//! [`Config::rx_work_margin_ns`], dstack #705), behind a block starts its
//! schedule again, and the skipped blocks are lost on both sides
//! (`dstack::stream::Blocks`; dstack #1: 2 ms restarted on a loaded PC). On
//! a device with both directions a pump between the two still hands the app
//! every received block, late; only the outputs whose time has passed are
//! lost (dstack #688, `writes_after_send` in the pump's warning). An app
//! that pulls its RX itself has W alone.
//! On a device with TX it is in the TX path and 6 ms unless set
//! ([`WORK_MARGIN_NS`], room for the 2.7 to 3.6 ms preemptions seen on
//! loaded PCs, where a dlink app's threads run unpinned and without real
//! time). An RX-only device's W is in none of its paths (a late block only
//! reaches the app later), so it is 15 ms ([`RX_WORK_MARGIN_NS`]; v0.6.32,
//! dstack #1: OBS on a loaded PC was preempted about 6 ms). W is at least
//! the block and 2 ms ([`least_work_margin`]). The default W of a device
//! with TX gives way, as up to v0.6.105, where the old 15 ms path left no
//! room for both it and P's TX floor (a converter's long TX delay: a
//! 22.05 kHz app on a 96 kHz network gets W 2.29 ms); a W the app sets
//! never gives way.
//!
//! P has a floor: on a device with TX, a TX packet's own age when it leaves
//! ([`tx_floor_ns`]: the most frames in a packet + the TX margin + 4 ms of
//! lateness, 4.58 ms at 96 kHz, 4.92 ms at 48 kHz; dstack #1), and
//! [`MIN_LATENCY_NS`] (4 ms) on an RX-only device. [`Config::device`]
//! refuses (a) + (b) under it, with the floor named. A latency Dante
//! Controller sets on the device replaces P (it is kept in the state file).
//!
//! ## The defaults keep the latency of v0.6.105
//!
//! An app that sets no receive buffer gets the P, W and paths it had under
//! the old 15 ms budget ([`REFERENCE_PATH_NS`]), for every config: 15 ms
//! less the work of the directions the device has (the larger direction's
//! when it has both), at least the floor; its (b) is that P less 1 ms.
//! Setting (a) alone moves P by the difference (the terms are
//! independent), never under the floor. At block 128, W 6 ms with TX:
//!
//! | Device | App | Directions | (a) | (b) | P | (c) RX | (c) TX |
//! |---|---|---|---|---|---|---|---|
//! | 48 kHz | 48 kHz | both | 1 ms | 8 ms | 9 ms | 2.67 ms | 6 ms |
//! | 96 kHz | 96 kHz | both | 1 ms | 8 ms | 9 ms | 1.33 ms | 6 ms |
//! | 96 kHz | 48 kHz | both | 1 ms | 7.36 ms | 8.36 ms | 1.33 + 0.63 ms | 6 + 0.64 ms |
//! | 96 kHz | 44.1 kHz | both | 1 ms | 4.92 ms | 5.92 ms | 1.33 + 1.32 ms | 6 + 3.08 ms |
//! | 48 kHz | 48 kHz | RX | 1 ms | 11.33 ms | 12.33 ms | 2.67 ms | |
//! | 96 kHz | 96 kHz | RX | 1 ms | 12.67 ms | 13.67 ms | 1.33 ms | |
//! | 96 kHz | 48 kHz | RX | 1 ms | 12.04 ms | 13.04 ms | 1.33 + 0.63 ms | |
//!
//! The last row is OBS on the editing PC: P 13.041666 ms = (a) 1 ms + (b)
//! 12.041666 ms, RX path 15 ms. A config the old budget could not hold
//! (an 8, 11.025 or 16 kHz app, whose filters alone take up to about
//! 19 ms; a 22.05 or 32 kHz app on a 44.1 or 48 kHz device) now starts at
//! P's floor instead of being refused. Our TX looped into our own RX takes the two
//! paths less the one P they share ((c) TX + P + (c) RX): the
//! whole-device test measures it.
//!
//! # An app on its own clock
//!
//! An app whose audio runs on its own clock (OBS's mix, a sound card)
//! cannot hand it to the pump block for block: the two clocks drift. The
//! app writes a [`bridge::Fifo`] (made with [`bridge::fifo_for`]) on its
//! own audio thread, and its [`Process`] fills the device's block with
//! [`bridge::Player::fill_at`] (`block.start()` as the start, so a block
//! the pump skipped resyncs the player once; dstack #303), which converts
//! from the app's rate and
//! steers the FIFO's depth against the drift ([`bridge`]; dsend's path,
//! dstack #241). Neither side takes a lock or allocates. That depth adds
//! to the path above: the app buffer, a fixed term the app states with
//! [`Config::app_buffer`] (its chunk, and a configured value that wins;
//! dstack #247) and the device logs at its start; [`Config::bridge_buffer`]
//! gives it to the [`bridge::Player`].
//!
//! The RX side, an app that takes the device's blocks and hands them to
//! its own clock (OBS's dante-input), stamps each block it pushes with
//! [`Block::play_at`] (dstack #295): the time the app plays the block, the
//! block's media start + the RX path P + (c) the device logs (the block
//! reaches the app the hand-off lead H before it, dstack #476), in the
//! app's monotonic clock (Linux's
//! `CLOCK_MONOTONIC`, Windows' raw QPC in ns: OBS's `os_gettime_ns`;
//! [`dstack::clock::app_monotonic_ns`]). For OBS that is
//! `obs_source_output_audio`'s `timestamp`. Stamped by the block's
//! `play_at` rather than by the time it is pushed, the app's own buffering
//! places the audio at one fixed latency at every start, whatever the
//! phase between the first block and the app's tick (a restart of OBS
//! moved it by one 1024-frame tick, 21.3 ms, before). The pump reads the
//! app's clock, the media clock and the app's clock again at each wake and
//! filters their offset (dstack #295 step 2: a read torn by a preemption is
//! rejected, the drift followed at most 100 ppm, a real step taken after 3
//! wakes with a warning), so `play_at` follows their drift and never jumps
//! on a torn read; a clock re-anchor moves the blocks' media starts by its
//! step and leaves `play_at` running on in the app's clock.
//! `play_at` is `None` while the device has no media clock.
//!
//! # Debug builds with a rate converter
//!
//! A device whose app rate differs from the network's runs the converter
//! ([`Rated`], `dstack-resample` over rubato) inside the pump's block.
//! Unoptimised, rubato takes longer than a block: intercom's debug tests
//! (a 48 kHz app on a 96 kHz device, block 1.33 ms) overran every block,
//! the longest 2.84 ms, and the tone broke (dstack #1, 4.11.2026); at
//! opt-level 3 the same block took at most 0.14 ms with no overrun. Cargo
//! takes profiles only from the top workspace, so a consumer that runs a
//! converting device in a debug build or its tests sets, in its own
//! workspace `Cargo.toml` (as dstack's own does):
//!
//! ```toml
//! [profile.dev.package.rubato]
//! opt-level = 3
//!
//! [profile.dev.package.dstack-resample]
//! opt-level = 3
//! ```
//!
//! A pump that overruns or restarts logs `engine pump lost or overran
//! blocks this second` once a second, with its `overruns` and that
//! second's longest block, `max_process_us` (dstack 0.6.25; that second's
//! since 0.6.32, the longest since the start before). Since 0.6.158 the
//! line splits the lost time by cause (dstack #354): `oversleep_max_us`
//! (the pump's sleep returned that late: the scheduler's), `drain_max_us`
//! and `drain_max_datagrams` (its socket drain before a block) and
//! `max_process_cpu_us` (a block's thread CPU time on Linux, `-` elsewhere:
//! far under `max_process_us`, the block was preempted, not slow).
//! Since 0.6.236 it also carries `pass_max_us` and `pass_max_cpu_us`
//! (dstack #408): that second's longest pass from its clock read to its
//! sleep's ask, and the largest pass's thread CPU time (`-` where
//! unmeasured). A late wake with a small `oversleep_max_us` and a
//! `pass_max_us` near its lateness lost the time in the pass before it;
//! far over `pass_max_cpu_us`, the thread was not run there.
//! Since 1.0.3 it carries `runq_wait_max_us` (dstack #526, Linux, `-`
//! elsewhere): the most time the pump's thread spent ready without a CPU
//! in one tick of 250 ms, all its waits together. Beside a large `oversleep_max_us`: close to
//! it (a little under is normal), other work held the CPU; a small part of
//! it, the thread was woken late, not starved.
//! A pump that owns no channels (every TX channel pulled by the TX thread,
//! no RX channel: dsend's) loses no audio when it re-bootstraps or
//! overruns, so since dstack #461 its second is an info line, `engine pump
//! re-bootstrapped or overran this second: it owns no channels, no audio
//! lost`, with the same fields.
//!
//! ```no_run
//! use dlink::{Block, Config, Link, Map, Place, Process};
//!
//! struct Gain;
//! impl Process for Gain {
//!     fn process(&mut self, block: &mut Block<'_>) {
//!         let input = block.input(0).to_vec();
//!         for (out, x) in block.output(0).iter_mut().zip(input) {
//!             *out = x * 0.5;
//!         }
//!     }
//! }
//!
//! let config = Config::new("songplayer", "/var/lib/songplayer/dlink.toml")
//!     .rx(["In L", "In R"])
//!     .tx(["Out L", "Out R"]);
//! let map = Map { rx: vec![0, 1], tx: vec![0, 1] };
//! let link = Link::start(&config, &Place::Iface("eth1".into()), map, Gain).unwrap();
//! // ... the app runs ...
//! link.stop();
//! ```

// The rtsan CI job (nightly, `--cfg iem_rtsan`) marks the RX pull's ring
// read (`bridge::pull`) as a real-time context (dstack #307).
#![cfg_attr(iem_rtsan, feature(sanitize))]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

pub use clock::Clock;
pub use dstack::daemon::Place;
pub use dstack::daemon::media::{Media, RxChannel};
pub use dstack::device::DeviceConfig;
pub use dstack::host::{HostError, Stopped};
pub use dstack::media::rx::RxDestinations;
pub use dstack::stream::Map;
pub use dstack::subscribe::{SubState, SubStatus};
pub use dstack_audio_io::{Block, Process};

pub mod bridge;
// The run's rotating log file (dlisten, dsend and dtray's tray on
// Windows): moved from dstack-endpoint so dtray, which must not depend on
// dstack-endpoint (cpal), shares it (dstack #571); now dstack's, so
// dmdns's Windows service shares it too (dstack #612).
pub use dstack::logfile;
pub mod rated;
pub mod slots;
pub mod tape;

mod clock;
mod kept;
mod latency;
mod pulling;
mod tx_pulling;

pub use kept::{Kept, KeptState, Phase};
use latency::rx_work_margin;
pub use latency::{
    Directions, MIN_LATENCY_NS, NETWORK_LATENCY_NS, REFERENCE_PATH_NS, RX_WORK_MARGIN_NS, Split,
    TX_LATE_NS, Terms, WORK_MARGIN_NS, default_work_margin, least_work_margin, ms, split,
    tx_floor_ns,
};
pub use rated::Rated;

use dstack::clock::TestClockPpm;
use dstack::daemon::PlaceWait;
use dstack::device::TimingProfile;
use dstack::embed::Embedded;
use dstack::media::bypass::FrameSender;

use pulling::{Launch, Pushed};

/// The sample rate unless the app sets one.
pub const SAMPLE_RATE: u32 = 48_000;
/// The pump's block unless the app sets one, frames (1.33 ms at 96 kHz,
/// 2.67 ms at 48 kHz): a quarter of the stack's wakes at block 32, and
/// four times the frames for each [`Rated`] call (dstack #90).
pub const BLOCK: u64 = 128;
/// The app rates dlink converts from and to, Hz.
pub const APP_RATES: std::ops::RangeInclusive<u32> = 8_000..=384_000;
/// How long [`Link::stop`] waits for the device's goodbyes.
pub const STOP_WAIT: Duration = Duration::from_secs(5);

/// What an app says about its device. Everything else is dlink's default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    name: String,
    state_file: PathBuf,
    rx: Vec<String>,
    tx: Vec<String>,
    sample_rate: u32,
    network_rate: Option<u32>,
    network_latency_ns: Option<u64>,
    receive_buffer_ns: Option<u64>,
    work_margin_ns: Option<u64>,
    rx_work_margin_ns: Option<u64>,
    /// The bridge app's chunk and its configured app buffer, ns (dstack
    /// #247).
    app_buffer: Option<(u64, Option<u64>)>,
    manufacturer: String,
    model: String,
    ports: Option<Ports>,
    process_id: Option<u16>,
    rx_port_base: Option<u16>,
    tx_port_base: Option<u16>,
    subscribe: Vec<(usize, String, String)>,
    flow_slots: Option<usize>,
    block: u64,
    frame_sender: Sender,
    test_clock_ppm: Option<TestClockPpm>,
    main_audio: bool,
}

/// The host's frame sender in a [`Config`] (compared by identity).
#[derive(Clone, Default)]
struct Sender(Option<Arc<dyn FrameSender>>);

impl std::fmt::Debug for Sender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() { "Some(..)" } else { "None" })
    }
}

impl PartialEq for Sender {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        }
    }
}

impl Eq for Sender {}

/// A device's own control ports, for a second device on one address (the
/// first keeps Dante's defaults: ARC 4440, CMC 8800, flows 4455).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ports {
    pub arc: u16,
    pub cmc: u16,
    pub flows: u16,
}

impl Config {
    /// A device named `name` (the name Dante Controller lists: 1 to 31 of
    /// A-Z a-z 0-9 and '-'), keeping what Dante Controller sets (names,
    /// subscriptions, latency) in `state_file`. No channels yet.
    pub fn new(name: impl Into<String>, state_file: impl Into<PathBuf>) -> Self {
        Self {
            name: name.into(),
            state_file: state_file.into(),
            rx: Vec::new(),
            tx: Vec::new(),
            sample_rate: SAMPLE_RATE,
            network_rate: None,
            network_latency_ns: None,
            receive_buffer_ns: None,
            work_margin_ns: None,
            rx_work_margin_ns: None,
            app_buffer: None,
            manufacturer: "dlink".to_string(),
            model: "dlink".to_string(),
            ports: None,
            process_id: None,
            rx_port_base: None,
            tx_port_base: None,
            subscribe: Vec::new(),
            flow_slots: None,
            block: BLOCK,
            frame_sender: Sender::default(),
            test_clock_ppm: None,
            main_audio: false,
        }
    }

    /// The RX channels' names, in channel order.
    pub fn rx<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.rx = names.into_iter().map(Into::into).collect();
        self
    }

    /// The TX channels' names, in channel order.
    pub fn tx<S: Into<String>>(mut self, names: impl IntoIterator<Item = S>) -> Self {
        self.tx = names.into_iter().map(Into::into).collect();
        self
    }

    /// The app's sample rate, Hz: its blocks come at this rate.
    pub fn sample_rate(mut self, hz: u32) -> Self {
        self.sample_rate = hz;
        self
    }

    /// The network's sample rate, Hz, when it differs from the app's: the
    /// device runs at it (a Dante flow needs both ends at one rate), and
    /// [`Rated`] converts between it and the app's rate on the device's
    /// clock (dstack #90: 96 kHz on the site, 48 kHz for the intercom and
    /// OBS). Unset: the app's rate.
    pub fn network_rate(mut self, hz: u32) -> Self {
        self.network_rate = Some(hz);
        self
    }

    /// The rate the device runs at: the network's, else the app's.
    pub fn device_rate(&self) -> u32 {
        self.network_rate.unwrap_or(self.sample_rate)
    }

    /// Whether the app's rate differs from the device's ([`Rated`] runs).
    pub fn converts(&self) -> bool {
        self.device_rate() != self.sample_rate
    }

    /// (a), the Dante network latency of this device's subscriptions, ns
    /// ([`NETWORK_LATENCY_NS`], 1 ms, unless set): what Dante Controller
    /// shows as the latency (0.25, 0.5, 1, 2 or 5 ms; about 1 ms or less on
    /// a one-switch gigabit VLAN with a hardware sender). The device's
    /// Dante latency P is this plus the receive buffer ([`split`], dstack
    /// #244).
    pub fn network_latency_ns(mut self, ns: u64) -> Self {
        self.network_latency_ns = Some(ns);
        self
    }

    /// (b), the receive buffer, ns: this PC's room for the network and the
    /// pump's wake and pass, sized from measurement (the status's
    /// `wake_delay_us` and `wake_delay_peak_us`; dstack #234, #244); the
    /// hand-off lead H (30 % of P, dstack #476) is taken out of it, so a
    /// flow is read at P - H. P = (a) + (b). Unset, it is
    /// what keeps P as it was up to v0.6.105 ([`REFERENCE_PATH_NS`]): the
    /// default changes no app's latency. A P under its floor
    /// ([`MIN_LATENCY_NS`], or [`tx_floor_ns`] with TX) is refused by
    /// [`Config::device`] with the other problems.
    pub fn receive_buffer_ns(mut self, ns: u64) -> Self {
        self.receive_buffer_ns = Some(ns);
        self
    }

    /// W, the pump's work margin, ns: how late the pump may run and still
    /// deliver its output in time (dstack #1); its schedule starts again
    /// past W, or past [`Config::rx_work_margin_ns`] (15 ms unless set)
    /// where that is more and the device has RX (dstack #688). On a device with TX it is in the
    /// TX path ([`Split::tx_handoff_ns`]); an RX-only device's W is in none
    /// of its paths. Unset: [`WORK_MARGIN_NS`] with TX (giving way to P's TX
    /// floor as up to v0.6.105, [`split`]), [`RX_WORK_MARGIN_NS`] RX only. One under the block and 2 ms, or over
    /// `dstack::stream::MAX_WORK_MARGIN`, is refused by [`Config::device`].
    pub fn work_margin_ns(mut self, ns: u64) -> Self {
        self.work_margin_ns = Some(ns);
        self
    }

    /// How late the pump of a device with RX may still hand the app a
    /// received block, ns (dstack #705): the samples stand in the RX rings
    /// meanwhile, and only the outputs whose time has passed are lost. It is
    /// in no path and moves no latency. From W to
    /// `dstack::stream::MAX_WORK_MARGIN` (42.6 ms at 96 kHz, 85.3 ms at
    /// 48 kHz); [`Config::device`] refuses another. Unset:
    /// [`RX_WORK_MARGIN_NS`] (15 ms), or W where that is more.
    ///
    /// For an app that places each block by its [`Block::play_at`] and plays
    /// it later than that (OBS with a sync offset). An app that writes the
    /// blocks into a [`bridge::Fifo`] leaves it unset: its FIFO has run dry
    /// long before, and the blocks that then come at once only make it
    /// deeper. An app that pulls its RX itself gets no block from the pump,
    /// and a device without RX has none: it changes nothing there.
    pub fn rx_work_margin_ns(mut self, ns: u64) -> Self {
        self.rx_work_margin_ns = Some(ns);
        self
    }

    /// Whether the app is its computer's main audio (dstack #692), such as
    /// a mixer. On Windows with the MMCSS service switched off its media
    /// threads then run at level 23 (dstack #696), above every ordinary
    /// program, when the app has the right "Increase scheduling priority"
    /// (it runs elevated). Without it they run at
    /// THREAD_PRIORITY_TIME_CRITICAL (dstack #694), 15 in every process
    /// class below real time: above the app's other threads, but level with
    /// a program Windows lends 15 after 4 to 5 s without a processor; the
    /// log warns of it. The app needs no raised class in either case. The
    /// default (`false`) leaves them at the class's own level there, so an
    /// app beside the main audio takes no CPU from it. It changes nothing
    /// with MMCSS on, nor on Linux. What each thread got is in the status
    /// (`engine.threads[]`).
    pub fn main_audio(mut self, main_audio: bool) -> Self {
        self.main_audio = main_audio;
        self
    }

    /// An app on its own clock that bridges through [`bridge::Player`]
    /// (dstack #247): its fixed chunk, ns (the frames it hands or takes at
    /// once, [`bridge::chunk_ns`]: OBS 1024 frames at 48 kHz, an ASIO
    /// bridge its ASIO buffer, dsend and dlisten their WASAPI period), and
    /// the app buffer it configured, if any. The FIFO's target is that value,
    /// else the chunk and one pump block ([`bridge::AppBuffer`]); the device
    /// logs it at its start beside the other terms, and refuses one outside
    /// [`bridge::MIN_APP_BUFFER_NS`] to [`bridge::MAX_APP_BUFFER_NS`].
    pub fn app_buffer(mut self, chunk_ns: u64, set_ns: Option<u64>) -> Self {
        self.app_buffer = Some((chunk_ns, set_ns));
        self
    }

    /// The bridge FIFO's target of this device ([`Config::app_buffer`]),
    /// its pump block at the device's rate; `None` for an app that stated
    /// none (it does not bridge). Pass it to [`bridge::Player::new`], with
    /// the producer's chunk: the app's own for a FIFO the app writes (TX,
    /// [`bridge::AppBuffer::chunk_ns`]), the pump's block for one the pump
    /// writes (RX, [`bridge::AppBuffer::block_ns`]), the app's callback for
    /// one its callback pulls (RX through [`bridge::RxPull`],
    /// [`bridge::AppBuffer::chunk_ns`]).
    pub fn bridge_buffer(&self) -> Option<bridge::AppBuffer> {
        let (chunk, set) = self.app_buffer?;
        let block_ns = bridge::chunk_ns(self.block, self.device_rate());
        Some(bridge::AppBuffer::new(chunk, block_ns).set(set))
    }

    /// The latency terms this config sets ([`Terms`]).
    pub fn terms(&self) -> Terms {
        Terms {
            network_latency_ns: self.network_latency_ns,
            receive_buffer_ns: self.receive_buffer_ns,
            work_margin_ns: self.work_margin_ns,
        }
    }

    /// The directions the device has: RX with RX channels, TX with TX
    /// channels ([`Directions::of`]).
    pub fn directions(&self) -> Directions {
        Directions::of(!self.rx.is_empty(), !self.tx.is_empty())
    }

    /// This config's latency in named terms ([`split`]) for the directions
    /// it has ([`Config::directions`]): the Dante latency and its two
    /// terms, the app hand-off, the pump's margin and each direction's
    /// path.
    pub fn split(&self) -> Result<Split, String> {
        split(
            self.terms(),
            self.device_rate(),
            self.sample_rate,
            self.block,
            self.directions(),
        )
    }

    /// The manufacturer and model Dante Controller shows (both `dlink`
    /// unless set).
    pub fn product(mut self, manufacturer: impl Into<String>, model: impl Into<String>) -> Self {
        self.manufacturer = manufacturer.into();
        self.model = model.into();
        self
    }

    /// The control ports, when another device on the same address holds
    /// Dante's defaults (several apps on one PC, intercom#5).
    pub fn ports(mut self, ports: Ports) -> Self {
        self.ports = Some(ports);
        self
    }

    /// The process id that tells this device apart from the others on the
    /// same address (0 unless set; each device on an address needs its own).
    pub fn process_id(mut self, id: u16) -> Self {
        self.process_id = Some(id);
        self
    }

    /// The RX flows' ports from `base` (`base` to `base + 31`). Unset, the
    /// device takes its slot's block in the dstack flow range 29800-31847
    /// (RX 29800 + 64k, k = the ARC port - 4440; dstack #264), which the
    /// generic Dante-leg filter accepts: set it only to move the ports, and
    /// keep them inside that range (a start WARN otherwise).
    pub fn rx_port_base(mut self, base: u16) -> Self {
        self.rx_port_base = Some(base);
        self
    }

    /// The TX flows' ports from `base` (`base` to `base + 31`). Unset, the
    /// device takes its slot's TX block (its RX block + 32, dstack #264).
    /// Clear of the RX flows' ports and of every slot's ARC, flow-control
    /// and CMC ports (4440-4486, 8800-8831), or the config is refused;
    /// outside 29800-31847 a start WARN.
    pub fn tx_port_base(mut self, base: u16) -> Self {
        self.tx_port_base = Some(base);
        self
    }

    /// RX channel `rx` (from 1) receives `tx_channel` of `tx_device`, by
    /// their Dante names (intercom#5). It holds from the first start and
    /// whenever the state file says nothing of that channel. What Dante
    /// Controller does to it is saved there and wins: another source, and a
    /// source taken off (dstack #739), which stays off over a restart until
    /// a controller sets one.
    pub fn subscribe(
        mut self,
        rx: usize,
        tx_channel: impl Into<String>,
        tx_device: impl Into<String>,
    ) -> Self {
        self.subscribe
            .push((rx, tx_channel.into(), tx_device.into()));
        self
    }

    /// At most `n` TX flows and `n` RX flows at once (1 to 32; 32 unless
    /// set): the device opens a socket for each, so an app that needs one
    /// or two flows holds few sockets.
    pub fn flow_slots(mut self, n: usize) -> Self {
        self.flow_slots = Some(n);
        self
    }

    /// The pump's block, frames at the device's rate: one of
    /// `dstack::stream::BLOCKS` (16, 32, 64, 128 or 256; [`BLOCK`] unless
    /// set). Another is refused by [`Config::device`] with the other
    /// problems. A smaller block wakes the pump more often; a larger one
    /// adds to the path's latency.
    pub fn block(mut self, frames: u64) -> Self {
        self.block = frames;
        self
    }

    /// The host's kernel send path for the device's TX (dstack #1, Windows
    /// only): dstack writes whole Ethernet II frames and hands each TX pass's
    /// frames to `sender` in one call (`dstack::media::bypass::FrameSender`).
    /// Without one (and off Windows) TX goes through the UDP sockets.
    pub fn frame_sender(mut self, sender: Arc<dyn FrameSender>) -> Self {
        self.frame_sender = Sender(Some(sender));
        self
    }

    /// TEST ONLY (dstack #305): the device runs on the TEST system clock
    /// ([`Clock::System`], this machine's own clock, no PTP network) with
    /// `ppm` of skew against the app's clock
    /// (`dstack::clock::app_monotonic_ns`), so the app's clock and the
    /// media clock drift as in the field (about 6 ppm) on a CI
    /// runner with no grandmaster. [`Link::start`] and [`Link::start_until`]
    /// then start on the system clock; [`Link::start_on`] with any other
    /// clock refuses it. -1000 to 1000 ppm; logged as a warning at start.
    /// The device's config carries it as `test_clock_ppm`.
    pub fn test_clock_ppm(mut self, ppm: f64) -> Self {
        self.test_clock_ppm = Some(TestClockPpm(ppm));
        self
    }

    /// The clock [`Link::start`] and [`Link::start_until`] start on: the
    /// TEST system clock with a [`Config::test_clock_ppm`], else `usual`.
    pub fn clock(&self, usual: Clock) -> Clock {
        if self.test_clock_ppm.is_some() {
            Clock::System
        } else {
            usual
        }
    }

    /// The device config dstack runs: the normal timing profile, the
    /// app's block ([`BLOCK`] unless set), the Dante latency P and the
    /// pump's margin W from the config's [`split`], 24-bit. Every problem is
    /// listed, as a config file's would be (a latency under its floor
    /// first).
    pub fn device(&self) -> Result<DeviceConfig, Vec<String>> {
        self.checked().map(|(cfg, _)| cfg)
    }

    /// [`Config::device`] and the [`split`] it runs, one computation.
    fn checked(&self) -> Result<(DeviceConfig, Split), Vec<String>> {
        let mut t = toml::Table::new();
        t.insert("name".into(), self.name.clone().into());
        t.insert("manufacturer".into(), self.manufacturer.clone().into());
        t.insert("model".into(), self.model.clone().into());
        let rate = self.device_rate();
        if !APP_RATES.contains(&self.sample_rate) {
            return Err(vec![format!(
                "sample_rate {} must be between {} and {} Hz",
                self.sample_rate,
                APP_RATES.start(),
                APP_RATES.end()
            )]);
        }
        t.insert("sample_rate".into(), i64::from(rate).into());
        t.insert("encoding".into(), 24.into());
        // A latency under its floor (or a margin out of range) is listed
        // first; the device is checked at the floor and the default margin
        // meanwhile, for the other problems.
        let split = self.split();
        let (latency_ns, margin, network_ns) = match &split {
            Ok(s) => (s.latency_ns, s.margin, s.network_latency_ns),
            Err(_) => (
                MIN_LATENCY_NS,
                default_work_margin(rate, self.block, self.directions()),
                0,
            ),
        };
        t.insert("latency_ns".into(), to_int(latency_ns).into());
        t.insert("block".into(), to_int(self.block).into());
        t.insert("work_margin".into(), to_int(margin).into());
        // dstack #688: the RX side of a device that also sends waits as long
        // for a late pump as an RX-only one's; #705: or as long as the app
        // says.
        let (rx_margin, rx_margin_problem) =
            match rx_work_margin(self.rx_work_margin_ns, rate, margin, self.directions()) {
                Ok(m) => (m, None),
                Err(p) => (None, Some(p)),
            };
        if let Some(m) = rx_margin {
            t.insert("rx_work_margin".into(), to_int(m).into());
        }
        // dstack #476: the pump hands each RX block H before its play_at.
        t.insert("rx_handoff_lead".into(), self.directions().has_rx().into());
        // dstack #476: H is at most (b), so no flow is read under (a).
        t.insert("network_latency_ns".into(), to_int(network_ns).into());
        t.insert("timing".into(), "normal".into());
        t.insert("main_audio".into(), self.main_audio.into());
        t.insert(
            "state_file".into(),
            self.state_file.to_string_lossy().into_owned().into(),
        );
        if let Some(p) = self.ports {
            t.insert("arc_port".into(), i64::from(p.arc).into());
            t.insert("cmc_port".into(), i64::from(p.cmc).into());
            t.insert("flows_port".into(), i64::from(p.flows).into());
        }
        if let Some(id) = self.process_id {
            t.insert("process_id".into(), i64::from(id).into());
        }
        if let Some(n) = self.flow_slots {
            t.insert(
                "flow_slots".into(),
                to_int(u64::try_from(n).unwrap_or(u64::MAX)).into(),
            );
        }
        if let Some(base) = self.rx_port_base {
            t.insert("rx_port_base".into(), i64::from(base).into());
        }
        if let Some(base) = self.tx_port_base {
            t.insert("tx_port_base".into(), i64::from(base).into());
        }
        if !self.subscribe.is_empty() {
            let subs: Vec<toml::Value> = self
                .subscribe
                .iter()
                .map(|(rx, ch, dev)| {
                    let mut s = toml::Table::new();
                    s.insert(
                        "rx".into(),
                        to_int(u64::try_from(*rx).unwrap_or(u64::MAX)).into(),
                    );
                    s.insert("tx_channel".into(), ch.clone().into());
                    s.insert("tx_device".into(), dev.clone().into());
                    s.into()
                })
                .collect();
            t.insert("subscribe".into(), subs.into());
        }
        if let Some(ppm) = self.test_clock_ppm {
            t.insert("test_clock_ppm".into(), ppm.0.into());
        }
        t.insert("rx".into(), self.rx.clone().into());
        t.insert("tx".into(), self.tx.clone().into());
        let text = toml::to_string(&t).map_err(|e| vec![e.to_string()])?;
        let checked = match (split, DeviceConfig::from_toml(&text)) {
            (Ok(s), Ok(cfg)) => {
                debug_assert_eq!(cfg.timing, TimingProfile::Normal);
                Ok((cfg, s))
            }
            (Ok(_), Err(e)) => Err(e.problems),
            (Err(p), Ok(_)) => Err(vec![p]),
            // A device rate of 0 is the device's own sample_rate problem:
            // listed once, as the device words it.
            (Err(_), Err(e)) if rate == 0 => Err(e.problems),
            (Err(p), Err(e)) => Err(std::iter::once(p).chain(e.problems).collect()),
        };
        let app_buffer = self.bridge_buffer().and_then(|b| b.problem());
        let more: Vec<String> = rx_margin_problem.into_iter().chain(app_buffer).collect();
        match checked {
            Ok(_) if !more.is_empty() => Err(more),
            Ok(ok) => Ok(ok),
            Err(mut problems) => {
                problems.extend(more);
                Err(problems)
            }
        }
    }
}

fn to_int(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// The device running inside the app.
pub struct Link {
    device: Embedded,
}

/// Waits until `place` is there (the address on an interface, or the
/// interface with its one IPv4 address), as [`Link::start_until`] does but
/// with no stop (dstack #225), for an app that uses the address before the
/// start: dsend and dlisten probe their free control ports on it, then
/// call [`Link::start`]. A place refused (an address the Dante network
/// cannot reach, an interface with several IPv4 addresses, an interface
/// list that cannot be read) is [`HostError::Run`] at once.
pub fn wait_for_place(place: &Place) -> Result<(), HostError> {
    // dstack #366: a test run serves on loopback (as `Link::start` does), so
    // its loopback place is there at once; every other place is looked up.
    if dstack::host::test_run::TestRun::from_env()
        .loopback(place)
        .is_some()
    {
        return Ok(());
    }
    dstack::daemon::wait_for_interface(place, dstack::host::interfaces, std::thread::sleep)
        .map(drop)
        .map_err(HostError::Run)
}

/// Whether `place` is there now, looked up once ([`wait_for_place`]
/// without its wait, dstack #713), for an app that tries its start again
/// itself. A place not there yet is [`HostError::Run`] too, as from
/// [`Link::start`].
pub fn place_there(place: &Place) -> Result<(), HostError> {
    if dstack::host::test_run::TestRun::from_env()
        .loopback(place)
        .is_some()
    {
        return Ok(());
    }
    let addrs = dstack::host::interfaces()
        .map_err(|e| HostError::Run(format!("the box's interfaces: {e}")))?;
    dstack::daemon::pick_interface(place, &addrs)
        .map(drop)
        .map_err(HostError::Run)
}

/// [`default_route_place`] looked up once (dstack #713): no default route
/// yet is [`HostError::Run`].
pub fn default_route_place_now() -> Result<Place, HostError> {
    dstack::host::default_route()
        .and_then(|a| a.ok_or_else(|| "the box has no default route yet".to_string()))
        .map(Place::Ip)
        .map_err(HostError::Run)
}

/// The default route's address as the device's place, for an app given no
/// address or interface (dsend, dlisten), waited for while the box has no
/// default route yet (at boot; dstack #230), with no time limit and the
/// same log lines as [`wait_for_place`]. A socket that cannot be opened and
/// an IPv6 route are [`HostError::Run`] at once.
pub fn default_route_place() -> Result<Place, HostError> {
    dstack::daemon::wait_for_route(dstack::host::default_route, std::thread::sleep)
        .map(Place::Ip)
        .map_err(HostError::Run)
}

impl Link {
    /// Starts the device of `config` on `place`, running `processor` every
    /// block on the RX channels `map.rx` into the TX channels `map.tx`.
    /// Its media clock is dsync's in-process follower when it is locked
    /// and the PC's dsync service otherwise (the owner's rule, dstack #68:
    /// a clock with or without the service, never worse than it). Call it
    /// outside any tokio runtime: the device runs its own.
    ///
    /// Every error returns at once, an address or interface not there yet
    /// too ([`HostError::Run`], "no interface of this box holds the
    /// address" or "no such interface, or it has no IPv4 address"; dstack
    /// #230, as up to v0.6.97): an app that retries on its own calls it
    /// again later. To wait for the place instead (the network still
    /// coming up at boot or logon), call [`Link::start_until`]; to have
    /// dlink wait, start and start the device again on its own thread
    /// (a late DHCP lease, a new address, a device that ended; #537), keep
    /// it with [`Kept`].
    pub fn start<P: Process + 'static>(
        config: &Config,
        place: &Place,
        map: Map,
        processor: P,
    ) -> Result<Link, HostError> {
        Self::start_on(config, place, map, processor, config.clock(Clock::Linked))
    }

    /// [`Link::start`] that waits for an address or interface not there
    /// yet (the network still coming up at boot or logon, dstack #225,
    /// #230) until `stop` is set: it looks the place up every second and
    /// logs the wait at its start, once a minute and when the place is
    /// there. Once `stop` is set, the call returns within one second with
    /// [`HostError::Run`] "stopped while waiting for the device's address"
    /// (or "... interface"); the app knows the stop is its own. A place
    /// already there starts the device even with `stop` set. Every other
    /// error returns at once, as from [`Link::start`].
    ///
    /// Call it on the app's own thread (never a UI thread: it blocks while
    /// it waits), and set `stop` at shutdown or before a rebuild.
    pub fn start_until<P: Process + 'static>(
        config: &Config,
        place: &Place,
        map: Map,
        processor: P,
        stop: &AtomicBool,
    ) -> Result<Link, HostError> {
        Self::start_placed(
            config,
            place,
            PlaceWait::Until(stop),
            map,
            processor,
            config.clock(Clock::Linked),
        )
    }

    /// [`Link::start`] on the clock `source` (`Clock::System` is for
    /// tests only; a [`Config::test_clock_ppm`] needs it, any other source
    /// refuses to start with it).
    pub fn start_on<P: Process + 'static>(
        config: &Config,
        place: &Place,
        map: Map,
        processor: P,
        source: Clock,
    ) -> Result<Link, HostError> {
        Self::start_placed(config, place, PlaceWait::Now, map, processor, source)
    }

    /// The start, a place not there yet met as `wait` says.
    fn start_placed<P: Process + 'static>(
        config: &Config,
        place: &Place,
        wait: PlaceWait<'_>,
        map: Map,
        processor: P,
        source: Clock,
    ) -> Result<Link, HostError> {
        Self::start_device(Pushed, config, place, wait, map, processor, source)
            .map(|(link, ())| link)
    }

    /// The start, a place not there yet met as `wait` says, the embedded
    /// device launched as `L` says (the RX rings' writer handed to the app
    /// for [`pulling::Pulled`]).
    fn start_device<L: Launch, P: Process + 'static>(
        launch: L,
        config: &Config,
        place: &Place,
        wait: PlaceWait<'_>,
        map: Map,
        processor: P,
        source: Clock,
    ) -> Result<(Link, L::Out), HostError> {
        let (cfg, s) = config.checked().map_err(|problems| {
            HostError::Setup(format!("dlink config: {}", problems.join("; ")))
        })?;
        let sender = config.frame_sender.0.clone();
        // An app that pulls its RX gets no block from the pump: no lead
        // (dstack #476; the embedded device switches it off itself).
        let s = if L::PULLS_RX { s.pulled() } else { s };
        for line in s.lines(config.directions(), config.terms()) {
            tracing::info!(device = %config.name, "dlink latency: {line}");
        }
        if let Some(buffer) = config.bridge_buffer() {
            tracing::info!(device = %config.name, "dlink latency: {}", buffer.line());
            if let Some(short) = buffer.short() {
                tracing::warn!(device = %config.name, "dlink: {short}");
            }
        }
        let (device, out) = if config.converts() {
            tracing::info!(
                device_rate = config.device_rate(),
                app_rate = config.sample_rate,
                "dlink: the device runs at the network's rate, the app at its own (converted on the device's clock)"
            );
            let (inputs, outputs) = (map.rx.len(), map.tx.len());
            let block = usize::try_from(cfg.block).unwrap_or(usize::MAX);
            let rated = Rated::new(
                processor,
                config.device_rate(),
                config.sample_rate,
                block,
                inputs,
                outputs,
            )
            .map_err(|e| HostError::Setup(format!("dlink rate conversion: {e}")))?;
            launch.launch(cfg, place, wait, map, rated, source.into(), sender)?
        } else {
            launch.launch(cfg, place, wait, map, processor, source.into(), sender)?
        };
        Ok((Link { device }, out))
    }

    /// The device's media side: the pump's and the flows' counts.
    pub fn media(&self) -> &Arc<Media> {
        self.device.media()
    }

    /// Each RX channel's subscription, status, flow and counts
    /// ([`Media::rx_channels`]): poll it to tell a lost flow from a quiet
    /// source (a `written` count that stops while the status reads
    /// receiving).
    pub fn rx_channels(&self) -> Vec<RxChannel> {
        self.device.media().rx_channels()
    }

    /// The (destination IPv4, UDP port) pairs the device's RX flows arrive
    /// on, with their generation (dstack #464, [`Media::rx_destinations`]):
    /// each multicast flow's group and port, the device's address with
    /// each unicast flow's port, as its flow plan was last published. Poll
    /// it and set a packet filter's match table again when the generation
    /// moved (dasio's NDIS filter, `IOCTL_DASIO_RX_MATCH`). The set is
    /// complete, up to 32 pairs; a table that holds fewer (dasio's 16)
    /// caps it itself.
    pub fn rx_destinations(&self) -> RxDestinations {
        self.device.media().rx_destinations()
    }

    /// The device's numbers as one JSON line: the clock, the flows, the
    /// pump, each channel (what `dstack-dev ctl status` prints). An app reads
    /// it here, without a dependency on `dstack` (dstack #102, #104).
    pub fn status(&self) -> String {
        dstack::ctl::status(self.device.media())
    }

    /// Sets the app's own part of [`Link::status`] (dstack #104): the
    /// status carries what `f` returns as `app` when it is one JSON object
    /// of at most 4096 bytes ([`Media::set_app_status`]). dtray shows its
    /// `line` (a short text) after the device's line and turns orange on
    /// `"state":"warn"`, red on `"state":"error"`. A later call replaces the
    /// hook.
    ///
    /// `f` runs on a thread of its own, once a second whether the status is
    /// read or not (dstack #317); the status carries its last answer, with
    /// `"stale":true` once that is over 3 s old (`f` has not returned:
    /// dtray shows orange). A slow `f` never delays the device. Never call
    /// [`Link::status`] from `f`.
    pub fn set_app_status(&self, f: impl Fn() -> String + Send + Sync + 'static) {
        self.device.media().set_app_status(f);
    }

    /// Sets the app's command hook (dstack #139): a request `app <words>` on
    /// the device's local endpoint (dtray's menu) or its control socket
    /// calls `f` with `<words>` and answers `ok` for `Ok("")`, the text for
    /// another `Ok`, `error: <reason>` for an `Err`
    /// ([`Media::set_app_command`]). Without a hook the answer is `error: no
    /// app command`. A later call replaces the hook.
    ///
    /// The command is the app's own (dlisten's output: `output <n>`); it
    /// changes nothing of the device. `f` runs on the device's control
    /// task: answer at once, and hand longer work to the app's own thread.
    pub fn set_app_command(
        &self,
        f: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
    ) {
        self.device.media().set_app_command(f);
    }

    /// Why the device ended by itself, if it did.
    pub fn ended(&self) -> Option<String> {
        self.device.ended()
    }

    /// Stops the pump, then the device, its goodbyes sent ([`STOP_WAIT`]).
    pub fn stop(self) -> Stopped {
        // The app's hooks go once the device stopped (dstack #602): a hook
        // that holds the media would keep every flow socket bound past the
        // stop, and the next start on the same ports in this process would
        // fail. A status call in flight is waited for up to 2 s
        // (`AppHook::clear`); a hook stalled longer frees them when it
        // returns. Another holder of the media or its RX side (an `RxPull`,
        // a clone the app keeps) frees them when it is dropped.
        let media = Arc::clone(self.device.media());
        let stopped = self.device.stop(STOP_WAIT);
        media.clear_app_hooks();
        stopped
    }
}

#[cfg(test)]
mod tests;
