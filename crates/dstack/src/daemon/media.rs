// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (C) 2026 dstack contributors.

//! The running device's audio side (Gen 3 phase B, plan Task 7): what the
//! daemon builds once and every server shares.
//!
//! - [`Media`]: the media clock (PTP time from dsync's poller), the RX
//!   channels' rings, the TX side ([`TxShared`], the flow-control server's
//!   table and the TX thread's plans and sources), the RX side
//!   ([`RxShared`], our flow sockets and the RX thread's plans and routes),
//!   the subscription [`Manager`], the request counts and the checks the
//!   control socket reads. ARC lists its flows ([`Media::flows`]), the
//!   heartbeat reads its records from it ([`Media::beat`]).
//! - [`Threads`]: the TX and RX threads ([`Media::spawn_threads`]); asked to
//!   end and waited for at the stop, never killed.
//! - [`Driver`]: the control side of our RX. Every
//!   [`crate::subscribe::TICK`] the manager's round ([`Driver::tick`]): its
//!   flow requests and stops go out through our flow-control client, one
//!   task each, their answers come back through [`Answers`]
//!   ([`Driver::answered`]); the RX thread gets the plans and routes; the
//!   RX channels whose status moved go to the channel-change notification;
//!   the checks read their rings ([`Media::step_checks`]).
//! - The stop ([`Driver::stop`]): every RX flow we were granted is stopped
//!   at its transmitter, one datagram each, all sent at once and their
//!   answers awaited [`STOP_WAIT`] at most; a request still in flight is
//!   dropped (its flow, if granted, gets no keepalive and expires at its
//!   transmitter).
//!
//! - The engine (phase C): [`Media::new`] builds an engine ring on each TX
//!   channel the engine feeds; [`Media::attach_engine`] shows its pump on
//!   the control socket's status ([`Media::engine`]).
//! - The app's own part of the status (dstack #104):
//!   [`Media::set_app_status`] sets a hook whose JSON object the status
//!   carries as `app` ([`Media::app_status`]). The hook runs on a thread of
//!   its own, never on the control task ([`app`], step 5).
//!
//! Locks are taken in the device's order (the device, then the TX control,
//! then the manager); the checks' lock, the engine's and the app hook's are
//! taken alone (the app hook runs on its own thread, outside its lock).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tracing::{info, warn};

use crate::arc::Running;
use crate::clock::{ClockStats, PtpClock, latency_samples, to_samples};
use crate::ctl::{Checks, Limits, Playout, Requests};
use crate::device::Device;
use crate::flows::client::Client;
use crate::flows::control::op;
use crate::info::{Changes, Sources};
use crate::media::ring::Ring;
use crate::media::rx::RxShared;
use crate::media::tx::TxShared;
use crate::media::{rx, tx};
use crate::stream::{PumpStats, PumpView};
use crate::subscribe::resolve::Resolver;
use crate::subscribe::{Action, Answer, FlowId, Manager};

pub mod app;
mod resend;

use crate::resend::links::Links;
use resend::{asks, start_resend};

pub use app::AppStatus;

/// How long the stop waits for the transmitters' answers to our stops:
/// every stop has gone out by then.
pub const STOP_WAIT: Duration = Duration::from_secs(1);
/// How long the stop waits for the TX and RX threads to end (each ends
/// within one of its waits, 33 ms).
pub const THREADS_WAIT: Duration = Duration::from_secs(1);

/// The media clock and what its poller keeps beside it.
#[derive(Clone)]
pub struct Clock {
    pub ptp: Arc<dyn PtpClock>,
    /// dsync's frequency adjustment, ppb (the heartbeat's 0x8001).
    pub freq: Arc<AtomicI32>,
    pub stats: Arc<ClockStats>,
}

/// The running device's audio side (see the module).
pub struct Media {
    /// Our address: the flow sockets', and where our flow requests leave
    /// from.
    pub ip: Ipv4Addr,
    pub clock: Arc<dyn PtpClock>,
    pub freq: Arc<AtomicI32>,
    pub clock_stats: Arc<ClockStats>,
    pub tx: Arc<TxShared>,
    pub rx: Arc<RxShared>,
    pub manager: Arc<Mutex<Manager>>,
    pub requests: Arc<Requests>,
    pub checks: Mutex<Checks>,
    /// The engine's pump once one is attached (phase C): the control
    /// socket's status shows it.
    engine: Engine,
    /// The channels' levels the heartbeat leaves for the meter frames.
    pub levels: Arc<crate::info::Levels>,
    /// The app's status hook, its thread and its cached part
    /// ([`Media::set_app_status`]).
    app: app::AppHook,
    /// The app's command hook ([`Media::set_app_command`]).
    app_command: app::CommandHook,
    /// dstack-dev's own control requests are answered
    /// ([`Media::allow_dev_requests`]).
    dev_requests: AtomicBool,
    /// The process's mDNS meter on our address ([`Media::set_mdns_meter`],
    /// dstack #289): the status shows its last minute.
    mdns: Mutex<Option<Arc<crate::discover::senders::Meter>>>,
    /// The local clients of the status endpoint, with their versions
    /// ([`Media::client_asked`], dstack #321).
    clients: Mutex<crate::network_floor::Clients>,
    /// The device's bridge figures ([`Media::bridge_figures`], dstack
    /// #391).
    bridge: Arc<crate::info::FigureSlot>,
    /// The device's start and its app's own losses
    /// ([`Media::loss_figures`], dstack #673).
    loss: Arc<crate::info::LossSlot>,
    /// Who changed the device's RX subscriptions (dstack #533): the ARC
    /// server adds, the info server reads ([`crate::info::sub_changes`]).
    pub who: Arc<crate::arc::who::Record>,
    /// The leg's NIC load the status shows (dstack #425).
    pub leg_load: crate::host::leg_load::Shown,
    /// The leg's filter, checked once a minute (dstack #609).
    pub leg_filter: crate::host::leg_filter::Shown,
    /// Where the device's mDNS runs (dstack #612): the PC's hub or its own
    /// process; set at the start.
    pub mdns_via: crate::announce::link::Shown,
    /// What the device can do with its resend links over the info port
    /// (dstack #524): its ability, its endpoint, its start.
    pub resend_links: Arc<Links>,
    /// The worst of the resend links without a lease for a minute (dstack
    /// #524), for the ARC record.
    pub resend_missing: crate::resend::standing::Shown,
}

