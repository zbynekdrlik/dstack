// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.
// Protocol facts (byte layouts, opcodes, behaviour) checked against
// inferno (https://github.com/teodly/inferno) as a reference; the code is
// our own.

//! The device's identity (#72 phase A): its config, a private TOML on the
//! box (this repository holds only the synthetic
//! `config/test-device.toml`), and its state, the names Dante
//! Controller set, kept in a state file so a restart comes back with them.
//!
//! - The config's TX names are the channels' default names (ARC 0x2000, the
//!   mDNS record marked `default`); the state's are their current names
//!   (ARC 0x2010, and a second mDNS record while they differ). RX names
//!   exist only as the state's (ARC 0x3000).
//! - The state's `name` is the device name it lists: the config's, until
//!   Dante Controller renames the device (ARC 0x1001). The state records
//!   the config's name it was made with (`config_name`): a config whose
//!   name changed since is a deliberate act and wins, as a change of
//!   channel counts does; a Controller rename under an unchanged config
//!   stays ([`DeviceState::follow_config_name`]).
//! - The state's RX subscriptions (phase B): which TX channel of which
//!   device each RX channel receives, set on our own device only (ARC
//!   0x3010), kept so a restart subscribes again. The file lists the
//!   subscribed channels by number (`[[subscriptions]]`, `rx` from 1); a
//!   state without any is written as phase A wrote it, so a phase A file
//!   loads unchanged.
//! - The state follows the config's channel counts (#72 phase C, Live 1: a
//!   config whose counts change is a deliberate act): a state file with
//!   fewer channels gets the new ones at the config's names, one with more
//!   is cut where nothing of its own would go ([`DeviceState::fit`]), and
//!   the fitted state is saved at once.
//! - It follows the config's channel names too (#718, #726): a channel that
//!   stands at another number takes its subscription there, one taken out
//!   takes it along, a name the config changed since wins, and a
//!   Controller's rename under an unchanged config stays ([`ConfigNames`]).
//! - Problems name a field and a channel number, never a name: the channel
//!   names may be the band's labels (P6), and no log may hold one.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::announce::{FPP_MAX, FPP_MIN};
use crate::media::tx::{TX_MARGIN_NS, ns_of};
use crate::stream::{BLOCK, BLOCKS, MAX_WORK_MARGIN, WORK_MARGIN};

/// The longest device or channel name, in bytes: Dante Controller ignores a
/// device with a longer name (inferno's `device_info.rs`), and Dante's
/// channel labels hold 31 characters too.
pub const MAX_NAME: usize = 31;
/// The most channels the device declares per direction.
pub const MAX_CHANNELS: usize = 512;
/// The sample rates the device can declare.
pub const SAMPLE_RATES: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];
/// The encodings (bits per sample) the device can declare.
pub const ENCODINGS: [u8; 3] = [16, 24, 32];

