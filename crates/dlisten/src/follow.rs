// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which output a run plays on, read after read of the output list (dstack
//! #506). Pure: the session reads the devices from cpal and passes their
//! names in; every decision here is tested with made-up lists.
//!
//! A run that names its output (`--output <text>`, [`Want::Named`]) plays
//! on that output only. While no output matches it plays nothing and
//! waits ([`Step::Wait`]); it opens the output when it appears
//! ([`Step::Open`]); it never falls back to another output (on 26.11.2026
//! the headphones of the sound engineer's SOLO listen were pulled out for
//! three minutes, the run fell to the notebook's speakers and stayed there
//! for the rest of the service). A run without `--output` ([`Want::Free`])
//! keeps what it did before: the saved choice or the default at the start,
//! the output playing found again by its endpoint id (else its name), the
//! default when it goes. In both, the output playing that is renamed (in
//! Sound settings: the same endpoint, its id kept) plays on: a named run
//! pinned that endpoint, and a rename is no unplug.

use crate::outputs::{self, Output, Refind};

/// What the run plays on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
    /// `--output <text>`: only an output whose id or name is the text or
    /// holds it (any case, [`matching`]); none other, ever.
    Named(String),
    /// No `--output`: the saved choice or the default at the start, then
    /// the output playing, the default when it goes.
    Free,
}

impl Want {
    /// The want of a run's `--output`.
    pub fn of(output: Option<&str>) -> Want {
        output.map_or(Want::Free, |t| Want::Named(t.to_string()))
    }
}

/// What the session does with a newly read output list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The output playing is still there, at `index`; `reopen` when its
    /// config (rate, channels, format) changed: its stream is opened again.
    Keep { index: usize, reopen: bool },
    /// Play on the output at `index` (it appeared, or it takes over).
    Open(usize),
    /// Play nothing: no output there may play.
    Wait,
}

/// The output to play on at the start, and a note to log: `Some(index)`,
/// or `None` to wait (nothing is there that may play). An error only when
/// a [`Want::Free`] run finds no output at all.
pub fn start(
    list: &[Output],
    want: &Want,
    saved: Option<&str>,
) -> Result<(Option<usize>, Option<String>), String> {
    match want {
        Want::Named(text) => Ok((matching(list, text), None)),
        Want::Free => outputs::choose(list, None, saved, outputs::Fallback::Default)
            .map(|(i, note)| (Some(i), note)),
    }
}

/// The output a [`Want::Named`] run may play on in `list`: by its id, its
/// exact name, then a name or an id that holds the text
/// ([`outputs::matching`], any case).
pub fn matching(list: &[Output], text: &str) -> Option<usize> {
    outputs::matching(list, text)
}

/// The prefix cpal's ALSA host gives an output's id (`alsa:hw:CARD=..`).
const ALSA: &str = "alsa:";

/// Whether `output`, the one playing found again by its id, is still the
/// one `text` names. A Windows endpoint keeps a rename (its id is the
/// endpoint, #543). An ALSA id is a PCM slot, and its name says what it
/// drives now: NVIDIA's HDMI PCMs follow the monitors' ELD (intercom#85,
/// strih-pp: `HDA NVidia, Blackmagic` moves from DEV=7 when an OBS output
/// starts), so such a PCM must still match the text, or [`next`] follows
/// the output that does. A text that is the card's own connector name
/// (`HDMI 2`) pins the slot, as the PCM's id does: kept whatever it drives.
fn still_named(output: &Output, text: &str) -> bool {
    !output.id.as_deref().is_some_and(|id| id.starts_with(ALSA))
        || connector(text)
        || matching(std::slice::from_ref(output), text).is_some()
}

/// Whether an ALSA PCM drives no monitor: its name is the card's own for
/// the connector, no ELD on it. Such a PCM plays into nothing; one that
/// names a monitor drives that screen.
fn no_monitor(output: &Output) -> bool {
    connector(&output.name)
}