/// One RX channel's state ([`Media::rx_channels`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RxChannel {
    /// The channel, from 1.
    pub rx: usize,
    /// What it is subscribed to, if anything.
    pub subscription: Option<crate::device::Subscription>,
    /// Its subscription's status (Dante's word and state:
    /// [`crate::subscribe::SubStatus::label`], `::state`).
    pub status: Option<crate::subscribe::SubStatus>,
    /// The RX flow it rides, from 1.
    pub flow: Option<usize>,
    /// That flow's packets so far.
    pub packets: u64,
    /// The samples written for this channel so far.
    pub written: u64,
}

/// The engine's pump's counts once one is attached
/// ([`Media::attach_engine`]), shared with the device's info server.
pub type Engine = Arc<Mutex<Option<Arc<PumpStats>>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Media {
    /// The audio side of `device` at `ip`: one ring per RX channel, the TX
    /// side (32 sockets on `ip`, cookies from `seed`, every TX channel
    /// silent, an engine ring on each TX channel index in `engine_tx`, from
    /// 0: the engine's; the standalone device passes none; the state file's
    /// multicast flows made again, [`TxShared::recreate_multicast`]), the
    /// RX side (32 flow sockets on `ip`), and the manager with the state file's
    /// subscriptions (their statuses the baseline of its first `changed`).
    /// Fails when a socket cannot be bound, or for an `engine_tx` index the
    /// device lacks (`InvalidInput`). The flow sockets bind the config's
    /// `rx_port_base` / `tx_port_base`; a device the host starts always has
    /// both (its slot's block by default, `host::prepare_on`, dstack #264),
    /// and only a test that builds the media side itself leaves one unset,
    /// for ports the OS chooses.
    pub fn new(
        device: &Device,
        ip: Ipv4Addr,
        clock: Clock,
        seed: u64,
        engine_tx: &[usize],
    ) -> std::io::Result<Media> {
        let cfg = &device.cfg;
        let rings: Arc<[Ring]> = (0..cfg.rx.len()).map(|_| Ring::new()).collect();
        // The side with fixed ports binds first, before the other side's
        // ports the OS chooses, which may lie in that range (camera-box,
        // strih-snv OBS 5.11.2026: "RX flow port 47217: Address already in
        // use" on a restart). The RX side unless only `tx_port_base` is set.
        let rx_side = || {
            RxShared::with_slots(
                cfg.sample_rate,
                ip,
                Arc::clone(&rings),
                cfg.rx_port_base,
                cfg.flow_slots,
            )
            .map(Arc::new)
        };
        let tx_side =
            || TxShared::new(cfg.clone(), ip, Arc::clone(&rings), seed, engine_tx).map(Arc::new);
        let (rx, tx) = if tx_binds_first(cfg.rx_port_base, cfg.tx_port_base) {
            let tx = tx_side()?;
            (rx_side()?, tx)
        } else {
            let rx = rx_side()?;
            (rx, tx_side()?)
        };
        tx.recreate_multicast(&device.state.multicast);
        let mut manager = Manager::new(cfg, &device.state.name, ip, rx.ports()?);
        manager.load(&device.state.subscriptions);
        manager.changed();
        manager.set_resend_asks(asks(cfg.timing));
        manager.set_resend_off(&device.state.resend_off);
        if asks(cfg.timing) && !device.state.resend_off.is_empty() {
            info!(
                switched_off = ?device.state.resend_off,
                "resend: links switched off, every other dstack source is asked for lost packets (dstack #524)"
            );
        }
        Ok(Media {
            ip,
            clock: clock.ptp,
            freq: clock.freq,
            clock_stats: clock.stats,
            tx,
            rx,
            manager: Arc::new(Mutex::new(manager)),
            requests: Arc::default(),
            checks: Mutex::new(Checks::new(cfg.rx.len(), cfg.sample_rate)),
            engine: Engine::default(),
            levels: Arc::default(),
            app: app::AppHook::default(),
            app_command: app::CommandHook::default(),
            dev_requests: AtomicBool::new(false),
            mdns: Mutex::new(None),
            clients: Mutex::default(),
            bridge: Arc::default(),
            loss: Arc::default(),
            who: Arc::default(),
            leg_load: crate::host::leg_load::Shown::default(),
            leg_filter: crate::host::leg_filter::Shown::default(),
            mdns_via: crate::announce::link::Shown::default(),
            resend_links: Arc::new(Links::new(cfg.timing, crate::stream::wake::unix_ms_now())),
            resend_missing: crate::resend::standing::Shown::default(),
        })
    }

    /// Shows the engine's pump counting into `stats` on the control
    /// socket's status (phase C; the engine attaches it once its pump is
    /// built, a later attach replaces it).
    pub fn attach_engine(&self, stats: Arc<PumpStats>) {
        *lock(&self.engine) = Some(stats);
    }

    /// Each RX channel's state for an application (dstack #20, the
    /// intercom: tell "the flow is lost" from "the source is quiet"): its
    /// subscription and status, the flow it rides and that flow's packets,
    /// and the samples written for it. A count that stops growing while
    /// the status reads receiving is a flow that stopped.
    pub fn rx_channels(&self) -> Vec<RxChannel> {
        let rings = self.rx.rings();
        let m = lock(&self.manager);
        (0..rings.len())
            .map(|rx| {
                let route = m.rx_route(rx);
                RxChannel {
                    rx: rx + 1,
                    subscription: m.subscription(rx).cloned(),
                    status: m.status(rx),
                    flow: route.map(|r| r.flow + 1),
                    packets: route.map_or(0, |r| self.rx.lane(r.flow).packets),
                    written: rings[rx].counters().written,
                }
            })
            .collect()
    }

    /// The (destination IPv4, UDP port) pairs our RX flows arrive on, with
    /// their generation (dstack #464, [`crate::media::rx::RxDestinations`]):
    /// each multicast flow's group and port, our address with each unicast
    /// flow's port, as the manager last published its plan. A reader that
    /// takes our flows' packets before the host's network stack (dasio's
    /// NDIS filter and its 16-pair match table) polls it and sets its
    /// filter again when the generation moved. The set is complete (up to
    /// [`crate::media::rx::MAX_FLOWS`] pairs); capping it is the reader's.
    pub fn rx_destinations(&self) -> crate::media::rx::RxDestinations {
        self.rx.rx_destinations()
    }

    /// Sets the app's own part of the status (dstack #104): the status
    /// carries what `f` returns as `app` when that text is one JSON object
    /// of at most [`crate::ctl::APP_MAX`] bytes ([`crate::ctl::app_object`]).
    /// A later call replaces the hook (its old part dropped; a refusal of
    /// the new one is warned again).
    ///
    /// `f` runs on a thread of its own (`dstack-app-status`, started at the
    /// first call, ended with the `Media`), never inside a status request:
    /// once every [`app::REFRESH`], read or not (dstack #317). The status
    /// carries the
    /// last part `f` returned, so a slow `f` never delays the device's ARC,
    /// CMC or status answers; a part older than [`app::STALE`] carries
    /// `"stale":true` (dtray shows it orange), and a hook still running then
    /// is warned once. The first status after the hook is set may have no
    /// part yet; the thread calls `f` at once. A panic in `f` keeps the
    /// last part (warned once;
    /// `f` is called again at the next refresh). A hook replaced while its
    /// call stalls holds the thread: the new one runs once that call
    /// returns. `f` makes no status request of its own
    /// ([`crate::ctl::status`], `Link::status`).
    ///
    /// dtray reads three keys of it: `line`, a short text shown after the
    /// device's own line, `state`, `"ok"`, `"warn"` (orange) or `"error"`
    /// (red), and `stale` (dstack's: set over the app's own). Every other
    /// key is the app's own; dtray shows it only in Copy status. Unlike the
    /// rest of the status, the part may carry names: it is the app's.
    pub fn set_app_status(&self, f: impl Fn() -> String + Send + Sync + 'static) {
        self.app.set(Arc::new(f));
    }

    /// The device's bridge figures (dstack #391, [`crate::info::bridge`]):
    /// a bridge device (dasio's bridge kind) sets their source here
    /// (dstack-asio's `Bridge::publish_figures`) and hands its underruns
    /// with [`crate::info::FigureSlot::set_underruns`]; from the first
    /// source on, the device answers dcontroller's bridge-figures request
    /// on 8700 ([`crate::info::client::bridge_figures`]). Empty, the
    /// device answers nothing to it.
    pub fn bridge_figures(&self) -> &Arc<crate::info::FigureSlot> {
        &self.bridge
    }

    /// The device's loss figures' slot (dstack #673,
    /// [`crate::info::loss_figures`]): every device answers its own losses
    /// on 8700; an app that knows blocks lost on its own side (dasio: the
    /// ASIO host's) hands them over with
    /// [`crate::info::LossSlot::set_app`].
    pub fn loss_figures(&self) -> &Arc<crate::info::LossSlot> {
        &self.loss
    }

    /// Holds the process's mDNS meter on our address (dstack #289, the
    /// host sets it at the start): the status's `mdns` shows its last
    /// minute, and the meter runs while a device holds it.
    pub fn set_mdns_meter(&self, meter: Arc<crate::discover::senders::Meter>) {
        *lock(&self.mdns) = Some(meter);
    }

    /// The mDNS meter's last minute, when a meter is held and a minute
    /// closed.
    pub fn mdns_minute(&self) -> Option<crate::discover::senders::Minute> {
        lock(&self.mdns).as_ref().and_then(|m| m.last())
    }

    /// The dstack peers below the network floor the process's mDNS meter
    /// heard within the hour (dstack #321); `None` without a meter.
    pub fn peers_below_floor(&self) -> Option<Vec<crate::network_floor::Below>> {
        lock(&self.mdns).as_ref().map(|m| m.below_floor())
    }

    /// A local client of the status endpoint asked, stating its `name` and
    /// `version` (dstack #321: dtray, dtray-cli): listed in the status, and
    /// warned about once an hour when it is below the network floor
    /// ([`crate::network_floor::warn_below`]).
    pub fn client_asked(&self, name: &str, version: crate::network_floor::Version) {
        let now = crate::network_floor::now_ns();
        lock(&self.clients).see(name, version, now);
        if version.below_floor() {
            crate::network_floor::warn_below(&crate::network_floor::Below {
                kind: crate::network_floor::Kind::Client,
                name: name.to_string(),
                address: None,
                version,
                seen_ns: now,
            });
        }
    }

    /// The local clients that asked within the hour.
    pub fn clients(&self) -> Vec<crate::network_floor::Client> {
        lock(&self.clients).list(crate::network_floor::now_ns())
    }

    /// The lowest version below the network floor of the local clients
    /// that asked within the hour, if any (dstack #323): what the ARC
    /// record announces ([`crate::announce::OLD_CLIENT_KEY`]).
    pub fn old_client(&self) -> Option<crate::network_floor::Version> {
        lock(&self.clients).lowest_below_floor(crate::network_floor::now_ns())
    }

    /// Drops the app's status and command hooks (dstack #602): `Link::stop`
    /// calls it once the device stopped, so a hook that holds this media
    /// (an `Arc<Media>` for its RX channels) never keeps the media, and its
    /// sockets, alive past the stop. A later `set_app_*` sets them again.
    pub fn clear_app_hooks(&self) {
        self.app.clear();
        self.app_command.clear();
        info!("the app's status and command hooks dropped (the device stops)");
    }

    /// Sets the app's command hook (dstack #139): a control request
    /// `app <words>` (the Unix socket, and the local endpoint dtray uses,
    /// [`crate::ctl::local`]) calls `f` with `<words>`, and answers `ok` for
    /// `Ok("")`, the text for another `Ok`, `error: <reason>` for an `Err`
    /// ([`crate::ctl::app_answer`]); without a hook `error: no app command`.
    /// A later call replaces the hook. The request is the app's own (its
    /// settings, such as dlisten's output); the device itself is never
    /// changed through it.
    ///
    /// `f` runs on the control task that got the request: it answers at
    /// once and hands longer work to the app's own thread (a slow `f` holds
    /// that connection, and a task of the device's runtime). A panic in `f`
    /// is answered as an error and warned.
    pub fn set_app_command(
        &self,
        f: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
    ) {
        self.app_command.set(Arc::new(f));
    }

    /// The app command hook's answer to `words` ([`Media::set_app_command`]),
    /// `None` without a hook.
    pub fn app_command(&self, words: &str) -> Option<Result<String, String>> {
        self.app_command.call(words)
    }

    /// Answers dstack-dev's own control requests from now (dstack #187):
    /// `tx-end <flow>`, which ends one of our TX flows for a controller's
    /// E2E. `daemon::cli::main` calls it for dstack's own binary only
    /// ([`crate::daemon::Build::dev_requests`]); no application's device
    /// answers them, and an embedded one has no control socket anyway.
    pub fn allow_dev_requests(&self) {
        self.dev_requests.store(true, Ordering::Relaxed);
    }

    /// Whether dstack-dev's own control requests are answered
    /// ([`Media::allow_dev_requests`]).
    pub fn dev_requests(&self) -> bool {
        self.dev_requests.load(Ordering::Relaxed)
    }

    /// Sends this device's TX through the host's `sender` (dstack #1): its
    /// own kernel send path (an NDIS filter), so packets skip Winsock's send
    /// path. Call it before the media threads start (before serving; dlink
    /// and [`crate::embed`] pass it through). Windows only: the TX thread
    /// then writes whole Ethernet II frames from our NIC's MAC and hands the
    /// frames of each pass to `sender` in one call, for unicast receivers
    /// the neighbour table resolved; multicast, unresolved receivers and any
    /// frame the sender did not take go through the UDP socket as before.
    /// `false` (logged): not Windows (Linux has its own path past the
    /// qdisc), no adapter holds the device's address, or a sender was set
    /// already; TX stays as it was.
    pub fn set_frame_sender(&self, sender: Arc<dyn crate::media::bypass::FrameSender>) -> bool {
        #[cfg(windows)]
        {
            let Some((ifindex, mac, name)) = crate::media::bypass::windows::nic(self.ip) else {
                warn!(ip = %self.ip, "no adapter holds the device's address: TX stays on the UDP socket");
                return false;
            };
            let nic = crate::media::tx::HostNic { ifindex, mac, name };
            if !self.tx.use_frame_sender(sender, nic) {
                warn!("a host frame sender was set already: the first one stays");
                return false;
            }
            true
        }
        #[cfg(not(windows))]
        {
            let _ = sender;
            info!("a host frame sender is used on Windows only: TX keeps its own path");
            false
        }
    }

    /// The app's part of the status as compact JSON (the cache the hook's
    /// thread keeps, never a call of the hook): `None` without a hook,
    /// before its first call returned, or when its text is no JSON object
    /// of at most [`crate::ctl::APP_MAX`] bytes (left out, and warned the
    /// first time for each hook); `"stale":true` set when the part is older
    /// than [`app::STALE`].
    pub fn app_status(&self) -> Option<String> {
        self.app.read()
    }

    /// The attached engine's numbers, `None` before one is attached.
    pub fn engine(&self) -> Option<PumpView> {
        lock(&self.engine).as_ref().map(|stats| stats.view())
    }

    /// The attached engine's counts, `None` before one is attached (the
    /// pump watch reads them each tick).
    pub fn engine_stats(&self) -> Option<Arc<PumpStats>> {
        lock(&self.engine).clone()
    }

    /// The numbers a control request is checked against.
    pub fn limits(&self) -> Limits {
        Limits {
            tx: self.tx.cfg.tx.len(),
            rx: self.tx.cfg.rx.len(),
            rate: self.tx.cfg.sample_rate,
        }
    }

    /// The flows as ARC lists them and where it leaves the subscriptions.
    pub fn flows(&self) -> Running {
        Running {
            tx: Arc::clone(&self.tx),
            rx: Arc::clone(&self.manager),
        }
    }

    /// The heartbeat's records.
    pub fn beat(&self) -> Sources {
        Sources {
            clock: Arc::clone(&self.clock),
            freq: Arc::clone(&self.freq),
            tx: Arc::clone(&self.tx),
            rx: Arc::clone(&self.rx),
            manager: Arc::clone(&self.manager),
            levels: Arc::clone(&self.levels),
            stats: Arc::clone(&self.clock_stats),
            bridge: Arc::clone(&self.bridge),
            who: Arc::clone(&self.who),
            resend: Arc::clone(&self.resend_links),
            device: None,
            loss: Arc::clone(&self.loss),
            engine: Arc::clone(&self.engine),
        }
    }

    /// Hands `m`'s plans and routes to the RX thread, and the flows'
    /// resend targets to the resend endpoint and the ring writer (dstack
    /// #524; nothing is made before the first linked flow).
    fn publish(&self, m: &Manager) {
        self.rx.publish(|slot| m.rx_plan(slot), |rx| m.rx_route(rx));
        self.rx.set_device_latency(m.latency_ns());
        self.rx.publish_resend(|slot| m.resend_target(slot));
    }

    /// One round of the checks at the media clock's now (none while the
    /// clock is not ready): each checked RX channel whose flow was granted
    /// reads its ring up to its playout point.
    pub fn step_checks(&self) {
        let Some(now_ns) = self.clock.now_ns() else {
            return;
        };
        let rings = self.rx.rings();
        let plays: Vec<Option<Playout>> = {
            let m = lock(&self.manager);
            (0..rings.len())
                .map(|rx| {
                    let plan = m.rx_plan(m.rx_route(rx)?.flow);
                    plan.live.then_some(Playout {
                        latency: plan.latency,
                        bits: plan.bps.saturating_mul(8),
                    })
                })
                .collect()
        };
        lock(&self.checks).step(to_samples(now_ns, self.tx.cfg.sample_rate), rings, &plays);
    }

    /// Starts the TX and RX threads on the media clock. When the RX thread
    /// cannot start, the TX thread is ended again.
    pub fn spawn_threads(&self) -> std::io::Result<Threads> {
        let tx = tx::spawn(Arc::clone(&self.clock), Arc::clone(&self.tx))?;
        match rx::spawn(
            Arc::clone(&self.clock),
            Arc::clone(&self.rx),
            self.tx.cfg.rx_thread_cpu(),
            Arc::clone(self.tx.scheduling()),
        ) {
            Ok(rx) => Ok(Threads {
                tx,
                rx,
                resend: start_resend(&self.tx, &self.rx, &self.resend_links),
            }),
            Err(e) => {
                self.tx.stop();
                let _ended = tx.join();
                Err(e)
            }
        }
    }
}

