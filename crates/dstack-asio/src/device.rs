// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a host needs from an ASIO driver ([`Device`]: the Windows glue
//! `win::WinDevice`, a test's fake, [`Unsupported`] off Windows), and the
//! checks of what an open read.
//!
//! A host follows the driver: its rate and sample types are read, never set
//! (Dante Controller or SoundGrid owns them). The block is the host's to
//! choose at the open, within what the driver offers ([`BlockSizes`]): the
//! one named in [`Channels::block_frames`], else the driver's preferred one.
//! It is never resized live (that made iemmixer's driver reset and fault).
//! The device lives and dies on one worker thread (a COM STA on Windows), so
//! it is not `Send`.

use std::fmt;

use crate::engine::Engine;
use crate::format::{Sample, unsupported_sample_text};
use crate::state::{DeviceEvents, Reason};

/// What a host asks a driver for. The channels are 0-based: the inputs become
/// the app's `Process` inputs in their order, `outputs` its outputs in this
/// order. Every other driver output plays silence; other inputs are not
/// opened.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Channels {
    pub inputs: Inputs,
    pub outputs: Vec<u32>,
    /// The frames of a block (a buffer switch), for an app made for one size:
    /// every open asks for it, also the one after a reset, and is refused
    /// when the driver does not offer it ([`BlockSizes::admit`]). `None`: the
    /// size the driver prefers.
    pub block_frames: Option<u32>,
}

/// Which driver inputs a host reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inputs {
    /// These, each of them (a bridge's channel map): a missing one, or ones
    /// that mix sample types, refuse the open.
    Exact(Vec<u32>),
    /// The driver's first `max` inputs when they share one supported sample
    /// type, else none, never a refusal (SongPlayer's loop check taps
    /// `min(inputs, 8)` this way and plays unchecked without them).
    FirstReadable { max: u32 },
}

impl Default for Inputs {
    fn default() -> Self {
        Inputs::Exact(Vec::new())
    }
}

/// What an open read from the driver.
#[derive(Clone, Debug, PartialEq)]
pub struct Opened {
    /// The driver's rate, Hz (admitted: 8–384 kHz).
    pub rate: f64,
    /// The frames of a block (the buffer a start creates): the one asked for
    /// in [`Channels::block_frames`], else the driver's preferred one.
    pub buffer_frames: u32,
    /// The block sizes the driver offers.
    pub offers: BlockSizes,
    /// Its channel counts.
    pub driver_inputs: u32,
    pub driver_outputs: u32,
    /// The inputs read (the app's `Process` inputs in this order), as
    /// [`resolve_inputs`] settled them.
    pub inputs: Vec<u32>,
    /// The outputs the app's `Process` outputs go to, in this order.
    pub outputs: Vec<u32>,
    /// The sample type of the inputs read (`None`: none read).
    pub input_sample: Option<Sample>,
    /// The sample type of every output (all are written).
    pub output_sample: Sample,
}

/// What a start read from the driver: its latencies, frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Started {
    pub input_latency_frames: u32,
    pub output_latency_frames: u32,
}

/// One ASIO driver, on its worker thread.
pub trait Device {
    /// Load the driver and read what it runs at (nothing is set); the
    /// `channels` and the block they name are checked against it
    /// ([`check_channels`], [`BlockSizes::admit`]).
    fn open(&mut self, driver: &str, channels: &Channels) -> Result<Opened, Reason>;
    /// Create the buffers and start; every buffer switch runs `engine`.
    fn start(&mut self, engine: Engine) -> Result<Started, Reason>;
    /// The driver's messages and the engine's counts since the last poll
    /// (Windows: pumps the thread's window messages too).
    fn poll(&mut self) -> DeviceEvents;
    /// Frames the driver took since the start.
    fn consumed_frames(&self) -> u64;
    /// The driver's latencies now (read again after its
    /// `kAsioLatenciesChanged`).
    fn latencies(&self) -> Started;
    /// Stop and release the driver (idempotent).
    fn close(&mut self);
}

/// The device off Windows: every open is refused, ASIO runs on Windows
/// only. An app's cross-platform code builds its runner on it.
#[derive(Debug, Default)]
pub struct Unsupported;

impl Device for Unsupported {
    fn open(&mut self, _driver: &str, _channels: &Channels) -> Result<Opened, Reason> {
        Err(Reason::WindowsOnly)
    }

    fn start(&mut self, _engine: Engine) -> Result<Started, Reason> {
        Err(Reason::WindowsOnly)
    }

    fn poll(&mut self) -> DeviceEvents {
        DeviceEvents::default()
    }

    fn consumed_frames(&self) -> u64 {
        0
    }

    fn latencies(&self) -> Started {
        Started::default()
    }

    fn close(&mut self) {}
}

/// The one sample type of `codes` (the ASIOSampleType of each channel used),
/// for `what` ("input", "output"): refused when one is unsupported or they
/// mix types; `None` for no channel.
pub fn one_sample(codes: &[i32], what: &str) -> Result<Option<Sample>, Reason> {
    let mut sample: Option<Sample> = None;
    for &code in codes {
        let this =
            Sample::from_code(code).map_err(|c| Reason::Refused(unsupported_sample_text(c)))?;
        if sample.is_some_and(|s| s != this) {
            return Err(Reason::Refused(format!(
                "the driver's {what} channels mix sample types"
            )));
        }
        sample = Some(this);
    }
    Ok(sample)
}

