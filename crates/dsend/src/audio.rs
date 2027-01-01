// SPDX-License-Identifier: MIT OR Apache-2.0

//! The captured output through cpal (WASAPI shared on Windows): thin glue,
//! which needs a sound card and so runs by hand, never in CI. Its decisions
//! are the library's: the choice of output
//! ([`dstack_endpoint::outputs`]), the push ([`dsend::capture`]), the
//! conversion and steering ([`dsend::source`]), each tested.
//!
//! An output device opened as an input stream is WASAPI loopback (cpal's
//! WASAPI host sets `AUDCLNT_STREAMFLAGS_LOOPBACK` for a render endpoint).
//! Loopback hands over no packets while nothing plays on the output, so a
//! second stream renders silence on it: the keep-alive, which keeps the
//! capture running on the output's clock (an idle output is sent as
//! silence, never as an underrun).
//!
//! The output's Windows volume and mute reach the captured samples where
//! Windows does not apply them to the loopback (dstack #543, an output
//! whose volume is its hardware's, dsend-audio's): a `dsend-volume` thread
//! reads them (`endpoint_volume`) into a gain the callback applies
//! ([`dsend::volume::push_scaled`]).
//!
//! A busy desktop must not starve the capture (dstack #198): its thread
//! joins MMCSS on the first callback, its loopback buffer rides out a
//! 200 ms stall, and a discontinuity is logged in ms (the decisions are
//! [`dsend::capture`]'s).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{BufferSize, FromSample, SampleFormat, SizedSample, StreamConfig};
use dsend::capture::{CAPTURE_BUFFER_MS, GapWatch, capture_buffer_frames};
use dsend::volume::{Gain, Ramp, push_scaled};
use dstack_endpoint::callback::{RaiseOnce, take_priority};
use dstack_endpoint::fifo::Fifo;
use dstack_endpoint::stream::{is_discontinuity, needs_reopen};

use crate::endpoint_volume::{self, Watch};

pub use dstack_endpoint::endpoints::{config_of, outputs};

/// A running capture of one output: dropping it stops both streams and
/// the read of its volume.
pub struct Capturing {
    _capture: cpal::Stream,
    _keep_alive: cpal::Stream,
    _volume: Option<Watch>,
    /// The gain the capture applies and the level last read (the status's
    /// `volume`, dstack #565).
    gain: Arc<Gain>,
}

impl Capturing {
    /// The capture's gain, with the output's volume last read
    /// ([`Gain::heard`]).
    pub fn gain(&self) -> Arc<Gain> {
        Arc::clone(&self.gain)
    }
}

/// Opens and starts the loopback capture of `device` at its mix `config`
/// into `fifo` (with the output's volume where Windows does not apply it,
/// dstack #543), and the silent keep-alive stream on the same output. A
/// stream error (the output lost, its format changed) sets `failed`: the
/// session opens the output again ([`dsend::status::reopen_due`]).
pub fn start(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    fifo: Arc<Fifo>,
    failed: &Arc<AtomicBool>,
) -> Result<Capturing, String> {
    let gain = Arc::new(Gain::default());
    let volume = endpoint_volume::watch(device, &gain);
    let (capture, keep_alive) = match config.sample_format() {
        SampleFormat::F32 => (
            capture::<f32>(device, config, fifo, Arc::clone(failed), Arc::clone(&gain))?,
            keep_alive::<f32>(device, config, Arc::clone(failed))?,
        ),
        SampleFormat::I16 => (
            capture::<i16>(device, config, fifo, Arc::clone(failed), Arc::clone(&gain))?,
            keep_alive::<i16>(device, config, Arc::clone(failed))?,
        ),
        SampleFormat::I32 => (
            capture::<i32>(device, config, fifo, Arc::clone(failed), Arc::clone(&gain))?,
            keep_alive::<i32>(device, config, Arc::clone(failed))?,
        ),
        SampleFormat::U16 => (
            capture::<u16>(device, config, fifo, Arc::clone(failed), Arc::clone(&gain))?,
            keep_alive::<u16>(device, config, Arc::clone(failed))?,
        ),
        SampleFormat::F64 => (
            capture::<f64>(device, config, fifo, Arc::clone(failed), Arc::clone(&gain))?,
            keep_alive::<f64>(device, config, Arc::clone(failed))?,
        ),
        other => {
            return Err(format!(
                "the output's sample format {other} is not supported"
            ));
        }
    };
    keep_alive
        .play()
        .map_err(|e| format!("the keep-alive stream did not start: {e}"))?;
    capture
        .play()
        .map_err(|e| format!("the loopback capture did not start: {e}"))?;
    Ok(Capturing {
        _capture: capture,
        _keep_alive: keep_alive,
        _volume: volume,
        gain,
    })
}