/// The device as the box's config declares it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceConfig {
    /// The device name ([`valid_device_name`]); the factory name of ARC
    /// 0x1003.
    pub name: String,
    /// mDNS `mf`.
    pub manufacturer: String,
    /// The board name: ARC 0x1003 and mDNS `router_info`.
    pub model: String,
    /// The RX channels' names, in channel order (channel 1 first).
    pub rx: Vec<String>,
    /// The TX channels' default names, in channel order.
    pub tx: Vec<String>,
    /// Hz, one of [`SAMPLE_RATES`].
    pub sample_rate: u32,
    /// Bits per sample, one of [`ENCODINGS`].
    pub encoding: u8,
    /// The latency the channels advertise, in ns (1 to `u32::MAX`, the
    /// width Dante's flow descriptors give it).
    pub latency_ns: u64,
    /// B, the engine pump's block in frames: one of [`BLOCKS`] (16 to 256),
    /// [`BLOCK`] when the config leaves it out. 16 halves B and lets W go
    /// down to 16 (#72: mic to in-ear under 1 ms); a config change, no
    /// build, takes it back.
    #[serde(default = "default_block")]
    pub block: u64,
    /// W, the engine pump's work margin in samples: the block to
    /// [`MAX_WORK_MARGIN`], [`WORK_MARGIN`] when the config leaves it out.
    #[serde(default = "default_work_margin")]
    pub work_margin: u64,
    /// How late the pump may still run a block, samples: W to
    /// [`MAX_WORK_MARGIN`], W when the config leaves it out (dstack #688,
    /// [`crate::stream::Timing::rx_margin`]). A block between W and this
    /// late still hands its inputs on; its outputs are lost. In no path.
    /// dlink sets it on a device with both directions.
    #[serde(default)]
    pub rx_work_margin: Option<u64>,
    /// The app is its computer's main audio (dstack #692): on Windows with
    /// MMCSS switched off its media threads run at
    /// level 23 (dstack #696), or at THREAD_PRIORITY_TIME_CRITICAL (dstack
    /// #694) when the app may not raise priorities, above the app's other
    /// threads in every process class below real time; the MMCSS join takes
    /// their usual THREAD_PRIORITY_HIGHEST back there. False when left out:
    /// such an app asks HIGHEST again there and nothing above it (dstack
    /// #737). It changes nothing elsewhere: with MMCSS on, on Linux and
    /// under the `low_latency` profile.
    #[serde(default)]
    pub main_audio: bool,
    /// The engine pump hands each RX block the lead H (30 % of P, at most
    /// P - `network_latency_ns`, [`crate::stream::handoff_lead`]) before
    /// its play time (dstack
    /// #476): it runs the block at B + P − H and the RX reads a flow at
    /// P − H, so a transmitter advertising more than P − H is read later.
    /// P and the blocks' play time stay. dlink sets it on every device
    /// with RX channels; off when left out (the low-latency engine, whose
    /// app plays as the pump runs). A device whose app pulls its RX rings
    /// itself ([`crate::embed::Embedded::start_pulling`]) has no lead.
    #[serde(default)]
    pub rx_handoff_lead: bool,
    /// (a), the Dante network latency, ns (dlink's split sets it, dstack
    /// #244): with `rx_handoff_lead` the lead is at most the receive buffer
    /// P - (a), so the RX never reads a flow under (a) (dstack #476). 0
    /// when left out: no floor.
    #[serde(default)]
    pub network_latency_ns: u64,
    /// The latency our TX channels advertise (their mDNS `latency_ns`), in
    /// ns: a receiver plays our audio at least this long after its stamp,
    /// and our TX drops a flow's packets that lag more. 1 to `u32::MAX`;
    /// `latency_ns` when the config leaves it out
    /// ([`DeviceConfig::advertised_latency_ns`]). #72 phase F sets it apart
    /// from the RX playout, as the IEM card's 0.25 ms. The advertised
    /// latency must cover `tx_fpp_max` frames + `tx_margin_ns` +
    /// [`TX_SEND_SLACK_NS`]: a packet that leaves later is played late.
    #[serde(default)]
    pub tx_latency_ns: Option<u64>,
    /// How long after a packet's last sample our TX sends it at the
    /// earliest, ns: our clock may run ahead of the grandmaster's. 0 to
    /// [`MAX_TX_MARGIN_NS`]; [`TX_MARGIN_NS`] when left out.
    #[serde(default = "default_tx_margin_ns")]
    pub tx_margin_ns: u64,
    /// Windows, the low-latency profile: how long before each deadline the
    /// media threads stop sleeping on the high-resolution timer and spin
    /// (yielding), ns, 0 to [`crate::clock::SPIN_TAIL_MAX_NS`]; the
    /// default [`crate::clock::SPIN_TAIL_NS`] spins every wait shorter
    /// than 50 ms, so at 1 ms the threads never sleep. A short tail
    /// (100-300 µs) frees their CPUs where the timer wakes on time (dasio,
    /// FOH, 3.11.2026).
    #[serde(default)]
    pub spin_tail_ns: Option<u64>,
    /// Windows, the low-latency profile, a TRIAL (dstack #1), off when left
    /// out: the bounded escape's period, ms,
    /// [`crate::clock::SPIN_ESCAPE_MIN_MS`] to
    /// [`crate::clock::SPIN_ESCAPE_MAX_MS`]. When set, the spin does not
    /// yield between the escape's blocks (Sleep(0) gave lower priorities
    /// the CPU on windows-2025), and every spinning media thread blocks one timer
    /// tick ([`crate::clock::ESCAPE_BLOCK_NS`]) at least once a period, so
    /// per-CPU system work runs; TX's relay thread sends its packets at
    /// their times meanwhile (dstack #141: nothing ahead of its time; TX
    /// puts the escape off, at most [`crate::clock::ESCAPE_DEFER_MAX_NS`],
    /// while the relay does not take over). Process-wide: the last device
    /// set wins.
    /// Accepted and ignored on Linux, whose wait never spins.
    #[serde(default)]
    pub spin_escape_ms: Option<u64>,
    /// Windows, the low-latency profile (dstack #351), off when left out:
    /// no yield in the last 500 µs before a deadline (a pause there, so a
    /// lower-priority thread such as Defender cannot keep the CPU past the
    /// due time), with a give at least every 10 ms so per-CPU system work
    /// still runs. Off: the spin yields on every turn (the v0.6.157 wait).
    /// Opt-in until its non-production soak passes. Process-wide: the last
    /// device set wins. Accepted and ignored on Linux, whose wait never
    /// spins.
    #[serde(default)]
    pub spin_no_yield_tail: bool,
    /// The most frames per packet our TX channels offer (mDNS `fpp`, a
    /// receiver asks for at most this, a request for more is refused):
    /// [`FPP_MIN`] to [`FPP_MAX`], [`FPP_MAX`] when left out. The IEM card
    /// sends 16.
    #[serde(default = "default_tx_fpp_max")]
    pub tx_fpp_max: u16,
    /// The frames per packet our RX asks of a transmitter read through its
    /// ARC (the band's stage devices: they publish no `_netaudio-chan`
    /// record, so nothing names their fpp): [`FPP_MIN`] to [`FPP_MAX`],
    /// [`crate::subscribe::directory::FPP`] when left out. A packet leaves its transmitter
    /// only after its last frame, so fewer frames cut the RX lateness
    /// (#72 phase F). Set, it also opts the device in to its own unicast
    /// flow over a transmitter's multicast flow with more frames a packet
    /// than its unicast flow would carry (dstack #297); left out, a
    /// multicast flow that carries the channel is always preferred.
    #[serde(default)]
    pub arc_rx_fpp: Option<u16>,
    /// The CPU the engine pump runs on (#72 phase F: an isolated core of
    /// its own), below [`MAX_CPU`]; anywhere the kernel puts it when left
    /// out.
    #[serde(default)]
    pub pump_cpu: Option<usize>,
    /// The CPU the TX thread runs on, and the RX thread unless `rx_cpu`
    /// names another, below [`MAX_CPU`]; anywhere when left out.
    #[serde(default)]
    pub io_cpu: Option<usize>,
    /// The CPU the RX thread runs on, below [`MAX_CPU`]; `io_cpu` when left
    /// out. A core apart from TX's keeps a received flood off the sends
    /// (gen3 on the N100 box, 31.10.2026: 7 stage flows at fpp 4 on the TX
    /// core delayed sends by up to 247 µs); the core the NIC's interrupts
    /// land on is a natural choice.
    #[serde(default)]
    pub rx_cpu: Option<usize>,
    /// The TX thread's `SCHED_FIFO` priority on Linux under the real-time
    /// profile, [`TX_PRIORITY`] (47, also when left out) to
    /// [`TX_PRIORITY_MAX`]; elsewhere it changes nothing (dstack #676). For
    /// a box whose NIC runs threaded NAPI above 47 and whose TX thread has a
    /// CPU of its own: a send takes the NIC's transmit lock, and on
    /// PREEMPT_RT its holder runs only at the TX thread's priority, so the
    /// NAPI thread on the holder's CPU keeps the send waiting (4.3 ms at 47
    /// under NAPI at 60, 26 us at 61; iemmixer#177). Where TX shares a CPU
    /// with NAPI or dsync, a raised pass goes before them: leave it out
    /// there. The process's `RLIMIT_RTPRIO` must allow it; a refused one
    /// runs at 47.
    ///
    /// [`TX_PRIORITY`]: crate::media::tx::TX_PRIORITY
    /// [`TX_PRIORITY_MAX`]: crate::media::tx::TX_PRIORITY_MAX
    #[serde(default)]
    pub tx_priority: Option<i32>,
    /// A playout point below a transmitter's advertised latency, samples,
    /// by its device name (case aside). Only with the owner's approval per
    /// device (dstack #1, 31.10.2026: by default an advertised latency is
    /// always honoured); the status marks such a flow `below_advertised`.
    /// It never goes below the flow's frames per packet or our latency.
    /// Each name a valid Dante device name, each value 1 to 65535.
    #[serde(default)]
    pub playout_override: BTreeMap<String, u32>,
    /// The frames per packet asked of a transmitter, by its device name
    /// (case aside): in place of its record's, `arc_rx_fpp` and the default
    /// (dstack #670). A transmitter that refuses it is asked for the
    /// record's from then on. Each name a valid Dante device name, once,
    /// each value [`FPP_MIN`] to [`FPP_MAX`] and at most the transmitter's
    /// playout here: its `playout_override` or `latency_ns`, the larger. It does not opt in to an own unicast flow over a
    /// multicast one (#297); only `arc_rx_fpp` does.
    #[serde(default)]
    pub rx_fpp_override: BTreeMap<String, u16>,
    /// The timing profile (owner, 31.10.2026): `low_latency`, the tight
    /// timing iemmixer and dasio need (the default), or `normal`, for an
    /// application that needs no lowest latency (dlink: SongPlayer, OBS,
    /// the intercom, owner 2.11.2026): no spinning core on Windows and no
    /// real-time priority for the media threads.
    #[serde(default)]
    pub timing: TimingProfile,
    /// The ARC port (UDP), advertised in the `_netaudio-arc` SRV:
    /// `arc::PORT` (4440) when left out.
    #[serde(default = "default_arc_port")]
    pub arc_port: u16,
    /// The CMC port (UDP), advertised in the `_netaudio-cmc` SRV:
    /// `cmc::PORT` (8800) when left out.
    #[serde(default = "default_cmc_port")]
    pub cmc_port: u16,
    /// The flow-control port (UDP), advertised in the channel records:
    /// `flows::control::PORT` (4455) when left out.
    #[serde(default = "default_flows_port")]
    pub flows_port: u16,
    /// The process id, in the device id (`cmc::device_id`), the mDNS
    /// `process` and the flow names: several devices on one address need
    /// distinct ones. `cmc::PROCESS_ID` (0) when left out.
    #[serde(default)]
    pub process_id: u16,
    /// The first of the RX flow ports (UDP): slot `n` (from 0) receives on
    /// `rx_port_base + n`, [`crate::media::rx::MAX_FLOWS`] ports. Left out,
    /// the device takes its slot's block in the dstack flow range (dstack
    /// #264, [`ports::flow_bases`]): RX on 29800 + 64k, k its ARC port -
    /// 4440, which the generic Dante-leg filter accepts on every PC. A
    /// device with an ARC port outside 4440-4471 must set both bases. A
    /// base whose ports leave 29800-31847 is a start WARN.
    #[serde(default)]
    pub rx_port_base: Option<u16>,
    /// The first of the TX flow ports (UDP): slot `n` (from 0) sends from
    /// `tx_port_base + n`, [`crate::media::tx::MAX_FLOWS`] ports, so a
    /// receiver's keepalives reach a port a filter names (dstack #262).
    /// Left out, the slot's TX block: its RX block + 32 (dstack #264). The
    /// range must stay clear of `rx_port_base`'s, of every slot's ARC,
    /// flow-control and CMC ports (4440-4471, 4455-4486, 8800-8831), of
    /// mDNS 5353 and of the info ports 8700/8702/8708.
    #[serde(default)]
    pub tx_port_base: Option<u16>,
    /// RX subscriptions the app declares (`[[subscribe]]`, intercom#5):
    /// at start, an RX channel the state file holds no subscription for
    /// takes its declared one ([`DeviceState::declare`]). What Dante
    /// Controller does to the channel is saved in the state file and wins:
    /// another source, and a source taken off (dstack #739). Each `rx` a
    /// channel number (from 1) at most once, the names Dante's.
    #[serde(default)]
    pub subscribe: Vec<Declared>,
    /// How many flow slots each direction opens a socket for, 1 to
    /// [`crate::media::rx::MAX_FLOWS`] (32 when left out): at most this
    /// many TX flows and this many RX flows at once. Fewer sockets for a
    /// device that needs few flows: on a Windows 10 PC the idle ones were
    /// suspected of lengthening a WFP receive DPC (dstack #1, dasio#1).
    #[serde(default = "default_flow_slots")]
    pub flow_slots: usize,
    /// Whether the device serves resends of its unicast TX flows to dstack
    /// receivers that ask (dstack #524, [`crate::resend`]): a thread and a
    /// UDP port of its own that answer only a receiver of ours, and keep a
    /// flow's packets only while that receiver holds a lease. On by default
    /// on every timing profile; `false` serves none
    /// ([`ports::resend_serving`]). A `normal` device still opens the port
    /// then, to ask its own sources from it.
    #[serde(default)]
    pub resend_serve: Option<bool>,
    /// The UDP port the resend server reads on: the device's slot's
    /// (31848 plus k, [`ports::resend_port`]) when left out, which the generic
    /// Dante-leg filter accepts; a device outside every slot serves none
    /// unless this is set. 1024 to 65535.
    #[serde(default)]
    pub resend_port: Option<u16>,
    /// TEST ONLY (dstack #305): the TEST system clock's skew, ppm, -1000 to
    /// 1000 ([`crate::clock::skewed`]). Only with the system clock
    /// (`host::ClockSource::System`, `--clock system`): any other source
    /// refuses to start with it. Logged as a warning at start.
    #[serde(default)]
    pub test_clock_ppm: Option<crate::clock::TestClockPpm>,
    /// Where the state ([`DeviceState`]) is kept.
    pub state_file: PathBuf,
}