/// The TX and RX threads, and the resend server's (dstack #524).
#[derive(Debug)]
pub struct Threads {
    tx: JoinHandle<()>,
    rx: JoinHandle<()>,
    resend: Option<crate::resend::ResendServer>,
}

impl Threads {
    /// Asks the TX and RX threads and the resend server's to end and waits
    /// up to `within` for them; `false`, and a warning, when one still runs
    /// then (it is left to end, never killed). Glue: the threads' loops end
    /// at their own stop flags.
    pub async fn stop(self, media: &Media, within: Duration) -> bool {
        media.tx.stop();
        media.rx.stop();
        if let Some(resend) = &self.resend {
            resend.ask_stop();
        }
        let deadline = tokio::time::Instant::now() + within;
        let resend_done = |t: &Threads| t.resend.as_ref().is_none_or(|r| r.is_finished());
        while !(self.tx.is_finished() && self.rx.is_finished() && resend_done(&self)) {
            if tokio::time::Instant::now() >= deadline {
                warn!(
                    wait_ms = within.as_millis(),
                    "a media thread did not end within the wait: left to end"
                );
                // The resend server is left too: its drop asks it to end
                // and never waits.
                return false;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let _ = self.tx.join();
        let _ = self.rx.join();
        true
    }
}

/// The answers to our flow requests, as their tasks hand them back: the
/// daemon's loop passes each to [`Driver::answered`].
pub type Answers = mpsc::UnboundedReceiver<(FlowId, Answer)>;

/// A flow's read, samples at the device's rate, as the status's `rx[]`
/// keys name it: the grant's log line carries it (dstack #403).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FlowRead {
    /// Its latency: its transmitter's advertised one or ours, the larger.
    latency: u64,
    /// The playout point it is read at (its latency, at least its fpp).
    playout: u32,
    /// Read this much later than the device's latency, whole blocks.
    delay: u16,
    /// Its transmitter's advertised latency (0: none).
    advertised: u64,
    /// The device latency P and the hand-off lead H (0 without one, dstack
    /// #476): our flows are read at P - H.
    ours: u64,
    lead: u64,
}

/// The line that names a flow read later because of the hand-off lead
/// (dstack #476): its transmitter advertises more than P - H.
pub const LEAD_READ_LATER: &str =
    "RX flow read later: its transmitter's latency is past P less the hand-off lead";

/// The control side of our RX (see the module).
pub struct Driver {
    media: Arc<Media>,
    client: Arc<Client>,
    changes: Arc<Changes>,
    answers: mpsc::UnboundedSender<(FlowId, Answer)>,
    /// Flow requests waiting for their answers.
    requests: JoinSet<()>,
    stops: JoinSet<()>,
    /// Our TX flows' late packets, logged once a second.
    late: crate::media::late::LateWatch,
    /// Our RX flows' missing packets, logged once a second.
    loss: crate::media::late::RxWatch,
    /// Our RX flows' reordered packets (dstack #278), timing and holes
    /// (dstack #234), logged once a minute.
    minute: crate::media::late::RxMinute,
    /// Our TX flows' failed sends, logged once a second with the OS error.
    sends: crate::media::late::SendWatch,
    /// The host frame sender's refused batches, logged once a second.
    host: crate::media::late::HostWatch,
    /// The engine pump's re-bootstraps, skipped blocks and overruns, logged
    /// once a second.
    pump: crate::stream::watch::PumpWatch,
    /// The engine pump's blocks that stop rising while the clock is ready,
    /// warned once a stall (dstack #440).
    stall: crate::stream::watch::stall::StallWatch,
    /// The TX pull's watch (dstack #363).
    fill: crate::media::tx::FillWatch,
    /// Other traffic on our NIC, logged once a minute; the leg's parent
    /// NIC's (dstack #425), the same.
    traffic: crate::traffic::TrafficWatch,
    leg: crate::host::leg_load::LegWatch,
    /// The leg's read ([`crate::host::leg_load::read`]; tests: their own).
    leg_read: fn(Ipv4Addr) -> Option<crate::host::leg_load::Reading>,
    /// The leg's filter watch (dstack #609) and its check
    /// ([`crate::host::leg_filter::check`]: Linux's probe, Windows' read of
    /// the firewall's store; tests: their own).
    filter: crate::host::leg_filter::FilterWatch,
    filter_check: fn(Ipv4Addr) -> crate::host::leg_filter::Look,
    /// The once-a-minute warning while the device's mDNS is not the PC's
    /// hub (dstack #612).
    via: crate::announce::link::ViaWatch,
    /// The resend links without a lease for a minute (dstack #524).
    resend: crate::resend::standing::Standing,
    /// Our other devices on the PC, whose audio is not other traffic
    /// (dstack #203).
    neighbours: crate::traffic::neighbours::Neighbours,
    /// The NIC's sent bytes on an address ([`crate::traffic::nic_sent_bytes`];
    /// tests: their own counter).
    nic: fn(Ipv4Addr) -> Option<u64>,
    /// The last 30 s of the NIC's traffic and the CPU, dumped once a burst
    /// of send refusals (dstack #195).
    recorder: crate::traffic::recorder::Recorder,
    /// The CPU times the recorder samples ([`crate::traffic::cpu::times`]).
    cpu: fn() -> Option<crate::traffic::recorder::CpuTimes>,
    /// The processes on our address a dump names
    /// ([`crate::traffic::processes::on_address`]; tests: their own).
    processes: fn(Ipv4Addr) -> String,
    /// A media thread's CPU pin found lost (another program's process
    /// affinity rule) or refused, each told once.
    pins: crate::media::repin::PinWatch,
    /// Each transmitter's Dante name by its flow control address, as our
    /// last request to it named it: a stop's log line names the device
    /// after its flow is gone from the manager (dstack #266).
    names: HashMap<SocketAddrV4, String>,
    /// Our address's interface, for the RX multicast flows' groups: joined
    /// again after a change (dstack #282).
    membership: crate::membership::Membership,
    /// Our address's interface, for the TX flow sockets' multicast send
    /// interface: named again after a change (dstack #411). A watch of its
    /// own, so a failure of one act never asks the other again.
    send_if: crate::membership::Membership,
    /// The interface list both watches read ([`crate::membership::links`]
    /// every [`crate::membership::EVERY`]; tests: their own).
    lister: crate::membership::Lister,
}

impl Driver {
    /// The driver of `media`'s manager, sending through `client` and
    /// telling `changes` the RX channels whose status moved; and where the
    /// answers come back.
    pub fn new(media: Arc<Media>, client: Client, changes: Arc<Changes>) -> (Driver, Answers) {
        let (answers, back) = mpsc::unbounded_channel();
        let lister = crate::membership::Lister::default();
        let membership = lister.watch(media.ip);
        let send_if = lister.watch(media.ip);
        (
            Driver {
                media,
                client: Arc::new(client),
                changes,
                answers,
                requests: JoinSet::new(),
                stops: JoinSet::new(),
                late: crate::media::late::LateWatch::new(),
                loss: crate::media::late::RxWatch::new(),
                minute: crate::media::late::RxMinute::new(),
                sends: crate::media::late::SendWatch::new(),
                host: crate::media::late::HostWatch::new(),
                pump: crate::stream::watch::PumpWatch::new(),
                stall: crate::stream::watch::stall::StallWatch::new(),
                fill: crate::media::tx::FillWatch::new(),
                traffic: crate::traffic::TrafficWatch::new(),
                leg: crate::host::leg_load::LegWatch::new(),
                leg_read: crate::host::leg_load::read,
                filter: crate::host::leg_filter::FilterWatch::new(),
                filter_check: crate::host::leg_filter::check,
                via: crate::announce::link::ViaWatch::new(),
                resend: crate::resend::standing::Standing::default(),
                neighbours: crate::traffic::neighbours::Neighbours::default(),
                nic: crate::traffic::nic_sent_bytes,
                recorder: crate::traffic::recorder::Recorder::new(),
                cpu: crate::traffic::cpu::times,
                processes: crate::traffic::processes::on_address,
                pins: crate::media::repin::PinWatch::new(),
                names: HashMap::new(),
                membership,
                send_if,
                lister,
            },
            back,
        )
    }

