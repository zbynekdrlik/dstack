// SPDX-License-Identifier: MIT OR Apache-2.0

use std::f64::consts::TAU;

use super::*;
use crate::format::Sample;

const RATE: u32 = 96_000;

fn spec(to_asio: usize, from_asio: usize) -> Spec {
    Spec {
        dante_rate: RATE,
        block_frames: 128,
        to_asio,
        from_asio,
        app_buffer_ns: None,
        to_asio_app_buffer_ns: None,
        from_asio_app_buffer_ns: None,
        converter_taps: None,
    }
}

/// A driver opened at `rate` and `buffer_frames` with `outputs` channels
/// to ASIO and `inputs` from it.
fn opened_with(rate: f64, buffer_frames: u32, outputs: usize, inputs: usize) -> Opened {
    Opened {
        rate,
        buffer_frames,
        offers: crate::BlockSizes::only(buffer_frames as i32),
        driver_inputs: 2,
        driver_outputs: 2,
        inputs: (0..inputs as u32).collect(),
        outputs: (0..outputs as u32).collect(),
        input_sample: Some(Sample::Int32),
        output_sample: Sample::Int32,
    }
}

fn opened(rate: f64, buffer_frames: u32) -> Opened {
    opened_with(rate, buffer_frames, 1, 1)
}

fn bridge(spec: Spec) -> Bridge {
    Bridge::new(spec).expect("a bridge")
}

/// dstack #247 for an ASIO bridge: the target is the ASIO buffer + one pump
/// block (256 frames at 96 kHz 2.667 ms + 128 frames 1.333 ms = 4 ms), or
/// the configured value verbatim.
#[test]
fn the_fifo_target_is_the_asio_buffer_and_one_pump_block_or_the_set_value() {
    let b = bridge(spec(1, 1));
    let t = b.app_buffer(&opened(96_000.0, 256));
    assert_eq!(
        (t.chunk_ns(), t.block_ns(), t.target_ns()),
        (2_666_667, 1_333_333, 4_000_000)
    );
    let t = b.app_buffer(&opened(48_000.0, 1024));
    assert_eq!(t.target_ns(), 21_333_333 + 1_333_333);
    let mut s = spec(1, 1);
    s.app_buffer_ns = Some(7_000_000);
    let b = bridge(s);
    assert_eq!(b.spec(), s);
    assert_eq!(b.app_buffer(&opened(96_000.0, 256)).target_ns(), 7_000_000);
    s.app_buffer_ns = Some(400_000_000);
    let mut b = bridge(s);
    let problem = b.app_buffer(&opened(96_000.0, 256)).problem();
    assert!(problem.is_some());
    assert_eq!(b.asio_side(&opened(96_000.0, 256)).err(), problem);
}

/// A sine at `hz` and `rate`, frame `n`.
fn tone(hz: f64, rate: f64, n: u64) -> f64 {
    0.5 * (TAU * hz * n as f64 / rate).sin()
}

/// A tone's frequency from its rising zero crossings, Hz.
fn frequency(x: &[f64], rate: f64) -> f64 {
    let ups: Vec<f64> = x
        .windows(2)
        .enumerate()
        .filter(|(_, w)| w[0] < 0.0 && w[1] >= 0.0)
        .map(|(i, w)| i as f64 + w[0] / (w[0] - w[1]))
        .collect();
    let (first, last) = (ups[0], ups[ups.len() - 1]);
    (ups.len() - 1) as f64 * rate / (last - first)
}

/// Both directions over simulated time: the pump's 128-frame blocks on the
/// network's clock, the driver's `buffer`-frame switches on its own,
/// `drift` ppm fast. Dante sends 1 kHz to the driver, the driver 2 kHz to
/// Dante.
struct Sim {
    bridge: Bridge,
    dante: DanteSide,
    asio: AsioSide,
    drift: f64,
    buffer: usize,
    dante_frames: u64,
    asio_frames: u64,
    /// The last seconds of each output, for the tone check.
    to_asio_out: Vec<f64>,
    from_asio_out: Vec<f64>,
    /// The FIFO depths, sampled after each step, frames (mean and the time).
    to_depth: (f64, f64),
    from_depth: (f64, f64),
}

impl Sim {
    fn new(drift: f64, buffer: usize, app_buffer_ns: Option<u64>) -> Self {
        Self::of(
            Spec {
                app_buffer_ns,
                ..spec(1, 1)
            },
            drift,
            buffer,
        )
    }