/// A declared RX subscription ([`DeviceConfig::subscribe`]): RX channel
/// `rx` (from 1) receives `tx_channel` of `tx_device`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Declared {
    pub rx: usize,
    pub tx_channel: String,
    pub tx_device: String,
}

/// A device's timing profile ([`DeviceConfig::timing`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingProfile {
    /// Tight timing: real-time priority for the media threads and, on
    /// Windows, a yielding spin through the last 50 ms of a wait.
    #[default]
    LowLatency,
    /// Stability and little CPU (dlink, #68): no real-time priority
    /// (normal; THREAD_PRIORITY_HIGHEST within the normal class on Windows,
    /// #90), no pinning, the high-resolution timer for the whole wait (on
    /// Windows our threads opt out of power throttling). Needs a latency of
    /// [`NORMAL_MIN_LATENCY_NS`] or more and a pump margin of
    /// [`NORMAL_MIN_WORK_MARGIN_NS`] or more ([`normal_work_margin`]).
    Normal,
}

/// Why a config was refused: every problem, in fields and channel numbers.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("device config: {}", .problems.join("; "))]
pub struct ConfigError {
    pub problems: Vec<String>,
}

impl DeviceConfig {
    /// Parses and checks a config; every problem is listed together.
    pub fn from_toml(text: &str) -> Result<Self, ConfigError> {
        let cfg: DeviceConfig = toml::from_str(text).map_err(|e| ConfigError {
            problems: vec![parse_problem(text, &e, CONFIG_KEYS)],
        })?;
        let problems = cfg.problems();
        if problems.is_empty() {
            Ok(cfg)
        } else {
            Err(ConfigError { problems })
        }
    }

    /// This config with the device latency `ns`, when it holds (the
    /// config's own rules, as at the start), else its problems: what a
    /// latency Dante Controller sets must pass.
    pub fn with_latency(&self, ns: u64) -> Result<DeviceConfig, Vec<String>> {
        let (min, max) = self.latency_range();
        if !(min..=max).contains(&ns) {
            return Err(vec![format!("latency_ns: {min} to {max}")]);
        }
        let mut c = self.clone();
        c.latency_ns = ns;
        let problems = c.problems();
        if problems.is_empty() {
            Ok(c)
        } else {
            Err(problems)
        }
    }

    /// The device latencies Dante Controller may set, ns (what the
    /// settings read states as min and max, 0x8306 and 0x8302): from
    /// [`LOW_MIN_LATENCY_NS`] ([`NORMAL_MIN_LATENCY_NS`] under the normal
    /// profile) to what the rings hold with the largest pump margin, half
    /// of them ([`MAX_LATENCY_SAMPLES`] at the rate); always including the
    /// configured latency.
    pub fn latency_range(&self) -> (u64, u64) {
        let min = match self.timing {
            TimingProfile::Normal => NORMAL_MIN_LATENCY_NS,
            TimingProfile::LowLatency => LOW_MIN_LATENCY_NS,
        };
        // A write sets latency_ns, which our TX channels advertise when
        // tx_latency_ns is left out: then the TX floor bounds it too
        // (dstack #196: 0.25 ms was stated and refused).
        let min = match self.tx_latency_ns {
            None => min.max(self.tx_floor_ns()),
            Some(_) => min,
        };
        let rate = u64::from(self.sample_rate.max(1));
        let max = MAX_LATENCY_SAMPLES * 1_000_000_000 / rate;
        (min.min(self.latency_ns), max.max(self.latency_ns))
    }

    /// The lowest latency our TX channels can advertise: a packet leaves
    /// `tx_fpp_max` frames + `tx_margin_ns` after its first sample, give or
    /// take [`TX_SEND_SLACK_NS`].
    pub fn tx_floor_ns(&self) -> u64 {
        ns_of(u64::from(self.tx_fpp_max), self.sample_rate) + self.tx_margin_ns + TX_SEND_SLACK_NS
    }

    /// The latency our TX channels advertise: `tx_latency_ns`, else
    /// `latency_ns`.
    pub fn advertised_latency_ns(&self) -> u64 {
        self.tx_latency_ns.unwrap_or(self.latency_ns)
    }

    /// The TX thread's `SCHED_FIFO` priority: `tx_priority`, else 47.
    pub fn tx_thread_priority(&self) -> i32 {
        self.tx_priority.unwrap_or(crate::media::tx::TX_PRIORITY)
    }

    /// The CPU the RX thread runs on: `rx_cpu`, else `io_cpu`.
    pub fn rx_thread_cpu(&self) -> Option<usize> {
        self.rx_cpu.or(self.io_cpu)
    }

    fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if !valid_device_name(&self.name) {
            out.push(DEVICE_NAME_RULE.to_string());
        }
        for (field, value) in [("manufacturer", &self.manufacturer), ("model", &self.model)] {
            if !valid_label(value) {
                out.push(format!(
                    "{field}: 1 to {MAX_NAME} printable ASCII characters"
                ));
            }
        }
        for (dir, names) in [("RX", &self.rx), ("TX", &self.tx)] {
            if names.len() > MAX_CHANNELS {
                out.push(format!(
                    "{dir}: {} channels, at most {MAX_CHANNELS}",
                    names.len()
                ));
            }
            out.extend(channel_problems(dir, names, None));
        }
        if !SAMPLE_RATES.contains(&self.sample_rate) {
            out.push(format!(
                "sample_rate: {} Hz is not one of {SAMPLE_RATES:?}",
                self.sample_rate
            ));
        }
        if !ENCODINGS.contains(&self.encoding) {
            out.push(format!(
                "encoding: {} bits is not one of {ENCODINGS:?}",
                self.encoding
            ));
        }
        if self.latency_ns == 0 || self.latency_ns > u64::from(u32::MAX) {
            out.push(format!("latency_ns: 1 to {}", u32::MAX));
        }
        if self
            .tx_latency_ns
            .is_some_and(|ns| ns == 0 || ns > u64::from(u32::MAX))
        {
            out.push(format!("tx_latency_ns: 1 to {}", u32::MAX));
        }
        if self.tx_margin_ns > MAX_TX_MARGIN_NS {
            out.push(format!("tx_margin_ns: 0 to {MAX_TX_MARGIN_NS}"));
        }
        if self
            .spin_tail_ns
            .is_some_and(|ns| ns > crate::clock::SPIN_TAIL_MAX_NS)
        {
            out.push(format!(
                "spin_tail_ns: 0 to {}",
                crate::clock::SPIN_TAIL_MAX_NS
            ));
        }
        if self.spin_escape_ms.is_some_and(|ms| {
            !(crate::clock::SPIN_ESCAPE_MIN_MS..=crate::clock::SPIN_ESCAPE_MAX_MS).contains(&ms)
        }) {
            out.push(format!(
                "spin_escape_ms: {} to {}",
                crate::clock::SPIN_ESCAPE_MIN_MS,
                crate::clock::SPIN_ESCAPE_MAX_MS
            ));
        }
        if !(FPP_MIN..=FPP_MAX).contains(&self.tx_fpp_max) {
            out.push(format!("tx_fpp_max: {FPP_MIN} to {FPP_MAX}"));
        }
        out.extend(self.test_clock_ppm.and_then(|ppm| ppm.problem()));
        if self
            .arc_rx_fpp
            .is_some_and(|f| !(FPP_MIN..=FPP_MAX).contains(&f))
        {
            out.push(format!("arc_rx_fpp: {FPP_MIN} to {FPP_MAX}"));
        }
        // A receiver plays our audio the advertised latency after its stamp;
        // our packet leaves tx_fpp_max frames + tx_margin_ns after its first
        // sample, give or take the send slack. Checked once each field is
        // valid on its own (one problem a field).
        let advertised = self.advertised_latency_ns();
        if SAMPLE_RATES.contains(&self.sample_rate)
            && (FPP_MIN..=FPP_MAX).contains(&self.tx_fpp_max)
            && self.tx_margin_ns <= MAX_TX_MARGIN_NS
            && (1..=u64::from(u32::MAX)).contains(&advertised)
            && self.tx_floor_ns() > advertised
        {
            out.push(format!(
                "tx_latency_ns (latency_ns when it is left out): \
                 below tx_fpp_max frames + tx_margin_ns + {TX_SEND_SLACK_NS} ns"
            ));
        }
        for (field, cpu) in [
            ("pump_cpu", self.pump_cpu),
            ("io_cpu", self.io_cpu),
            ("rx_cpu", self.rx_cpu),
        ] {
            let limit = max_cpu_for(crate::clock::Os::current());
            if cpu.is_some_and(|c| c >= limit) {
                out.push(format!("{field}: 0 to {}", limit - 1));
            }
        }
        let priorities = crate::media::tx::TX_PRIORITY..=crate::media::tx::TX_PRIORITY_MAX;
        if !priorities.contains(&self.tx_thread_priority()) {
            out.push(format!(
                "tx_priority: {} to {}",
                priorities.start(),
                priorities.end()
            ));
        }
        if !BLOCKS.contains(&self.block) {
            out.push("block: 16, 32, 64, 128 or 256 frames".to_string());
        }
        // W is at least one block: the config's when it is valid, else the
        // default's (one problem a field).
        let least = if BLOCKS.contains(&self.block) {
            self.block
        } else {
            BLOCK
        };
        if !(least..=MAX_WORK_MARGIN).contains(&self.work_margin) {
            out.push(format!("work_margin: {least} to {MAX_WORK_MARGIN} samples"));
        }
        if let Some(m) = self.rx_work_margin
            && !(self.work_margin..=MAX_WORK_MARGIN).contains(&m)
        {
            out.push(format!(
                "rx_work_margin: work_margin to {MAX_WORK_MARGIN} samples"
            ));
        }
        if self.timing == TimingProfile::Normal {
            if self.latency_ns < NORMAL_MIN_LATENCY_NS {
                out.push(format!(
                    "latency_ns: at least {NORMAL_MIN_LATENCY_NS} under timing = \"normal\""
                ));
            }
            let least = crate::clock::latency_samples(NORMAL_MIN_WORK_MARGIN_NS, self.sample_rate);
            if self.work_margin < least {
                out.push(format!(
                    "work_margin: at least {least} samples (2 ms) under timing = \"normal\""
                ));
            }
        }
        if !(1..=crate::media::rx::MAX_FLOWS).contains(&self.flow_slots) {
            out.push(format!("flow_slots: 1 to {}", crate::media::rx::MAX_FLOWS));
        }
        if let Some(problem) = self
            .resend_port
            .and_then(|p| ports::resend_port_problem(p, self.arc_port))
        {
            out.push(problem);
        }
        let mut seen = Vec::new();
        for d in &self.subscribe {
            let sub = Subscription {
                tx_channel: d.tx_channel.clone(),
                tx_device: d.tx_device.clone(),
            };
            if d.rx == 0 || d.rx > self.rx.len() {
                out.push(format!(
                    "subscribe: rx {} is not an RX channel (1 to {})",
                    d.rx,
                    self.rx.len()
                ));
            } else if seen.contains(&d.rx) {
                out.push(format!("subscribe: rx {} twice", d.rx));
            }
            if !sub.is_valid() {
                out.push(format!(
                    "subscribe: rx {}: a valid Dante channel and device name",
                    d.rx
                ));
            }
            seen.push(d.rx);
        }
        for (device, &samples) in &self.playout_override {
            if !valid_device_name(device) || !(1..=u32::from(u16::MAX)).contains(&samples) {
                out.push(
                    "playout_override: a valid Dante device name and 1 to 65535 samples"
                        .to_string(),
                );
            }
        }
        let mut fpp_names = std::collections::BTreeSet::new();
        for (device, &fpp) in &self.rx_fpp_override {
            if !fpp_names.insert(device.to_ascii_lowercase()) {
                out.push("rx_fpp_override: a device named twice (case aside)".to_string());
            }
            if !valid_device_name(device) || !(FPP_MIN..=FPP_MAX).contains(&fpp) {
                out.push(format!(
                    "rx_fpp_override: a valid Dante device name and {FPP_MIN} to {FPP_MAX} frames"
                ));
                continue;
            }
            let playout = self
                .playout_override
                .iter()
                .filter(|(d, _)| d.eq_ignore_ascii_case(device))
                .map(|(_, &samples)| u64::from(samples))
                .fold(
                    crate::clock::latency_samples(self.latency_ns, self.sample_rate),
                    u64::max,
                );
            if u64::from(fpp) > playout {
                // No name: a problem may be logged.
                out.push(format!(
                    "rx_fpp_override: {fpp} frames a packet do not fit a playout of {playout} \
                     samples (its first frame leaves only after its last)"
                ));
            }
        }
        if let Some(base) = self.rx_port_base {
            let last = u32::from(base) + crate::media::rx::MAX_FLOWS as u32 - 1;
            let ours = [self.arc_port, self.cmc_port, self.flows_port];
            if base < 1024
                || last > u32::from(u16::MAX)
                || ours
                    .iter()
                    .any(|&p| (u32::from(base)..=last).contains(&u32::from(p)))
            {
                out.push(format!(
                    "rx_port_base: 1024 to {}, its {} ports clear of the ARC, CMC and flow-control ports",
                    u16::MAX as usize + 1 - crate::media::rx::MAX_FLOWS,
                    crate::media::rx::MAX_FLOWS
                ));
            }
        }
        if let Some(base) = self.tx_port_base
            && let Some(clash) = ports::tx_clash(
                base,
                self.rx_port_base,
                [self.arc_port, self.cmc_port, self.flows_port],
            )
        {
            out.push(format!(
                "tx_port_base: 1024 to {}, its {} ports clear of rx_port_base's ports, \
                 the device's ARC, CMC and flow-control ports, every slot's \
                 (4440-4486, 8800-8831), mDNS 5353 and 8700/8702/8708; {clash}",
                u16::MAX as usize + 1 - crate::media::tx::MAX_FLOWS,
                crate::media::tx::MAX_FLOWS
            ));
        }
        if self.state_file.as_os_str().is_empty() {
            out.push("state_file: empty".to_string());
        }
        out
    }
}

fn default_arc_port() -> u16 {
    crate::arc::PORT
}

fn default_cmc_port() -> u16 {
    crate::cmc::PORT
}

fn default_flows_port() -> u16 {
    crate::flows::control::PORT
}

fn default_flow_slots() -> usize {
    crate::media::rx::MAX_FLOWS
}

fn default_block() -> u64 {
    BLOCK
}

fn default_work_margin() -> u64 {
    WORK_MARGIN
}

fn default_tx_margin_ns() -> u64 {
    TX_MARGIN_NS
}

fn default_tx_fpp_max() -> u16 {
    FPP_MAX
}

/// The largest `tx_margin_ns` a config may set (1 ms).
pub const MAX_TX_MARGIN_NS: u64 = 1_000_000;
/// The spread of our TX send times past their due time, measured on the
/// realtime box (p99.9 50 µs, #72 phase F): the advertised latency must
/// cover `tx_fpp_max` frames + `tx_margin_ns` + this.
pub const TX_SEND_SLACK_NS: u64 = 50_000;
/// The least device latency Dante Controller may set under the
/// low-latency profile: gen3's 250 µs.
pub const LOW_MIN_LATENCY_NS: u64 = 250_000;
/// The most device latency, samples: half the rings, less the largest
/// pump margin and block, so a playout point never laps a ring.
pub const MAX_LATENCY_SAMPLES: u64 = (crate::media::ring::SLOTS as u64) / 2 - MAX_WORK_MARGIN - 256;