    /// One round of the manager now, with the channel records `resolver`
    /// knows; then the checks' round, the kernel RX ring's close or open
    /// (dstack #464) and the late, loss, RX minute, send,
    /// host, pump, pump stall, TX pull, traffic, leg load (#425), resend link (#524) and pin watches, the traffic recorder and its
    /// dump at a refusal (dstack #195), and the interface watches that join
    /// the RX multicast flows' groups again after a change (dstack #282)
    /// and name the TX flow sockets' multicast send interface again (#411).
    pub fn tick(&mut self, resolver: &dyn Resolver) {
        let now = self.media.rx.now_ns();
        let packets = self.media.rx.packets();
        let actions = self.with_manager(|m| m.tick(now, &packets, resolver));
        self.act(actions);
        self.media.step_checks();
        self.media.rx.tend_kernel_ring(now);
        self.late.watch(now, &self.media.tx);
        let manager = &self.media.manager;
        // dstack #408: the media clock's now dates each lost packet.
        let media_now = self
            .media
            .clock
            .now_ns()
            .map(|ns| to_samples(ns, self.media.rx.rate()));
        self.loss.watch_at(now, media_now, &self.media.rx, |slot| {
            lock(manager).flow_device(slot).map(str::to_owned)
        });
        let rebootstraps = self.media.engine().map(|v| v.rebootstraps);
        self.minute
            .watch(now, &self.media.rx, rebootstraps, |slot| {
                lock(manager).flow_device(slot).map(str::to_owned)
            });
        self.sends.watch(now, &self.media.tx);
        self.host.watch(now, &self.media.tx);
        let engine = self.media.engine_stats();
        self.pump
            .watch(now, &self.media.tx.cfg.name, engine.as_deref());
        self.stall.watch(
            now,
            &self.media.tx.cfg.name,
            engine.as_deref(),
            self.media.clock.now_ns().is_some(),
        );
        self.fill.watch(now, &self.media.tx);
        let ip = self.media.ip;
        let nic = self.nic;
        let ours = self.media.tx.bytes_sent();
        let window = self
            .neighbours
            .tick(&mut self.traffic, now, ip, || nic(ip), ours);
        self.record(now, window.as_ref(), ours);
        let leg_read = self.leg_read;
        self.leg.watch(now, || leg_read(ip), &self.media.leg_load);
        let filter_check = self.filter_check;
        self.filter
            .watch(now, || filter_check(ip), &self.media.leg_filter);
        self.via.watch(self.media.mdns_via.now());
        self.resend.watch(
            now,
            &lock(&self.media.manager),
            &self.media.rx,
            &self.media.resend_missing,
        );
        self.pins.watch(
            crate::media::repin::pin_resets(),
            crate::media::repin::pin_refusals(),
        );
        let rx = &self.media.rx;
        // A rejoin the RX thread could not complete is asked again.
        if rx.take_groups_missing() {
            self.membership.failed();
        }
        self.membership.keep(
            std::time::Instant::now(),
            &mut self.lister.read,
            "every RX multicast flow (joined by the RX thread)",
            || {
                rx.rejoin_groups();
                Ok(())
            },
        );
        // Linux keeps IP_MULTICAST_IF as the interface's index: after a
        // re-create our multicast flows send nothing until it is named
        // again (dstack #411).
        self.media.tx.keep_send_interface(
            &mut self.send_if,
            std::time::Instant::now(),
            &mut self.lister.read,
        );
    }

