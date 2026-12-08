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
//!   which buttons it offers. "Rename and re-route" only after a plan of
//!   that very name that the host could make (no reason): a plan whose
//!   reason says why the host could not plan (unreachable, none, too many)
//!   offers only "Rename only" and "Cancel".
//! - [`choose`]: what a button writes, and the next stage. A re-route is
//!   written ONLY by the "Rename and re-route" button and only when the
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
    let v = v?.as_object()?;
    let text = |k: &str| v.get(k).and_then(Value::as_str);
    let state = match text("state")? {
        "sending" => StepState::Sending,
        "refused" => StepState::Refused,
        "no answer" => StepState::NoAnswer,
        s if s == done => StepState::Done,
        _ => return None,
    };
    let list = if done == "renamed" {
        "rerouted"
    } else {
        "receivers"
    };
    Some(Step {
        id: u32::try_from(v.get("id")?.as_u64()?).ok()?,
        asked: text("asked")?.to_string(),
        reroute: v.get("reroute").and_then(Value::as_bool).unwrap_or(false),
        state,
        name: text("name").map(str::to_string),
        names: v
            .get(list)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        reason: text("reason").map(str::to_string),
    })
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

/// How long dsend may take to show a request it took, ms: it takes the
/// file at its next wake (1 s) and dtray reads its status at its next tick
/// (1 s). Past it with no step of the request shown, dsend did not take it
/// (an older dsend without renames, or one restarting: a far start drops a
/// request left from before), and the dialog says so.
pub const TAKE_MS: u64 = 5_000;

/// The dialog at `stage` for the row's status `row` (none: the sender is
/// gone) with `typed` in the name field, `waited_ms` since the stage began.
pub fn dialog_view(
    stage: &Stage,
    row: Option<&RenameRow>,
    typed: &str,
    waited_ms: u64,
) -> DialogView {
    let mut v = DialogView {
        message: String::new(),
        receivers: String::new(),
        check: false,
        reroute: false,
        rename_only: false,
        editable: false,
        close: "Cancel",
    };
    let Some(row) = row else {
        v.message = GONE.to_string();
        return v;
    };
    match stage {
        Stage::Edit => edit_view(&mut v, row, typed),
        Stage::Planning { id, name } => {
            let plan = row
                .plan
                .as_ref()
                .filter(|p| p.id == *id && p.asked == *name);
            match plan {
                // The name changed after the plan: check it again.
                _ if typed.trim() != name => edit_view(&mut v, row, typed),
                None if waited_ms > TAKE_MS => {
                    edit_view(&mut v, row, typed);
                    v.message = NOT_TAKEN.to_string();
                }
                None => {
                    v.message = format!("Checking \"{name}\" with the bridge\u{2026}");
                }
                Some(p) => planned_view(&mut v, row, typed, p),
            }
        }
        Stage::Renaming { id, name, reroute } => {
            v.close = "Close";
            let done = row
                .rename
                .as_ref()
                .filter(|r| r.id == *id && r.asked == *name && r.reroute == *reroute);
            v.message = match done.map(|r| (r, r.state)) {
                None if waited_ms > TAKE_MS => NOT_TAKEN.to_string(),
                None | Some((_, StepState::Sending)) => {
                    format!("Renaming the bridge's Dante device to \"{name}\"\u{2026}")
                }
                Some((r, StepState::Done)) => {
                    v.receivers = r.names.join("\n");
                    let now = r.name.as_deref().unwrap_or(name);
                    let mut m = format!("Renamed to \"{now}\".");
                    if *reroute {
                        m.push_str(&match r.names.len() {
                            0 => " No receiver was re-routed.".to_string(),
                            n => format!(" Re-routed {}:", receivers_word(n)),
                        });
                    } else {
                        m.push_str(" No receiver was re-routed (rename only).");
                    }
                    if let Some(why) = &r.reason {
                        m.push_str(&format!(" ({why})"));
                    }
                    m
                }
                Some((r, _)) => format!("Not renamed: {}", reason_of(r)),
            };
        }
    }
    v
}

/// The text of a request dsend did not take ([`TAKE_MS`]).
const NOT_TAKEN: &str = "dsend did not take the request (a dsend older than v0.6.268 cannot \
                         rename, or it was starting): check again, or update dsend.";

/// `n` receivers as the dialog counts them: "1 receiver", "3 receivers".
fn receivers_word(n: usize) -> String {
    if n == 1 {
        "1 receiver".to_string()
    } else {
        format!("{n} receivers")
    }
}

