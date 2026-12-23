// SPDX-License-Identifier: MIT OR Apache-2.0

//! A running bridge: the device, the socket and the two threads (thin glue:
//! its decisions are `bridge.rs`'s, each unit-tested; this file is proven
//! by `tests/it/whole_path.rs` and left out of the mutation gate, which runs
//! no whole-device test).

use dstack::winsock::ClonePrivate as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dstack::ctl::Requests;
use dstack::subscribe::instance::Instances;

use dlink::bridge::{Idle, Stats, TxPull, fifo_for};
use dlink::{Clock, Link, Map, Place, Stopped};

use super::{
    BridgeStatus, Options, Release, Shared, Taken, name_due, next_release, player_for, warn_due,
};
use crate::rename::{
    Answer, Ask, Decision, Effects, HostError, Job, NOT_RUN, RenameHost, Renames, Rerouted,
    STEP_FAILED, expired, run_job, taken_of,
};
use crate::wire::{self, CHANNELS};

/// The stream reader's wait for a datagram.
const READ_WAIT: Duration = Duration::from_millis(5);
/// The reader's pause after a failed read (never a busy loop).
const ERROR_PAUSE: Duration = Duration::from_millis(1);
/// The status log's period, in releases (1 min).
const LOG_EVERY: u64 = 6000;

fn now() -> i64 {
    dstack::clock::app_monotonic_ns()
}

/// A running bridge (the module doc of `bridge`). Dropping it stops it as
/// [`Bridge::stop`] does.
pub struct Bridge {
    link: Option<Link>,
    shared: Arc<Shared>,
    stream: SocketAddr,
    threads: Vec<JoinHandle<()>>,
}

impl Bridge {
    /// Starts a bridge named `name` (its Dante name): the dlink TX device on
    /// `dante` (the Dante leg's address), the far stream's listener on
    /// `stream` (a routed address, port 0: any free), taking only
    /// `sender`'s datagrams. The device follows the Dante clock (dsync, as
    /// every dlink device). Fails at once when `dante` is not there.
    pub fn start(
        dante: &Place,
        stream: SocketAddr,
        sender: IpAddr,
        name: &str,
        options: &Options,
    ) -> Result<Bridge, String> {
        let clock = options.link_config(name).clock(Clock::Linked);
        Self::start_on(dante, stream, sender, name, options, clock)
    }

    /// [`Bridge::start`] on the clock `clock` (tests: `Clock::System`).
    pub fn start_on(
        dante: &Place,
        stream: SocketAddr,
        sender: IpAddr,
        name: &str,
        options: &Options,
        clock: Clock,
    ) -> Result<Bridge, String> {
        let config = options.link_config(name);
        let buffer = config
            .bridge_buffer()
            .ok_or_else(|| "far bridge: the device config states no app buffer".to_string())?;
        let socket = UdpSocket::bind(stream)
            .map_err(|e| format!("far bridge: the stream's listener on {stream}: {e}"))?;
        // A NACK to a sender that went away must not end the reads in a
        // connection reset (Windows).
        dstack::winsock::no_connreset(&socket)
            .map_err(|e| format!("far bridge: the stream's listener: {e}"))?;
        let stream = socket
            .local_addr()
            .map_err(|e| format!("far bridge: the stream's listener: {e}"))?;
        let stats: Arc<Stats> = Arc::default();
        let fifo = Arc::new(fifo_for(CHANNELS, options.far_rate));
        let player = player_for(&fifo, options.far_rate, options.dante_rate, buffer, &stats)?;
        let (pull, switch) = TxPull::switched(player, CHANNELS);
        let link = Link::start_tx_pulling_on(
            &config,
            dante,
            Map {
                rx: vec![],
                tx: (0..CHANNELS).collect(),
            },
            Idle,
            pull,
            clock,
        )
        .map_err(|e| format!("far bridge: the Dante device {name} did not start: {e}"))?;
        let shared = Arc::new(Shared::new(options.far, stats));
        let release = Release::new(Arc::clone(&shared), switch, fifo, options, buffer, now());
        let mut bridge = Bridge {
            link: Some(link),
            shared,
            stream,
            threads: Vec::new(),
        };
        let reader = Arc::clone(&bridge.shared);
        let renaming = match bridge.link.as_ref() {
            Some(l) => Renaming::start(Device {
                ip: l.media().ip,
                arc_port: options.ports.map_or(dstack::arc::PORT, |p| p.arc),
                requests: Arc::clone(&l.media().requests),
                host: options.host.clone(),
                shared: Arc::clone(&bridge.shared),
            })?,
            None => return Err("far bridge: no device".to_string()),
        };
        // The device's current name (a Dante Controller rename too), for
        // the sender (dstack #543).
        let media = bridge.link.as_ref().map(|l| Arc::clone(l.media()));
        let device_name = move || {
            media.as_ref().map(|m| {
                m.manager
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .host()
                    .to_string()
            })
        };
        bridge.spawn("dstack-far-rx", move || {
            read_stream(&reader, &socket, sender, device_name, renaming)
        })?;
        bridge.spawn("dstack-far-play", move || play(release))?;
        let shown = Arc::clone(&bridge.shared);
        if let Some(link) = &bridge.link {
            link.set_app_status(move || shown.status(now()).json().to_string());
        }
        tracing::info!(
            name,
            stream = %stream,
            sender = %sender,
            dante_rate = options.dante_rate,
            far_rate = options.far_rate,
            buffer_ms = options.far.buffer_ns as f64 / 1e6,
            host = options.host.is_some(),
            "far bridge: running (the Dante device on the leg, the stream on its own address)"
        );
        Ok(bridge)
    }

