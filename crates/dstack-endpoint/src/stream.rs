// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a running endpoint stream's error means (dstack #164): cpal's error
//! callback reports glitches and fatal faults alike. A glitch (an xrun:
//! WASAPI's data-discontinuity flag, seen on the first packets of a fresh
//! loopback stream) leaves the stream running; opening it again for one
//! starts a fresh stream that reports another, every retry (seen live on a
//! Windows PC, 10.11.2026). Only a fault opens the endpoint again.

use cpal::ErrorKind;

/// Whether a stream error of `kind` leaves the stream dead, so the app
/// opens the endpoint again: every kind but a glitch (an xrun), a reroute
/// the stream follows by itself, and a refused real-time promotion.
pub fn needs_reopen(kind: ErrorKind) -> bool {
    !matches!(
        kind,
        ErrorKind::Xrun | ErrorKind::DeviceChanged | ErrorKind::RealtimeDenied
    )
}

/// Whether a stream error of `kind` is a data discontinuity (dstack #198:
/// WASAPI's flag, cpal's xrun): audio was lost between two packets, which
/// dsend measures on the next packet.
pub fn is_discontinuity(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::Xrun)
}

/// The period (frames a callback) an output stream asks for off Windows:
/// the app buffer's chunk (`chunk_ns`) at the output's `rate`, within the
/// device's supported `range` (min, max) when it tells one; never 0. ALSA's
/// own default period on an HDMI PCM was 16384 frames (0.34 s) against
/// dlisten's 11 ms FIFO: an underrun a second (#539).
pub fn period_frames(chunk_ns: u64, rate: u32, range: Option<(u32, u32)>) -> u32 {
    let frames = u128::from(chunk_ns) * u128::from(rate) / 1_000_000_000;
    let frames = u32::try_from(frames).unwrap_or(u32::MAX).max(1);
    match range {
        Some((min, max)) if min <= max => frames.clamp(min, max),
        _ => frames,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_glitch_keeps_the_stream_and_a_fault_opens_it_again() {
        for kind in [
            ErrorKind::Xrun,
            ErrorKind::DeviceChanged,
            ErrorKind::RealtimeDenied,
        ] {
            assert!(!needs_reopen(kind), "{kind:?}");
        }
        for kind in [
            ErrorKind::DeviceNotAvailable,
            ErrorKind::StreamInvalidated,
            ErrorKind::HostUnavailable,
            ErrorKind::DeviceBusy,
            ErrorKind::BackendError,
        ] {
            assert!(needs_reopen(kind), "{kind:?}");
        }
    }

    #[test]
    fn only_an_xrun_is_a_discontinuity() {
        assert!(is_discontinuity(ErrorKind::Xrun));
        for kind in [
            ErrorKind::DeviceChanged,
            ErrorKind::RealtimeDenied,
            ErrorKind::DeviceNotAvailable,
            ErrorKind::StreamInvalidated,
            ErrorKind::BackendError,
        ] {
            assert!(!is_discontinuity(kind), "{kind:?}");
        }
    }

    /// #539: ALSA's own default period on an HDMI PCM was 16384 frames
    /// (0.34 s) against dlisten's 11 ms FIFO: an underrun a second. The
    /// stream asks for the app buffer's chunk as its period instead.
    #[test]
    fn the_period_is_the_chunk_within_the_device_s_range() {
        assert_eq!(period_frames(10_000_000, 48_000, None), 480);
        assert_eq!(period_frames(10_000_000, 96_000, None), 960);
        assert_eq!(period_frames(10_000_000, 44_100, None), 441);
        // Clamped into what the device takes.
        assert_eq!(period_frames(10_000_000, 48_000, Some((1024, 8192))), 1024);
        assert_eq!(period_frames(10_000_000, 48_000, Some((16, 256))), 256);
        assert_eq!(period_frames(10_000_000, 48_000, Some((64, 4096))), 480);
        // Never 0.
        assert_eq!(period_frames(0, 48_000, None), 1);
        // A range that is no range (min over max): ignored, never a panic.
        assert_eq!(period_frames(10_000_000, 48_000, Some((512, 256))), 480);
    }
}
