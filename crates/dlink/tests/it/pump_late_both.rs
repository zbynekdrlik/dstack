// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #688: a device that receives and sends hands on its received
//! audio when its pump is later than its TX margin W (6 ms) and at most
//! 15 ms late. stream-snv's OBS lost sound 8 times in 33 h there. dstack
//! #705: or as late as the app set (OBS lost 17.3 ms on air at the 15).
//!
//! The device of the field at the defaults: RX and TX, W 6 ms. Its app
//! sleeps now and then, so the next wake is between the two margins. Every late wake is judged by its own record, so a runner that
//! stalls longer changes no verdict. On loopback (dstack #366).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dlink::{
    Block, Clock, Config, Link, Map, Place, Ports, Process, RX_WORK_MARGIN_NS, Stopped, SubStatus,
    WORK_MARGIN_NS,
};

use crate::one_device;

const RATE: u32 = 48_000;
const LEVEL: f64 = 0.5;
/// Blocks between naps: about 1.4 naps a second.
const NAP_EVERY: u64 = 256;
/// The late wakes between the two margins to see, and the longest wait.
const WANTED: usize = 5;
const BOUND: Duration = Duration::from_secs(30);

struct Constant;

impl Process for Constant {
    fn process(&mut self, block: &mut Block<'_>) {
        block.output(0).fill(LEVEL);
    }
}

/// Sleeps `nap` every [`NAP_EVERY`] blocks, copies its input on, and
/// counts the blocks whose start does not follow the one before.
struct Napping {
    nap: Duration,
    calls: u64,
    next: Option<u64>,
    jumps: Arc<AtomicU64>,
}

impl Process for Napping {
    fn process(&mut self, block: &mut Block<'_>) {
        let start = block.start();
        if self.next.is_some() && self.next != start {
            self.jumps.fetch_add(1, Ordering::Relaxed);
        }
        self.next = start.map(|s| s + block.frames() as u64);
        let input = block.input(0).to_vec();
        block.output(0).copy_from_slice(&input);
        self.calls += 1;
        if self.calls.is_multiple_of(NAP_EVERY) {
            std::thread::sleep(self.nap);
        }
    }
}

#[test]
fn a_pump_later_than_its_tx_margin_skips_no_received_block() {
    skips_no_received_block(None, WORK_MARGIN_NS, Duration::from_millis(11));
}

/// dstack #705: past the 15 ms, where the app set 40.
#[test]
fn a_pump_later_than_15_ms_skips_no_received_block_where_the_app_set_40() {
    skips_no_received_block(
        Some(40_000_000),
        RX_WORK_MARGIN_NS,
        Duration::from_millis(28),
    );
}

/// An app naps so that wakes come over `over_ns` and under the RX margin
/// (`rx_margin_ns`, unset the default), and none of them loses a received
/// block.
fn skips_no_received_block(rx_margin_ns: Option<u64>, over_ns: u64, nap: Duration) {
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let place = Place::Ip(std::net::Ipv4Addr::LOCALHOST);
    let tx_config = Config::new("dlink-lateboth-tx", dir.path().join("tx.toml"))
        .tx(["Out 1"])
        .sample_rate(RATE);
    let mut both_config = Config::new("dlink-lateboth", dir.path().join("both.toml"))
        .rx(["In 1"])
        .tx(["Back 1"])
        .sample_rate(RATE)
        .ports(Ports {
            arc: 4441,
            cmc: 8801,
            flows: 4456,
        })
        .process_id(1)
        .subscribe(1, "Out 1", "dlink-lateboth-tx");
    if let Some(ns) = rx_margin_ns {
        both_config = both_config.rx_work_margin_ns(ns);
    }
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
    let jumps = Arc::new(AtomicU64::new(0));
    let device = Link::start_on(
        &both_config,
        &place,
        Map {
            rx: vec![0],
            tx: vec![0],
        },
        Napping {
            nap,
            calls: 0,
            next: None,
            jumps: Arc::clone(&jumps),
        },
        Clock::System,
    )
    .expect("the device started");
    let end = Instant::now() + BOUND;
    while device.rx_channels()[0].status != Some(SubStatus::Receiving) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    let pump = device.media().engine_stats().expect("the pump");
    // Between the margins, clear of either by the rounding to whole us.
    let to_ns = rx_margin_ns.unwrap_or(RX_WORK_MARGIN_NS);
    let between = over_ns / 1_000 + 25..=to_ns / 1_000 - 25;
    let seen = || {
        let mut recent = pump.wakes().recent();
        recent.retain(|w| between.contains(&w.behind_us));
        recent
    };
    while seen().len() < WANTED && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
    let (late, view) = (seen(), pump.view());
    let jumped = jumps.load(Ordering::Relaxed);
    let status = device.rx_channels()[0].status;
    assert!(matches!(device.stop(), Stopped::Done));
    assert!(matches!(sender.stop(), Stopped::Done));
    assert_eq!(status, Some(SubStatus::Receiving));
    assert!(late.len() >= WANTED, "{late:?}, {view:?}");
    assert!(
        late.iter().all(|w| !w.rebootstrap),
        "a wake between the margins started the schedule again: {late:?}, {view:?}"
    );
    // The app's blocks follow each other but where the schedule started
    // again for another reason (a runner's stall past the margin).
    assert!(jumped <= view.rebootstraps, "{jumped}: {view:?}");
}
