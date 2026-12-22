// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #543: dsend's far mode on loopback. A synthetic capture (a
//! thread that writes 10 ms of a 3-channel output into a capture FIFO
//! every 10 ms, as the WASAPI loopback callback does) feeds dsend's far
//! thread ([`Far`]), which sends channels 1 and 2 through a relay that
//! drops and reorders datagrams to a far bridge
//! ([`dstack_far::bridge::Bridge`]); a dlink RX device subscribed to the
//! bridge's L and R hears it. Every sample the receiver hears in the
//! judged window must follow the one before by exactly one sample of the
//! capture's tone (sample-exact apart from the fixed delay), the bridge
//! must have nothing concealed or too late, and the far thread's counts
//! must show the relay's losses resent. Then a new capture is handed
//! over, and then a new address to send from: each starts a new stream,
//! which the bridge takes as a restart. On loopback and the system clock (`.claude/rules/tests.md`),
//! the shape of `dstack-far/tests/it/whole_path.rs`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dlink::{Block, Clock, Config, Link, Map, Place, Ports, Process, Stopped, SubStatus};
use dsend::far::{Far, Feed};
use dstack_endpoint::fifo::Fifo;
use dstack_endpoint::player::fifo_for;
use dstack_far::bridge::{Bridge, Options};
use dstack_far::rename::{NO_HOST, PlanResult};

use crate::one_device;

const RATE: u32 = 48_000;
/// The capture's channels: the tone on 1 and 2, a third that must not
/// reach the stream.
const CAPTURE_CHANNELS: usize = 3;
/// The tone: 10 Hz, a period of 4800 samples; L sine, R cosine.
const TONE_HZ: f64 = 10.0;
const PERIOD: f64 = RATE as f64 / TONE_HZ;
const LEVEL: f64 = 0.5;
/// The capture's packet: WASAPI's 10 ms period.
const PACKET: usize = 480;
const JUDGED: Duration = Duration::from_secs(6);

fn localhost() -> Ipv4Addr {
    Ipv4Addr::LOCALHOST
}

/// The receiver: each sample's place in the tone's period, against the one
/// before, while `judging`.
struct Listen {
    judging: Arc<AtomicBool>,
    heard: Arc<AtomicU64>,
    off: Arc<AtomicU64>,
    last: Option<f64>,
}

/// How far `p` is from `q` + 1 in the period, samples (wrapped).
fn step_error(q: f64, p: f64) -> f64 {
    let d = (p - q - 1.0).rem_euclid(PERIOD);
    d.min(PERIOD - d)
}

impl Process for Listen {
    fn process(&mut self, block: &mut Block<'_>) {
        let (l, r) = (block.input(0), block.input(1));
        let judging = self.judging.load(Ordering::Relaxed);
        let (mut heard, mut off) = (0, 0);
        for (&x, &y) in l.iter().zip(r) {
            let amp = x.hypot(y);
            let p = x.atan2(y).rem_euclid(std::f64::consts::TAU) / std::f64::consts::TAU * PERIOD;
            let bad =
                (amp - LEVEL).abs() > 0.01 || self.last.is_some_and(|q| step_error(q, p) > 0.25);
            self.last = Some(p);
            if judging {
                heard += 1;
                off += u64::from(bad);
            }
        }
        self.heard.fetch_add(heard, Ordering::Relaxed);
        self.off.fetch_add(off, Ordering::Relaxed);
    }
}

/// A relay between the far thread and the bridge: drops every 23rd
/// datagram from the sender and holds every 17th behind the next (a
/// reorder); carries the bridge's NACKs back.
fn relay(sock: UdpSocket, bridge: SocketAddr, stop: Arc<AtomicBool>, dropped: Arc<AtomicU64>) {
    sock.set_read_timeout(Some(Duration::from_millis(20)))
        .expect("the relay's timeout");
    let mut buf = [0u8; 2048];
    let mut sender: Option<SocketAddr> = None;
    let mut held: Option<Vec<u8>> = None;
    let mut n_from_sender = 0u64;
    while !stop.load(Ordering::Relaxed) {
        let Ok((n, from)) = sock.recv_from(&mut buf) else {
            continue;
        };
        if from == bridge {
            if let Some(s) = sender {
                let _ = sock.send_to(&buf[..n], s);
            }
            continue;
        }
        sender = Some(from);
        n_from_sender += 1;
        if n_from_sender.is_multiple_of(23) {
            dropped.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if n_from_sender.is_multiple_of(17) && held.is_none() {
            held = Some(buf[..n].to_vec());
            continue;
        }
        let _ = sock.send_to(&buf[..n], bridge);
        if let Some(h) = held.take() {
            let _ = sock.send_to(&h, bridge);
        }
    }
}

/// The capture: a [`PACKET`] of the tone into `fifo` every 10 ms on its
/// own clock (channel 3 a constant 0.9), until `stop`; the latest write's
/// lateness back.
fn capture(fifo: Arc<Fifo>, stop: Arc<AtomicBool>) -> Duration {
    let mut next = Instant::now();
    let mut n: u64 = 0;
    let mut late = Duration::ZERO;
    while !stop.load(Ordering::Relaxed) {
        next += Duration::from_millis(10);
        if let Some(w) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(w);
        }
        late = late.max(Instant::now().saturating_duration_since(next));
        fifo.push_with(PACKET, |f, c| {
            let ph = std::f64::consts::TAU * (n + f as u64) as f64 / PERIOD;
            match c {
                0 => LEVEL * ph.sin(),
                1 => LEVEL * ph.cos(),
                _ => 0.9,
            }
        });
        n += PACKET as u64;
    }
    late
}