/// The least device latency of the normal profile (dlink, #68): its
/// threads wake without real-time priority, so the receivers need room.
pub const NORMAL_MIN_LATENCY_NS: u64 = 4_000_000;
/// The least pump work margin of the normal profile: a wake up to this
/// late still makes its block.
pub const NORMAL_MIN_WORK_MARGIN_NS: u64 = 2_000_000;

/// The normal profile's pump work margin for a device latency: half of it
/// (a wake that late still makes its block), within
/// [`MAX_WORK_MARGIN`].
pub fn normal_work_margin(latency_ns: u64, rate: u32) -> u64 {
    crate::clock::latency_samples(latency_ns / 2, rate).min(MAX_WORK_MARGIN)
}
/// The CPUs a `pump_cpu` or `io_cpu` may name: Linux's `CPU_SETSIZE`.
pub const MAX_CPU: usize = 1024;

/// The CPUs a `pump_cpu`, `io_cpu` or `rx_cpu` may name on `os`: Windows
/// pins a thread only within its first processor group (64 CPUs,
/// `SetThreadAffinityMask`), elsewhere [`MAX_CPU`].
pub fn max_cpu_for(os: crate::clock::Os) -> usize {
    match os {
        crate::clock::Os::Windows => 64,
        crate::clock::Os::Other => MAX_CPU,
    }
}

const DEVICE_NAME_RULE: &str = "name: not a valid Dante device name \
     (1 to 31 of A-Z a-z 0-9 and '-', no '-' at either end)";

/// A Dante device name: 1 to [`MAX_NAME`] of A-Z, a-z, 0-9 and `-`, with no
/// `-` at either end (Dante Controller's rule; it is also the device's
/// mDNS host label).
pub fn valid_device_name(s: &str) -> bool {
    (1..=MAX_NAME).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

/// A Dante channel name: 1 to [`MAX_NAME`] printable ASCII characters
/// (space included), none of `=`, `.` and `@` (Dante's labels: `@` joins a
/// channel to its device, `=` splits a TXT entry, `.` a DNS name).
pub fn valid_channel_name(s: &str) -> bool {
    (1..=MAX_NAME).contains(&s.len())
        && s.bytes()
            .all(|b| (0x20..=0x7e).contains(&b) && !matches!(b, b'=' | b'.' | b'@'))
}

/// A manufacturer or model: 1 to [`MAX_NAME`] printable ASCII characters.
fn valid_label(s: &str) -> bool {
    (1..=MAX_NAME).contains(&s.len()) && s.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

/// The problems of one direction's channel names, by channel number: an
/// invalid name, a name another channel has (case aside, as mDNS compares
/// names), and for TX names with their `defaults` a name that is another
/// channel's default name (it would be that channel's mDNS name too).
pub(crate) fn channel_problems(
    dir: &str,
    names: &[String],
    defaults: Option<&[String]>,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut first: HashMap<String, usize> = HashMap::new();
    let default_of: HashMap<String, usize> = defaults
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(i, d)| (d.to_ascii_lowercase(), i))
        .collect();
    for (i, name) in names.iter().enumerate() {
        let n = i + 1;
        if !valid_channel_name(name) {
            out.push(format!(
                "{dir} channel {n}: not a valid Dante channel name \
                 (1 to 31 printable ASCII characters, none of = . @)"
            ));
            continue;
        }
        let key = name.to_ascii_lowercase();
        if let Some(&j) = first.get(&key) {
            out.push(format!(
                "{dir} channel {n}: the same name as channel {}",
                j + 1
            ));
        } else {
            first.insert(key.clone(), i);
        }
        if let Some(&j) = default_of.get(&key).filter(|&&j| j != i) {
            out.push(format!(
                "{dir} channel {n}: the default name of channel {}",
                j + 1
            ));
        }
    }
    out
}

/// The first channel past the config's `defaults` (its number, from 1)
/// whose name in `names` is not its default name ([`default_past`]): a cut
/// there would drop a rename.
fn renamed_past(names: &[String], defaults: &[String]) -> Option<usize> {
    (defaults.len()..names.len())
        .find(|&i| default_past(defaults, i + 1).as_deref() != Some(names[i].as_str()))
        .map(|i| i + 1)
}

/// Channel `n`'s default name past the config's `defaults` (`n` above
/// their count; the config names no such channel): the config's numbering
/// carried on, when its last name ends in its own channel number (`RX 32`
/// → `RX 33`; `064` → `065`, the digits' width kept); `None` when it does
/// not, or the config has no channel there: no default is known, so any
/// name past the count counts as a rename.
fn default_past(defaults: &[String], n: usize) -> Option<String> {
    let last = defaults.last()?;
    let prefix = last.trim_end_matches(|c: char| c.is_ascii_digit());
    let digits = &last[prefix.len()..];
    let numbered = digits.parse::<usize>().ok()? == defaults.len();
    numbered.then(|| format!("{prefix}{n:0width$}", width = digits.len()))
}

/// The running device: its config and the names it lists now. The ARC
/// server changes the names; the mDNS records are built from both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub cfg: DeviceConfig,
    pub state: DeviceState,
    /// The local status endpoint's port on 127.0.0.1 ([`crate::ctl::local`]),
    /// once it listens: announced in the ARC record for dtray (#104).
    pub status_port: Option<u16>,
}

impl Device {
    /// The device as it starts: `cfg`, with the names of its state file
    /// (the config's when there is none; one with other channel counts
    /// fitted to `cfg` and saved; [`DeviceState::load_or_default`]).
    /// A latency Dante Controller set holds over the config's
    /// ([`DeviceState::latency_for`]); a config that changed its own since
    /// drops it, and the state is saved without it.
    pub fn load(mut cfg: DeviceConfig) -> io::Result<Self> {
        let mut state = DeviceState::load_or_default(&cfg)?;
        let (latency, dropped) = state.latency_for(&cfg);
        if dropped {
            state.save(&cfg.state_file)?;
        }
        cfg.latency_ns = latency;
        Ok(Self {
            cfg,
            state,
            status_port: None,
        })
    }
}

/// An RX channel's subscription: the TX channel and the device it comes
/// from, by their Dante names (as Dante Controller sets them, ARC 0x3010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subscription {
    pub tx_channel: String,
    pub tx_device: String,
}

impl Subscription {
    /// Whether both names follow Dante's rules.
    pub fn is_valid(&self) -> bool {
        valid_channel_name(&self.tx_channel) && valid_device_name(&self.tx_device)
    }
}

/// One of our own multicast TX flows a controller created (ARC 2.8.9's
/// create, dstack #193), as the state file keeps it (dstack #207): its
/// slot in the TX table (from 0; the media-local id Dante lists is
/// `slot + 1`) and its TX channels (from 1). Its group, frames a packet
/// and encoding follow the address and the config at each start
/// ([`crate::media::tx::TxTable::add_own_multicast`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedMulticast {
    pub slot: usize,
    pub channels: Vec<u16>,
}