    /// A thread of the bridge; on a failure the bridge stops (it drops).
    fn spawn(&mut self, name: &str, f: impl FnOnce() + Send + 'static) -> Result<(), String> {
        let t = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(f)
            .map_err(|e| format!("far bridge: the thread {name}: {e}"))?;
        self.threads.push(t);
        Ok(())
    }

    /// The stream listener's address (the port taken, for port 0).
    pub fn stream_addr(&self) -> SocketAddr {
        self.stream
    }

    /// The status now (the module doc of `bridge`).
    pub fn status(&self) -> BridgeStatus {
        self.shared.status(now())
    }

    /// The dlink device.
    pub fn link(&self) -> Option<&Link> {
        self.link.as_ref()
    }

    /// Why the bridge ended by itself, if it did: one of its threads (a
    /// panic), or its device.
    pub fn ended(&self) -> Option<String> {
        if let Some(t) = self.threads.iter().find(|t| t.is_finished()) {
            return Some(format!(
                "the thread {} ended",
                t.thread().name().unwrap_or("?")
            ));
        }
        self.link.as_ref().and_then(Link::ended)
    }

    fn halt(&mut self) -> Option<Stopped> {
        self.shared.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        let link = self.link.take()?;
        tracing::info!(
            status = %self.shared.status(now()).line(),
            "far bridge: stopped"
        );
        Some(link.stop())
    }

    /// Stops the threads, then the device (its goodbyes sent).
    pub fn stop(mut self) -> Stopped {
        self.halt().unwrap_or(Stopped::Done)
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.halt();
    }
}

/// A job handed to the rename thread: the request, where its answer goes,
/// the device's name before it, and a handle of the stream's socket to
/// answer on (one per job, so an idle thread holds no handle of the
/// port).
struct Handed {
    /// When it was handed (the app's clock).
    handed_ns: i64,
    ask: Ask,
    job: Job,
    to: SocketAddr,
    name_now: String,
    socket: UdpSocket,
}

/// The rename thread's answer to a request, sent already, for the reader's
/// kept answers.
type Done = (Ask, Answer);

/// How long the network is asked whether a name is taken.
const TAKEN_WAIT: Duration = Duration::from_secs(2);
/// How often the taken check looks at what came.
const TAKEN_LOOK: Duration = Duration::from_millis(20);
/// The device's own ARC's answer to the rename, at most.
const ARC_WAIT: Duration = Duration::from_secs(1);
/// The ARC record a taken name has.
const ARC_SERVICE: &str = "_netaudio-arc._udp.local.";

