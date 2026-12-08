// SPDX-License-Identifier: MIT OR Apache-2.0

//! The captured output's Windows volume and mute (dstack #543). An output
//! whose volume or mute is its HARDWARE's (`IAudioEndpointVolume::
//! QueryHardwareSupport`: dsend-audio's endpoint, whose topology has
//! volume and mute nodes) never has them applied to its loopback: Windows
//! hands the slider to the driver, and the loopback dsend captures stays
//! at full level (marek-nb, 8.12.2026: the volume did nothing). On such an
//! output dsend applies them itself to the captured samples, in Dante and
//! far mode alike; an output whose volume Windows applies in software
//! already carries it in its loopback (a muted speaker's loopback is
//! silence), so dsend leaves it, or the level would be applied twice.
//!
//! - [`gain`]: the factor dsend applies for a [`Level`] read on an output
//!   with [`Hardware`] support: the master level in dB as Windows plays a
//!   speaker (`10^(dB/20)`: -10 dB is 0.3162 of the samples, the
//!   coordinator's decision of 8.12.2026, never the slider's position), 0
//!   when muted.
//! - [`Follow`]: reads the output's [`EndpointVolume`] (the binary's
//!   WASAPI glue, a fake in the tests) every look, sets the [`Gain`] the
//!   capture callback reads, and says what changed ([`Note`], for the
//!   log).
//! - [`push_scaled`]: the capture callback's push with the gain, ramped
//!   over one packet from the last gain to the new one, so a change never
//!   clicks.
//! - [`Heard`], [`status`]: the level last read (dB and mute), which
//!   dsend's status carries as `volume` for dtray to show read only
//!   (dstack #565), in Dante and far mode alike.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use dstack_endpoint::fifo::Fifo;

/// What Windows reports of the output's volume.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Level {
    /// The master volume's scalar, 0 to 1 (the slider's position, for the
    /// log).
    pub scalar: f32,
    /// The master volume's level, dB (`GetMasterVolumeLevel`: Windows'
    /// own curve of the slider, what a speaker plays at).
    pub db: f32,
    pub muted: bool,
}

/// Which of the output's volume and mute are its hardware's (Windows
/// then never applies them to the loopback).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Hardware {
    pub volume: bool,
    pub mute: bool,
}

/// The output's volume as Windows has it (the binary's WASAPI glue).
pub trait EndpointVolume {
    /// Which of the volume and mute are the hardware's.
    fn hardware(&self) -> Result<Hardware, String>;
    /// The volume now.
    fn level(&self) -> Result<Level, String>;
}

/// The factor dsend applies to the captured samples for `level` on an
/// output with `hw` support: 0 when muted in hardware, the level in dB as
/// an amplitude (`10^(dB/20)`, at most 1: a driver's boost over 0 dB is
/// not applied) when the volume is the hardware's, else 1 (Windows
/// applied it).
pub fn gain(level: Level, hw: Hardware) -> f32 {
    if hw.mute && level.muted {
        0.0
    } else if hw.volume && !level.db.is_nan() {
        10f32.powf(level.db / 20.0).min(1.0)
    } else {
        1.0
    }
}

/// The gain the capture callback reads, lock-free (an `f32`'s bits); 1
/// until the first look. It also keeps the level last read for the
/// status ([`Gain::heard`], dstack #565).
#[derive(Debug)]
pub struct Gain {
    gain: AtomicU32,
    /// The level last read, packed ([`Gain::heard`]); 0 before the first.
    heard: AtomicU64,
}

impl Default for Gain {
    fn default() -> Self {
        Gain {
            gain: AtomicU32::new(1.0f32.to_bits()),
            heard: AtomicU64::new(0),
        }
    }
}

impl Gain {
    /// The gain now.
    pub fn get(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }

    /// Sets the gain.
    pub fn set(&self, g: f32) {
        self.gain.store(g.to_bits(), Ordering::Relaxed);
    }

    /// The level last read ([`Follow::look`]); none before the first read.
    pub fn heard(&self) -> Option<Heard> {
        let word = self.heard.load(Ordering::Relaxed);
        (word != 0).then(|| Heard {
            db: f32::from_bits(word as u32),
            muted: word & HEARD_MUTED != 0,
        })
    }

    /// Keeps `level` for [`Gain::heard`]: one word, so a reader never sees
    /// a level and a mute of two reads.
    fn hear(&self, level: Level) {
        let muted = if level.muted { HEARD_MUTED } else { 0 };
        let word = muted + HEARD_KNOWN + u64::from(level.db.to_bits());
        self.heard.store(word, Ordering::Relaxed);
    }
}

/// [`Gain::heard`]'s word: a level was read (never 0 then, 0 dB unmuted
/// included).
const HEARD_KNOWN: u64 = 1 << 40;
/// [`Gain::heard`]'s word: muted. The level's `f32` bits are the low 32.
const HEARD_MUTED: u64 = 1 << 32;