    /// [`Sim::new`] for a bridge of `spec` (one channel each way).
    fn of(spec: Spec, drift: f64, buffer: usize) -> Self {
        let mut bridge = bridge(spec);
        let dante = bridge.dante_side().expect("once");
        assert!(bridge.dante_side().is_none(), "only once");
        let asio = bridge
            .asio_side(&opened(f64::from(RATE), buffer as u32))
            .expect("asio side");
        Sim {
            bridge,
            dante,
            asio,
            drift,
            buffer,
            dante_frames: 0,
            asio_frames: 0,
            to_asio_out: Vec::new(),
            from_asio_out: Vec::new(),
            to_depth: (0.0, 0.0),
            from_depth: (0.0, 0.0),
        }
    }

    fn run(&mut self, seconds: f64, keep_from: f64) {
        let net = f64::from(RATE);
        let card = net * (1.0 + self.drift * 1e-6);
        let end = self.dante_frames as f64 / net + seconds;
        let mut input = vec![0.0; self.buffer.max(128)];
        let mut output = vec![0.0; self.buffer.max(128)];
        loop {
            let t_dante = self.dante_frames as f64 / net;
            let t_asio = self.asio_frames as f64 / card;
            if t_dante.min(t_asio) >= end {
                break;
            }
            if t_dante <= t_asio {
                let n = 128;
                for (i, x) in input[..n].iter_mut().enumerate() {
                    *x = tone(1000.0, net, self.dante_frames + i as u64);
                }
                self.dante
                    .process(&mut Block::new(n, &input[..n], &mut output[..n]));
                if t_dante >= keep_from {
                    self.from_asio_out.extend_from_slice(&output[..n]);
                    let d = self.asio.from_asio.as_ref().unwrap().len() as f64;
                    self.from_depth.0 += d;
                    self.from_depth.1 += 1.0;
                }
                self.dante_frames += n as u64;
            } else {
                let n = self.buffer;
                for (i, x) in input[..n].iter_mut().enumerate() {
                    // The card's own clock makes its tone.
                    *x = tone(2000.0, card, self.asio_frames + i as u64);
                }
                self.asio
                    .process(&mut Block::new(n, &input[..n], &mut output[..n]));
                if t_asio >= keep_from {
                    self.to_asio_out.extend_from_slice(&output[..n]);
                    let d = self.bridge.to_asio_fifo().unwrap().len() as f64;
                    self.to_depth.0 += d;
                    self.to_depth.1 += 1.0;
                }
                self.asio_frames += n as u64;
            }
        }
    }
}

fn mean_ms(d: (f64, f64)) -> f64 {
    d.0 / d.1 / f64::from(RATE) * 1000.0
}

/// A card `drift` ppm off the network, 256-frame buffers at 96 kHz, both
/// directions at the target (`set`, or the default 4 ms) over three
/// simulated minutes: no underrun after the priming, no re-centre, no
/// overflow, the depth near the target, each player's correction at the
/// drift, and each tone arriving at its frequency.
fn both_ways(drift: f64, set: Option<u64>) {
    let target_ms = set.map_or(4.0, |ns| ns as f64 / 1e6);
    let mut s = Sim::new(drift, 256, set);
    s.run(180.0, 160.0);
    let to = s.bridge.to_asio_stats();
    let from = s.bridge.from_asio_stats();
    let (to_ms, from_ms) = (mean_ms(s.to_depth), mean_ms(s.from_depth));
    println!(
        "drift {drift} ppm: to ASIO depth {to_ms:.2} ms ppm {:.2} underruns {}; \
         from ASIO depth {from_ms:.2} ms ppm {:.2} underruns {}",
        to.ppm(),
        to.underruns(),
        from.ppm(),
        from.underruns()
    );
    for (what, st) in [("to", &to), ("from", &from)] {
        assert_eq!(st.underruns(), 0, "{what}: no underrun after priming");
        assert_eq!(st.recentres(), 0, "{what}");
        assert!(!st.priming(), "{what}: playing");
        assert!(
            (st.target_ms() - target_ms).abs() < 1e-6,
            "{what}: target {}",
            st.target_ms()
        );
    }
    assert_eq!(s.bridge.to_asio_fifo().unwrap().overflows(), 0);
    assert_eq!(s.asio.from_asio.as_ref().unwrap().overflows(), 0);
    // To ASIO the driver's clock reads the network's audio: a card fast by
    // +d takes more frames (+d ppm); from ASIO the network takes the card's
    // audio, its producer fast by +d: -d ppm.
    assert!((to.ppm() - drift).abs() < 3.0, "to: {} ppm", to.ppm());
    assert!((from.ppm() + drift).abs() < 3.0, "from: {} ppm", from.ppm());
    assert!((to_ms - target_ms).abs() < 2.5, "to: depth {to_ms} ms");
    assert!(
        (from_ms - target_ms).abs() < 2.5,
        "from: depth {from_ms} ms"
    );
    let card = f64::from(RATE) * (1.0 + drift * 1e-6);
    let f_to = frequency(&s.to_asio_out, card);
    let f_from = frequency(&s.from_asio_out, f64::from(RATE));
    assert!((f_to - 1000.0).abs() < 0.05, "to ASIO: {f_to} Hz");
    assert!((f_from - 2000.0).abs() < 0.1, "from ASIO: {f_from} Hz");
}