/// A buffer for one answer datagram.
fn answer_buffer() -> Vec<u8> {
    Vec::with_capacity(wire::MAX_DATAGRAM)
}

/// Sends `answer` to `to` on `socket` (through `out`), logged.
fn send_answer(socket: &UdpSocket, out: &mut Vec<u8>, answer: &Answer, to: SocketAddr) {
    match answer {
        Answer::Plan(p) => {
            tracing::info!(id = p.id, ok = p.ok, name = ?p.name, receivers = ?p.receivers, reason = ?p.reason, to = %to, "far bridge: a rename plan answered");
            wire::write_planned(out, p.id, p.ok, &p.name, p.reason.as_deref(), &p.receivers);
        }
        Answer::Rename(r) => {
            tracing::info!(id = r.id, ok = r.ok, name = ?r.name, rerouted = ?r.rerouted, reason = ?r.reason, to = %to, "far bridge: a rename answered");
            wire::write_renamed(out, r.id, r.ok, &r.name, r.reason.as_deref(), &r.rerouted);
        }
    }
    if let Err(e) = socket.send_to(out, to) {
        tracing::warn!("far bridge: a rename's answer not sent: {e}");
    }
}

/// Whether another device on the network has `name`: one legacy-unicast
/// mDNS query of its ARC record from our address `ip`
/// ([`Instances`], dropped after: through the PC's mDNS hub when the
/// bridge's device is linked to it, dstack #612, else its own socket), any
/// answer within
/// [`TAKEN_WAIT`] is another device's.
fn name_taken(ip: Ipv4Addr, name: &str, stop: &AtomicBool) -> Result<bool, String> {
    let mut ask = Instances::new();
    ask.start(ip)
        .map_err(|e| format!("the mDNS query's socket on {ip}: {e}"))?;
    let end = Instant::now() + TAKEN_WAIT;
    let mut heard = false;
    while !heard
        && !stop.load(Ordering::Relaxed)
        && !end.saturating_duration_since(Instant::now()).is_zero()
    {
        heard = ask.record(name, ARC_SERVICE).is_some();
        if !heard {
            std::thread::sleep(TAKEN_LOOK);
        }
    }
    taken_of(heard, ask.send_errors())
}

/// Renames the device at `ip` (its ARC on `arc_port`) `name` through its
/// own ARC (0x1001): the ARC server renames, saves, announces and tells
/// the subscribe manager, as for Dante Controller. Nothing is sent once
/// `stop` is set.
fn arc_rename(
    ip: Ipv4Addr,
    arc_port: u16,
    requests: &Requests,
    name: &str,
    stop: &AtomicBool,
) -> Result<(), String> {
    let seq = AtomicU16::new(1);
    let mut arc = dstack::arc::client::Udp::open(
        ip,
        SocketAddrV4::new(ip, arc_port),
        &seq,
        ARC_WAIT,
        requests,
        stop,
    )
    .map_err(|e| format!("the device's ARC: {e}"))?;
    dstack::arc::control::rename_device(&mut arc, name).map_err(|e| format!("{e:?}"))
}

/// Where the rename thread works ([`Effects`]): the device's address, its
/// ARC port, the device's request counts, the host, and the bridge's stop.
struct Device {
    ip: Ipv4Addr,
    arc_port: u16,
    requests: Arc<Requests>,
    host: Option<RenameHost>,
    shared: Arc<Shared>,
}

impl Effects for Device {
    fn taken(&mut self, name: &str) -> Result<bool, String> {
        name_taken(self.ip, name, &self.shared.stop)
    }

    fn rename(&mut self, name: &str) -> Result<(), String> {
        let r = arc_rename(
            self.ip,
            self.arc_port,
            &self.requests,
            name,
            &self.shared.stop,
        );
        if r.is_ok() {
            tracing::info!(new = %name, "far bridge: the Dante device renamed for its sender");
        }
        r
    }