    /// The traffic recorder's step at `now`, this device's audio bytes
    /// `ours` (dstack #195): the traffic watch's last `window` gives the
    /// neighbours' audio; a sample once a second; and at the first refusal
    /// of a burst (the TX slots' flags,
    /// [`crate::media::tx::TxShared::take_refused`]) a sample of the part
    /// second that held it, then one WARN with the
    /// refused slots, the record ([`crate::traffic::recorder::Recorder::report`]:
    /// per second the NIC's sent bytes, this device's audio, the other
    /// traffic, this process's and the machine's CPU) and the processes
    /// holding the most endpoints on our address (Windows).
    fn record(&mut self, now: u64, window: Option<&crate::traffic::Traffic>, ours: u64) {
        self.recorder.after_window(window);
        let ip = self.media.ip;
        let (nic, cpu) = (self.nic, self.cpu);
        self.recorder.record(now, || nic(ip), ours, cpu);
        let slots = self.media.tx.take_refused();
        if self.recorder.refused(now, !slots.is_empty()) {
            // The part second that held the refusal ends the record.
            self.recorder.record_now(now, || nic(ip), ours, cpu);
            warn!(
                slots = ?slots,
                seconds = %self.recorder.report(),
                processes = %(self.processes)(ip),
                "NIC refused sends: the last 30 s of traffic"
            );
        }
    }