/// The names the device lists now: the config's until Dante Controller
/// renames a channel, then the state file's; and its RX subscriptions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceState {
    pub name: String,
    /// The config's device name this state was made with or last followed:
    /// a config naming the device otherwise renamed it. Empty in a file
    /// written before the state recorded it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub config_name: String,
    pub rx: Vec<String>,
    pub tx: Vec<String>,
    /// RX channel `n`'s subscription at index `n − 1`: empty while none was
    /// ever made, else one entry per RX channel (anything else is refused).
    /// The file lists only the subscribed channels, by number.
    #[serde(default, with = "saved", skip_serializing_if = "saved::none")]
    pub subscriptions: Vec<Option<Subscription>>,
    /// The device latency Dante Controller set (ARC 0x1101), ns: it holds
    /// over the config's while the config keeps the value it was set
    /// against (`config_latency_ns`), as a Controller's rename does
    /// (dasio #2: what Dante Controller sets is kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ns: Option<u64>,
    /// The config's latency when `latency_ns` was set: a config that says
    /// another latency since wins, and the Controller's value goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_latency_ns: Option<u64>,
    /// Our own multicast TX flows a controller created, one per slot in
    /// slot order (dstack #207): made again at each start, before any
    /// sends ([`crate::media::tx::TxShared::recreate_multicast`]), as a
    /// hardware device keeps a created multicast flow across a reboot. A
    /// file written before has none; none are written as no key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub multicast: Vec<SavedMulticast>,
    /// The source devices whose resend link is switched off (dstack #524,
    /// resend on request), by name in lower case: a receiver that asks
    /// ([`crate::resend::asks::may_ask`]) asks
    /// every dstack source for its lost packets unless the source is named
    /// here ([`crate::resend::links::switch`] adds and removes). None are
    /// written as no key.
    ///
    /// In the file they stand as `!<source>` under `resend_from`, the key
    /// of v0.6.264 to v0.6.312: those refuse a file with a key they do not
    /// know, so a key of its own would stop a device rolled back to one.
    /// To them `!<source>` links a source that does not exist. A name
    /// without `!` is a link an old version switched on: dropped (every
    /// link is on now) and never written.
    #[serde(
        default,
        rename = "resend_from",
        with = "resend_exceptions",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub resend_off: Vec<String>,
    /// The RX channels (from 0) whose subscription is the config's
    /// declared one ([`DeviceState::declare`]), never changed since: a
    /// save leaves them out of the file, so the config keeps declaring
    /// them (intercom's report on v0.5.11).
    #[serde(skip)]
    pub declared: BTreeSet<usize>,
    /// The declared RX channels (from 0) whose source a controller took
    /// off ([`DeviceState::set_subscription`]): [`DeviceState::declare`]
    /// leaves them empty until a controller gives them one (dstack #739).
    /// In the file they stand in the comment lines of `config_channels`.
    #[serde(skip)]
    pub taken_off: BTreeSet<usize>,
    /// The config's channel names this state was made with or last
    /// followed ([`ConfigNames`]); `None` from a file written before the
    /// state recorded them. In the file they stand in comment lines.
    #[serde(skip)]
    pub config_channels: Option<ConfigNames>,
}

/// [`DeviceState::resend_off`] in the file: `!<source>` each.
mod resend_exceptions {
    use serde::{Deserialize, Deserializer, Serializer};

    /// No Dante device name holds it.
    const OFF: char = '!';

    pub fn serialize<S: Serializer>(off: &[String], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(off.iter().map(|name| format!("{OFF}{name}")))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
        let names = Vec::<String>::deserialize(d)?;
        Ok(names
            .iter()
            .filter_map(|n| n.strip_prefix(OFF))
            .map(str::to_string)
            .collect())
    }
}

/// What [`DeviceState::fit`] changed: each direction's channel count
/// before and after (the config's).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refit {
    pub rx: (usize, usize),
    pub tx: (usize, usize),
}

impl DeviceState {
    /// The config's names, no subscription.
    pub fn from_config(cfg: &DeviceConfig) -> Self {
        Self {
            name: cfg.name.clone(),
            config_name: cfg.name.clone(),
            rx: cfg.rx.clone(),
            tx: cfg.tx.clone(),
            subscriptions: Vec::new(),
            latency_ns: None,
            config_latency_ns: None,
            multicast: Vec::new(),
            resend_off: Vec::new(),
            declared: BTreeSet::new(),
            taken_off: BTreeSet::new(),
            config_channels: Some(ConfigNames::of(cfg)),
        }
    }

    /// A controller created our multicast flow of `channels` in `slot`:
    /// kept, in place of any saved in that slot.
    pub fn set_multicast(&mut self, slot: usize, channels: &[u16]) {
        self.remove_multicast(slot);
        self.multicast.push(SavedMulticast {
            slot,
            channels: channels.to_vec(),
        });
        self.multicast.sort_by_key(|f| f.slot);
    }

    /// A controller deleted our multicast flow in `slot`: no longer kept.
    pub fn remove_multicast(&mut self, slot: usize) {
        self.multicast.retain(|f| f.slot != slot);
    }

    /// Gives each RX channel `cfg` declares a subscription for
    /// ([`DeviceConfig::subscribe`]) that one, unless it holds one already
    /// (Dante Controller's, from the state file) or a controller took its
    /// source off (`taken_off`). Not saved: the config keeps declaring it.
    /// Returns the RX channels (from 0) it set.
    pub fn declare(&mut self, cfg: &DeviceConfig) -> Vec<usize> {
        let mut set = Vec::new();
        let mut left = Vec::new();
        for d in &cfg.subscribe {
            let Some(rx) = d.rx.checked_sub(1).filter(|&rx| rx < self.rx.len()) else {
                continue;
            };
            let len = self.rx.len().max(self.subscriptions.len());
            self.subscriptions.resize(len, None);
            if self.taken_off.contains(&rx) {
                left.push(d.rx);
            } else if self.subscriptions[rx].is_none() {
                self.subscriptions[rx] = Some(Subscription {
                    tx_channel: d.tx_channel.clone(),
                    tx_device: d.tx_device.clone(),
                });
                self.declared.insert(rx);
                set.push(rx);
            }
        }
        if !set.is_empty() {
            info!(
                channels = set.len(),
                "RX subscriptions taken from the config"
            );
        }
        if !left.is_empty() {
            info!(
                channels = ?left,
                "RX channels whose source was taken off by a controller stay \
                 without the config's until a controller gives them one"
            );
        }
        set
    }

    /// The latency the device runs with: the Controller's while the config
    /// still says what it said when that was set, else the config's (the
    /// Controller's value is dropped then; `true` when it was).
    pub fn latency_for(&mut self, cfg: &DeviceConfig) -> (u64, bool) {
        match (self.latency_ns, self.config_latency_ns) {
            (Some(set), Some(was)) if was == cfg.latency_ns => (set, false),
            (None, None) => (cfg.latency_ns, false),
            _ => {
                self.latency_ns = None;
                self.config_latency_ns = None;
                (cfg.latency_ns, true)
            }
        }
    }

    /// Dante Controller set the latency to `ns`; `config_ns` is the
    /// config's (kept from the first such write).
    pub fn set_latency(&mut self, ns: u64, config_ns: u64) {
        self.config_latency_ns.get_or_insert(config_ns);
        self.latency_ns = Some(ns);
    }

    /// Renames the device to `name`; our own RX subscribed to our own TX
    /// follow the name (a foreign receiver's subscription to the old name
    /// is its owner's: a renamed Dante device loses those everywhere).
    /// Returns the RX channels (from 0) whose subscription moved.
    pub fn rename(&mut self, name: &str) -> Vec<usize> {
        let mut moved = Vec::new();
        for (rx, sub) in self.subscriptions.iter_mut().enumerate() {
            if let Some(sub) = sub
                && sub.tx_device.eq_ignore_ascii_case(&self.name)
            {
                sub.tx_device = name.to_string();
                self.declared.remove(&rx);
                moved.push(rx);
            }
        }
        self.name = name.to_string();
        moved
    }

    /// Follows `cfg`'s device name at start; `true` when the state changed
    /// and must be saved. A config whose name differs from the one the
    /// state recorded renamed the device: it wins over the state's name
    /// (iemmixer, 1.11: the state's name won silently, and a rename by
    /// config took a restart to find). Under the recorded config name, a
    /// different state name is Dante Controller's rename and stays. A file
    /// written before the record keeps its name, with a warning when it is
    /// not the config's, and records the config's name.
    pub fn follow_config_name(&mut self, cfg: &DeviceConfig) -> bool {
        if self.config_name == cfg.name {
            if self.name != cfg.name {
                info!(
                    name = %self.name,
                    config_name = %cfg.name,
                    "the device keeps the name Dante Controller gave it; \
                     a new name in the config wins over it"
                );
            }
            return false;
        }
        if self.config_name.is_empty() {
            if self.name != cfg.name {
                warn!(
                    name = %self.name,
                    config_name = %cfg.name,
                    "the device keeps the state file's name, not the config's: \
                     the state does not record which config named it; rename it \
                     in Dante Controller, or change the config's name once more"
                );
            }
        } else {
            let old = self.name.clone();
            let moved = self.rename(&cfg.name);
            info!(
                old = %old,
                name = %cfg.name,
                own_subscriptions = moved.len(),
                "the config renamed the device (saved)"
            );
        }
        self.config_name = cfg.name.clone();
        true
    }

    /// RX channel `rx`'s subscription (from 0).
    pub fn subscription(&self, rx: usize) -> Option<&Subscription> {
        self.subscriptions.get(rx)?.as_ref()
    }