    fn plan(&mut self, old: &str, new: &str) -> Option<Result<Vec<String>, HostError>> {
        self.host.as_ref().map(|h| h.plan(old, new))
    }

    fn reroute(
        &mut self,
        old: &str,
        new: &str,
        receivers: &[String],
    ) -> Option<Result<Rerouted, HostError>> {
        self.host.as_ref().map(|h| h.reroute(old, new, receivers))
    }

    fn stopped(&self) -> bool {
        self.shared.stop.load(Ordering::Relaxed)
    }
}

/// The step `h` on `device`; a panic outside the host (which `RenameHost`
/// catches itself) is answered [`STEP_FAILED`], logged.
fn run_caught(device: &mut Device, h: &Handed) -> Answer {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_job(&h.job, &h.name_now, device)
    }))
    .unwrap_or_else(|_| {
        tracing::error!(ask = ?h.ask, "far bridge: a rename step panicked");
        h.ask.refused(&h.name_now, STEP_FAILED)
    })
}

/// The reader's renames (the module doc of `bridge`): the decisions
/// ([`Renames`]) and the channels to and from the rename thread.
struct Renaming {
    renames: Renames,
    jobs: mpsc::Sender<Handed>,
    done: Receiver<Done>,
    out: Vec<u8>,
}

impl Renaming {
    /// The reader's renames, and their `dstack-far-rename` thread: it runs
    /// each job on `device`, hands the answer back to the reader, then
    /// sends it. It is never joined (a name check, an ARC wait or a host
    /// must not hold the bridge's stop): it ends after its job once the
    /// reader has dropped its channel.
    fn start(device: Device) -> Result<Renaming, String> {
        let (jobs, todo) = mpsc::channel::<Handed>();
        let (finished, done) = mpsc::channel::<Done>();
        std::thread::Builder::new()
            .name("dstack-far-rename".into())
            .spawn(move || {
                let mut device = device;
                let mut out = answer_buffer();
                while let Ok(h) = todo.recv() {
                    let answer = if expired(h.handed_ns, now()) {
                        tracing::warn!(ask = ?h.ask, "far bridge: a rename step not run: it waited behind a held one");
                        h.ask.refused(&h.name_now, NOT_RUN)
                    } else {
                        run_caught(&mut device, &h)
                    };
                    // Handed back first, then sent: the sender's next
                    // request (its rename right after the plan's answer)
                    // finds this one done, never still running.
                    let gone = finished.send((h.ask, answer.clone())).is_err();
                    // A stopped bridge's sender gets nothing more from it.
                    if !gone {
                        send_answer(&h.socket, &mut out, &answer, h.to);
                    }
                    drop(h.socket);
                    if gone {
                        break;
                    }
                }
            })
            .map_err(|e| format!("far bridge: the thread dstack-far-rename: {e}"))?;
        Ok(Renaming {
            renames: Renames::default(),
            jobs,
            done,
            out: answer_buffer(),
        })
    }

    /// The sender's request `ask` from `from` at `now_ns`, the device
    /// named `name_now`: answered at once, handed to the rename thread, or
    /// left (it runs).
    fn on_request(
        &mut self,
        socket: &UdpSocket,
        now_ns: i64,
        ask: Ask,
        from: SocketAddr,
        name_now: &str,
    ) {
        // The name is the network's, not checked yet: Debug, so a control
        // character never reaches the log as such.
        tracing::info!(ask = ?ask, from = %from, now = name_now, "far bridge: the sender asks a rename step");
        // The thread's answers that came are taken first (module doc).
        self.follow(now_ns);
        match self.renames.on_request(now_ns, ask.clone(), name_now) {
            Decision::Answer(a) => send_answer(socket, &mut self.out, &a, from),
            Decision::Running => tracing::debug!("far bridge: that rename step is still running"),
            Decision::Run(job) => {
                let handed = socket
                    .clone_private()
                    .map_err(|e| format!("the stream socket's handle: {e}"))
                    .and_then(|socket| {
                        self.jobs
                            .send(Handed {
                                handed_ns: now_ns,
                                ask: ask.clone(),
                                job,
                                to: from,
                                name_now: name_now.to_string(),
                                socket,
                            })
                            .map_err(|_| "the thread is gone".to_string())
                    });
                match handed {
                    Ok(()) => tracing::info!("far bridge: the rename step handed to its thread"),
                    Err(e) => {
                        tracing::warn!("far bridge: a rename step not handed: {e}");
                        let a = self.renames.not_handed(now_ns, ask, name_now);
                        send_answer(socket, &mut self.out, &a, from);
                    }
                }
            }
        }
    }

