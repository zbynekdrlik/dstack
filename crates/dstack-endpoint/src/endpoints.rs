// SPDX-License-Identifier: MIT OR Apache-2.0

//! The PC's output endpoints through cpal (WASAPI shared on Windows, ALSA
//! on Linux): thin glue, which needs a sound card and so runs by hand,
//! never in CI. dlisten plays on one; dsend captures one's loopback. The
//! choice among them is [`crate::outputs`] (tested).

use cpal::traits::{DeviceTrait, HostTrait};

use crate::outputs::Output;

/// The host's output devices, with their names as the library sees them.
/// An error when the audio system cannot list them.
pub fn outputs() -> Result<(Vec<cpal::Device>, Vec<Output>), String> {
    let host = cpal::default_host();
    // The default by its endpoint id, never `Device == Device`: cpal
    // 0.18.2's WASAPI default device is a handle that follows the default
    // (`DeviceHandle::DefaultOutput`), equal to no listed device, so no
    // output was ever marked default on Windows (dstack #543). Its `id()`
    // resolves the current default endpoint's id.
    let id_of = |d: &cpal::Device| d.id().ok().map(|id| id.to_string());
    // alsa-lib prints every PCM it cannot open while the list probes
    // them (dstack #539): dropped for the read, the default's too,
    // `crate::alsa_quiet`.
    crate::alsa_quiet::quiet(|| {
        let default = host.default_output_device().as_ref().and_then(id_of);
        let devices: Vec<cpal::Device> = host
            .output_devices()
            .map_err(|e| {
                format!(
                    "the audio system ({}) lists no outputs: {e}",
                    host.id().name()
                )
            })?
            .collect();
        let described = describe(&devices, default.as_deref(), id_of);
        Ok((devices, described))
    })
}

/// Each device's name, id, default mark and default config.
fn describe(
    devices: &[cpal::Device],
    default: Option<&str>,
    id_of: impl Fn(&cpal::Device) -> Option<String>,
) -> Vec<Output> {
    devices
        .iter()
        .map(|d| Output {
            name: d
                .description()
                .map_or_else(|e| format!("<unnamed: {e}>"), |n| n.name().to_string()),
            id: id_of(d),
            default: crate::outputs::is_default(id_of(d).as_deref(), default),
            config: d.default_output_config().map_or_else(
                |e| crate::outputs::unknown_config(&e.to_string()),
                |c| {
                    format!(
                        "{} Hz, {} ch, {}",
                        c.sample_rate(),
                        c.channels(),
                        c.sample_format()
                    )
                },
            ),
        })
        .collect()
}

/// The output's default config (its shared mix format: rate, channels,
/// sample format).
pub fn config_of(device: &cpal::Device) -> Result<cpal::SupportedStreamConfig, String> {
    device
        .default_output_config()
        .map_err(|e| format!("the output has no default config: {e}"))
}