fn capture<T: SizedSample + Send + 'static>(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    fifo: Arc<Fifo>,
    failed: Arc<AtomicBool>,
    gain: Arc<Gain>,
) -> Result<cpal::Stream, String>
where
    f32: FromSample<T>,
{
    // The first packet at the gain read before the stream (no ramp from
    // full level on a muted output).
    let mut ramp = Ramp::at(gain.get());
    let channels = usize::from(config.channels());
    let rate = config.sample_rate();
    let frames = capture_buffer_frames(rate);
    let stream_config = StreamConfig {
        buffer_size: BufferSize::Fixed(frames),
        ..config.config()
    };
    // Set by the error callback, read by the next packet: both run on
    // cpal's capture thread, the flag before the packet it concerns.
    let flagged = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&flagged);
    let mut raise = RaiseOnce::of("loopback capture thread");
    let mut gaps = GapWatch::new(rate);
    let start = Instant::now();
    let stream = device
        .build_input_stream::<T, _, _>(
            stream_config,
            move |data: &[T], info: &cpal::InputCallbackInfo| {
                let told = raise.on_call(take_priority);
                push_scaled(
                    &fifo,
                    data,
                    channels,
                    |x| f64::from(x.to_sample::<f32>()),
                    gain.get(),
                    &mut ramp,
                );
                // After the sound: the log may wait for the disk.
                if let Some((in_mmcss, line)) = told {
                    if in_mmcss {
                        tracing::info!("dsend: {line}");
                    } else {
                        tracing::warn!("dsend: {line}");
                    }
                }
                let packet = data.len().checked_div(channels).unwrap_or(0);
                if let Some(gap) = gaps.packet(
                    info.timestamp().capture.as_nanos() as u64,
                    packet,
                    start.elapsed().as_nanos() as u64,
                    flagged.swap(false, Ordering::Relaxed),
                ) {
                    tracing::warn!("dsend: {}", gap.line());
                }
            },
            // The driver's own thread: a lost device or a driver error.
            move |e| {
                tracing::warn!("dsend: the loopback capture reported: {e}");
                if is_discontinuity(e.kind()) {
                    flag.store(true, Ordering::Relaxed);
                }
                if needs_reopen(e.kind()) {
                    failed.store(true, Ordering::Relaxed);
                }
            },
            None,
        )
        .map_err(|e| format!("the loopback capture could not be opened: {e}"))?;
    tracing::info!(
        frames,
        ms = CAPTURE_BUFFER_MS,
        "dsend: the loopback buffer (a stall up to its length loses nothing at WASAPI)"
    );
    Ok(stream)
}

fn keep_alive<T: SizedSample + Send + 'static>(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, String> {
    device
        .build_output_stream::<T, _, _>(
            config.config(),
            |data: &mut [T], _| data.fill(T::EQUILIBRIUM),
            move |e| {
                tracing::warn!("dsend: the keep-alive stream reported: {e}");
                if needs_reopen(e.kind()) {
                    failed.store(true, Ordering::Relaxed);
                }
            },
            None,
        )
        .map_err(|e| format!("the keep-alive stream could not be opened: {e}"))
}