#[test]
fn dsend_s_far_thread_carries_the_capture_into_the_bridge_s_dante_device_sample_exact() {
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let place = Place::Ip(localhost());
    // The receiver below runs at RATE: the bridge's Dante side is set to it
    // (its default is the network's 96 kHz, dstack #543).
    let options = Options {
        dante_rate: RATE,
        ..Options::new(dir.path().join("bridge.toml"))
    };
    let bridge = Bridge::start_on(
        &place,
        SocketAddr::new(localhost().into(), 0),
        localhost().into(),
        "far-dsend-bridge",
        &options,
        Clock::System,
    )
    .expect("the bridge started");
    let relay_sock = UdpSocket::bind(SocketAddr::new(localhost().into(), 0)).unwrap();
    let relay_addr = relay_sock.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicU64::new(0));
    let relaying = {
        let (stop, dropped, to) = (
            Arc::clone(&stop),
            Arc::clone(&dropped),
            bridge.stream_addr(),
        );
        std::thread::spawn(move || relay(relay_sock, to, stop, dropped))
    };
    // The capture's FIFO, as dsend's session makes it for the output.
    let fifo = Arc::new(fifo_for(CAPTURE_CHANNELS, RATE));
    let capturing = {
        let (fifo, stop) = (Arc::clone(&fifo), Arc::clone(&stop));
        std::thread::spawn(move || capture(fifo, stop))
    };
    let far = Far::start(
        IpAddr::V4(localhost()),
        relay_addr,
        Feed {
            fifo: Arc::clone(&fifo),
            in_rate: RATE,
        },
    )
    .expect("the far thread started");
    let rx_config = Config::new("far-dsend-rx", dir.path().join("rx.toml"))
        .rx(["In L", "In R"])
        .sample_rate(RATE)
        .ports(Ports {
            arc: 4441,
            cmc: 8801,
            flows: 4456,
        })
        .process_id(1)
        .subscribe(1, "L", "far-dsend-bridge")
        .subscribe(2, "R", "far-dsend-bridge");
    let judging = Arc::new(AtomicBool::new(false));
    let (heard, off) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let receiver = Link::start_on(
        &rx_config,
        &place,
        Map {
            rx: vec![0, 1],
            tx: vec![],
        },
        Listen {
            judging: Arc::clone(&judging),
            heard: Arc::clone(&heard),
            off: Arc::clone(&off),
            last: None,
        },
        Clock::System,
    )
    .expect("the receiving device started");
    let end = Instant::now() + Duration::from_secs(20);
    let ready = || {
        receiver
            .rx_channels()
            .iter()
            .all(|c| c.status == Some(SubStatus::Receiving))
            && bridge.status().far.playing
    };
    while !ready() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        ready(),
        "not receiving: {:?}, bridge {}",
        receiver.rx_channels(),
        bridge.status().line()
    );
    // The converters' filters and the player's priming settle.
    std::thread::sleep(Duration::from_secs(2));
    let before = bridge.status();
    judging.store(true, Ordering::Relaxed);
    std::thread::sleep(JUDGED);
    judging.store(false, Ordering::Relaxed);
    let after = bridge.status();
    let sent = far.reading();
    let named = far.dante_name();
    let first_stream = sent.stream;

    // A new capture (a reopen after a stall): a new stream, which the
    // bridge takes as another run.
    let restarts_before = after.far.counts.restarts;
    let next = Arc::new(fifo_for(2, RATE));
    next.push_with(10 * PACKET, |_, _| 0.25);
    far.feed(Feed {
        fifo: Arc::clone(&next),
        in_rate: RATE,
    })
    .expect("the far thread takes a new capture");
    let end = Instant::now() + Duration::from_secs(5);
    while bridge.status().far.counts.restarts == restarts_before && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    let restarts = bridge.status().far.counts.restarts - restarts_before;
    let switched = far.reading();
    // The address moved (another network): the next stream is sent from
    // the new one, and the bridge takes it as another run too.
    let moved = Ipv4Addr::new(127, 0, 0, 2);
    let restarts_before = bridge.status().far.counts.restarts;
    far.rebind(IpAddr::V4(moved))
        .expect("the far thread takes a new address");
    next.push_with(10 * PACKET, |_, _| 0.25);
    let end = Instant::now() + Duration::from_secs(5);
    while bridge.status().far.counts.restarts == restarts_before && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    let rebound = bridge.status().far.counts.restarts - restarts_before;
    let after_move = far.reading();
    let named_after_move = far.dante_name();
    // dstack #543: a rename plan reaches the bridge through the far thread
    // and its answer comes back (this bridge has no host: a rename can be
    // made, nothing re-routed). Asked again every 200 ms, as dsend's
    // session does every second (the relay drops datagrams; the bridge's
    // name check waits 2 s).
    let end = Instant::now() + Duration::from_secs(8);
    let mut asked = Instant::now();
    far.plan(1, "far-dsend-renamed".into())
        .expect("the far thread takes a plan");
    while far.plan_result().is_none_or(|r| r.id != 1) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
        if asked.elapsed() >= Duration::from_millis(200) {
            asked = Instant::now();
            far.plan(1, "far-dsend-renamed".into())
                .expect("the far thread takes a plan");
        }
    }
    let planned = far.plan_result();
    // A new request forgets it (dsend's session does so before the send).
    far.forget_rename();
    let forgotten = (far.plan_result(), far.rename_result());
    assert!(!far.ended());

    stop.store(true, Ordering::Relaxed);
    let capture_late = capturing.join().expect("the capture thread");
    relaying.join().expect("the relay thread");
    far.stop();
    let (heard, off) = (heard.load(Ordering::Relaxed), off.load(Ordering::Relaxed));
    let json = after.json();
    assert_eq!((bridge.ended(), receiver.ended()), (None, None));
    assert!(matches!(receiver.stop(), Stopped::Done));
    assert!(matches!(bridge.stop(), Stopped::Done));
    let c = after.far.counts;
    assert!(heard >= 5 * u64::from(RATE), "{heard} heard: {json}");
    // The capture thread held past the bridge's far buffer (less a 50 ms
    // margin), or the bridge's release past its FIFO's 40 ms, is the
    // runner (a loaded box), anything else ours.
    let release_late_in_window =
        after.release_late_max_ms > before.release_late_max_ms && after.release_late_max_ms > 35.0;
    let verdict = if release_late_in_window
        || capture_late
            > Duration::from_nanos(dstack_far::receive::BUFFER_NS) - Duration::from_millis(50)
    {
        "RUNNER"
    } else {
        "OURS"
    };
    assert_eq!(
        (
            off,
            c.concealed,
            c.too_late,
            after.underruns - before.underruns,
            after.other_senders
        ),
        (0, 0, 0, 0, 0),
        "verdict {verdict}: samples off the tone's step, the bridge's concealed, too late, its player's underruns in the window, other senders; {heard} heard, the bridge {json}, the far thread {sent:?} (capture latest {capture_late:?})"
    );
    // The stream is the capture's own rate and the tone's pair only.
    assert_eq!(after.far.rate, Some(RATE), "{json}");
    // The relay's losses were asked and resent by the far thread, in time.
    let lost = dropped.load(Ordering::Relaxed);
    assert!(lost >= 20, "{lost} dropped by the relay");
    assert!(c.recovered >= lost - 5 && c.lost >= c.recovered, "{json}");
    assert!(sent.counts.resent >= c.recovered, "{sent:?}: {json}");
    assert!(sent.counts.nacks > 0, "{sent:?}");
    assert_eq!(
        (
            sent.counts.send_errors,
            sent.counts.unavailable,
            sent.streams
        ),
        (0, 0, 1),
        "{sent:?}"
    );
    assert_eq!(sent.from.map(|a| a.ip()), Some(IpAddr::V4(localhost())));
    // The new capture is a new stream; the counts go on over both.
    assert_eq!(switched.streams, 2, "{switched:?}");
    assert_ne!(switched.stream, first_stream);
    assert!(
        switched.counts.packets >= sent.counts.packets,
        "{switched:?}"
    );
    assert_eq!(restarts, 1, "the bridge's restarts after the new stream");
    assert_eq!(rebound, 1, "the bridge's restarts after the move");
    assert_eq!(after_move.streams, 3, "{after_move:?}");
    assert_eq!(after_move.from.map(|a| a.ip()), Some(IpAddr::V4(moved)));
    // The bridge told the sender its Dante name (dstack #543), and a new
    // stream keeps it until the bridge sends it again.
    assert_eq!(named.as_deref(), Some("far-dsend-bridge"));
    assert_eq!(named_after_move.as_deref(), Some("far-dsend-bridge"));
    assert_eq!(
        planned,
        Some(PlanResult {
            id: 1,
            ok: true,
            name: "far-dsend-bridge".into(),
            receivers: Vec::new(),
            reason: Some(NO_HOST.into()),
        })
    );
    assert_eq!(forgotten, (None, None));
}