    /// Our own local status port ([`crate::ctl::local`]; `None`: none), so
    /// the traffic watch never counts this device among its neighbours.
    pub fn set_status_port(&mut self, port: Option<u16>) {
        self.neighbours.set_own(port);
    }

    /// The PC watches on a thread of their own from now on (dstack #686).
    pub fn watch_apart(&mut self) -> std::io::Result<()> {
        Ok(())
    }

    /// The answer to the request of `flow`.
    pub fn answered(&mut self, flow: FlowId, answer: Answer) {
        match answer {
            // The flow's read with its grant (dstack #403): a transmitter's
            // latency over ours reads its audio later (`delay`), and moves
            // the app's blocks' `play_at` with it.
            Answer::Granted(_) => match self.read_of(flow) {
                Some((device, r)) => {
                    info!(
                        device = %device,
                        flow = flow.slot + 1,
                        latency = r.latency,
                        playout = r.playout,
                        delay = r.delay,
                        advertised = r.advertised,
                        "RX flow granted"
                    );
                    // dstack #476: once at its grant, with the numbers.
                    if r.lead > 0 && r.delay > 0 {
                        info!(
                            device = %device,
                            flow = flow.slot + 1,
                            advertised = r.advertised,
                            latency = r.ours,
                            lead = r.lead,
                            read_point = r.ours - r.lead,
                            delay = r.delay,
                            "{LEAD_READ_LATER}"
                        );
                    }
                }
                None => info!(device = %"-", flow = flow.slot + 1, "RX flow granted"),
            },
            Answer::Refused(status) => info!(
                device = %self.device_of(flow),
                flow = flow.slot + 1,
                status = format_args!("{status:#06x}"),
                "RX flow refused"
            ),
            Answer::Failed => info!(
                device = %self.device_of(flow),
                flow = flow.slot + 1,
                "RX flow request had no answer"
            ),
        }
        let now = self.media.rx.now_ns();
        let actions = self.with_manager(|m| m.answered(flow, answer, now));
        self.act(actions);
    }