    /// Sets (or with `None` removes) RX channel `rx`'s subscription (from
    /// 0); `false`, nothing changed, for a channel `cfg` does not have or
    /// a name Dante's rules refuse. The list grows to one entry per RX
    /// channel at the first change. A declared channel whose source is
    /// removed is remembered as `taken_off`.
    pub fn set_subscription(
        &mut self,
        cfg: &DeviceConfig,
        rx: usize,
        sub: Option<Subscription>,
    ) -> bool {
        if rx >= cfg.rx.len() || sub.as_ref().is_some_and(|s| !s.is_valid()) {
            return false;
        }
        self.subscriptions.resize(cfg.rx.len(), None);
        if sub.is_none() && declares(cfg, rx) {
            self.taken_off.insert(rx);
        } else {
            self.taken_off.remove(&rx);
        }
        self.subscriptions[rx] = sub;
        self.declared.remove(&rx);
        true
    }

    /// The state file's names, or the config's when there is no file
    /// (nothing written then). A file with other channel counts than the
    /// config's is fitted to them ([`DeviceState::fit`]) and, once it holds,
    /// saved over the file at once, so the next start reads a matching one
    /// (one info line, the counts only). So is one whose device name follows
    /// the config's ([`DeviceState::follow_config_name`]). A file that cannot be read, cannot
    /// be fitted or does not hold is an error naming the file, the file
    /// left as it was; so is a fitted state that cannot be saved.
    pub fn load_or_default(cfg: &DeviceConfig) -> io::Result<Self> {
        let path = &cfg.state_file;
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let mut state = Self::from_config(cfg);
                state.declare(cfg);
                return Ok(state);
            }
            Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
        };
        let invalid = |why: String| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {why}", path.display()),
            )
        };
        let mut state: Self =
            toml::from_str(&text).map_err(|e| invalid(parse_problem(&text, &e, &[])))?;
        // The file lists the subscribed channels up to the highest; the
        // state holds one entry per RX channel.
        if !state.subscriptions.is_empty() {
            let len = state.subscriptions.len().max(state.rx.len());
            state.subscriptions.resize(len, None);
        }
        state.config_channels = ConfigNames::read(&text);
        state.taken_off = config_names::read_taken_off(&text);
        let before = (state.rx.len(), state.tx.len());
        state.follow_channel_names(cfg);
        state
            .fit(cfg)
            .map_err(|problems| invalid(problems.join("; ")))?;
        let refit = Refit {
            rx: (before.0, state.rx.len()),
            tx: (before.1, state.tx.len()),
        };
        let refitted = refit.rx.0 != refit.rx.1 || refit.tx.0 != refit.tx.1;
        let renamed = state.follow_config_name(cfg);
        let recorded = state.record_channel_names(cfg);
        let problems = state.problems(cfg);
        if !problems.is_empty() {
            return Err(invalid(problems.join("; ")));
        }
        // Ended: a channel the config no longer declares (declared again
        // later, its source is wanted anew), and one the file holds a source
        // for (written by hand).
        let taken_off = state.taken_off.len();
        let subscriptions = &state.subscriptions;
        (state.taken_off)
            .retain(|&rx| declares(cfg, rx) && !matches!(subscriptions.get(rx), Some(Some(_))));
        let forgotten = state.taken_off.len() != taken_off;
        if renamed || recorded || refitted || forgotten {
            state.save(path)?;
        }
        state.declare(cfg);
        if refitted {
            info!(
                rx_before = refit.rx.0,
                rx_after = refit.rx.1,
                tx_before = refit.tx.0,
                tx_after = refit.tx.1,
                "the device state follows the config's channel counts (saved)"
            );
        }
        Ok(state)
    }

    /// Fits the channel lists to `cfg`'s counts (#72 phase C, Live 1: a
    /// config whose counts change is a deliberate act). A direction with
    /// fewer channels than the config gets the config's names for the new
    /// ones (no subscription); its channels keep their names and
    /// subscriptions. One with more is cut to the config's count, but only
    /// when every channel cut off is at its default name (`default_past`)
    /// and, for RX, no subscription past the count is held: else nothing
    /// changes and the problems name the kind and the first channel by
    /// number (never a name). `None` when the counts already fit. At a load
    /// only a file without the config's channel names ([`ConfigNames`])
    /// needs it: with them the lists have followed the config already.
    pub fn fit(&mut self, cfg: &DeviceConfig) -> Result<Option<Refit>, Vec<String>> {
        let refit = Refit {
            rx: (self.rx.len(), cfg.rx.len()),
            tx: (self.tx.len(), cfg.tx.len()),
        };
        if refit.rx.0 == refit.rx.1 && refit.tx.0 == refit.tx.1 {
            return Ok(None);
        }
        let cuts_rx = refit.rx.0 > refit.rx.1;
        let mut out = Vec::new();
        for (dir, names, defaults) in [("RX", &self.rx, &cfg.rx), ("TX", &self.tx, &cfg.tx)] {
            if let Some(n) = renamed_past(names, defaults) {
                out.push(format!(
                    "{} {dir} channels, the config {}: \
                     a renamed {dir} channel past the config's count (channel {n})",
                    names.len(),
                    defaults.len()
                ));
            }
        }
        // A fit that does not cut RX leaves a subscription past the RX
        // count to `problems` (the file's own fault, refused as before).
        let subscribed = (self.subscriptions.iter().enumerate())
            .skip(cfg.rx.len())
            .find(|(_, sub)| sub.is_some());
        if let Some((i, _)) = subscribed.filter(|_| cuts_rx) {
            out.push(format!(
                "{} RX channels, the config {}: \
                 a subscribed RX channel past the config's count (channel {})",
                self.rx.len(),
                cfg.rx.len(),
                i + 1
            ));
        }
        if !out.is_empty() {
            return Err(out);
        }
        for (names, defaults) in [(&mut self.rx, &cfg.rx), (&mut self.tx, &cfg.tx)] {
            names.truncate(defaults.len());
            let kept = names.len();
            names.extend_from_slice(&defaults[kept..]);
        }
        // One subscription entry per RX channel, or none.
        if cuts_rx {
            self.subscriptions.truncate(cfg.rx.len());
        } else if !self.subscriptions.is_empty() {
            let len = self.subscriptions.len().max(cfg.rx.len());
            self.subscriptions.resize(len, None);
        }
        Ok(Some(refit))
    }

    /// Whether these names fit `cfg`: its channel counts, Dante's name
    /// rules, and no TX name that is another channel's (default) name; the
    /// subscriptions: none or one entry per RX channel, each with names
    /// Dante's rules allow.
    pub fn problems(&self, cfg: &DeviceConfig) -> Vec<String> {
        let mut out = Vec::new();
        if !valid_device_name(&self.name) {
            out.push(DEVICE_NAME_RULE.to_string());
        }
        for (dir, names, want) in [
            ("RX", &self.rx, cfg.rx.len()),
            ("TX", &self.tx, cfg.tx.len()),
        ] {
            if names.len() != want {
                out.push(format!("{} {dir} channels, the config {want}", names.len()));
            }
        }
        let (subs, want) = (self.subscriptions.len(), cfg.rx.len());
        if subs > want {
            out.push(format!(
                "a subscription of RX channel {subs}, the config has {want} RX channels"
            ));
        } else if subs != 0 && subs != want {
            out.push(format!(
                "{subs} subscription entries, the config has {want} RX channels"
            ));
        }
        if out.is_empty() {
            out.extend(channel_problems("RX", &self.rx, None));
            out.extend(channel_problems("TX", &self.tx, Some(&cfg.tx)));
            for (i, sub) in self.subscriptions.iter().enumerate() {
                let Some(sub) = sub else { continue };
                if !valid_channel_name(&sub.tx_channel) {
                    out.push(format!(
                        "RX channel {}: a subscription to an invalid channel name",
                        i + 1
                    ));
                }
                if !valid_device_name(&sub.tx_device) {
                    out.push(format!(
                        "RX channel {}: a subscription to an invalid device name",
                        i + 1
                    ));
                }
            }
        }
        out
    }

    /// Whether [`DeviceState::save`] can write `path`, asked at the daemon's
    /// start so a folder it cannot write is found then, not at the first
    /// rename: the temporary file `save` writes beside it is created and
    /// removed again. An error names the file; `path` itself is never
    /// touched.
    pub fn check_writable(path: &Path) -> io::Result<()> {
        let named = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", path.display()));
        let tmp = temporary(path).map_err(named)?;
        fs::File::create(&tmp)
            .and_then(|file| file.sync_all())
            .and_then(|()| fs::remove_file(&tmp))
            .map_err(named)
    }

    /// Writes the state to `path`: a synced temporary file beside it, then a
    /// rename over it and a sync of the directory, so a crash leaves the old
    /// state or the new one, never a torn file.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let named = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", path.display()));
        let tmp = temporary(path).map_err(named)?;
        let text = if self.declared.is_empty() {
            toml::to_string(self)
        } else {
            let mut kept = self.clone();
            for &rx in &self.declared {
                if let Some(sub) = kept.subscriptions.get_mut(rx) {
                    *sub = None;
                }
            }
            toml::to_string(&kept)
        }
        .map_err(io::Error::other)?;
        let record = match &self.config_channels {
            Some(names) => names.lines(&self.taken_off).map_err(named)?,
            None => String::new(),
        };
        let text = record + &text;
        let written = write_synced(&tmp, text.as_bytes())
            .and_then(|()| fs::rename(&tmp, path))
            .and_then(|()| sync_dir(path));
        if written.is_err() {
            // The temporary file, if any, is not the state: it goes.
            let _ = fs::remove_file(&tmp);
        }
        written.map_err(named)
    }
}