/// At the default 4 ms a card ±50 ppm off holds both ways (a crystal's
/// usual spread). The correction moves only 5 ppm a second (inaudibly) and
/// the rate fit locks after 60 s, so at ±100 ppm the default drops out
/// twice in its first 80 s, in the direction whose consumer is the faster
/// clock (pinned below); a set 5 ms holds ±100 ppm.
#[test]
fn a_card_50_ppm_fast_runs_both_ways_at_the_default_target() {
    both_ways(50.0, None);
}

#[test]
fn a_card_50_ppm_slow_runs_both_ways_at_the_default_target() {
    both_ways(-50.0, None);
}

#[test]
fn a_card_100_ppm_fast_runs_both_ways_at_a_5_ms_target() {
    both_ways(100.0, Some(5_000_000));
}

#[test]
fn a_card_100_ppm_slow_runs_both_ways_at_a_5_ms_target() {
    both_ways(-100.0, Some(5_000_000));
}

/// The default holds ±100 ppm only once the correction caught up: it drops
/// out at most twice in the first 80 s (measured: at about 27 s and 67 s,
/// while the correction slews 5 ppm/s and the rate fit locks), in the
/// direction whose consumer is the faster clock, and never after.
fn drops_at_most_twice_at_the_start(drift: f64) {
    let mut s = Sim::new(drift, 256, None);
    s.run(80.0, 1e9);
    let to = s.bridge.to_asio_stats();
    let from = s.bridge.from_asio_stats();
    let early = to.underruns() + from.underruns();
    s.run(100.0, 1e9);
    println!("drift {drift} ppm at the default: {early} dropouts in the first 80 s");
    assert!(early <= 2, "{early}");
    assert_eq!(
        to.underruns() + from.underruns(),
        early,
        "none after the lock"
    );
}

#[test]
fn a_card_100_ppm_fast_drops_out_at_most_twice_at_the_default_then_holds() {
    drops_at_most_twice_at_the_start(100.0);
}

#[test]
fn a_card_100_ppm_slow_drops_out_at_most_twice_at_the_default_then_holds() {
    drops_at_most_twice_at_the_start(-100.0);
}

/// A reopen makes a new driver side; the pump's side takes the new
/// from-ASIO player at its next block and gives the old one back to be
/// freed. Before any open the pump's side plays silence.
#[test]
fn a_reopen_hands_the_pump_a_new_player_and_frees_the_old() {
    let mut bridge = bridge(spec(2, 2));
    let mut dante = bridge.dante_side().unwrap();
    let input = vec![0.5; 2 * 128];
    let mut output = vec![1.0; 2 * 128];
    dante.process(&mut Block::new(128, &input, &mut output));
    assert!(output.iter().all(|&x| x == 0.0), "no driver yet: silence");
    assert_eq!(bridge.from_asio_stats().underruns(), 0);
    assert_eq!(bridge.to_asio_fifo().unwrap().len(), 128, "RX went in");
    let _first = bridge.asio_side(&opened_with(96_000.0, 256, 2, 2)).unwrap();
    dante.process(&mut Block::new(128, &input, &mut output));
    assert_eq!(bridge.collect(), 1, "the idle player came back");
    let _second = bridge.asio_side(&opened_with(48_000.0, 512, 2, 2)).unwrap();
    dante.process(&mut Block::new(128, &input, &mut output));
    assert_eq!(bridge.collect(), 1, "the first player came back");
    assert_eq!(bridge.to_asio_fifo().unwrap().channels(), 2);
}

