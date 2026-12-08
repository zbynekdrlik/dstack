// SPDX-License-Identifier: MIT OR Apache-2.0

//! A far bridge's rename from the panel (dstack #543 shape v3,
//! dcontroller#217; the dialog in the far row's place, dstack #565). Pure,
//! every platform; the binary's `panel_win/rename.rs` is the dialog's
//! Win32 glue.
//!
//! Two steps, as dsend asks them of the bridge: a PLAN (`plan <id>
//! <name>`, what a rename to `name` would re-route), then a RENAME
//! (`rename <id> <name>`, or `rename <id> <name> reroute` to move the
//! receivers the plan listed), each written to the sender's
//! `<state stem>.far.rename` beside its status. dsend shows where each
//! stands in its far status (`rename_plan`, `rename`: [`step_of`]).
//!
//! - [`dialog_view`]: what the dialog shows at a [`Stage`] for the row's
//!   status and the name typed: the message, the planned receivers, and
//!   which buttons it offers. [Rename and re-route] only after a plan of
//!   that very name that the host could make (no reason): a plan whose
//!   reason says why the host could not plan (unreachable, none, too many)
//!   offers only [Rename only] and [Cancel].
//! - [`choose`]: what a button writes, and the next stage. A re-route is
//!   written ONLY by the [Rename and re-route] button and only when the
//!   view offers it (the owner's ruling: no re-route without the user's
//!   click).

use std::path::PathBuf;

use serde_json::Value;

/// A rename file's suffix: dsend's `far::rename_path` of the same state
/// file (`<state stem>.far.rename`).
pub const RENAME_SUFFIX: &str = ".far.rename";

/// Where one of dsend's steps stands (its `state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    /// Asked of the bridge, no answer yet.
    Sending,
    /// The bridge answered ok (`planned`, `renamed`).
    Done,
    /// Refused (by the bridge or by dsend).
    Refused,
    /// No answer from the bridge in 20 s.
    NoAnswer,
}

/// One of dsend's steps (its last plan or rename) as its status shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub id: u32,
    /// The name asked.
    pub asked: String,
    /// A rename's re-route (false for a plan).
    pub reroute: bool,
    pub state: StepState,
    /// The device's name now, when the bridge said it.
    pub name: Option<String>,
    /// The plan's receivers to re-route, or the rename's re-routed.
    pub names: Vec<String>,
    /// Why not, or (a plan answered ok) why the host could not plan.
    pub reason: Option<String>,
}

/// The status's `rename_plan` (`done` = "planned") or `rename` (`done` =
/// "renamed", its list `rerouted`): none for null, a missing key or a
/// shape it does not know.
pub fn step_of(v: Option<&Value>, done: &str) -> Option<Step> {
    let _ = (v, done);
    None
}

/// A far row's rename part: where its requests go and what dsend shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameRow {
    /// The sender's name (the row's).
    pub sender: String,
    /// Its rename file.
    pub request: PathBuf,
    /// The bridge's Dante name for it now (`dante_name`).
    pub dante_name: Option<String>,
    /// dsend's last plan and rename.
    pub plan: Option<Step>,
    pub rename: Option<Step>,
}

/// Where the dialog is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    /// The user types a name.
    Edit,
    /// Plan `id` of `name` asked.
    Planning { id: u32, name: String },
    /// Rename `id` to `name` asked, with or without the re-route.
    Renaming {
        id: u32,
        name: String,
        reroute: bool,
    },
}

/// A button of the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Check the name with the bridge (the plan).
    Check,
    /// Rename and re-route the planned receivers.
    Reroute,
    /// Rename only.
    RenameOnly,
}

/// What the dialog shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialogView {
    pub message: String,
    /// The planned receivers, one a line (empty when none to show).
    pub receivers: String,
    /// Which buttons may be clicked.
    pub check: bool,
    pub reroute: bool,
    pub rename_only: bool,
    /// The name field may be changed.
    pub editable: bool,
    /// The closing button's word: "Cancel" before a rename, "Close" after.
    pub close: &'static str,
}

/// The dialog at `stage` for the row's status `row` (none: the sender is
/// gone) with `typed` in the name field.
pub fn dialog_view(stage: &Stage, row: Option<&RenameRow>, typed: &str) -> DialogView {
    let _ = (stage, row, typed);
    DialogView {
        message: String::new(),
        receivers: String::new(),
        check: false,
        reroute: false,
        rename_only: false,
        editable: false,
        close: "Cancel",
    }
}

/// The button `choice` clicked at `stage`: the request's words to write
/// and the next stage; none when the view does not offer it. `id` is the
/// id a new plan takes ([`next_id`]).
pub fn choose(
    stage: &Stage,
    choice: Choice,
    row: Option<&RenameRow>,
    typed: &str,
    id: u32,
) -> Option<(Stage, String)> {
    let _ = (stage, choice, row, typed, id);
    None
}

/// The id a new plan takes: past every id dtray used (`last`) and dsend
/// shows, and never under `seed` (the second of the dialog's start, so a
/// restarted dtray never reuses an id of its earlier run).
pub fn next_id(last: Option<u32>, row: Option<&RenameRow>, seed: u32) -> u32 {
    let _ = (last, row);
    seed
}

#[cfg(test)]
mod tests;
