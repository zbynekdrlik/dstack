// SPDX-License-Identifier: MIT OR Apache-2.0

//! dsend's side of a far bridge's rename (dstack #543, dcontroller#217
//! shape v3): dtray's requests taken from `<state stem>.far.rename`
//! ([`rename_path`]), asked of the bridge until each answer comes, and
//! what the status shows. Two steps, as the bridge takes them
//! ([`dstack_far::rename`]): `plan <id> <name>` (what a rename would
//! re-route), then `rename <id> <name>` or `rename <id> <name> reroute`
//! (the plan's id and name: re-route exactly the receivers it returned).
//! Pure (the caller's clock and the bridge's last answers in); the session
//! (`session/far_mode.rs`, glue) logs each outcome and sends.

use std::path::{Path, PathBuf};

use dstack_far::rename::{AskStep, Asking, NO_ANSWER, NOT_A_NAME, PlanResult, RenameResult};

/// A rename file's extension: dtray's rename requests,
/// `<state file's stem>.far.rename` beside the status.
pub const RENAME_EXTENSION: &str = "far.rename";
/// A bridge's refusal that gave no reason.
pub const REFUSED: &str = "refused by the bridge";

/// The rename file of the run whose state file is `state` (dtray writes a
/// request there, dsend takes it at its next wake with
/// [`super::take_pick`]).
pub fn rename_path(state: &Path) -> PathBuf {
    state.with_extension(RENAME_EXTENSION)
}

/// One of dtray's requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// What renaming the bridge's device `name` would do.
    Plan { id: u32, name: String },
    /// Rename it `name`; with `reroute` the receivers plan `id` returned
    /// follow.
    Rename {
        id: u32,
        name: String,
        reroute: bool,
    },
}

impl Request {
    /// Its id and name.
    pub fn id_name(&self) -> (u32, &str) {
        match self {
            Request::Plan { id, name } | Request::Rename { id, name, .. } => (*id, name),
        }
    }
}

/// dtray's request `words`: `plan <id> <name>`, `rename <id> <name>` or
/// `rename <id> <name> reroute` (the id dtray's, a u32 it never reuses
/// for another plan; the name one word). An error for anything else.
pub fn request_of(words: &str) -> Result<Request, String> {
    let bad = || {
        format!(
            "not `plan <id> <name>` or `rename <id> <name> [reroute]`: {}",
            words.trim()
        )
    };
    let w: Vec<&str> = words.split_whitespace().collect();
    let id = |s: &str| s.parse::<u32>().map_err(|_| bad());
    match w.as_slice() {
        ["plan", i, name] => Ok(Request::Plan {
            id: id(i)?,
            name: (*name).to_string(),
        }),
        ["rename", i, name] => Ok(Request::Rename {
            id: id(i)?,
            name: (*name).to_string(),
            reroute: false,
        }),
        ["rename", i, name, "reroute"] => Ok(Request::Rename {
            id: id(i)?,
            name: (*name).to_string(),
            reroute: true,
        }),
        _ => Err(bad()),
    }
}

/// Why `name` cannot be asked of the bridge (it is no Dante device name),
/// `None` when it can: dsend refuses it without a send.
pub fn name_refusal(name: &str) -> Option<&'static str> {
    (!dstack::device::valid_device_name(name)).then_some(NOT_A_NAME)
}

/// Where a step stands, as the far status shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepState {
    /// Asked, no answer yet.
    Sending,
    /// The bridge answered: `ok`, the device's name now, the receivers
    /// (the plan's to re-route, the rename's re-routed), why not or what
    /// went wrong.
    Answered {
        ok: bool,
        name: String,
        names: Vec<String>,
        reason: Option<String>,
    },
    /// Refused here, never sent.
    Refused { reason: String },
    /// No answer in [`dstack_far::rename::ASK_TIMEOUT_NS`].
    NoAnswer,
}

/// A step of dtray's (its last plan, or its last rename) and where it
/// stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepShown {
    pub id: u32,
    /// The name asked.
    pub asked: String,
    /// A rename's re-route (false for a plan).
    pub reroute: bool,
    pub state: StepState,
}

impl StepShown {
    /// The parts both steps show: `state` (its words for `ok` and not ok
    /// answered), `name`, the list, `reason`.
    fn parts<'a>(
        &'a self,
        ok_word: &'a str,
    ) -> (&'a str, Option<&'a str>, &'a [String], Option<String>) {
        match &self.state {
            StepState::Sending => ("sending", None, &[], None),
            StepState::Answered {
                ok,
                name,
                names,
                reason,
            } => (
                if *ok { ok_word } else { "refused" },
                Some(name.as_str()),
                names,
                // A bridge's refusal that gave no reason still says one.
                reason
                    .clone()
                    .or_else(|| (!*ok).then(|| REFUSED.to_string())),
            ),
            StepState::Refused { reason } => ("refused", None, &[], Some(reason.clone())),
            StepState::NoAnswer => ("no answer", None, &[], Some(NO_ANSWER.to_string())),
        }
    }

    /// As the status's `rename_plan`: `id`, `asked`, `state` (`sending`,
    /// `planned`, `refused`, `no answer`), `name` (the device's name now
    /// when the bridge said it), `receivers` (those the host would
    /// re-route), `reason` (null when none; with `planned` why the host
    /// could not plan: only a rename without re-route can be offered).
    pub fn plan_json(&self) -> serde_json::Value {
        let (state, name, names, reason) = self.parts("planned");
        serde_json::json!({
            "id": self.id,
            "asked": self.asked,
            "state": state,
            "name": name,
            "receivers": names,
            "reason": reason,
        })
    }

    /// As the status's `rename`: `id`, `asked`, `reroute`, `state`
    /// (`sending`, `renamed`, `refused`, `no answer`), `name`, `rerouted`
    /// (the receivers the host re-routed), `reason`.
    pub fn rename_json(&self) -> serde_json::Value {
        let (state, name, names, reason) = self.parts("renamed");
        serde_json::json!({
            "id": self.id,
            "asked": self.asked,
            "reroute": self.reroute,
            "state": state,
            "name": name,
            "rerouted": names,
            "reason": reason,
        })
    }
}

