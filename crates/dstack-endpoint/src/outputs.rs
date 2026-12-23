// SPDX-License-Identifier: MIT OR Apache-2.0

//! The output devices as dlisten offers them (dstack #139): the list for
//! `--list-outputs` and the choice for `--output`. Pure: the binary reads
//! the devices from cpal and passes their names in.

use std::time::Duration;

/// One output device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub name: String,
    /// The endpoint's id (cpal's `Device::id`: on Windows the MMDevice id,
    /// which a rename in Sound settings keeps), None when the audio system
    /// cannot tell it.
    pub id: Option<String>,
    /// The system's default output.
    pub default: bool,
    /// Its default config (rate, channels, format), as the line shows it;
    /// [`unknown_config`]'s text when it cannot be read.
    pub config: String,
}

/// How [`Output::config`] starts when the config cannot be read.
const UNKNOWN_CONFIG: &str = "no default config: ";

/// [`Output::config`]'s text for a config that cannot be read (`error`).
pub fn unknown_config(error: &str) -> String {
    format!("{UNKNOWN_CONFIG}{error}")
}

impl Output {
    /// Whether its config was read. An ALSA PCM held by a stream (dlisten's
    /// own) lists busy, its config unread (#539): that is no other format.
    pub fn config_known(&self) -> bool {
        !self.config.starts_with(UNKNOWN_CONFIG)
    }
}

/// The error for a PC with no output device (a CI runner, a server).
pub const NONE: &str = "no audio output device found (none is connected, or the audio \
                        service does not run)";

/// How long the list must stay the same before a start takes another
/// output than the one it would, seconds ([`await_choice`]).
const SETTLED_S: u64 = 10;
/// How long a start waits with outputs listed, settled or not, seconds.
const LISTED_S: u64 = 60;
/// Every how many seconds a wait is logged again.
const LOG_EVERY_S: u64 = 60;

/// What a start picks its output by ([`choose`]).
#[derive(Debug, Clone, Copy)]
pub struct Choice<'a> {
    /// `--output`.
    pub wanted: Option<&'a str>,
    /// The saved choice.
    pub saved: Option<&'a str>,
    pub fallback: Fallback,
}

impl Choice<'_> {
    /// Whether it names an output of its own, not just the system's
    /// default.
    fn named(&self) -> bool {
        self.wanted.is_some() || self.saved.is_some() || self.fallback != Fallback::Default
    }

    /// Whether the output it names is in `list`.
    fn listed(&self, list: &[Output]) -> bool {
        match (self.wanted, self.saved, self.fallback) {
            (Some(text), _, _) => matching(list, text).is_some(),
            (None, Some(name), _) => saved_position(list, name).is_some(),
            (None, None, Fallback::Prefer(part)) => {
                matches!(
                    fall_back(list, Fallback::Prefer(part)),
                    Ok((_, Took::Holding(_)))
                )
            }
            (None, None, Fallback::Default) => false,
        }
    }
}

/// Whether a wait that lasted `waited` seconds is logged now: at its start
/// and once a minute.
fn log_due(waited: u64) -> bool {
    waited.is_multiple_of(LOG_EVERY_S)
}

/// The output list a start picks from (`read`: the devices and the list,
/// `sleep`: the thread's; `app` names the program in the log).
///
/// At logon a program starts before Windows' audio is up: the FOH PC's
/// dsend found no output 7 s after the boot and ended for the day (dstack
/// #661). So an empty list, or an audio system that does not answer, is
/// read again each second, without a limit, as the device's address is
/// (#225). The endpoints then come one by one. The output `choice` names
/// ends the wait at once; without it (gone, or not up yet) the start waits
/// until the same outputs were listed for 10 s (60 s of any outputs at most:
/// one that comes and goes must not hold it), so it does not take the
/// speakers a moment before its own output appears. A choice of the
/// system's default takes the first list that is not empty, and after an
/// empty one a list settled the same way.
pub fn await_choice<D>(
    app: &str,
    choice: &Choice<'_>,
    mut read: impl FnMut() -> Result<(D, Vec<Output>), String>,
    mut sleep: impl FnMut(Duration),
) -> (D, Vec<Output>) {
    // The names and ids alone: a format that reads differently each time
    // is no other list.
    let mut last: Vec<(String, Option<String>)> = Vec::new();
    let mut waited = 0;
    let mut settled = 0;
    let mut listed_for = 0;
    let mut empty_for = 0;
    loop {
        let why = match read() {
            Ok((devices, list)) if !list.is_empty() => {
                if choice.listed(&list) || (waited == 0 && !choice.named()) {
                    return (devices, list);
                }
                let now: Vec<_> = list
                    .iter()
                    .map(|o| (o.name.clone(), o.id.clone()))
                    .collect();
                if now == last {
                    settled += 1;
                } else {
                    settled = 0;
                }
                if settled == SETTLED_S || listed_for == LISTED_S {
                    return (devices, list);
                }
                if log_due(listed_for) {
                    tracing::info!(
                        waited_s = waited,
                        outputs = now.len(),
                        "{app}: the outputs are coming up: waiting for its own, at most until they stay the same for {SETTLED_S} s or {LISTED_S} s in all"
                    );
                }
                last = now;
                listed_for += 1;
                None
            }
            Ok(_) => Some(NONE.to_string()),
            Err(e) => Some(e),
        };
        if let Some(why) = why {
            last.clear();
            if log_due(empty_for) {
                tracing::warn!(
                    waited_s = waited,
                    "{app}: {why}: waiting for one (looked up every second, no time limit)"
                );
            }
            empty_for += 1;
        }
        sleep(Duration::from_secs(1));
        waited += 1;
    }
}

