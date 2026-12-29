// SPDX-License-Identifier: MIT OR Apache-2.0

//! The latency menu (pure, every platform): the values a device offers,
//! as Dante Controller lists them, within the range its ARC settings give
//! ([`dstack::arc::control::Settings`]: `latency_min_ns`,
//! `latency_max_ns`), the configured one checked. The tray menu shows
//! them and writes a choice with [`dstack::arc::control::set_latency`];
//! `dtray --set-latency <device> <ms>` writes the same way from the
//! command line, any value in ms inside that range, not only the menu's
//! (dstack #213: [`ns_of_ms`], [`pick`], [`read_back`]; [`crate::set`]).

use dstack::arc::control::Settings;

/// Dante's latency values, ns: 0.25, 0.5, 1, 2, 5 and 10 ms.
pub const DANTE_NS: [u32; 6] = [
    250_000, 500_000, 1_000_000, 2_000_000, 5_000_000, 10_000_000,
];

/// One value of the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub ns: u32,
    /// As the menu shows it (`0.25 ms`).
    pub label: String,
    /// The device's configured latency.
    pub checked: bool,
}

/// `ns` as the menu shows it: milliseconds, no trailing zeros
/// (`0.25 ms`, `1 ms`).
pub fn label(ns: u32) -> String {
    label_wide(u64::from(ns))
}

/// [`label`] of any `u64` of ns (a value asked past a `u32`).
pub fn label_wide(ns: u64) -> String {
    let whole = ns / 1_000_000;
    let frac = ns % 1_000_000;
    if frac == 0 {
        return format!("{whole} ms");
    }
    let digits = format!("{frac:06}");
    format!("{whole}.{} ms", digits.trim_end_matches('0'))
}

/// The menu of a device with `settings`: each of [`DANTE_NS`] from its
/// minimum to its maximum, both included, and the configured one checked,
/// at its place by size also when it is none of those (#722: a dlink
/// device's is its network latency plus its buffer). None when the device
/// names no range (no value is guessed).
pub fn choices(settings: &Settings) -> Vec<Choice> {
    let (Some(min), Some(max)) = (settings.latency_min_ns, settings.latency_max_ns) else {
        return Vec::new();
    };
    let configured = settings.latency_configured_ns;
    let mut values: Vec<u32> = DANTE_NS
        .into_iter()
        .filter(|&ns| min <= ns && ns <= max)
        .chain(configured)
        .collect();
    values.sort_unstable();
    values.dedup();
    values
        .into_iter()
        .map(|ns| Choice {
            ns,
            label: label(ns),
            checked: configured == Some(ns),
        })
        .collect()
}

/// The latency `ms` names in milliseconds, in ns: ASCII digits, then
/// optionally a point and more digits (`0.333`, `0.333334`, `2`, `1.0`;
/// the menu's labels without " ms" name the same values as the menu). Six
/// decimals are whole ns, the precision [`label`] prints, so a device's
/// own configured latency can be written back exactly (dstack #213); more
/// are rounded half up at the seventh. `None` for anything else (a sign,
/// a space, a unit, `.5`, `1.`) and for a value past a `u64` of ns (one
/// past a `u32` is a value, outside any device's range: [`pick`]).
pub fn ns_of_ms(ms: &str) -> Option<u64> {
    let (whole, frac) = match ms.split_once('.') {
        Some((whole, frac)) => (whole, Some(frac)),
        None => (ms, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole) || !frac.is_none_or(digits) {
        return None;
    }
    let frac = frac.unwrap_or("").as_bytes();
    let digit = |i: usize| frac.get(i).map_or(0, |&b| u64::from(b - b'0'));
    let part: u64 = NS_OF_DECIMAL
        .iter()
        .enumerate()
        .map(|(i, &weight)| digit(i) * weight)
        .sum();
    let round = u64::from(digit(NS_OF_DECIMAL.len()) >= 5);
    whole
        .parse::<u64>()
        .ok()?
        .checked_mul(1_000_000)?
        .checked_add(part + round)
}

/// The ns of a digit at each of the six decimals of a value in ms.
const NS_OF_DECIMAL: [u64; 6] = [100_000, 10_000, 1000, 100, 10, 1];

/// The latency `ms` names ([`ns_of_ms`]) when it lies in the range the
/// device states in `settings` (`latency_min_ns` to `latency_max_ns`, both
/// included: any value there, not only Dante's, dstack #213); the reason
/// otherwise: the device names no range, `ms` is no value, or it is
/// outside the range (the error names the range).
pub fn pick(settings: &Settings, ms: &str) -> Result<u32, String> {
    let (Some(min), Some(max)) = (settings.latency_min_ns, settings.latency_max_ns) else {
        return Err("the device names no latency range; nothing written".to_string());
    };
    let ns = ns_of_ms(ms).ok_or_else(|| {
        format!("{ms} is not a latency in ms (such as 0.5 or 0.333); nothing written")
    })?;
    match u32::try_from(ns) {
        Ok(ns) if (min..=max).contains(&ns) => Ok(ns),
        _ => Err(format!(
            "{} is outside the latency range the device states ({} to {}); nothing written",
            label_wide(ns),
            label(min),
            label(max)
        )),
    }
}

/// The verdict on a write of `asked` from the configured latency the
/// device reads back after it: the line when they are equal, the reason
/// otherwise (a value read back as the menu shows it, or none).
pub fn read_back(asked: u32, read: Option<u32>) -> Result<String, String> {
    match read {
        Some(ns) if ns == asked => Ok(format!(
            "the latency is set to {}; it reads back {}",
            label(asked),
            label(ns)
        )),
        Some(ns) => Err(format!(
            "the latency {} was written, but it reads back {}",
            label(asked),
            label(ns)
        )),
        None => Err(format!(
            "the latency {} was written, but the device reads back no configured latency",
            label(asked)
        )),
    }
}

#[cfg(test)]
mod tests;