    /// The stop: every RX flow we were granted is stopped at its
    /// transmitter (the stops all go out at once, their answers awaited
    /// [`STOP_WAIT`] at most), every request in flight is dropped, and the
    /// RX thread receives nothing more.
    pub async fn stop(&mut self) {
        self.requests.abort_all();
        let actions = self.with_manager(Manager::stop_all);
        let flows = actions.len();
        self.act(actions);
        let all = tokio::time::timeout(STOP_WAIT, async {
            while self.stops.join_next().await.is_some() {}
        })
        .await
        .is_ok();
        self.stops.abort_all();
        info!(
            flows,
            answered = all,
            "RX flows stopped at their transmitters"
        );
    }

    /// `f` on the manager, then the plans and routes to the RX thread and
    /// the statuses that moved to the notification.
    fn with_manager(&self, f: impl FnOnce(&mut Manager) -> Vec<Action>) -> Vec<Action> {
        let (actions, moved) = {
            let mut m = lock(&self.media.manager);
            let actions = f(&mut m);
            self.media.publish(&m);
            (actions, m.changed())
        };
        self.changes.add(moved);
        actions
    }

    /// The transmitter's Dante name of `flow` while the manager holds it
    /// (dstack #266); `-` once another flow took its slot or none is there.
    fn device_of(&self, flow: FlowId) -> String {
        let m = lock(&self.media.manager);
        m.flow(flow.slot).filter(|v| v.id == flow).map_or_else(
            || String::from("-"),
            |v| crate::media::late::named(&v.device),
        )
    }