/// `--list-outputs`' text: one line per output, `*` before the default.
/// An error when there is none.
pub fn list_text(outputs: &[Output]) -> Result<String, String> {
    if outputs.is_empty() {
        return Err(NONE.to_string());
    }
    Ok(outputs
        .iter()
        .map(|o| {
            let mark = if o.default { '*' } else { ' ' };
            // The id tells apart outputs of one name: ALSA lists each PCM
            // of a card under the card's description (#539).
            match &o.id {
                Some(id) => format!("{mark} {} ({}) id={id}", o.name, o.config),
                None => format!("{mark} {} ({})", o.name, o.config),
            }
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Whether a listed output is the system's default, by its endpoint id
/// (`id`) against the default's (`default`): both read and equal. Two
/// unreadable ids are no default (dstack #543: compared as devices, cpal
/// 0.18's WASAPI default never matched a listed output).
pub fn is_default(id: Option<&str>, default: Option<&str>) -> bool {
    matches!((id, default), (Some(a), Some(b)) if a == b)
}

/// The output a text names (`--output`), any case: the first whose id is
/// the text (with or without its host part: `hw:CARD=PCH,DEV=7` is
/// `alsa:hw:CARD=PCH,DEV=7`), else whose name is the text, else whose name
/// holds it, else whose id holds it (`plughw:CARD=HID` names the card's
/// `plughw:CARD=HID,DEV=0`). ALSA lists every PCM of a card under one
/// name; only the id tells them apart (#539).
pub fn matching(outputs: &[Output], text: &str) -> Option<usize> {
    // An id is the text (or its part after the host): exactly first (ids
    // that differ only in case are two outputs), then in any case.
    let id_is = |id: &str, text: &str| {
        id == text || id.split_once(':').is_some_and(|(_, device)| device == text)
    };
    let exact = outputs
        .iter()
        .position(|o| o.id.as_deref().is_some_and(|id| id_is(id, text)));
    let text = text.to_lowercase();
    let id_of = |o: &Output| o.id.as_deref().map(str::to_lowercase);
    exact
        .or_else(|| {
            outputs
                .iter()
                .position(|o| id_of(o).is_some_and(|id| id_is(&id, &text)))
        })
        .or_else(|| outputs.iter().position(|o| o.name.to_lowercase() == text))
        .or_else(|| {
            outputs
                .iter()
                .position(|o| o.name.to_lowercase().contains(&text))
        })
        .or_else(|| {
            outputs
                .iter()
                .position(|o| id_of(o).is_some_and(|id| id.contains(&text)))
        })
}

/// Whether another output in `outputs` carries output `index`'s name, in
/// any case (as [`matching`] compares names).
fn repeated(outputs: &[Output], index: usize) -> bool {
    let name = outputs[index].name.to_lowercase();
    outputs
        .iter()
        .enumerate()
        .any(|(i, o)| i != index && o.name.to_lowercase() == name)
}

/// Each output's label, the name a list shows and a choice is saved and
/// asked by (dtray's menu, the contract API): its name, or its name and
/// `[id]` when another output carries the same name (ALSA lists every PCM
/// of a card under one name, #539; Windows endpoints keep their names).
pub fn labels(outputs: &[Output]) -> Vec<String> {
    (0..outputs.len())
        .map(|i| match &outputs[i].id {
            Some(id) if repeated(outputs, i) => format!("{} [{id}]", outputs[i].name),
            _ => outputs[i].name.clone(),
        })
        .collect()
}

/// The text a run pins output `index` by (dtray's choice in a named run):
/// its name when [`matching`] takes that name back to it, else its id when
/// that does (a repeated name, or a name another output's id equals); else
/// `None` (a repeated name with no id, or a name no text takes back to
/// this output): a pin always matches its own output, and a choice with no
/// pin is refused rather than pinned to another.
pub fn pin_of(outputs: &[Output], index: usize) -> Option<String> {
    let back = |text: &String| matching(outputs, text) == Some(index);
    let name = (!repeated(outputs, index)).then(|| outputs[index].name.clone());
    name.filter(back)
        .or_else(|| outputs[index].id.clone().filter(back))
}

/// The output a saved choice names: its label ([`labels`]), else the
/// whole label `<name> [<id>]` of an output whose name no longer repeats,
/// else its name in any case (saved before labels); each only when it
/// names one output alone.
fn saved_position(outputs: &[Output], saved: &str) -> Option<usize> {
    let labels = labels(outputs);
    let by_label = |i: &usize| labels[*i] == saved;
    // The whole label of an output whose name no longer repeats (never a
    // tail of the saved text: an id may end another id).
    let by_id = |i: &usize| {
        outputs[*i]
            .id
            .as_deref()
            .is_some_and(|id| saved == format!("{} [{id}]", outputs[*i].name))
    };
    let by_name = |i: &usize| outputs[*i].name.to_lowercase() == saved.to_lowercase();
    only(outputs.len(), by_label)
        .or_else(|| only(outputs.len(), by_id))
        .or_else(|| only(outputs.len(), by_name))
}

/// The one index below `n` that `hit` holds for; `None` for none or
/// several. A saved text must name one output alone: two outputs of one
/// name with no id share a label, and a plain name that now repeats
/// names neither.
fn only(n: usize, hit: impl Fn(&usize) -> bool) -> Option<usize> {
    let mut hits = (0..n).filter(hit);
    let first = hits.next()?;
    hits.next().is_none().then_some(first)
}

/// The output to play on: the one `wanted` names ([`matching`]), else (no
/// `wanted`) the default one. An error names what is missing.
pub fn pick(outputs: &[Output], wanted: Option<&str>) -> Result<usize, String> {
    if outputs.is_empty() {
        return Err(NONE.to_string());
    }
    match wanted {
        Some(w) => matching(outputs, w).ok_or_else(|| {
            format!(
                "no output's name holds {:?} (see --list-outputs)",
                w.to_lowercase()
            )
        }),
        None => outputs
            .iter()
            .position(|o| o.default)
            .ok_or_else(|| "no default output (name one with --output)".to_string()),
    }
}

/// The output a binary takes when neither `--output` nor a saved choice
/// names one ([`choose`]). Each binary states its own: dlisten plays where
/// Windows plays ([`Fallback::Default`]), dsend captures its own output
/// ([`DSEND`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// The system's default output.
    Default,
    /// The first output whose name holds this (any case), else the
    /// system's default.
    Prefer(&'static str),
}

/// dsend's fallback: its own render endpoint (`drivers/dsend-audio`, dstack
/// #184), which Windows lists as "Speakers (dsend)", over the default, so
/// dsend never captures the PC's real speakers while its own output exists.
pub const DSEND: Fallback = Fallback::Prefer("dsend");

/// Which output [`fall_back`] took.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Took {
    /// The first whose name holds [`Fallback::Prefer`]'s text.
    Holding(String),
    /// The system's default.
    Default,
    /// The first listed: no output is marked as the default (#543: on
    /// Windows cpal 0.18 marked none, and the start exited).
    First,
}

impl Took {
    /// How a note names it.
    fn text(&self) -> String {
        match self {
            Took::Holding(part) => format!("the output holding {part:?}"),
            Took::Default => "the default".to_string(),
            Took::First => {
                "the first listed (no output is marked as the system's default)".to_string()
            }
        }
    }
}

/// The output [`Fallback`] gives, and which it took: the default, else
/// (none marked) the first listed. An error only when nothing is listed.
fn fall_back(outputs: &[Output], fallback: Fallback) -> Result<(usize, Took), String> {
    if outputs.is_empty() {
        return Err(NONE.to_string());
    }
    if let Fallback::Prefer(part) = fallback {
        let part = part.to_lowercase();
        if let Some(i) = outputs
            .iter()
            .position(|o| o.name.to_lowercase().contains(&part))
        {
            return Ok((i, Took::Holding(part)));
        }
    }
    Ok(match outputs.iter().position(|o| o.default) {
        Some(i) => (i, Took::Default),
        None => (0, Took::First),
    })
}

/// The output to play on at the start: `--output` (`wanted`) first, then
/// the one the tray's menu saved (`saved`: its label, the id in it, or its
/// exact name), then the
/// binary's [`Fallback`]. A saved output that is gone falls back to the
/// same, and a fallback with no default output marked takes the first
/// listed; both with the note to log (WARN) as the second value.
pub fn choose(
    outputs: &[Output],
    wanted: Option<&str>,
    saved: Option<&str>,
    fallback: Fallback,
) -> Result<(usize, Option<String>), String> {
    if wanted.is_some() {
        return pick(outputs, wanted).map(|i| (i, None));
    }
    let Some(name) = saved else {
        return fall_back(outputs, fallback).map(|(i, took)| {
            let note = (took == Took::First).then(|| {
                format!(
                    "no output is marked as the system's default: taking the first listed, {:?}",
                    outputs[i].name
                )
            });
            (i, note)
        });
    };
    match saved_position(outputs, name) {
        Some(i) => Ok((i, None)),
        None => fall_back(outputs, fallback).map(|(i, took)| {
            let note = format!(
                "the saved output {name:?} is not there: playing on {}, {:?}",
                took.text(),
                outputs[i].name
            );
            (i, Some(note))
        }),
    }
}

/// Where the output in use is found in a newly read list ([`refind`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refind {
    /// Still there, at `index`; `changed` when its config (rate, channels,
    /// format) is not what it was: its stream must be opened again.
    Same { index: usize, changed: bool },
    /// Gone: the default output (the first when none is the default), at
    /// this index, takes over.
    Default(usize),
    /// Gone, and the list is empty.
    Gone,
}

/// Where the output `old` is in the new list `now`: by its endpoint id
/// when it has one (a rename in Sound settings keeps the id), else by its
/// exact name. The name decides only among outputs whose id is unknown
/// (the audio system could not tell it this time) or when `old` has none:
/// an output listed with another id is another endpoint, even when it
/// carries the old name.
pub fn position_of(old: &Output, now: &[Output]) -> Option<usize> {
    let Some(id) = &old.id else {
        return now.iter().position(|o| o.name == old.name);
    };
    now.iter()
        .position(|o| o.id.as_ref() == Some(id))
        .or_else(|| {
            now.iter()
                .position(|o| o.id.is_none() && o.name == old.name)
        })
}

/// The output `old` in the new list `now`: by its endpoint id (else its
/// exact name, [`position_of`]), else the default, else the first
/// ([`Refind`]).
pub fn refind(old: &Output, now: &[Output]) -> Refind {
    match position_of(old, now) {
        Some(index) => Refind::Same {
            index,
            changed: now[index].config_known() && now[index].config != old.config,
        },
        None if now.is_empty() => Refind::Gone,
        None => Refind::Default(now.iter().position(|o| o.default).unwrap_or(0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_output_in_use_is_found_again_by_name_or_falls_back_to_the_default() {
        let list = outputs();
        let phones = list[2].clone();
        // Moved in the list: found by name, unchanged.
        let moved = vec![list[2].clone(), list[1].clone()];
        assert_eq!(
            refind(&phones, &moved),
            Refind::Same {
                index: 0,
                changed: false
            }
        );
        // Its config changed (another mix format): to be opened again.
        let mut other = list.clone();
        other[2].config = "44100 Hz, 2 ch, f32".into();
        assert_eq!(
            refind(&phones, &other),
            Refind::Same {
                index: 2,
                changed: true
            }
        );
        // Unplugged: the default takes over.
        assert_eq!(refind(&phones, &list[..2]), Refind::Default(1));
        // No default: the first. Nothing at all: gone.
        let mut none = list[..2].to_vec();
        none[1].default = false;
        assert_eq!(refind(&phones, &none), Refind::Default(0));
        assert_eq!(refind(&phones, &[]), Refind::Gone);
    }

    /// marek-nb, 9.12.2026: the captured output renamed in Sound settings
    /// ("Dante (dsend)" to "Speakers (dsend)", the same endpoint) was taken
    /// for gone, and dsend captured the default (the speakers) instead.
    #[test]
    fn a_renamed_output_is_the_same_output_by_its_id() {
        let list = outputs();
        let phones = list[2].clone();
        let mut renamed = list.clone();
        renamed[2].name = "Kopfhörer".into();
        assert_eq!(
            refind(&phones, &renamed),
            Refind::Same {
                index: 2,
                changed: false
            }
        );
        // Another endpoint took the old name: the id decides, never the name.
        let mut swapped = renamed.clone();
        swapped[0].name = phones.name.clone();
        assert_eq!(
            refind(&phones, &swapped),
            Refind::Same {
                index: 2,
                changed: false
            }
        );
        // No id on either side (the audio system could not tell it): by name.
        let mut anonymous = phones.clone();
        anonymous.id = None;
        assert_eq!(
            refind(&anonymous, &list),
            Refind::Same {
                index: 2,
                changed: false
            }
        );
        assert_eq!(position_of(&anonymous, &renamed), None);
        // Its own id unread this time, the others read: by its name still.
        let mut unread = list.clone();
        unread[2].id = None;
        assert_eq!(position_of(&phones, &unread), Some(2));
        // No id read at all: by name.
        let blind: Vec<Output> = list
            .iter()
            .map(|o| Output {
                id: None,
                ..o.clone()
            })
            .collect();
        assert_eq!(position_of(&phones, &blind), Some(2));
        // A true swap of two names: each endpoint is found by its id.
        let mut swap = list.clone();
        swap[0].name = list[2].name.clone();
        swap[2].name = list[0].name.clone();
        assert_eq!(position_of(&phones, &swap), Some(2));
        assert_eq!(position_of(&list[0], &swap), Some(0));
        // Gone, its name now on another endpoint (another id): not that one.
        let mut taken = list[..2].to_vec();
        taken[0].name = phones.name.clone();
        assert_eq!(position_of(&phones, &taken), None);
        assert_eq!(refind(&phones, &taken), Refind::Default(1));
    }

    fn outputs() -> Vec<Output> {
        let o = |name: &str, default| Output {
            name: name.into(),
            id: Some(format!("{{0.0.0.00000000}}.{{{name}}}")),
            default,
            config: "48000 Hz, 2 ch, f32".into(),
        };
        vec![
            o("Speakers (Realtek)", false),
            o("HDMI Monitor", true),
            o("Headphones", false),
        ]
    }

    #[test]
    fn no_output_is_a_clear_error_never_a_panic() {
        assert_eq!(list_text(&[]), Err(NONE.to_string()));
        assert_eq!(pick(&[], None), Err(NONE.to_string()));
        assert_eq!(pick(&[], Some("x")), Err(NONE.to_string()));
        assert!(NONE.starts_with("no audio output device found"));
    }

    /// #543 (a far notebook, 8.12.2026): with no output marked default (cpal
    /// 0.18's WASAPI equality never matched the default handle), a start
    /// with no name took nothing and exited. It takes the first listed
    /// output (cpal lists active endpoints only) and says so.
    #[test]
    fn with_no_default_the_first_output_is_taken_with_a_note() {
        let mut none = outputs();
        none[1].default = false;
        let note = Some(
            "no output is marked as the system's default: taking the first listed, \
             \"Speakers (Realtek)\""
                .to_string(),
        );
        assert_eq!(
            choose(&none, None, None, Fallback::Default),
            Ok((0, note.clone()))
        );
        // dsend's fallback with no dsend output: the same.
        assert_eq!(choose(&none, None, None, DSEND), Ok((0, note)));
        // A saved output that is gone: the note says both.
        assert_eq!(
            choose(&none, None, Some("USB DAC"), Fallback::Default),
            Ok((
                0,
                Some(
                    "the saved output \"USB DAC\" is not there: playing on the first listed \
                     (no output is marked as the system's default), \"Speakers (Realtek)\""
                        .to_string()
                )
            ))
        );
        // A default there: no note, as before.
        assert_eq!(
            choose(&outputs(), None, None, Fallback::Default),
            Ok((1, None))
        );
        // Nothing listed: still the error.
        assert_eq!(
            choose(&[], None, None, Fallback::Default),
            Err(NONE.to_string())
        );
    }

    #[test]
    fn the_default_is_the_output_whose_id_is_the_default_s() {
        let id = "wasapi:{0.0.0.00000000}.{a}";
        assert!(is_default(Some(id), Some(id)));
        assert!(!is_default(Some(id), Some("wasapi:{0.0.0.00000000}.{b}")));
        // An id that cannot be read is never the default, on either side,
        // nor are two unread ones.
        assert!(!is_default(None, Some(id)));
        assert!(!is_default(Some(id), None));
        assert!(!is_default(None, None));
    }

    #[test]
    fn the_list_marks_the_default() {
        assert_eq!(
            list_text(&outputs()).unwrap(),
            "  Speakers (Realtek) (48000 Hz, 2 ch, f32) id={0.0.0.00000000}.{Speakers (Realtek)}\n\
             * HDMI Monitor (48000 Hz, 2 ch, f32) id={0.0.0.00000000}.{HDMI Monitor}\n  \
             Headphones (48000 Hz, 2 ch, f32) id={0.0.0.00000000}.{Headphones}"
        );
        // An output whose id cannot be read: no id part.
        let mut blind = outputs();
        blind[0].id = None;
        assert!(
            list_text(&blind)
                .unwrap()
                .starts_with("  Speakers (Realtek) (48000 Hz, 2 ch, f32)\n")
        );
    }

    /// mediabox-besiedka-snv, 15.12.2026 (#539): cpal 0.18 lists each ALSA
    /// PCM of a card under the card's description, so "HDA Intel PCH, HDMI
    /// 1" was there six times (hw, plughw, hdmi, dmix ...) and `--output`
    /// could not tell them apart. The PCM id does.
    fn alsa() -> Vec<Output> {
        let o = |name: &str, id: &str, config: &str| Output {
            name: name.into(),
            id: Some(format!("alsa:{id}")),
            default: false,
            config: config.into(),
        };
        let busy = "no default config: The requested device is temporarily busy.";
        vec![
            o("Discard all samples", "null", "48000 Hz, 2 ch, f32"),
            o("HDA Intel PCH, BenQ GL2480", "hdmi:CARD=PCH,DEV=0", busy),
            o(
                "HDA Intel PCH, HDMI 1",
                "hdmi:CARD=PCH,DEV=1",
                "48000 Hz, 2 ch, i32",
            ),
            o(
                "HDA Intel PCH, HDMI 1",
                "hw:CARD=PCH,DEV=7",
                "48000 Hz, 2 ch, i32",
            ),
            o(
                "HDA Intel PCH, HDMI 1",
                "plughw:CARD=PCH,DEV=7",
                "48000 Hz, 2 ch, f32",
            ),
            o(
                "USB Audio and HID, USB Audio",
                "plughw:CARD=HID,DEV=0",
                "48000 Hz, 2 ch, i16",
            ),
        ]
    }

    #[test]
    fn an_alsa_output_is_matched_by_its_pcm_id_first() {
        let list = alsa();
        // The PCM id, with or without the host part, in any case.
        assert_eq!(matching(&list, "hw:CARD=PCH,DEV=7"), Some(3));
        assert_eq!(matching(&list, "alsa:hw:CARD=PCH,DEV=7"), Some(3));
        assert_eq!(matching(&list, "PLUGHW:card=pch,dev=7"), Some(4));
        // A name still matches as before: exact, then held.
        assert_eq!(matching(&list, "hda intel pch, hdmi 1"), Some(2));
        assert_eq!(matching(&list, "HDMI 1"), Some(2));
        // The stable card name the doc gives: an id that holds it.
        assert_eq!(matching(&list, "plughw:CARD=HID"), Some(5));
        assert_eq!(matching(&list, "nothing like it"), None);
        // `pick` (`--output` at a start) follows the same order.
        assert_eq!(pick(&list, Some("hw:CARD=PCH,DEV=7")), Ok(3));
        assert_eq!(pick(&list, Some("plughw:CARD=HID")), Ok(5));
    }

    /// #539: dtray's list, the contract API's outputs and a saved choice
    /// name an output by its label: its name when no other output carries
    /// it (every Windows endpoint), else its name and id, so the six "HDA
    /// Intel PCH, HDMI 1" PCMs are six choices, not one.
    #[test]
    fn a_repeated_name_is_told_apart_by_its_id_in_the_labels() {
        let list = alsa();
        assert_eq!(
            labels(&list),
            vec![
                "Discard all samples".to_string(),
                "HDA Intel PCH, BenQ GL2480".into(),
                "HDA Intel PCH, HDMI 1 [alsa:hdmi:CARD=PCH,DEV=1]".into(),
                "HDA Intel PCH, HDMI 1 [alsa:hw:CARD=PCH,DEV=7]".into(),
                "HDA Intel PCH, HDMI 1 [alsa:plughw:CARD=PCH,DEV=7]".into(),
                "USB Audio and HID, USB Audio".into(),
            ]
        );
        // Unique names (Windows): the labels are the names.
        let win = outputs();
        assert_eq!(
            labels(&win),
            win.iter().map(|o| o.name.clone()).collect::<Vec<_>>()
        );
        // A pin names a repeated name's output by its id, a unique one by
        // its name; either matches back to it.
        assert_eq!(
            pin_of(&list, 4).as_deref(),
            Some("alsa:plughw:CARD=PCH,DEV=7")
        );
        assert_eq!(
            pin_of(&list, 5).as_deref(),
            Some("USB Audio and HID, USB Audio")
        );
        for i in 0..list.len() {
            let pin = pin_of(&list, i).unwrap();
            assert_eq!(matching(&list, &pin), Some(i), "{i}");
        }
        // A repeated name with no id read: the label is the name alone, and
        // there is no pin (the name would match another output first).
        let mut blind = list.clone();
        blind[3].id = None;
        assert_eq!(labels(&blind)[3], "HDA Intel PCH, HDMI 1");
        assert_eq!(pin_of(&blind, 3), None);
        // A saved choice is a label: found again by it.
        assert_eq!(
            choose(
                &list,
                None,
                Some("HDA Intel PCH, HDMI 1 [alsa:plughw:CARD=PCH,DEV=7]"),
                Fallback::Default
            ),
            Ok((4, None))
        );
    }

    /// Names that differ only in case are one name to `matching`, so they
    /// are one name to the labels and the pin too (the second review of
    /// #605).
    #[test]
    fn names_that_differ_in_case_are_told_apart_by_id() {
        let o = |name: &str, id: &str| Output {
            name: name.into(),
            id: Some(id.into()),
            default: false,
            config: "48000 Hz, 2 ch, f32".into(),
        };
        let list = vec![o("USB DAC", "a"), o("usb dac", "b")];
        assert_eq!(pin_of(&list, 1).as_deref(), Some("b"));
        assert_eq!(matching(&list, &pin_of(&list, 1).unwrap()), Some(1));
        assert_eq!(
            labels(&list),
            vec!["USB DAC [a]".to_string(), "usb dac [b]".into()]
        );
    }

    /// The third review of #605: a pin always matches its own output back,
    /// a saved label never picks an output by a tail of its id alone, and
    /// a saved plain name is found in any case.
    #[test]
    fn pins_and_saved_choices_never_land_on_another_output() {
        let o = |name: &str, id: &str| Output {
            name: name.into(),
            id: Some(id.into()),
            default: false,
            config: "48000 Hz, 2 ch, f32".into(),
        };
        // A unique name equal to another output's id: the id step of
        // `matching` would take the other one, so the pin is the id.
        let list = vec![o("Out", "alsa:default"), o("default", "alsa:hw:1")];
        for i in 0..list.len() {
            let pin = pin_of(&list, i).unwrap();
            assert_eq!(matching(&list, &pin), Some(i), "{pin}");
        }
        // A saved label whose output is gone, another output's id its tail.
        let left = vec![o("Card", "x")];
        assert!(
            choose(&left, None, Some("Card [a [x]"), Fallback::Default)
                .unwrap()
                .1
                .is_some()
        );
        // A saved plain name in another case: found.
        let dac = vec![o("Speakers", "s"), o("USB DAC", "d")];
        assert_eq!(
            choose(&dac, None, Some("usb dac"), Fallback::Default),
            Ok((1, None))
        );
    }

    /// The last review of #605: ids that differ only in case are two
    /// outputs; an exact id wins over a case-insensitive one, so each
    /// pins.
    #[test]
    fn ids_that_differ_in_case_each_pin() {
        let o = |id: &str| Output {
            name: "HDA".into(),
            id: Some(id.into()),
            default: false,
            config: "48000 Hz, 2 ch, f32".into(),
        };
        let list = vec![o("alsa:HW:1"), o("alsa:hw:1")];
        for i in 0..list.len() {
            let pin = pin_of(&list, i).unwrap();
            assert_eq!(matching(&list, &pin), Some(i), "{pin}");
        }
        // Any case still finds an id when no exact one is there.
        assert_eq!(matching(&list[1..], "ALSA:HW:1"), Some(0));
    }

    /// A saved choice survives a list that changed shape: an older run's
    /// plain name (saved before labels) and a label whose name no longer
    /// repeats are still found, before any fallback (#539 review).
    #[test]
    fn a_saved_choice_is_found_by_label_then_id_then_name() {
        let list = alsa();
        // An older run saved a plain name that now repeats: no output is
        // surely it, so the fallback with its note (never the first of the
        // name in silence; the second review of #605).
        let plain = choose(
            &list,
            None,
            Some("HDA Intel PCH, HDMI 1"),
            Fallback::Default,
        );
        assert!(plain.unwrap().1.is_some());
        // A plain name that is unique: found.
        assert_eq!(
            choose(
                &list,
                None,
                Some("USB Audio and HID, USB Audio"),
                Fallback::Default
            ),
            Ok((5, None))
        );
        // Two outputs of one name, no id: one label for both, so neither is
        // surely the saved one.
        let mut twins = vec![list[2].clone(), list[3].clone()];
        twins[0].id = None;
        twins[1].id = None;
        let twin = choose(
            &twins,
            None,
            Some("HDA Intel PCH, HDMI 1"),
            Fallback::Default,
        );
        assert!(twin.unwrap().1.is_some());
        // An id holding " [" still parses out of its label.
        let mut odd = list.clone();
        odd[4].id = Some("alsa:odd [x".into());
        let label = labels(&odd)[4].clone();
        assert_eq!(label, "HDA Intel PCH, HDMI 1 [alsa:odd [x]");
        let one = vec![odd[0].clone(), odd[4].clone()];
        assert_eq!(
            choose(&one, None, Some(&label), Fallback::Default),
            Ok((1, None))
        );
        // Saved as a label, the list now holds one PCM of that name: by
        // the id in the label.
        let one = vec![list[0].clone(), list[4].clone()];
        assert_eq!(labels(&one)[1], "HDA Intel PCH, HDMI 1");
        assert_eq!(
            choose(
                &one,
                None,
                Some("HDA Intel PCH, HDMI 1 [alsa:plughw:CARD=PCH,DEV=7]"),
                Fallback::Default
            ),
            Ok((1, None))
        );
        // A label whose output is gone: the fallback with its note.
        let gone = vec![list[0].clone(), list[2].clone()];
        assert!(
            choose(
                &gone,
                None,
                Some("HDA Intel PCH, HDMI 1 [alsa:plughw:CARD=PCH,DEV=7]"),
                Fallback::Default
            )
            .unwrap()
            .1
            .is_some()
        );
    }

    /// #539: while dlisten plays on an ALSA PCM, the next list read shows
    /// that PCM busy (its config cannot be read), and the run took it for
    /// a format change: it reopened every 5 s and failed on its own hold.
    #[test]
    fn an_unreadable_config_is_no_config_change() {
        let list = alsa();
        let playing = list[3].clone();
        assert!(playing.config_known());
        assert!(!list[1].config_known());
        let mut now = list.clone();
        now[3].config = "no default config: The requested device is temporarily busy.".into();
        assert_eq!(
            refind(&playing, &now),
            Refind::Same {
                index: 3,
                changed: false
            }
        );
        // A readable, other config still reopens.
        now[3].config = "44100 Hz, 2 ch, i32".into();
        assert_eq!(
            refind(&playing, &now),
            Refind::Same {
                index: 3,
                changed: true
            }
        );
        // The text endpoints writes for an unreadable config is the one
        // `config_known` tells.
        assert!(
            !Output {
                config: unknown_config("x"),
                ..playing
            }
            .config_known()
        );
    }

    #[test]
    fn an_output_is_picked_by_part_of_its_name_in_any_case() {
        assert_eq!(pick(&outputs(), Some("realtek")), Ok(0));
        assert_eq!(pick(&outputs(), Some("PHONES")), Ok(2));
        assert_eq!(
            pick(&outputs(), Some("o")),
            Ok(1),
            "the first that holds it"
        );
        assert_eq!(
            pick(&outputs(), Some("USB")),
            Err("no output's name holds \"usb\" (see --list-outputs)".into())
        );
    }

    #[test]
    fn the_command_line_wins_over_the_saved_output() {
        assert_eq!(
            choose(
                &outputs(),
                Some("phones"),
                Some("HDMI Monitor"),
                Fallback::Default
            ),
            Ok((2, None))
        );
        assert!(
            choose(
                &outputs(),
                Some("USB"),
                Some("HDMI Monitor"),
                Fallback::Default
            )
            .is_err()
        );
    }

    #[test]
    fn the_saved_output_is_found_by_its_exact_name() {
        assert_eq!(
            choose(&outputs(), None, Some("Headphones"), Fallback::Default),
            Ok((2, None))
        );
        assert_eq!(
            choose(&outputs(), None, None, Fallback::Default),
            Ok((1, None))
        );
    }

    #[test]
    fn a_saved_output_that_is_gone_falls_back_to_the_default_with_a_note() {
        assert_eq!(
            choose(&outputs(), None, Some("USB DAC"), Fallback::Default),
            Ok((
                1,
                Some(
                    "the saved output \"USB DAC\" is not there: playing on the default, \
                     \"HDMI Monitor\""
                        .into()
                )
            ))
        );
        // Not by part of its name: the saved name is the whole name.
        assert_eq!(
            choose(&outputs(), None, Some("Head"), Fallback::Default)
                .unwrap()
                .0,
            1
        );
        assert_eq!(
            choose(&[], None, Some("x"), Fallback::Default),
            Err(NONE.to_string())
        );
    }

    #[test]
    fn without_a_name_the_default_is_picked() {
        assert_eq!(pick(&outputs(), None), Ok(1));
        let mut none = outputs();
        none[1].default = false;
        assert_eq!(
            pick(&none, None),
            Err("no default output (name one with --output)".into())
        );
    }

    /// The list with dsend's own output (drivers/dsend-audio) last, not the
    /// default: Windows still plays on the HDMI monitor.
    fn with_dsend() -> Vec<Output> {
        let mut list = outputs();
        list.push(Output {
            name: "Speakers (DSEND)".into(),
            id: None,
            default: false,
            config: "48000 Hz, 2 ch, f32".into(),
        });
        list
    }

    #[test]
    fn dsend_takes_its_own_output_over_the_default_unless_one_is_named() {
        // Nothing named or saved: its own output (any case), not the default.
        assert_eq!(choose(&with_dsend(), None, None, DSEND), Ok((3, None)));
        // --output and the saved choice still win.
        assert_eq!(
            choose(&with_dsend(), Some("phones"), None, DSEND),
            Ok((2, None))
        );
        assert_eq!(
            choose(&with_dsend(), None, Some("HDMI Monitor"), DSEND),
            Ok((1, None))
        );
        // A saved output that is gone falls back to dsend's own output too.
        assert_eq!(
            choose(&with_dsend(), None, Some("USB DAC"), DSEND),
            Ok((
                3,
                Some(
                    "the saved output \"USB DAC\" is not there: playing on the output \
                     holding \"dsend\", \"Speakers (DSEND)\""
                        .into()
                )
            ))
        );
    }

    #[test]
    fn without_its_own_output_dsend_takes_the_default() {
        assert_eq!(choose(&outputs(), None, None, DSEND), Ok((1, None)));
        assert_eq!(
            choose(&outputs(), None, Some("USB DAC"), DSEND)
                .unwrap()
                .1
                .unwrap(),
            "the saved output \"USB DAC\" is not there: playing on the default, \
             \"HDMI Monitor\""
        );
        assert_eq!(choose(&[], None, None, DSEND), Err(NONE.to_string()));
    }

    #[test]
    fn dlisten_never_takes_the_dsend_output_by_default() {
        // dlisten's fallback is the system default, even when the dsend
        // output exists (it would play into nothing).
        assert_eq!(
            choose(&with_dsend(), None, None, Fallback::Default),
            Ok((1, None))
        );
        assert_eq!(
            choose(&with_dsend(), None, Some("USB DAC"), Fallback::Default)
                .unwrap()
                .0,
            1
        );
    }

    /// A choice without `--output`.
    fn choice(saved: Option<&'static str>, fallback: Fallback) -> Choice<'static> {
        Choice {
            wanted: None,
            saved,
            fallback,
        }
    }

    /// [`await_choice`] over reads of the output list one after another
    /// (the last one repeats): the read it ended at (from 0) and its list.
    fn awaited(choice: &Choice<'_>, reads: &[Result<Vec<Output>, String>]) -> (u64, Vec<Output>) {
        let (mut at, mut slept) = (0, 0);
        let (read, list) = await_choice(
            "test",
            choice,
            || {
                let read = reads[at.min(reads.len() - 1)].clone();
                at += 1;
                read.map(|list| (at as u64 - 1, list))
            },
            |d| {
                slept += d.as_secs();
                assert!(slept < 1000, "it never ends");
            },
        );
        assert_eq!(read, slept, "one second a read");
        (read, list)
    }

    const PLAIN: Choice<'static> = Choice {
        wanted: None,
        saved: None,
        fallback: Fallback::Default,
    };

    #[test]
    fn a_start_with_its_output_listed_waits_for_nothing() {
        let all = [Ok(outputs())];
        let own = Fallback::Prefer("hdmi");
        for c in [
            PLAIN,
            choice(Some("Headphones"), Fallback::Default),
            choice(Some("Headphones"), Fallback::Prefer("none such")),
            choice(None, own),
            Choice {
                wanted: Some("realtek"),
                ..choice(Some("gone"), own)
            },
        ] {
            assert_eq!(awaited(&c, &all), (0, outputs()), "{c:?}");
        }
    }

    /// dstack #661: at logon the audio service is not up yet: no outputs,
    /// or an error, then the endpoints one by one. The system's default is
    /// taken once they stayed the same for [`SETTLED_S`].
    #[test]
    fn a_start_before_the_audio_service_waits_until_the_outputs_settle() {
        let all = outputs();
        let mut reads = vec![Ok(vec![]); 100];
        reads.push(Err("the audio service does not run".into()));
        reads.extend(vec![Ok(all[..1].to_vec()); 4]);
        reads.push(Ok(all.clone()));
        assert_eq!(awaited(&PLAIN, &reads), (105 + SETTLED_S, all));
    }

    /// The speakers are up first (after no output, or at the first look):
    /// the output the start names ends the wait as soon as it is there.
    #[test]
    fn a_start_waits_for_its_own_output_among_those_coming_up() {
        let all = outputs();
        let first = all[..1].to_vec();
        let own = choice(Some("Headphones"), Fallback::Default);
        let reads = [Ok(vec![]), Ok(first.clone()), Ok(all.clone())];
        assert_eq!(awaited(&own, &reads), (2, all.clone()));
        assert_eq!(awaited(&own, &reads[1..]), (1, all.clone()));
        let preferred = choice(None, Fallback::Prefer("headphones"));
        assert_eq!(awaited(&preferred, &reads[1..]), (1, all));
        // It never comes: the start goes on with what there is.
        assert_eq!(awaited(&own, &[Ok(first.clone())]), (SETTLED_S, first));
    }

    /// The outputs gone again while they settle: the wait starts over. A
    /// format that reads differently does not.
    #[test]
    fn a_settling_list_starts_over_only_when_its_outputs_change() {
        let some = outputs();
        let mut reads = vec![Ok(vec![]), Ok(some.clone()), Ok(vec![]), Ok(some.clone())];
        assert_eq!(awaited(&PLAIN, &reads).0, 3 + SETTLED_S);
        let mut busy = some.clone();
        busy[0].config = unknown_config("busy");
        reads.extend([Ok(busy), Ok(some)]);
        assert_eq!(awaited(&PLAIN, &reads).0, 3 + SETTLED_S);
    }

    /// Another output that comes and goes for good does not hold the start:
    /// a minute after the first list it takes what there is.
    #[test]
    fn a_list_that_never_settles_ends_the_wait_after_a_minute() {
        let all = outputs();
        let own = choice(Some("gone"), Fallback::Default);
        let mut reads = vec![Ok(vec![]); 5];
        for k in 0..200 {
            reads.push(Ok(all[..1 + k / 5 % 2].to_vec()));
        }
        assert_eq!(awaited(&own, &reads), (5 + 60, all[..1].to_vec()));
        // No output at every other look: the looks that list one count on.
        let gaps: Vec<_> = (0..200).map(|k| Ok(all[..1 - k % 2].to_vec())).collect();
        assert_eq!(awaited(&own, &gaps), (2 * 60, all[..1].to_vec()));
    }

    #[test]
    fn a_wait_is_logged_at_its_start_and_once_a_minute() {
        let logged: Vec<u64> = (0..=130).filter(|&s| log_due(s)).collect();
        assert_eq!(logged, [0, 60, 120]);
    }
}
