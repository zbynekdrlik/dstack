// SPDX-License-Identifier: MIT OR Apache-2.0

//! The output device through cpal (WASAPI shared on Windows, ALSA on
//! Linux): thin glue, which needs a sound card and so runs by hand, never
//! in CI. Its decisions are the library's: the choice of output
//! ([`dlisten::outputs`]), the conversion and steering
//! ([`dlisten::player`]), each tested.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use dlink::bridge::SharedPull;
use dlisten::player::Player;
#[cfg(windows)]
use dstack_endpoint::callback::RaiseOnce;

pub use dstack_endpoint::endpoints::{config_of, outputs};

/// A running output stream and its config.
pub struct Playing {
    /// Kept for its life: dropping it stops the output.
    _stream: cpal::Stream,
}

/// Opens (does not start) a stream of `player` on `device` at `config`
/// (its default), with a callback of `period` frames when one is asked
/// (off Windows, dstack #539; else the driver's own): the driver's callback first brings the FIFO up to date
/// from the RX rings (`pull`, dstack #307: the thread with the deadline
/// reads the network audio itself), then pulls the frames, each made into
/// the driver's sample format. A stream error (the output lost, its driver
/// reset) sets `failed`: the session opens the output again.
pub fn open(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    player: Player,
    pull: &Arc<SharedPull>,
    failed: &Arc<AtomicBool>,
    period: Option<u32>,
) -> Result<cpal::Stream, String> {
    let (pull, failed) = (Arc::clone(pull), Arc::clone(failed));
    let mut stream = config.config();
    if let Some(frames) = period {
        stream.buffer_size = cpal::BufferSize::Fixed(frames);
    }
    let format = config.sample_format();
    match format {
        SampleFormat::F32 => build::<f32>(device, &stream, player, pull, failed),
        SampleFormat::I16 => build::<i16>(device, &stream, player, pull, failed),
        SampleFormat::I32 => build::<i32>(device, &stream, player, pull, failed),
        SampleFormat::U16 => build::<u16>(device, &stream, player, pull, failed),
        SampleFormat::F64 => build::<f64>(device, &stream, player, pull, failed),
        other => Err(format!(
            "the output's sample format {other} is not supported"
        )),
    }
}

/// Starts an opened stream.
pub fn start(stream: cpal::Stream) -> Result<Playing, String> {
    stream
        .play()
        .map_err(|e| format!("the output did not start: {e}"))?;
    Ok(Playing { _stream: stream })
}

fn build<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut player: Player,
    pull: Arc<SharedPull>,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream, String> {
    let outputs = usize::from(config.channels);
    #[cfg(windows)]
    let mut raise = RaiseOnce::of("output thread");
    device
        .build_output_stream::<T, _, _>(
            *config,
            move |data: &mut [T], _| {
                // cpal leaves its thread at the process's level: on a PC
                // whose programs share two processors it waited past
                // WASAPI's buffer and the card played silence (dstack #737).
                #[cfg(windows)]
                let told = raise.on_call(dstack_endpoint::callback::take_priority);
                // Never waits: only an old stream's last callback during an
                // output switch, or the main thread's idle drain, can hold
                // it (dstack #307). On Windows the frames it wrote tell the
                // player whether this call follows a gap of the output
                // itself (the callback held past WASAPI's buffer: the card
                // played silence, and the call asks for the whole buffer).
                // Elsewhere (ALSA through PipeWire or Pulse) a call follows
                // the hardware position, with no whole-buffer call to tell a
                // gap by: the plain fill.
                let pulled = pull.pull();
                #[cfg(windows)]
                player.fill_pulled(pulled, data, outputs, |x| T::from_sample(x as f32));
                // After the sound: the log may wait for the disk.
                #[cfg(windows)]
                if let Some((in_mmcss, line)) = told {
                    if in_mmcss {
                        tracing::info!("dlisten: {line}");
                    } else {
                        tracing::warn!("dlisten: {line}");
                    }
                }
                #[cfg(not(windows))]
                {
                    let _ = pulled;
                    player.fill_with(data, outputs, |x| T::from_sample(x as f32));
                }
            },
            // The driver's own thread: a lost device or a driver error.
            move |e| {
                tracing::warn!("dlisten: the output stream reported: {e}");
                if dstack_endpoint::stream::needs_reopen(e.kind()) {
                    failed.store(true, Ordering::Relaxed);
                }
            },
            None,
        )
        .map_err(|e| format!("the output stream could not be opened: {e}"))
}