    /// The transmitter's Dante name of `flow` ([`Driver::device_of`]) and
    /// how the manager reads it, as the status shows it (dstack #403), from
    /// one look under the manager's lock; `None` once another flow took
    /// its slot or none is there.
    fn read_of(&self, flow: FlowId) -> Option<(String, FlowRead)> {
        let m = lock(&self.media.manager);
        let v = m.flow(flow.slot).filter(|v| v.id == flow)?;
        let plan = m.rx_plan(flow.slot);
        let rate = self.media.tx.cfg.sample_rate;
        let device = crate::media::late::named(&v.device);
        Some((
            device,
            FlowRead {
                latency: latency_samples(v.latency_ns, rate),
                playout: plan.latency,
                delay: plan.delay,
                advertised: latency_samples(v.advertised_ns, rate),
                ours: latency_samples(m.latency_ns(), rate),
                lead: m.handoff_lead(),
            },
        ))
    }

    /// Sends the manager's datagrams, one task each; finished tasks are
    /// reaped.
    fn act(&mut self, actions: Vec<Action>) {
        while self.requests.try_join_next().is_some() {}
        while self.stops.try_join_next().is_some() {}
        for action in actions {
            match action {
                Action::Request { flow, to, req } => {
                    let peer = self.media.requests.sent(IpAddr::V4(*to.ip()), op::REQUEST);
                    let device = self.device_of(flow);
                    self.names.insert(to, device.clone());
                    info!(
                        device = %device,
                        %to,
                        peer,
                        flow = flow.slot + 1,
                        channels = req.channels.len(),
                        fpp = req.fpp,
                        "RX flow requested"
                    );
                    let client = Arc::clone(&self.client);
                    let answers = self.answers.clone();
                    self.requests.spawn(async move {
                        let answer = Answer::of(&client.request_flow(to, &req).await);
                        // The loop is gone only at the stop, which wants no
                        // answer.
                        let _ = answers.send((flow, answer));
                    });
                }
                Action::Stop { to, handle } => {
                    let peer = self.media.requests.sent(IpAddr::V4(*to.ip()), op::STOP);
                    let device = self.names.get(&to).map_or("-", String::as_str).to_owned();
                    info!(device = %device, %to, peer, "RX flow stop sent");
                    let client = Arc::clone(&self.client);
                    self.stops.spawn(async move {
                        if let Err(e) = client.stop_flow(to, &handle).await {
                            warn!(device = %device, %to, peer, error = %e, "an RX flow stop was not answered");
                        }
                    });
                }
            }
        }
    }
}

/// Whether the TX flow sockets bind before the RX ones: only when the TX
/// ports are fixed (`tx_port_base`) and the RX ports are the OS's, so an
/// RX socket cannot take a fixed TX port (dstack #262). Fixed RX ports
/// (`rx_port_base`) bind first otherwise, as before.
fn tx_binds_first(rx_port_base: Option<u16>, tx_port_base: Option<u16>) -> bool {
    rx_port_base.is_none() && tx_port_base.is_some()
}

#[cfg(test)]
mod test_hooks;
#[cfg(test)]
pub(crate) mod tests;
