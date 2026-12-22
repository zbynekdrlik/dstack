// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #524, the whole path of resend on request, on loopback: a dlink
//! TX device (its resend server on by default, the `normal` profile) sends
//! a constant to a dlink RX device, which links to it by itself: nothing in
//! any file names the link. The receiver drops every [`DROP_EVERY`]th
//! packet of the flow after its read, as if the wire lost it
//! (`RxShared::drop_flow_packets`). Every dropped packet is asked again
//! from the receiver's resend port and placed from the RESEND before it
//! plays: no gap, the tone whole, the raw loss still counted (`lost`). With
//! the link switched off in the state file (`!<source>`) the same drop is
//! lost (the control: the drop bites), and the receiver makes no resend
//! state at all.
//!
//! The source's first check (its ARC record carries `dstack_vers`) runs
//! through the receiver's real resolver: a direct mDNS query on loopback.
//!
//! A link switched back on while the receiver runs, over the info port 8700 with
//! dstack's own client (`info::client::resend_switch`, the request
//! dcontroller sends), recovers the same (no restart), and the switch is in
//! the receiver's state file.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dlink::{Block, Clock, Config, Link, Map, Place, Ports, Process, Stopped, SubStatus};

/// One device pair at a time: both tests bind the same ports.
static ONE_DEVICE: Mutex<()> = Mutex::new(());

fn test_ipv4() -> std::net::Ipv4Addr {
    std::net::Ipv4Addr::LOCALHOST
}

const RATE: u32 = 48_000;
const LEVEL: f64 = 0.5;
/// (b) 20 ms: P 21 ms, the approved reserve's scale; a resend on loopback
/// comes back within about two pump blocks.
const RECEIVE_BUFFER_NS: u64 = 20_000_000;
/// Every this many'th packet of the flow is dropped at the receiver.
const DROP_EVERY: u64 = 50;
/// The judged window, from the first drop.
const JUDGED: Duration = Duration::from_secs(6);
/// How long the link may take to be granted (the ARC record's query, the
/// HELLO's WELCOME).
const GRANT_WAIT: Duration = Duration::from_secs(20);

const TX: &str = "dlink-resend-tx";
const RX: &str = "dlink-resend-rx";

struct Constant;

impl Process for Constant {
    fn process(&mut self, block: &mut Block<'_>) {
        block.output(0).fill(LEVEL);
    }
}

/// Counts input 0's samples on and off the level while `judge` is set.
struct Judge {
    judge: Arc<AtomicU64>,
    on: Arc<AtomicU64>,
    off: Arc<AtomicU64>,
}

impl Process for Judge {
    fn process(&mut self, block: &mut Block<'_>) {
        if self.judge.load(Ordering::Relaxed) != 0 {
            let on = block
                .input(0)
                .iter()
                .filter(|&&x| (x - LEVEL).abs() < 1e-3)
                .count() as u64;
            self.on.fetch_add(on, Ordering::Relaxed);
            self.off
                .fetch_add(block.frames() as u64 - on, Ordering::Relaxed);
        }
    }
}

/// What one run measured over the judged window.
#[derive(Debug)]
struct Run {
    /// The flow's slot's gaps and their frames that rose in the window.
    gaps: u64,
    gap_frames: u64,
    packets: u64,
    /// The receiver's resend counts of the slot, `None` without any resend
    /// state.
    asked: Option<dstack::resend::asking::AskCounts>,
    on: u64,
    off: u64,
    /// The ring's holes never written that rose: the sender's (it may skip
    /// a packet on a loaded box), never the drop's (a drop is never
    /// written unless it is recovered).
    sender_silence: u64,
    /// The silence the sender's own pump sent (its TX lanes' `holes`:
    /// positions its pump left unwritten on a loaded box, written by the
    /// receiver as zeros with no RX hole): the sender's, never the drop's.
    sender_pump_silence: u64,
    granted: bool,
    /// Both pumps' views at the end (their restarts), for the message.
    #[allow(dead_code, reason = "read by the failure message's Debug")]
    pumps: String,
}

/// How the receiver's link to the sender is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Linking {
    /// Switched off in the state file.
    Off,
    /// On by default: no state file at the start.
    Default,
    /// Switched off in the state file, switched on over the info port once
    /// the flow receives.
    Switched,
}