/// Whether `cfg` declares a source for RX channel `rx` (from 0).
fn declares(cfg: &DeviceConfig, rx: usize) -> bool {
    cfg.subscribe.iter().any(|d| d.rx == rx + 1)
}

/// The subscriptions as the state file holds them: one `[[subscriptions]]`
/// table per subscribed RX channel, `rx` its number from 1 (inferno's
/// `SavedChannelState`), read back as one entry per channel up to the
/// highest listed. A number of 0, past [`MAX_CHANNELS`] or listed twice is
/// refused by its number (never a name).
mod saved {
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    use super::{MAX_CHANNELS, Subscription};

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Entry {
        rx: u32,
        tx_channel: String,
        tx_device: String,
    }

    /// No subscription at all: the field is left out.
    pub(super) fn none(subs: &[Option<Subscription>]) -> bool {
        subs.iter().all(Option::is_none)
    }

    pub(super) fn serialize<S: Serializer>(
        subs: &[Option<Subscription>],
        s: S,
    ) -> Result<S::Ok, S::Error> {
        let entries: Vec<Entry> = subs
            .iter()
            .enumerate()
            .filter_map(|(i, sub)| {
                let sub = sub.as_ref()?;
                Some(Entry {
                    rx: u32::try_from(i + 1).ok()?,
                    tx_channel: sub.tx_channel.clone(),
                    tx_device: sub.tx_device.clone(),
                })
            })
            .collect();
        entries.serialize(s)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Vec<Option<Subscription>>, D::Error> {
        let entries = Vec::<Entry>::deserialize(d)?;
        let mut subs: Vec<Option<Subscription>> = Vec::new();
        for e in entries {
            let rx = usize::try_from(e.rx).unwrap_or(usize::MAX);
            if rx == 0 || rx > MAX_CHANNELS {
                return Err(D::Error::custom(format!(
                    "RX channel {}: no device has it (1 to {MAX_CHANNELS})",
                    e.rx
                )));
            }
            subs.resize(subs.len().max(rx), None);
            if subs[rx - 1].is_some() {
                return Err(D::Error::custom(format!(
                    "RX channel {rx} is subscribed twice"
                )));
            }
            subs[rx - 1] = Some(Subscription {
                tx_channel: e.tx_channel,
                tx_device: e.tx_device,
            });
        }
        Ok(subs)
    }
}

/// The temporary file [`DeviceState::save`] writes beside `path`
/// (`<name>.tmp`); an error for a path that is no file path.
fn temporary(path: &Path) -> io::Result<PathBuf> {
    let file_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a file path"))?;
    let mut tmp_name = file_name.to_os_string();
    tmp_name.push(".tmp");
    Ok(path.with_file_name(tmp_name))
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Syncs the directory holding `path`, so the rename is durable (Unix; on
/// Windows a directory cannot be opened as a file and the rename is
/// durable through NTFS's journal).
#[cfg(unix)]
fn sync_dir(path: &Path) -> io::Result<()> {
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    fs::File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// The config schema's own words: every key of [`DeviceConfig`] and of its
/// `[[subscribe]]` table ([`Declared`]), and the [`TimingProfile`] names.
/// They are public, so a parse error may name them ([`redact`]), also when
/// a typed value happens to equal one (`timing = "rx"`). A test reads
/// serde's own lists and keeps this one equal to them: a new nested
/// `deny_unknown_fields` table or enum joins that test too. A struct-variant
/// enum must not join the config as it is: toml lists its unexpected keys
/// raw and unquoted (`unexpected keys in table: ...`), which [`redact`]
/// cannot cut.
/// The keys of `playout_override` and `rx_fpp_override` are device names
/// (site data) and never here.
const CONFIG_KEYS: &[&str] = &[
    "name",
    "manufacturer",
    "model",
    "rx",
    "tx",
    "sample_rate",
    "encoding",
    "latency_ns",
    "block",
    "work_margin",
    "rx_work_margin",
    "main_audio",
    "rx_handoff_lead",
    "network_latency_ns",
    "tx_latency_ns",
    "tx_margin_ns",
    "spin_tail_ns",
    "spin_escape_ms",
    "spin_no_yield_tail",
    "tx_fpp_max",
    "arc_rx_fpp",
    "pump_cpu",
    "io_cpu",
    "rx_cpu",
    "tx_priority",
    "playout_override",
    "rx_fpp_override",
    "timing",
    "arc_port",
    "cmc_port",
    "flows_port",
    "process_id",
    "rx_port_base",
    "tx_port_base",
    "subscribe",
    "flow_slots",
    "resend_serve",
    "resend_port",
    "test_clock_ppm",
    "state_file",
    "tx_channel",
    "tx_device",
    "low_latency",
    "normal",
];

/// A parse error as a line number and the message redacted ([`redact`])
/// but for the backticked words in `keys`: toml's own rendering shows the
/// line, and neither it nor a quoted value (a name, a misspelt key) may
/// reach a log, while a key of our own schema is public (#313).
fn parse_problem(text: &str, e: &toml::de::Error, keys: &[&str]) -> String {
    let message = redact(e.message(), keys);
    match e.span() {
        Some(span) => {
            let end = span.start.min(text.len());
            let line = text.as_bytes()[..end]
                .iter()
                .filter(|b| **b == b'\n')
                .count()
                + 1;
            format!("line {line}: {message}")
        }
        None => message,
    }
}

/// `message` with every quoted span, `"..."` or `` `...` ``, cut to its
/// quote marks around an ellipsis, but for a backticked span that is exactly
/// one of `keys` (our schema's words: serde backticks a missing or expected
/// key too). serde quotes a value Debug-escaped, so inside `"..."` a
/// backslash escapes the next character. It backticks a key raw: a typed
/// key may hold a backtick itself, so the message's first backticked span
/// (where serde puts typed text: an unknown field or variant, an integer, a
/// float) runs to the last `` `, expected `` or else the last backtick,
/// and a key holding `` ` `` can never split it. An unclosed span runs to
/// the end.
fn redact(message: &str, keys: &[&str]) -> String {
    let mut out = String::new();
    let mut rest = message;
    let mut first_tick = true;
    while let Some(at) = rest.find(['"', '`']) {
        out.push_str(&rest[..at]);
        let body = &rest[at + 1..];
        let (q, end) = if rest[at..].starts_with('"') {
            ('"', closing_quote(body))
        } else if first_tick {
            first_tick = false;
            ('`', body.rfind("`, expected ").or_else(|| body.rfind('`')))
        } else {
            ('`', body.find('`'))
        };
        match end {
            Some(end) => {
                out.push_str(&quoted(q, &body[..end], keys));
                rest = &body[end + 1..];
            }
            None => {
                out.push_str(&quoted(q, "", keys));
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Where the `"..."` span `body` (past its opening quote) closes: its first
/// quote that no backslash escapes.
fn closing_quote(body: &str) -> Option<usize> {
    let mut escaped = false;
    for (at, c) in body.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return Some(at),
            _ => {}
        }
    }
    None
}

/// One quoted span as [`redact`] writes it: whole when it is a backticked
/// key in `keys`, else its quote marks around an ellipsis.
fn quoted(q: char, held: &str, keys: &[&str]) -> String {
    if q == '`' && keys.contains(&held) {
        format!("`{held}`")
    } else {
        format!("{q}\u{2026}{q}")
    }
}

mod config_names;
pub mod ports;

pub use config_names::ConfigNames;

#[cfg(test)]
mod tests;
