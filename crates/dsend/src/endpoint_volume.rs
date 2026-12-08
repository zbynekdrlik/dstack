// SPDX-License-Identifier: MIT OR Apache-2.0

//! The captured output's Windows volume read (dstack #543): thin WASAPI
//! glue, Windows only, run by hand (it needs the output); every decision
//! is [`dsend::volume`]'s, each tested with a fake endpoint.
//!
//! A `dsend-volume` thread per capture opens the output's
//! `IAudioEndpointVolume` by its endpoint id in its own COM apartment
//! (MTA), reads which of the volume and mute are the hardware's once, then
//! the master level (dB, and its slider position for the log) and mute
//! every [`LOOK`] into the [`Gain`] the
//! capture callback reads ([`dsend::volume::Follow`]), and logs what
//! changed. An output whose volume cannot be opened is warned and
//! captured at full level, as before.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use cpal::traits::DeviceTrait;
use dsend::volume::{EndpointVolume, Follow, Gain, Hardware, Level};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    ENDPOINT_HARDWARE_SUPPORT_MUTE, ENDPOINT_HARDWARE_SUPPORT_VOLUME, IMMDeviceEnumerator,
    MMDeviceEnumerator,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::PCWSTR;

/// How often the volume is read.
const LOOK: Duration = Duration::from_millis(50);
/// How long a capture's start waits for the first read (the first packets
/// then carry the output's gain, not full level).
const FIRST_WAIT: Duration = Duration::from_secs(1);

/// An output's `IAudioEndpointVolume`.
struct Wasapi(IAudioEndpointVolume);

impl EndpointVolume for Wasapi {
    fn hardware(&self) -> Result<Hardware, String> {
        // SAFETY: a COM call on an interface this thread's apartment made.
        let mask = unsafe { self.0.QueryHardwareSupport() }
            .map_err(|e| format!("its hardware support: {e}"))?;
        Ok(Hardware {
            volume: mask & ENDPOINT_HARDWARE_SUPPORT_VOLUME != 0,
            mute: mask & ENDPOINT_HARDWARE_SUPPORT_MUTE != 0,
        })
    }

    fn level(&self) -> Result<Level, String> {
        // SAFETY: as above.
        let scalar = unsafe { self.0.GetMasterVolumeLevelScalar() }
            .map_err(|e| format!("its volume: {e}"))?;
        // SAFETY: as above.
        let db = unsafe { self.0.GetMasterVolumeLevel() }
            .map_err(|e| format!("its level in dB: {e}"))?;
        // SAFETY: as above.
        let muted = unsafe { self.0.GetMute() }.map_err(|e| format!("its mute: {e}"))?;
        Ok(Level {
            scalar,
            db,
            muted: muted.as_bool(),
        })
    }
}

/// Opens the endpoint `id`'s volume (COM initialized on this thread).
fn open(id: &str) -> Result<Wasapi, String> {
    let wide: Vec<u16> = id.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: COM calls on this thread's apartment; `wide` is a
    // NUL-terminated string that outlives the call.
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("the device list: {e}"))?;
        let device = devices
            .GetDevice(PCWSTR(wide.as_ptr()))
            .map_err(|e| format!("the output {id}: {e}"))?;
        device
            .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
            .map(Wasapi)
            .map_err(|e| format!("its volume control: {e}"))
    }
}

/// A running read of one output's volume: dropping it tells the thread to
/// end at its next look and never waits for it (a COM call held by a hung
/// driver must not hold dsend's main thread, which drops a capture when it
/// switches or reopens the output). The thread holds only the gain.
pub struct Watch {
    stop: Arc<AtomicBool>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Starts following `device`'s volume into `gain`, its first read done
/// before it returns (up to [`FIRST_WAIT`]). `None` when it cannot be
/// read (warned: the capture keeps full level).
pub fn watch(device: &cpal::Device, gain: &Arc<Gain>) -> Option<Watch> {
    let id = match device.id() {
        Ok(id) => id.id().to_string(),
        Err(e) => {
            tracing::warn!(
                "dsend: the captured output's volume is not followed (no endpoint id: {e})"
            );
            return None;
        }
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (ready, first) = mpsc::channel();
    let thread = {
        let (stop, gain) = (Arc::clone(&stop), Arc::clone(gain));
        std::thread::Builder::new()
            .name("dsend-volume".into())
            .spawn(move || run(&id, &gain, &stop, &ready))
    };
    // The handle is dropped: the thread is detached (see `Watch`).
    if let Err(e) = thread {
        tracing::warn!("dsend: the captured output's volume is not followed (its thread: {e})");
        return None;
    }
    let _ = first.recv_timeout(FIRST_WAIT);
    Some(Watch { stop })
}

/// The thread: COM in, the output's volume opened, read every [`LOOK`]
/// until `stop`; `ready` after the first read (or the failure).
fn run(id: &str, gain: &Gain, stop: &AtomicBool, ready: &mpsc::Sender<()>) {
    // SAFETY: this thread's own COM initialization, undone below.
    let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let opened = open(id).and_then(|ep| Ok((ep.hardware()?, ep)));
    match opened {
        Err(e) => {
            tracing::warn!(
                "dsend: the captured output's volume is not followed ({e}): \
                 Windows' volume and mute are not applied by dsend"
            );
            let _ = ready.send(());
        }
        Ok((hw, ep)) => {
            let mut follow = Follow::new(hw);
            let mut first = true;
            while !stop.load(Ordering::Relaxed) {
                if let Some(note) = follow.look(&ep, gain) {
                    if note.warn {
                        tracing::warn!("dsend: {}", note.text);
                    } else {
                        tracing::info!("dsend: {}", note.text);
                    }
                }
                if std::mem::replace(&mut first, false) {
                    let _ = ready.send(());
                }
                std::thread::sleep(LOOK);
            }
        }
    }
    if joined {
        // SAFETY: paired with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
}