fn run(how: Linking) -> Run {
    let link_on = how != Linking::Off;
    let _one = ONE_DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let place = Place::Ip(test_ipv4());
    let state = dir.path().join("rx.toml");
    if how != Linking::Default {
        std::fs::write(
            &state,
            format!("name = \"{RX}\"\nrx = [\"In 1\"]\ntx = []\nresend_from = [\"!{TX}\"]\n"),
        )
        .unwrap();
    }
    let tx_config = Config::new(TX, dir.path().join("tx.toml"))
        .tx(["Out 1"])
        .sample_rate(RATE)
        .receive_buffer_ns(RECEIVE_BUFFER_NS);
    let rx_config = Config::new(RX, state.clone())
        .rx(["In 1"])
        .sample_rate(RATE)
        .receive_buffer_ns(RECEIVE_BUFFER_NS)
        .ports(Ports {
            arc: 4441,
            cmc: 8801,
            flows: 4456,
        })
        .process_id(1)
        .subscribe(1, "Out 1", TX);
    let sender = Link::start_on(
        &tx_config,
        &place,
        Map {
            rx: vec![],
            tx: vec![0],
        },
        Constant,
        Clock::System,
    )
    .expect("the sending device started");
    let judge = Arc::new(AtomicU64::new(0));
    let on = Arc::new(AtomicU64::new(0));
    let off = Arc::new(AtomicU64::new(0));
    let receiver = Link::start_on(
        &rx_config,
        &place,
        Map {
            rx: vec![0],
            tx: vec![],
        },
        Judge {
            judge: Arc::clone(&judge),
            on: Arc::clone(&on),
            off: Arc::clone(&off),
        },
        Clock::System,
    )
    .expect("the receiving device started");
    let end = Instant::now() + Duration::from_secs(15);
    while receiver.rx_channels()[0].status != Some(SubStatus::Receiving) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    let rx = Arc::clone(&receiver.media().rx);
    let slot = receiver.rx_channels()[0].flow.expect("a flow") - 1;
    if how == Linking::Switched {
        // The request dcontroller sends, to the address's 8700 (both
        // devices share it: only the receiver named answers).
        let sock = dstack::info::client::unicast_socket(test_ipv4()).unwrap();
        let s = dstack::info::client::resend_switch(
            &sock,
            test_ipv4(),
            None,
            RX,
            TX,
            true,
            Duration::from_secs(5),
        )
        .expect("the switch answered");
        assert_eq!(
            (s.outcome, s.linked, s.links_total),
            (dstack::resend::links::Outcome::Done, true, 1),
            "{s:?}"
        );
        let saved = std::fs::read_to_string(&state).unwrap();
        assert!(saved.contains(RX) && !saved.contains("resend_"), "{saved}");
    }
    // With the link on, wait for its lease (a HELLO answered Granted).
    let lived =
        |rx: &dstack::media::rx::RxShared| rx.asking().is_some_and(|a| a.counts(slot).granted > 0);
    let mut granted = false;
    if link_on {
        let end = Instant::now() + GRANT_WAIT;
        while !lived(&rx) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        granted = lived(&rx);
    }
    std::thread::sleep(Duration::from_millis(500));
    let unwritten = || {
        let ring = rx.rings()[0].counters();
        ring.holes - ring.late
    };
    let sent_silence = || -> u64 {
        (0..dstack::media::tx::MAX_FLOWS)
            .map(|s| sender.media().tx.lane(s).holes)
            .sum()
    };
    let first = (rx.lane(slot), unwritten());
    let silence_first = sent_silence();
    let asked_first = rx.asking().map(|a| a.counts(slot));
    rx.drop_flow_packets(DROP_EVERY);
    // The first drop's hole plays a P later: judge the tone from then.
    std::thread::sleep(Duration::from_millis(100));
    judge.store(1, Ordering::Relaxed);
    std::thread::sleep(JUDGED);
    judge.store(0, Ordering::Relaxed);
    rx.drop_flow_packets(0);
    // The last drops' holes are judged a P on.
    std::thread::sleep(Duration::from_millis(200));
    let (c, holes) = (rx.lane(slot), unwritten());
    let sender_pump_silence = sent_silence() - silence_first;
    let pumps = format!(
        "receiver {:?}, sender {:?}",
        receiver.media().engine(),
        sender.media().engine()
    );
    let asked = rx
        .asking()
        .map(|a| a.counts(slot).since(&asked_first.unwrap_or_default()));
    assert_eq!((sender.ended(), receiver.ended()), (None, None));
    assert!(matches!(receiver.stop(), Stopped::Done));
    assert!(matches!(sender.stop(), Stopped::Done));
    Run {
        gaps: c.gaps - first.0.gaps,
        gap_frames: c.gap_frames - first.0.gap_frames,
        packets: c.packets - first.0.packets,
        asked,
        on: on.load(Ordering::Relaxed),
        off: off.load(Ordering::Relaxed),
        sender_silence: holes - first.1,
        sender_pump_silence,
        granted,
        pumps,
    }
}

#[test]
fn a_flow_from_a_dstack_source_recovers_every_packet_the_wire_lost_by_default() {
    recovers(run(Linking::Default));
}

#[test]
fn a_link_switched_on_over_the_info_port_recovers_without_a_restart() {
    recovers(run(Linking::Switched));
}

/// A linked run's verdict: every drop asked and recovered in time.
fn recovers(r: Run) {
    assert!(r.granted, "the lease was never granted: {r:?}");
    let a = r.asked.expect("the link's resend state");
    // About 6 s of 1500 packets a second at 48 kHz (fpp 32), every 50th
    // dropped: about 180 drops, each asked and recovered.
    assert_eq!(r.gaps, 0, "a dropped packet stayed missing: {r:?}");
    assert!(a.recovered >= 100, "too few recovered: {r:?}");
    assert!(a.lost >= a.recovered, "the raw loss stays visible: {r:?}");
    assert_eq!(a.too_late, 0, "{r:?}");
    assert!(
        r.off <= r.sender_silence + r.sender_pump_silence + 2 * 128,
        "{} samples off the level: {r:?}",
        r.off
    );
    assert!(r.on >= JUDGED.as_secs() * u64::from(RATE) * 9 / 10, "{r:?}");
}

#[test]
fn with_the_link_switched_off_the_same_loss_stays_lost_and_nothing_is_asked() {
    let r = run(Linking::Off);
    assert!(r.asked.is_none(), "resend state with every link off: {r:?}");
    assert!(r.gaps >= 50, "the drop did not bite: {r:?}");
    // About one packet in 50 of the window's: every drop lost.
    assert!(r.gaps * (DROP_EVERY - 1) >= r.packets * 9 / 10, "{r:?}");
    assert_eq!(r.gap_frames % r.gaps, 0, "whole packets: {r:?}");
    assert!(r.off >= r.gap_frames / 2, "{r:?}");
}