/// Whether `name` is the card's own name for a connector, with no monitor
/// named (`HDA NVidia, HDMI 2`, or the bare `HDMI 2`).
fn connector(name: &str) -> bool {
    let tail = name.rsplit(", ").next().unwrap_or(name);
    // In any case, as `matching` reads a pin.
    tail.get(..5)
        .is_some_and(|head| head.eq_ignore_ascii_case("HDMI "))
        .then(|| &tail[5..])
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// What to do with the new list `now`, `playing` the output that plays
/// (the last one played, for a [`Want::Free`] run).
pub fn next(want: &Want, playing: Option<&Output>, now: &[Output]) -> Step {
    if let Want::Named(text) = want {
        // The output playing, while it is listed: by its endpoint id (a
        // rename in Sound settings keeps it), else by its exact name (a run
        // re-named by dtray's menu names it whole, so it still matches).
        // An ALSA PCM that lost the name goes to the output holding it
        // now; while none does it is kept if it drives no monitor (the TV
        // off, one ELD read between two monitors: no gap), never when it
        // drives another screen.
        if let Some(p) = playing
            && let Some(index) = outputs::position_of(p, now)
        {
            if !still_named(&now[index], text) {
                if let Some(other) = matching(now, text) {
                    return Step::Open(other);
                }
                if !no_monitor(&now[index]) {
                    return Step::Wait;
                }
            }
            // A config that cannot be read now (an ALSA PCM held by this
            // stream reads busy, #539) is no other format.
            return Step::Keep {
                index,
                reopen: now[index].config_known() && now[index].config != p.config,
            };
        }
        return matching(now, text).map_or(Step::Wait, Step::Open);
    }
    match playing {
        Some(p) => match outputs::refind(p, now) {
            Refind::Same { index, changed } => Step::Keep {
                index,
                reopen: changed,
            },
            Refind::Default(index) => Step::Open(index),
            Refind::Gone => Step::Wait,
        },
        None if now.is_empty() => Step::Wait,
        None => Step::Open(now.iter().position(|o| o.default).unwrap_or(0)),
    }
}

/// A line the session logs about a missing named output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Warn(String),
    Info(String),
}

/// The log of a named output that is missing: a WARN at once, then a line
/// a minute while it stays missing ([`MissingLog::due`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingLog {
    text: String,
    lines: u64,
}

impl MissingLog {
    /// The log of a wait for the output named `text`.
    pub fn new(text: &str) -> MissingLog {
        MissingLog {
            text: text.to_string(),
            lines: 0,
        }
    }

    /// The line due `missing_s` seconds after the output went missing (the
    /// session asks at each read of the list, every 5 s): the WARN at the
    /// first ask, then one INFO line at each new whole minute (a late ask
    /// gives one line, never one per minute missed).
    pub fn due(&mut self, missing_s: u64) -> Option<Line> {
        let minutes = missing_s / 60;
        if self.lines == 0 {
            self.lines = minutes + 1;
            return Some(Line::Warn(format!(
                "dlisten: no output holding {:?} is there (--output): playing nothing until it \
                 comes, never on another output",
                self.text
            )));
        }
        if minutes < self.lines {
            return None;
        }
        self.lines = minutes + 1;
        Some(Line::Info(format!(
            "dlisten: still waiting for an output holding {:?} (missing {minutes} min): playing \
             nothing",
            self.text
        )))
    }

    /// The line when the output `name` is there again after `missing_s`
    /// seconds.
    pub fn found(&self, name: &str, missing_s: u64) -> String {
        let (m, s) = (missing_s / 60, missing_s % 60);
        let after = if m == 0 {
            format!("{s} s")
        } else {
            format!("{m} min {s} s")
        };
        format!("dlisten: the output {name:?} is there again after {after}: playing on it")
    }
}

/// How long after trouble (a stream error, the pinned output gone) the
/// output list is read at every tick (dstack #598).
pub const QUICK_LOOK_MS: u64 = 30_000;

/// Whether the main thread reads the output list at tick `tick` (dstack
/// #598): every `every` ticks, and at every tick for [`QUICK_LOOK_MS`]
/// after trouble (`trouble_ms`: the time since a stream error or since the
/// pinned output went missing). On 12.12.2026 a 0.11 s Headphones blip on
/// mbc cost 4.85 s of silence: the list was read only every 5 s.
pub fn look_due(tick: u32, every: u32, trouble_ms: Option<u64>) -> bool {
    trouble_ms.is_some_and(|ms| ms < QUICK_LOOK_MS) || tick.is_multiple_of(every)
}

#[cfg(test)]
mod tests;