/// What dtray's request became ([`Renamer::take`]), for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Took {
    /// Words that are no request (the error); nothing changes.
    NoRequest(String),
    /// Refused here, never sent: why.
    Refused {
        req: Request,
        why: String,
        replaced: Option<Request>,
    },
    /// Asked of the bridge from now on: the session forgets the bridge's
    /// last answers first (`Far::forget_rename`), so an answer kept from an
    /// earlier request is never read as this one's.
    Asked {
        req: Request,
        replaced: Option<Request>,
    },
}

/// What the session does for the request in flight ([`Renamer::follow`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Follow {
    /// Nothing now.
    Nothing,
    /// Send the request (`first`: its first send).
    Send { req: Request, first: bool },
    /// The plan's answer came (shown now).
    Planned(PlanResult),
    /// The rename's answer came (shown now).
    Renamed(RenameResult),
    /// Given up after the asker's timeout (shown as no answer).
    GaveUp { req: Request, sends: u32 },
}

/// dsend's renames (module doc): the request in flight and the last plan
/// and rename shown.
#[derive(Debug, Default)]
pub struct Renamer {
    asking: Option<(Request, Asking)>,
    plan: Option<StepShown>,
    rename: Option<StepShown>,
}

impl Renamer {
    /// dtray's request `words` at `now_ns`: a request replaces the one in
    /// flight (dtray's dialog shows only its latest; a step the bridge
    /// runs already still finishes there); a name that is no Dante device
    /// name is refused here.
    pub fn take(&mut self, words: &str, now_ns: i64) -> Took {
        let req = match request_of(words) {
            Ok(r) => r,
            Err(e) => return Took::NoRequest(e),
        };
        let replaced = self.asking.take().map(|(r, _)| r);
        let (id, name) = req.id_name();
        let refusal = name_refusal(name);
        let state = match refusal {
            Some(why) => StepState::Refused {
                reason: why.to_string(),
            },
            None => StepState::Sending,
        };
        *self.slot(&req) = Some(StepShown {
            id,
            asked: name.to_string(),
            reroute: matches!(req, Request::Rename { reroute: true, .. }),
            state,
        });
        match refusal {
            Some(why) => Took::Refused {
                req,
                why: why.to_string(),
                replaced,
            },
            None => {
                self.asking = Some((req.clone(), Asking::new(id, now_ns)));
                Took::Asked { req, replaced }
            }
        }
    }

    /// The request in flight at `now_ns`, the bridge's last answers
    /// `plan` and `rename` (of any request).
    pub fn follow(
        &mut self,
        now_ns: i64,
        plan: Option<&PlanResult>,
        rename: Option<&RenameResult>,
    ) -> Follow {
        let Some((req, a)) = &mut self.asking else {
            return Follow::Nothing;
        };
        let heard = match req {
            Request::Plan { .. } => plan.map(|p| p.id),
            Request::Rename { .. } => rename.map(|r| r.id),
        };
        let step = a.step(now_ns, heard);
        let (req, sends) = (req.clone(), a.sends());
        match step {
            AskStep::Wait => Follow::Nothing,
            AskStep::Send => Follow::Send {
                req,
                first: sends == 1,
            },
            AskStep::Answered => {
                self.asking = None;
                match (plan, rename) {
                    (Some(p), _) if matches!(req, Request::Plan { .. }) => {
                        self.show(&req, p.ok, &p.name, &p.receivers, &p.reason);
                        Follow::Planned(p.clone())
                    }
                    (_, Some(r)) => {
                        self.show(&req, r.ok, &r.name, &r.rerouted, &r.reason);
                        Follow::Renamed(r.clone())
                    }
                    // `heard` came from the answer of the request's kind.
                    _ => Follow::Nothing,
                }
            }
            AskStep::NoAnswer => {
                self.asking = None;
                if let Some(shown) = self.slot(&req) {
                    shown.state = StepState::NoAnswer;
                }
                Follow::GaveUp { req, sends }
            }
        }
    }

    /// The last plan and where it stands (the status's `rename_plan`).
    pub fn plan(&self) -> Option<&StepShown> {
        self.plan.as_ref()
    }

    /// The last rename and where it stands (the status's `rename`).
    pub fn rename(&self) -> Option<&StepShown> {
        self.rename.as_ref()
    }

    /// `req`'s answer shown.
    fn show(
        &mut self,
        req: &Request,
        ok: bool,
        name: &str,
        names: &[String],
        reason: &Option<String>,
    ) {
        if let Some(shown) = self.slot(req) {
            shown.state = StepState::Answered {
                ok,
                name: name.to_string(),
                names: names.to_vec(),
                reason: reason.clone(),
            };
        }
    }

    /// Where `req`'s kind is shown.
    fn slot(&mut self, req: &Request) -> &mut Option<StepShown> {
        match req {
            Request::Plan { .. } => &mut self.plan,
            Request::Rename { .. } => &mut self.rename,
        }
    }
}

#[cfg(test)]
mod tests;