/// The captured output's volume as dsend's status shows it (dstack #565):
/// its level in dB (Windows' own curve, what dsend applies on a hardware
/// volume) and its mute.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Heard {
    pub db: f32,
    pub muted: bool,
}

/// The status's `volume` key for `heard`: `{"db": <level, one decimal>,
/// "muted": <bool>}`; null before the first read (or with no level).
pub fn status(heard: Option<Heard>) -> serde_json::Value {
    match heard {
        Some(h) if h.db.is_finite() => serde_json::json!({
            "db": (f64::from(h.db) * 10.0).round() / 10.0 + 0.0,
            "muted": h.muted,
        }),
        _ => serde_json::Value::Null,
    }
}

/// The gain the last packet ended on (the capture callback's own).
#[derive(Debug, Clone, Copy)]
pub struct Ramp {
    applied: f32,
}

impl Default for Ramp {
    fn default() -> Self {
        Ramp { applied: 1.0 }
    }
}

impl Ramp {
    /// A capture's ramp that starts at the gain read before its first
    /// packet (a muted output's first packet is silence, never a ramp down
    /// from full level).
    pub fn at(gain: f32) -> Ramp {
        Ramp { applied: gain }
    }
}

/// Writes the interleaved `data` of `channels` channels into `fifo`, as
/// [`crate::capture::push_interleaved`] does, each sample times the gain:
/// `target` on every frame when `ramp` ended on it, else a line from
/// `ramp`'s last gain to `target` over the packet (its last frame at
/// `target`). Returns the frames written.
pub fn push_scaled<T: Copy>(
    fifo: &Fifo,
    data: &[T],
    channels: usize,
    to: impl Fn(T) -> f64,
    target: f32,
    ramp: &mut Ramp,
) -> usize {
    let Some(frames) = data.len().checked_div(channels).filter(|&n| n > 0) else {
        return 0;
    };
    let (from, end) = (f64::from(ramp.applied), f64::from(target));
    let step = (end - from) / frames as f64;
    let at = |f: usize| from + step * (f + 1) as f64;
    let written = fifo.push_with(frames, |f, c| {
        if c < channels {
            to(data[f * channels + c]) * at(f)
        } else {
            0.0
        }
    });
    ramp.applied = target;
    written
}

/// The level as the log says it: `50 % (-10.0 dB)`, `50 % (-10.0 dB),
/// muted`.
fn level_words(l: Level) -> String {
    let pct = format!("{:.0} % ({:.1} dB)", l.scalar * 100.0, l.db);
    if l.muted {
        format!("{pct}, muted")
    } else {
        pct
    }
}

/// What dsend applies of an output with `hw` support, for the log.
fn applies(hw: Hardware) -> &'static str {
    match (hw.volume, hw.mute) {
        (true, true) => {
            "dsend applies its volume and mute (both are the output's hardware's: \
             Windows never applies them to the loopback)"
        }
        (true, false) => {
            "dsend applies its volume (the hardware's); Windows applies its mute to the loopback"
        }
        (false, true) => {
            "dsend applies its mute (the hardware's); Windows applies its volume to the loopback"
        }
        (false, false) => "Windows applies its volume and mute to the loopback: dsend leaves them",
    }
}

/// A line for the log: a warning or an info line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub warn: bool,
    pub text: String,
}

/// The output's volume followed (module doc).
#[derive(Debug)]
pub struct Follow {
    hw: Hardware,
    last: Option<Level>,
    /// The read error logged last (once until it changes or a read works).
    error: Option<String>,
}

impl Follow {
    /// Follows an output with `hw` support.
    pub fn new(hw: Hardware) -> Follow {
        Follow {
            hw,
            last: None,
            error: None,
        }
    }

    /// One look at `ep`: `gain` set from its level, and a note when the
    /// level changed (the first look's says what dsend applies), or when
    /// a read failed (once; the gain then stays).
    pub fn look(&mut self, ep: &impl EndpointVolume, gain: &Gain) -> Option<Note> {
        let level = match ep.level() {
            Ok(l) => l,
            Err(e) => {
                if !crate::far::warn_new(&mut self.error, Some(&e)) {
                    return None;
                }
                let text = format!(
                    "the captured output's volume could not be read: {e} (the gain stays {:.2})",
                    gain.get()
                );
                return Some(Note { warn: true, text });
            }
        };
        self.error = None;
        gain.hear(level);
        let before = self.last.replace(level);
        if before == Some(level) {
            return None;
        }
        let g = self::gain(level, self.hw);
        gain.set(g);
        let text = match before {
            None => format!(
                "the captured output's volume: {}; {}",
                level_words(level),
                applies(self.hw)
            ),
            Some(old) => {
                let applied = if self.hw.volume || self.hw.mute {
                    format!("dsend applies a gain of {g:.2}")
                } else {
                    format!("Windows applies it, dsend's gain stays {g:.2}")
                };
                format!(
                    "the captured output's volume is now {} (was {}): {applied}",
                    level_words(level),
                    level_words(old)
                )
            }
        };
        Some(Note { warn: false, text })
    }
}

#[cfg(test)]
mod tests;