/// The one sample type of every driver output (`codes`): a driver with
/// none is refused, as SongPlayer refuses it.
pub fn admit_outputs(codes: &[i32]) -> Result<Sample, Reason> {
    one_sample(codes, "output")?
        .ok_or_else(|| Reason::Refused("the driver has no output channel".into()))
}

/// The inputs read and their sample type, for `inputs` on a driver with
/// `driver_inputs` channels; `codes` reads the sample type codes of the
/// given channels (a driver call). Exact inputs refuse a mix or an
/// unsupported type; the first readable ones are none then, never a
/// refusal (nor when reading their types fails).
pub fn resolve_inputs(
    inputs: &Inputs,
    driver_inputs: u32,
    codes: impl Fn(&[u32]) -> Result<Vec<i32>, Reason>,
) -> Result<(Vec<u32>, Option<Sample>), Reason> {
    match inputs {
        Inputs::Exact(list) => Ok((list.clone(), one_sample(&codes(list)?, "input")?)),
        Inputs::FirstReadable { max } => {
            let list: Vec<u32> = (0..driver_inputs.min(*max)).collect();
            match codes(&list).map(|c| one_sample(&c, "input")) {
                Ok(Ok(Some(sample))) => Ok((list, Some(sample))),
                _ => Ok((Vec::new(), None)),
            }
        }
    }
}

/// Whether `channels` exist on a driver with `inputs` and `outputs`
/// channels, each used once; the refusal names the first that does not.
/// First-readable inputs are never out of range.
pub fn check_channels(channels: &Channels, inputs: u32, outputs: u32) -> Result<(), Reason> {
    let exact = match &channels.inputs {
        Inputs::Exact(list) => list.as_slice(),
        Inputs::FirstReadable { .. } => &[],
    };
    for (list, count, what) in [
        (exact, inputs, "input"),
        (channels.outputs.as_slice(), outputs, "output"),
    ] {
        for (i, &c) in list.iter().enumerate() {
            if c >= count {
                return Err(Reason::Refused(format!(
                    "the driver has {count} {what} channels (asked for {what} {})",
                    c + 1
                )));
            }
            if list[..i].contains(&c) {
                return Err(Reason::Refused(format!(
                    "{what} channel {} is asked for twice",
                    c + 1
                )));
            }
        }
    }
    Ok(())
}

/// The block sizes a driver offers, as its `getBufferSize` reported them
/// (frames).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockSizes {
    pub min: i32,
    pub max: i32,
    pub preferred: i32,
    pub steps: Steps,
}

/// The sizes between a driver's smallest and largest block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Steps {
    /// None (a granularity of 0).
    Fixed,
    /// Every so many frames from the smallest on.
    Linear(i32),
    /// The smallest, doubled again and again (a granularity of -1).
    PowersOfTwo,
}

impl BlockSizes {
    /// A driver with this one size (a test's fake).
    pub fn only(frames: i32) -> Self {
        BlockSizes {
            min: frames,
            max: frames,
            preferred: frames,
            steps: Steps::Fixed,
        }
    }

    /// Whether the driver takes a block of `frames`: its preferred, smallest
    /// or largest one, or one between those on its steps.
    pub fn offers(&self, frames: u32) -> bool {
        let Ok(frames) = i32::try_from(frames) else {
            return false;
        };
        if frames <= 0 {
            return false;
        }
        if [self.preferred, self.min, self.max].contains(&frames) {
            return true;
        }
        if self.min <= 0 || frames < self.min || frames > self.max {
            return false;
        }
        match self.steps {
            Steps::Fixed => false,
            Steps::Linear(step) => step > 0 && (frames - self.min) % step == 0,
            Steps::PowersOfTwo => frames % self.min == 0 && (frames / self.min).count_ones() == 1,
        }
    }

    /// The block an open creates: the `named` one, refused (never rounded)
    /// when the driver does not offer it; with none named the preferred one,
    /// refused unless it is positive.
    pub fn admit(&self, named: Option<u32>) -> Result<u32, Reason> {
        match named {
            Some(frames) if self.offers(frames) => Ok(frames),
            Some(frames) => Err(Reason::Refused(format!(
                "the driver has no block of {frames} frames (it offers {self})"
            ))),
            None => u32::try_from(self.preferred)
                .ok()
                .filter(|f| *f > 0)
                .ok_or_else(|| {
                    Reason::Refused(format!(
                        "the driver prefers a buffer of {} frames",
                        self.preferred
                    ))
                }),
        }
    }
}

impl fmt::Display for BlockSizes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (min, max) = (self.min, self.max);
        match self.steps {
            _ if min == max => write!(f, "{min}")?,
            Steps::Fixed => write!(f, "{min} or {max}")?,
            Steps::Linear(step) => write!(f, "{min} to {max} in steps of {step}")?,
            Steps::PowersOfTwo => write!(f, "{min} to {max}, each double the last")?,
        }
        write!(f, ", preferred {}", self.preferred)
    }
}

#[cfg(test)]
mod tests;
