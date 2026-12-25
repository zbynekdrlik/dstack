// SPDX-License-Identifier: MIT OR Apache-2.0

//! dstack #688: a device that receives and sends hands on its received
//! audio when its pump is later than its TX margin W (6 ms) and at most
//! 15 ms late. stream-snv's OBS lost sound 8 times in 33 h there.
//!
//! The device of the field at the defaults: RX and TX, W 6 ms. Its app
//! sleeps [`NAP`] now and then, so the next wake is between the two
//! margins. Every late wake is judged by its own record, so a runner that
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
const NAP: Duration = Duration::from_millis(11);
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

/// Sleeps [`NAP`] every [`NAP_EVERY`] blocks, copies its input on, and
/// counts the blocks whose start does not follow the one before.
struct Napping {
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
            std::thread::sleep(NAP);
        }
    }
}

#[test]
fn a_pump_later_than_its_tx_margin_skips_no_received_block() {
    let _one = one_device::hold();
    let dir = tempfile::tempdir().unwrap();
    let place = Place::Ip(std::net::Ipv4Addr::LOCALHOST);
    let tx_config = Config::new("dlink-lateboth-tx", dir.path().join("tx.toml"))
        .tx(["Out 1"])
        .sample_rate(RATE);
    let both_config = Config::new("dlink-lateboth", dir.path().join("both.toml"))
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
    let between = WORK_MARGIN_NS / 1_000 + 25..=RX_WORK_MARGIN_NS / 1_000 - 25;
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
    // again for another reason (a runner's stall past 15 ms).
    assert!(jumped <= view.rebootstraps, "{jumped}: {view:?}");
}
