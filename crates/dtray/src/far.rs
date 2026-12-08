// SPDX-License-Identifier: MIT OR Apache-2.0

//! dsend's far senders on this PC (dstack #543). A dsend in far mode
//! (`--bridge`) has no Dante device, so discovery never finds it: it
//! writes its status once a second to `<state file>.far.json` in dsend's
//! state folder ([`dir_for`]), and dtray reads that folder the way it
//! reads dasio's ([`crate::dasio`]), one line per far sender ([`read`]).
//!
//! - [`parse`]: the file's keys dtray shows (`name`, `bridge`, `line`,
//!   `state`, `unix_ms`, `dante_name`: the bridge's Dante name for the
//!   sender; `picker`: its Output picker, dstack #543; `sender.far.json` beside this file is the
//!   fixture dsend's own test writes the same keys as).
//! - [`shown`]: the line and its colour: the sender's `state` (`ok`
//!   green, `warn` orange), red when the file is older than [`STALE_MS`]
//!   (the sender stopped: a clean stop removes the file, so one left is a
//!   dsend that died) or cannot be read.
//!
//! Only dsend's default state folder is read: a far dsend started with
//! `--state <file>` elsewhere is not shown.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tracing::warn;

use crate::model::{self, AppState, Colour};
use crate::panel::rename::{self, RenameRow, Step};
use crate::panel::{self, OutputRow};

/// dsend's folder under the user's state folder (`dstack/dsend`).
pub const APP: &str = "dsend";
/// A far status file's name ends so.
pub const SUFFIX: &str = ".far.json";
/// The far dsend's pick file beside its status ends so (dtray's Output
/// choice, which dsend takes at its next wake: dstack #543).
pub const PICK_SUFFIX: &str = ".far.pick";
/// A status older than this is a sender that stopped, ms (dsend writes
/// it every second).
pub const STALE_MS: u64 = 5_000;

/// dsend's state folder (as `dstack_endpoint::cli::state_path` places a
/// run's state file): on Windows `<local_app_data>\dstack\dsend`, else
/// `<xdg_state_home>/dstack/dsend` or `<home>/.local/state/dstack/dsend`;
/// `temp/dstack/dsend` when none is named.
pub fn dir_for(
    windows: bool,
    local_app_data: Option<OsString>,
    xdg_state_home: Option<OsString>,
    home: Option<OsString>,
    temp: PathBuf,
) -> PathBuf {
    let set = |v: Option<OsString>| v.filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if windows {
        set(local_app_data)
    } else {
        set(xdg_state_home).or_else(|| set(home).map(|h| h.join(".local").join("state")))
    };
    base.unwrap_or(temp).join("dstack").join(APP)
}

/// This user's dsend state folder ([`dir_for`] with the environment).
pub fn dir() -> PathBuf {
    dir_for(
        cfg!(windows),
        std::env::var_os("LOCALAPPDATA"),
        std::env::var_os("XDG_STATE_HOME"),
        std::env::var_os("HOME"),
        std::env::temp_dir(),
    )
}

/// A far sender's status, the keys dtray shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sender {
    pub name: String,
    pub bridge: String,
    /// dsend's line ([`model::app_flat`]), when it has one.
    pub line: Option<String>,
    pub state: Option<AppState>,
    /// When dsend wrote it, unix ms.
    pub unix_ms: u64,
    /// The Dante name the bridge gives the sender (`dante_name`, dstack
    /// #543; none before the bridge sent it, or from an older bridge).
    pub dante_name: Option<String>,
    /// Its output picker: what it captures and the outputs it offers
    /// (`outputs`, `output`; none before it lists them, dstack #543).
    pub output: Option<OutputRow>,
    /// dsend's last rename plan and rename (`rename_plan`, `rename`;
    /// dstack #543, none before the first or from an older dsend).
    pub rename_plan: Option<Step>,
    pub rename: Option<Step>,
    /// It takes rename requests: its status has the `rename_plan` key
    /// (null before the first; a dsend older than v0.6.268 has none).
    pub renames: bool,
}

