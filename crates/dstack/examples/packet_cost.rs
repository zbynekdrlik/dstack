// SPDX-License-Identifier: MIT OR Apache-2.0
//! The RX and TX cost per packet (dstack #658), for callgrind: one receiver
//! or one transmitter stepped by hand over loopback, 7 flows of 8 channels
//! at 96 kHz, 114 000 packets/s of media time (iemmixer's load, where RX and
//! TX share a small CPU). Every pass does the same work in every run, so the
//! instructions are the same too, on a loaded box as well.
//! `scripts/packet-cost.sh` runs it and compares with the budget.
use dstack::media::{
    packet,
    ring::Ring,
    rx::{Receiver, RxPlan, RxRoute, RxShared},
    source::Source,
    tx::{Transmitter, TxShared, ns_of},
};
use dstack::{clock, device::DeviceConfig, flows::control::FlowRequest};
use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    sync::Arc,
    time::Instant,
};
const RATE: u32 = 96_000;
const T: u64 = 365 * 86_400 * 96_000;
const LO: Ipv4Addr = Ipv4Addr::LOCALHOST;
/// 4 flows of 4 frames, 3 of 16: 4*24000 + 3*6000 = 114 000 packets/s.
const FPPS: [u64; 7] = [4, 4, 4, 4, 16, 16, 16];
const CH: usize = 8;

fn sock() -> (UdpSocket, SocketAddrV4) {
    let s = UdpSocket::bind((LO, 0)).unwrap();
    s.set_nonblocking(true).unwrap();
    let SocketAddr::V4(a) = s.local_addr().unwrap() else {
        panic!()
    };
    (s, a)
}
fn rx_shared() -> Arc<RxShared> {
    let rings: Arc<[Ring]> = (0..FPPS.len() * CH)
        .map(|_| Ring::new())
        .collect::<Vec<_>>()
        .into();
    let s = Arc::new(RxShared::new(RATE, LO, rings).unwrap());
    let plan = RxPlan {
        src: Some(LO),
        bps: 3,
        nslots: CH as u8,
        latency: 40,
        delay: 0,
        block: 16,
        live: true,
        generation: 1,
        group: None,
    };
    s.publish(
        |f| {
            if f < FPPS.len() {
                plan
            } else {
                RxPlan::default()
            }
        },
        |c| {
            (c < FPPS.len() * CH).then_some(RxRoute {
                flow: c / CH,
                slot: c % CH,
            })
        },
    );
    s
}
fn build(out: &mut [u8], pos: u64, fpp: usize) -> usize {
    let (secs, sub) = clock::stamp(pos, RATE);
    packet::write(out, secs, sub, CH, 3, fpp, |f, s| {
        ((pos as i32 + f as i32) << 8) ^ (s as i32) << 20
    })
}
fn tx_shared() -> (Arc<TxShared>, Vec<UdpSocket>) {
    let cfg = DeviceConfig::from_toml(include_str!("../../../config/test-device.toml")).unwrap();
    let n = cfg.tx.len();
    let rings: Arc<[Ring]> = (0..1).map(|_| Ring::new()).collect::<Vec<_>>().into();
    let engine: Vec<usize> = (0..n).collect();
    let s = Arc::new(TxShared::new(cfg, LO, rings, 1, &engine).unwrap());
    for c in 0..n {
        assert!(s.set_source(c, Source::Engine));
    }
    let mut sinks = vec![];
    {
        let mut c = s.lock();
        for (i, fpp) in FPPS.iter().enumerate() {
            let (k, at) = sock();
            let first = if i % 2 == 0 { 1 } else { 9 };
            c.table
                .add(
                    &FlowRequest {
                        rx_host: "peer".into(),
                        rx_flow_name: format!("f{i}"),
                        sample_rate: RATE,
                        bits: 24,
                        channels: (first..first + CH as u16).map(Some).collect(),
                        fpp: *fpp as u16,
                        rx: at,
                    },
                    s.now_ns(),
                )
                .unwrap();
            sinks.push(k);
        }
        s.publish(&c);
    }
    (s, sinks)
}
#[inline(never)]
fn measured_rx(rx: &mut Receiver, sh: &RxShared, now: u64) {
    let _ = rx.wait(rx.timeout(sh.now_ns()));
    let m = sh.now_ns();
    rx.pass(Some(now), m);
}
#[inline(never)]
fn measured_tx(tx: &mut Transmitter, base: Instant, now: u64) -> u64 {
    tx.timed_step(Some(now), 0, || {
        (
            base.elapsed().as_nanos() as u64,
            dstack::stream::split::thread_cpu_ns(),
        )
    });
    let t = tx.wake_ns(Some(now));
    tx.slept(t, Some(now), Some(t), true);
    t
}
fn step_rx(ms: u64) {
    let sh = rx_shared();
    let mut rx = Receiver::new(sh.clone()).unwrap();
    let (s, _) = sock();
    let dest: Vec<_> = (0..FPPS.len()).map(|f| sh.local_addr(f).unwrap()).collect();
    let mut next = [T; 7];
    let mut buf = [0u8; 1500];
    // A pass each 6 samples (62.5 us): the thread's 50 us rest and a wake.
    let passes = ms * 16;
    for k in 1..=passes {
        let now = T + 6 * k;
        for f in 0..FPPS.len() {
            while next[f] + FPPS[f] <= now {
                let n = build(&mut buf, next[f], FPPS[f] as usize);
                s.send_to(&buf[..n], dest[f]).unwrap();
                next[f] += FPPS[f];
            }
        }
        measured_rx(&mut rx, &sh, ns_of(now + 8, RATE));
    }
    let c: Vec<_> = (0..7).map(|f| sh.lane(f)).collect();
    // A packet refused or late costs less: the figure would be for other work.
    let bad: u64 = c.iter().map(|c| c.late + c.gaps + c.out_of_order).sum();
    assert_eq!(bad, 0, "every packet in time and in order");
    let packets: u64 = c.iter().map(|c| c.packets).sum();
    println!("rx packets {packets} passes {passes}");
}
fn step_tx(ms: u64) {
    let (sh, sinks) = tx_shared();
    let mut tx = Transmitter::new(sh.clone());
    let base = Instant::now();
    let mut now = ns_of(T, RATE);
    let end = now + ms * 1_000_000;
    let mut filled = T - 512;
    let (mut passes, mut buf) = (0u64, [0u8; 1500]);
    while now < end {
        let to = clock::to_samples(now, RATE) + 256;
        let block: Vec<i32> = (filled..to).map(|p| (p as i32) << 8).collect();
        for c in 0..16 {
            sh.engine_ring(c).unwrap().put_at(filled, &block);
        }
        filled = to;
        now = measured_tx(&mut tx, base, now).max(now + 1);
        passes += 1;
        if passes % 16 == 0 {
            for s in &sinks {
                while s.recv(&mut buf).is_ok() {}
            }
        }
    }
    let c: Vec<_> = (0..7).map(|f| sh.lane(f)).collect();
    let bad: u64 = c.iter().map(|c| c.send_errors + c.holes).sum();
    assert_eq!(bad, 0, "every packet sent, from written audio");
    let packets: u64 = c.iter().map(|c| c.packets).sum();
    println!("tx packets {packets} passes {passes}");
}
fn main() {
    // Media time stepped through: 57 000 packets.
    const MS: u64 = 500;
    match std::env::args().nth(1).as_deref() {
        Some("rx") => step_rx(MS),
        Some("tx") => step_tx(MS),
        _ => panic!("packet_cost rx|tx"),
    }
}