/// The text of a sender gone while the dialog is open.
const GONE: &str =
    "The far sender stopped (or its status cannot be read): nothing can be renamed now.";

/// The name field's view: may `typed` be checked?
fn edit_view(v: &mut DialogView, row: &RenameRow, typed: &str) {
    v.editable = true;
    let name = typed.trim();
    v.message = if name.is_empty() {
        "Type the bridge's new Dante name.".to_string()
    } else if !dstack::device::valid_device_name(name) {
        "Not a Dante device name: 1 to 31 letters, digits or '-', no '-' at either end.".to_string()
    } else if row.dante_name.as_deref() == Some(name) {
        format!("\"{name}\" is the bridge's name already.")
    } else {
        v.check = true;
        format!("Check what renaming the bridge's Dante device to \"{name}\" would do.")
    };
}

/// The view once this plan's answer `p` came.
fn planned_view(v: &mut DialogView, row: &RenameRow, typed: &str, p: &Step) {
    match p.state {
        StepState::Sending => {
            v.message = format!("Checking \"{}\" with the bridge\u{2026}", p.asked);
        }
        StepState::Done => {
            // Another name may still be typed (and checked again).
            v.editable = true;
            v.rename_only = true;
            v.receivers = p.names.join("\n");
            v.message = match &p.reason {
                // The host could not plan: only a rename without re-route.
                Some(why) => format!(
                    "The bridge can be renamed \"{}\", but its receivers cannot be \
                     re-routed now ({why}): rename only, then re-route them in dcontroller.",
                    p.asked
                ),
                None => {
                    v.reroute = true;
                    if p.names.is_empty() {
                        format!(
                            "No receiver follows the old name: renaming to \"{}\" moves nothing.",
                            p.asked
                        )
                    } else {
                        format!(
                            "Renaming to \"{}\" can re-route {} to the new name \
                             (all of them, with \"Rename and re-route\"):",
                            p.asked,
                            match p.names.len() {
                                1 => "this receiver".to_string(),
                                n => format!("these {n} receivers"),
                            }
                        )
                    }
                }
            };
        }
        StepState::Refused | StepState::NoAnswer => {
            edit_view(v, row, typed);
            v.message = format!("Cannot rename: {}", reason_of(p));
        }
    }
}

/// A refused or unanswered step's reason, or a word for none.
fn reason_of(s: &Step) -> String {
    s.reason
        .clone()
        .unwrap_or_else(|| "refused by the bridge".to_string())
}

/// The button `choice` clicked at `stage` (`waited_ms` since it began):
/// the request's words to write and the next stage; none when the view
/// does not offer it. `id` is the id a new plan takes ([`next_id`]).
pub fn choose(
    stage: &Stage,
    choice: Choice,
    row: Option<&RenameRow>,
    typed: &str,
    id: u32,
    waited_ms: u64,
) -> Option<(Stage, String)> {
    let v = dialog_view(stage, row, typed, waited_ms);
    match choice {
        Choice::Check if v.check => {
            let name = typed.trim().to_string();
            let words = format!("plan {id} {name}");
            Some((Stage::Planning { id, name }, words))
        }
        Choice::Reroute | Choice::RenameOnly => {
            let Stage::Planning { id, name } = stage else {
                return None;
            };
            let reroute = choice == Choice::Reroute;
            let offered = if reroute { v.reroute } else { v.rename_only };
            if !offered {
                return None;
            }
            let words = if reroute {
                format!("rename {id} {name} reroute")
            } else {
                format!("rename {id} {name}")
            };
            Some((
                Stage::Renaming {
                    id: *id,
                    name: name.clone(),
                    reroute,
                },
                words,
            ))
        }
        Choice::Check => None,
    }
}

/// The id a new plan takes: past every id dtray used (`last`) and dsend
/// shows, and never under `seed` (the second of the dialog's start, so a
/// restarted dtray never reuses an id of its earlier run). A clock set back
/// can reuse one: the bridge then answers from its kept answer of that id
/// and name, a stale view at worst, and it re-routes only the receivers
/// that kept plan listed.
pub fn next_id(last: Option<u32>, row: Option<&RenameRow>, seed: u32) -> u32 {
    let shown = row
        .into_iter()
        .flat_map(|r| r.plan.iter().chain(r.rename.iter()))
        .map(|s| s.id);
    last.into_iter()
        .chain(shown)
        .map(|i| i.wrapping_add(1))
        .fold(seed, u32::max)
}

#[cfg(test)]
mod tests;