/// The status of a file's `text`; `None` when it is no JSON object or has
/// no `name` or `unix_ms`.
pub fn parse(text: &str) -> Option<Sender> {
    let v: Value = serde_json::from_str(text).ok()?;
    let obj = v.as_object()?;
    let text_of = |k: &str| obj.get(k).and_then(Value::as_str);
    let name = model::app_flat(text_of("name")?);
    let state = match text_of("state") {
        Some("ok") => Some(AppState::Ok),
        Some("warn") => Some(AppState::Warn),
        Some("error") => Some(AppState::Error),
        _ => None,
    };
    Some(Sender {
        name,
        bridge: model::app_flat(text_of("bridge").unwrap_or("?")),
        line: text_of("line")
            .map(model::app_flat)
            .filter(|l| !l.is_empty()),
        state,
        unix_ms: obj.get("unix_ms").and_then(Value::as_u64)?,
        dante_name: text_of("dante_name")
            .map(model::app_flat)
            .filter(|n| !n.trim().is_empty()),
        output: obj.get("picker").and_then(|p| picker(p, &v)),
        rename_plan: rename::step_of(obj.get("rename_plan"), "planned"),
        rename: rename::step_of(obj.get("rename"), "renamed"),
        renames: obj.contains_key("rename_plan"),
    })
}

/// A far status's `picker` (the shape of an app status's part) as the
/// panel's picker: none when it lists no output; dsend CAPTURES the output
/// it names, so the row says so. The captured output's volume is the
/// status's own `volume` (`whole`, dstack #565).
fn picker(part: &Value, whole: &Value) -> Option<OutputRow> {
    let mut row = panel::output_part_as(part, true).filter(|o| !o.choices.is_empty())?;
    row.volume = panel::volume_text(whole.get("volume"));
    Some(row)
}

/// A far sender's line in the menu (its part cut to
/// [`model::APP_LINE_MAX`]) and the panel (whole), and its colour.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub line: String,
    pub whole: String,
    pub colour: Colour,
    /// The picker of a sender that runs ([`Sender::output`]; none for a
    /// stopped or unreadable one).
    pub output: Option<OutputRow>,
    /// Where a pick goes ([`pick_for`] of its status file; set by
    /// [`read`]).
    pub pick: Option<PathBuf>,
    /// A running sender's rename part ([`rename_row`]; set by [`read`]).
    pub rename: Option<RenameRow>,
}

/// Whether a status written at `unix_ms` is a stopped sender's at
/// `now_ms`: older than [`STALE_MS`] (one from the future, a clock set
/// back, is not).
pub fn stale(unix_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(unix_ms) > STALE_MS
}

/// How dtray shows `s` at `now_ms`: `<name>: far to <bridge> (Dante
/// "<dante name>"); <line>` (no name part before the bridge sent one),
/// coloured by its state (none: orange), or `<name>: far sender stopped
/// (<age> s ago)` in red when [`stale`].
pub fn shown(s: &Sender, now_ms: u64) -> Shown {
    if stale(s.unix_ms, now_ms) {
        let age = now_ms.saturating_sub(s.unix_ms) / 1000;
        let line = format!("{}: far sender stopped ({age} s ago)", s.name);
        return Shown {
            whole: line.clone(),
            line,
            colour: Colour::Red,
            output: None,
            pick: None,
            rename: None,
        };
    }
    let colour = match s.state {
        Some(AppState::Ok) => Colour::Green,
        Some(AppState::Error) => Colour::Red,
        Some(AppState::Warn) | None => Colour::Orange,
    };
    let head = match &s.dante_name {
        Some(d) => format!(
            "{}: far to {} (Dante \"{}\")",
            s.name,
            s.bridge,
            model::app_flat(d)
        ),
        None => format!("{}: far to {}", s.name, s.bridge),
    };
    let with = |part: Option<String>| match part {
        Some(p) => format!("{head}; {p}"),
        None => head.clone(),
    };
    Shown {
        line: with(s.line.as_deref().map(model::app_line)),
        whole: with(s.line.clone()),
        colour,
        output: s.output.clone(),
        pick: None,
        rename: None,
    }
}