    /// The rename thread's answers that came by `now_ns` (sent already):
    /// kept for retries.
    fn follow(&mut self, now_ns: i64) {
        while let Ok((ask, answer)) = self.done.try_recv() {
            self.renames.answered(now_ns, ask, answer);
        }
    }
}

/// The stream reader (the module doc of `bridge`): the audio into the far
/// buffer, the NACKs and the device's name (`device_name`) back, the
/// sender's rename requests through `renaming`.
fn read_stream(
    shared: &Shared,
    socket: &UdpSocket,
    sender: IpAddr,
    device_name: impl Fn() -> Option<String>,
    mut renaming: Renaming,
) {
    // A whole UDP datagram, so no size is an error on Windows.
    let mut buf = vec![0u8; 65_536];
    let mut ranges = Vec::with_capacity(wire::MAX_RANGES);
    let mut nack = Vec::with_capacity(wire::MAX_DATAGRAM);
    let mut named = Vec::with_capacity(wire::NAME_HEAD + wire::MAX_NAME);
    let mut name_sent: Option<(i64, SocketAddr)> = None;
    let mut reply: Option<SocketAddr> = None;
    let (mut warned_other, mut warned_error) = (None, None);
    while !shared.stop.load(Ordering::Relaxed) {
        match dstack::recv::recv_from_within(socket, &mut buf, READ_WAIT) {
            Ok(Some((n, from))) => match shared.on_datagram(now(), &buf[..n], from, sender) {
                Taken::Audio => reply = Some(from),
                Taken::Ask(ask) => {
                    let name_now = device_name().unwrap_or_default();
                    renaming.on_request(socket, now(), ask, from, &name_now);
                }
                Taken::Other if warn_due(&mut warned_other, now()) => tracing::warn!(
                    from = %from.ip(),
                    sender = %sender,
                    "far bridge: datagrams from another address than the sender's: dropped (warned once a minute)"
                ),
                _ => {}
            },
            Ok(None) => {}
            Err(e) => {
                shared.read_errors.fetch_add(1, Ordering::Relaxed);
                if warn_due(&mut warned_error, now()) {
                    tracing::warn!(
                        "far bridge: the stream's read failed (warned once a minute): {e}"
                    );
                }
                std::thread::sleep(ERROR_PAUSE);
            }
        }
        if let Some(to) = shared.nack(now(), reply, &mut ranges, &mut nack) {
            match socket.send_to(&nack, to) {
                Ok(_) => {
                    shared.nacks_sent.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => tracing::debug!("far bridge: a NACK not sent: {e}"),
            }
        }
        renaming.follow(now());
        if let Some(to) = name_due(&mut name_sent, now(), reply)
            && shared.streaming()
            && let Some(name) = device_name()
        {
            wire::write_name(&mut named, &name);
            if let Err(e) = socket.send_to(&named, to) {
                tracing::debug!("far bridge: the name not sent: {e}");
            }
        }
    }
}

/// The release thread: every `RELEASE_NS` on an absolute schedule of the
/// app's clock.
fn play(mut r: Release) {
    let mut next = now();
    let mut releases: u64 = 0;
    while !r.shared.stop.load(Ordering::Relaxed) {
        let (due, sleep) = next_release(next, now());
        next = due;
        std::thread::sleep(Duration::from_nanos(sleep));
        let woke = now();
        r.shared.released(woke - next);
        r.tick(woke);
        releases += 1;
        if releases.is_multiple_of(LOG_EVERY) {
            tracing::info!("far bridge: {}", r.shared.status(now()).line());
        }
    }
    r.switch.collect();
}
