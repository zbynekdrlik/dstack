// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #543: the whole far path on loopback. A far sender (the
//! library's [`Sender`], as dsend's far mode uses it) sends a stereo tone
//! through a relay that drops and reorders datagrams to a bridge
//! ([`Bridge`]: the far buffer, the release, the app-clock bridge and a
//! dlink TX device); a dlink RX device subscribed to the bridge's L and R
//! hears it. Every sample the receiver hears in the judged window must
//! follow the one before by exactly one sample of the sender's tone (no
//! sample lost, repeated or concealed: sample-exact apart from the fixed
//! delay), the bridge must have recovered the relay's losses by resend
//! with nothing concealed or too late, and its fill must sit at the default
//! buffer. On loopback and the system clock (`.claude/rules/tests.md`).

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dlink::{Block, Clock, Config, Link, Map, Place, Ports, Process, Stopped, SubStatus};
use dstack_far::bridge::{Bridge, Options};
use dstack_far::send::{FRAMES, Sender};

use crate::one_device;

const RATE: u32 = 48_000;
/// The tone: 10 Hz, a period of 4800 samples; L sine, R cosine.
const TONE_HZ: f64 = 10.0;
const PERIOD: f64 = RATE as f64 / TONE_HZ;
/// The bridge's default Dante rate (the network's, dstack #543): the far
/// stream at RATE is converted up to it, and the receiver runs at it.
const DANTE: u32 = dstack_far::bridge::DANTE_RATE;
/// The tone's period at the receiver, samples.
const RX_PERIOD: f64 = DANTE as f64 / TONE_HZ;
const LEVEL: f64 = 0.5;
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
    let d = (p - q - 1.0).rem_euclid(RX_PERIOD);
    d.min(RX_PERIOD - d)
}

impl Process for Listen {
    fn process(&mut self, block: &mut Block<'_>) {
        let (l, r) = (block.input(0), block.input(1));
        let judging = self.judging.load(Ordering::Relaxed);
        let (mut heard, mut off) = (0, 0);
        for (&x, &y) in l.iter().zip(r) {
            let amp = x.hypot(y);
            let p =
                x.atan2(y).rem_euclid(std::f64::consts::TAU) / std::f64::consts::TAU * RX_PERIOD;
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

/// A relay between the sender and the bridge: drops every 23rd datagram
/// from the sender and holds every 17th behind the next (a reorder);
/// carries the bridge's NACKs back.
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

#[test]
fn a_far_sender_s_tone_comes_out_of_the_bridge_s_dante_device_sample_exact() {
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let place = Place::Ip(localhost());
    // The bridge's defaults: its Dante side at the network's 96 kHz, the
    // far stream at the sender's 48 kHz (dstack #543).
    let options = Options::new(dir.path().join("bridge.toml"));
    let bridge = Bridge::start_on(
        &place,
        SocketAddr::new(localhost().into(), 0),
        localhost().into(),
        "far-bridge-test",
        &options,
        Clock::System,
    )
    .expect("the bridge started");
    // The relay in front of the bridge.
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
    // The far sender: 5 ms of the tone every 5 ms on its own clock.
    let sending = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let mut s = Sender::new(SocketAddr::new(localhost().into(), 0), relay_addr, RATE)
                .expect("the sender");
            let mut next = Instant::now();
            let mut n: u64 = 0;
            let mut late = Duration::ZERO;
            let mut buf = vec![0.0f32; FRAMES * 2];
            while !stop.load(Ordering::Relaxed) {
                next += Duration::from_micros(5000);
                if let Some(w) = next.checked_duration_since(Instant::now()) {
                    std::thread::sleep(w);
                }
                late = late.max(Instant::now().saturating_duration_since(next));
                for f in 0..FRAMES {
                    let ph = std::f64::consts::TAU * (n + f as u64) as f64 / PERIOD;
                    buf[2 * f] = (LEVEL * ph.sin()) as f32;
                    buf[2 * f + 1] = (LEVEL * ph.cos()) as f32;
                }
                n += FRAMES as u64;
                s.send(&buf);
            }
            (s.stats(), late)
        })
    };
    let rx_config = Config::new("far-bridge-rx", dir.path().join("rx.toml"))
        .rx(["In L", "In R"])
        .sample_rate(DANTE)
        .ports(Ports {
            arc: 4441,
            cmc: 8801,
            flows: 4456,
        })
        .process_id(1)
        .subscribe(1, "L", "far-bridge-test")
        .subscribe(2, "R", "far-bridge-test");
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
    // The fill, read every 100 ms through the window (its median judged).
    let mut fills = Vec::new();
    let end = Instant::now() + JUDGED;
    while !end.saturating_duration_since(Instant::now()).is_zero() {
        std::thread::sleep(Duration::from_millis(100));
        fills.push(bridge.status().far.fill_ms);
    }
    judging.store(false, Ordering::Relaxed);
    let after = bridge.status();
    fills.sort_by(f64::total_cmp);
    let fill = fills[fills.len() / 2];
    stop.store(true, Ordering::Relaxed);
    let (sent, sender_late) = sending.join().expect("the sender thread");
    relaying.join().expect("the relay thread");
    let (heard, off) = (heard.load(Ordering::Relaxed), off.load(Ordering::Relaxed));
    let json = after.json();
    assert_eq!((bridge.ended(), receiver.ended()), (None, None));
    assert!(matches!(receiver.stop(), Stopped::Done));
    assert!(matches!(bridge.stop(), Stopped::Done));
    let c = after.far.counts;
    assert!(heard >= 5 * u64::from(DANTE), "{heard} heard: {json}");
    // Who lost audio, should any be lost: the release thread held past the
    // bridge FIFO's 40 ms, or the sender past the far buffer, is the
    // runner (a loaded box), anything else ours.
    let release_late_in_window =
        after.release_late_max_ms > before.release_late_max_ms && after.release_late_max_ms > 35.0;
    let verdict = if release_late_in_window
        || sender_late
            > Duration::from_nanos(dstack_far::receive::BUFFER_NS) - Duration::from_millis(10)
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
        "verdict {verdict}: samples off the tone's step, the bridge's concealed, too late, its player's underruns in the window, other senders; {heard} heard, the bridge {json}, the sender {} (latest {sender_late:?})",
        sent.json()
    );
    // The relay's losses were asked and resent, and came in time.
    let lost = dropped.load(Ordering::Relaxed);
    assert!(lost >= 20, "{lost} dropped by the relay");
    assert!(c.recovered >= lost - 5 && c.lost >= c.recovered, "{json}");
    assert!(
        sent.resent.load(Ordering::Relaxed) >= c.recovered,
        "{}",
        sent.json()
    );
    // The fill sits at the default buffer and a packet, less the newest
    // arrival's age (the median over the window: a late sender wake moves
    // one reading).
    let buffer_ms = dstack_far::receive::BUFFER_NS as f64 / 1e6;
    assert!(
        (buffer_ms - 10.0..=buffer_ms + 10.0).contains(&fill),
        "fill {fill} ms (median; all {fills:?}): {json}"
    );
}