/// The rename part of sender `s` whose status file is `status`, at
/// `now_ms`: its request file ([`rename_for`]), the bridge's Dante name
/// and dsend's last plan and rename; none when nothing would take a
/// request: a stopped sender, one still in its start's wait (no outputs
/// listed yet: a far start drops a request left from before), or a dsend
/// that has no renames ([`Sender::renames`]).
pub fn rename_row(s: &Sender, now_ms: u64, status: &Path) -> Option<RenameRow> {
    let takes = s.renames && s.output.is_some() && !stale(s.unix_ms, now_ms);
    takes.then(|| RenameRow {
        sender: s.name.clone(),
        request: rename_for(status),
        dante_name: s.dante_name.clone(),
        plan: s.rename_plan.clone(),
        rename: s.rename.clone(),
    })
}

/// The rename file beside the status file `status` (its [`SUFFIX`] made
/// [`rename::RENAME_SUFFIX`]; dsend's `far::rename_path` of the same state
/// file).
pub fn rename_for(status: &Path) -> PathBuf {
    beside(status, rename::RENAME_SUFFIX)
}

/// The line of a status file that cannot be read, named by `file` (its
/// name less [`SUFFIX`]).
pub fn unreadable(file: &str, why: &str) -> Shown {
    let name = file.strip_suffix(SUFFIX).unwrap_or(file);
    let line = format!("{name}: far status unreadable ({why})");
    Shown {
        whole: line.clone(),
        line,
        colour: Colour::Red,
        output: None,
        pick: None,
        rename: None,
    }
}

/// The pick file beside the status file `status` (its [`SUFFIX`] made
/// [`PICK_SUFFIX`]; dsend's `far::pick_path` of the same state file).
pub fn pick_for(status: &Path) -> PathBuf {
    beside(status, PICK_SUFFIX)
}

/// The file beside the status file `status` whose [`SUFFIX`] is `suffix`
/// instead.
fn beside(status: &Path, suffix: &str) -> PathBuf {
    let name = status
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = name.strip_suffix(SUFFIX).unwrap_or(&name);
    status.with_file_name(format!("{stem}{suffix}"))
}

/// Writes the pick `words` ([`crate::output::pick_words`]) to `path`
/// whole: into `<path>.tmp`, then renamed over it.
pub fn write_pick(path: &Path, words: &str) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, words)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// The warning for dsend's state folder that could not be read with `e`;
/// `None` when there is none (dsend never ran here).
pub fn folder_unreadable(e: &std::io::Error) -> Option<&'static str> {
    (e.kind() != ErrorKind::NotFound).then_some("dsend's state folder could not be read")
}

/// The far senders whose status files are in `dir`, by file name, as
/// shown at `now_ms`. No folder is no sender; a folder that cannot be read
/// is warned and counts as none.
pub fn read(dir: &Path, now_ms: u64) -> Vec<Shown> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            if let Some(why) = folder_unreadable(&e) {
                warn!(error = %e, dir = %dir.display(), "dtray: {why}");
            }
            return Vec::new();
        }
    };
    let mut files: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.ends_with(SUFFIX).then(|| (name, e.path()))
        })
        .collect();
    files.sort();
    files
        .iter()
        .map(|(name, path)| match std::fs::read_to_string(path) {
            Ok(text) => parse(&text).map_or_else(
                || unreadable(name, "not a far status"),
                |s| {
                    let mut seen = shown(&s, now_ms);
                    // A running sender's picker writes beside its status,
                    // and so does its rename dialog.
                    seen.pick = seen.output.is_some().then(|| pick_for(path));
                    seen.rename = rename_row(&s, now_ms, path);
                    seen
                },
            ),
            Err(e) => unreadable(name, &e.to_string()),
        })
        .collect()
}

/// Unix ms now.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests;