/// The handover is dlink's switch: a pump that has not taken the last
/// player refuses the next open rather than queue it, and a pump that is
/// gone refuses every one.
#[test]
fn an_open_the_pump_has_not_taken_is_refused() {
    let mut b = bridge(spec(1, 1));
    let _dante = b.dante_side();
    assert!(b.asio_side(&opened(96_000.0, 256)).is_ok());
    assert_eq!(
        b.asio_side(&opened(96_000.0, 256)).err().as_deref(),
        Some(dlink::bridge::switch::NOT_TAKEN)
    );
    let mut b = bridge(spec(1, 1));
    drop(b.dante_side());
    assert_eq!(
        b.asio_side(&opened(96_000.0, 256)).err().as_deref(),
        Some(dlink::bridge::switch::GONE)
    );
}

/// The open's channels must be the spec's counts.
#[test]
fn an_open_with_other_channel_counts_is_refused() {
    let mut b = bridge(spec(2, 1));
    assert_eq!(
        b.asio_side(&opened_with(96_000.0, 256, 1, 1))
            .err()
            .as_deref(),
        Some("the driver's channels (1 out, 1 in) are not the bridge's (2 to ASIO, 1 from ASIO)")
    );
    assert!(b.asio_side(&opened_with(96_000.0, 256, 2, 0)).is_err());
    assert!(b.asio_side(&opened_with(96_000.0, 256, 2, 1)).is_ok());
}

/// A one-way bridge: no FIFO, no player and silence on the unused side.
#[test]
fn a_one_way_bridge_has_nothing_the_other_way() {
    let mut b = bridge(spec(0, 1));
    assert!(b.to_asio_fifo().is_none());
    let mut dante = b.dante_side().unwrap();
    let mut asio = b.asio_side(&opened_with(96_000.0, 64, 0, 1)).unwrap();
    assert!(asio.player.is_none());
    let input = vec![0.25; 64];
    let mut output = vec![1.0; 64];
    asio.process(&mut Block::new(64, &input, &mut output));
    assert!(output.iter().all(|&x| x == 0.0), "nothing to the driver");
    assert_eq!(
        asio.from_asio.as_ref().unwrap().len(),
        64,
        "its input went in"
    );
    let mut out = vec![1.0; 128];
    dante.process(&mut Block::new(128, &[], &mut out));
    assert!(out.iter().all(|&x| x == 0.0), "still priming: silence");
    assert_eq!(b.collect(), 1);
    let mut b = bridge(spec(1, 0));
    let asio = b.asio_side(&opened_with(96_000.0, 64, 1, 0)).unwrap();
    assert!(asio.from_asio.is_none() && asio.player.is_some());
    assert_eq!(b.collect(), 0, "no switch: nothing to free");
    let mut dante = b.dante_side().unwrap();
    let mut out = vec![1.0; 128];
    dante.process(&mut Block::new(128, &[0.5; 128], &mut out));
    assert!(out.iter().all(|&x| x == 0.0), "no TX from ASIO: silence");
}

/// Each piece of a block longer than a chunk passes its own start, so a
/// whole block never resyncs the player; a block the engine skipped does,
/// once (dstack #303).
#[test]
fn a_skipped_block_resyncs_the_player_and_its_pieces_never_do() {
    let mut b = bridge(spec(1, 1));
    let mut dante = b.dante_side().unwrap();
    let _asio = b.asio_side(&opened_with(96_000.0, 256, 1, 1)).unwrap();
    let block = 3 * CHUNK;
    let input = vec![0.5; block];
    let mut output = vec![0.0; block];
    let mut start = 1_000_000;
    for _ in 0..4 {
        dante.process(&mut Block::new(block, &input, &mut output).at(start));
        start += block as u64;
    }
    assert_eq!(b.from_asio_stats().resyncs(), 0, "pieces of whole blocks");
    start += 8 * 128;
    dante.process(&mut Block::new(block, &input, &mut output).at(start));
    assert_eq!(b.from_asio_stats().resyncs(), 1, "the skip");
}

mod default_floor;
mod directions;
mod floor;
mod pull;
mod pump_skip;
mod taps;
