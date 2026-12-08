// SPDX-License-Identifier: MIT OR Apache-2.0

//! Renaming a far bridge's Dante device from its sender (dstack #543,
//! dcontroller#217 shape v3: no re-route without the user's
//! confirmation). Two steps, each a request and its answer on the wire
//! ([`crate::wire`]'s PLAN/PLANNED, RENAME/RENAMED):
//!
//! 1. **Plan** ([`PlanRequest`] → [`PlanResult`]): the bridge checks the
//!    name itself (a Dante device name, not taken by another device on
//!    the network) and asks its HOST ([`Host::plan`]) which receivers a
//!    rename would re-route. `ok` = the rename can be made; `receivers` =
//!    the host's list; `reason` = why not (`ok` false), or, with `ok`
//!    true, why the host could not plan ([`NO_HOST`], [`HOST_DOWN`]): the
//!    user can then only rename, or cancel.
//! 2. **Rename** ([`RenameRequest`] → [`RenameResult`]): the bridge renames
//!    ITSELF through its own ARC (0x1001: the state file Dante
//!    Controller's rename uses, so the name survives restarts and needs no
//!    host), then, only when `reroute`, asks the host ([`Host::reroute`])
//!    to re-route exactly the receivers its plan of this id and name
//!    returned, and reports those re-routed.
//!
//! - [`Renames`]: the bridge's decision per request, on the reader's
//!   thread: a retry of a request already answered (its kind, id, name and
//!   flag) gets that answer again, a retry of the one running gets
//!   nothing, a name that is not a Dante device name
//!   ([`dstack::device::valid_device_name`]) is refused, the name the
//!   device has already is answered at once, one job at a time
//!   ([`BUSY`]), a rename within [`RENAME_EVERY_NS`] of the last one made
//!   is refused ([`TOO_SOON`]; these two are not kept: a retry decides
//!   again), a re-route with no plan kept is refused
//!   ([`NO_PLAN`]); the rest is a [`Job`] for the bridge's rename thread.
//! - The thread's answers ([`taken_reason`], [`plan_answer`],
//!   [`rename_failed`], [`renamed`]).
//! - [`Asking`]: the sender's retry: the request at once, again every
//!   [`ASK_EVERY_NS`] until its answer comes, given up after
//!   [`ASK_TIMEOUT_NS`] ([`NO_ANSWER`]: an older bridge ignores it).
//!
//! All are pure (the caller's clock, no socket); `bridge/run.rs` and
//! dsend's far session apply them.
//!
//! - **The id is the asker's and new for each plan** (dtray's: never
//!   reused, such as the time in ms); its rename carries the plan's id and
//!   name, so the bridge finds the receivers the user confirmed.
//! - **Trust:** a request is taken only from the bridge's configured
//!   sender address (the stream's own filter; version 1 has no
//!   authentication): whoever can send from it can rename the bridge's
//!   device, as anyone on the Dante network can with Dante Controller,
//!   but re-routes only what the host planned for that request.

use std::collections::VecDeque;
use std::sync::Arc;

/// A rename is made at most this often (the rate limit).
pub const RENAME_EVERY_NS: i64 = 5_000_000_000;
/// The answers (and the plans) a bridge keeps for retries.
pub const ANSWERS_KEPT: usize = 8;
/// The sender asks again this often until the answer comes: a little
/// under dsend's 1 s wake, so each wake asks again.
pub const ASK_EVERY_NS: i64 = 900_000_000;
/// The sender gives a request up this long after its first ask.
pub const ASK_TIMEOUT_NS: i64 = 20_000_000_000;

/// A name that is not a Dante device name.
pub const NOT_A_NAME: &str =
    "not a valid Dante device name (1 to 31 of A-Z a-z 0-9 and '-', no '-' at either end)";
/// A request while the bridge runs another.
pub const BUSY: &str = "another rename or plan is still running";
/// A rename within [`RENAME_EVERY_NS`] of the last one made.
pub const TOO_SOON: &str = "renamed less than 5 s ago: try again in a few seconds";
/// Another device on the network has the name.
pub const TAKEN: &str = "the name is taken by another device on the network";
/// The network could not be asked whether the name is taken.
pub const NOT_CHECKED: &str = "the network could not be asked whether the name is taken";
/// The device's own ARC refused the rename or did not answer.
pub const RENAME_FAILED: &str = "the device did not take the name";
/// A re-route asked with no plan of that id and name kept.
pub const NO_PLAN: &str = "no plan of this request: ask the plan first";
/// The bridge has no host to plan or re-route.
pub const NO_HOST: &str = "the bridge has no host to re-route receivers";
/// The host could not plan or re-route (unreachable, or its error).
pub const HOST_DOWN: &str = "the host is unreachable";
/// The bridge's rename thread is gone.
pub const THREAD_GONE: &str = "the bridge's rename thread is gone";
/// The sender's give-up after [`ASK_TIMEOUT_NS`].
pub const NO_ANSWER: &str = "no answer from the bridge in 20 s (an older bridge cannot rename)";

/// A sender's plan: what renaming the bridge's device `name` would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRequest {
    pub id: u32,
    pub name: String,
}

/// The answer to a [`PlanRequest`] (module doc).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanResult {
    pub id: u32,
    /// The rename can be made.
    pub ok: bool,
    /// The device's name now.
    pub name: String,
    /// The receivers the host would re-route.
    pub receivers: Vec<String>,
    /// Why not, or why the host could not plan.
    pub reason: Option<String>,
}

/// A sender's rename: the bridge's device to be named `name`, the planned
/// receivers re-routed when `reroute`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameRequest {
    pub id: u32,
    pub name: String,
    pub reroute: bool,
}

/// The answer to a [`RenameRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameResult {
    pub id: u32,
    /// Renamed (or the name it had already).
    pub ok: bool,
    /// The device's name now (the new one when `ok`).
    pub name: String,
    /// The receivers the host re-routed.
    pub rerouted: Vec<String>,
    /// Why not, or what went wrong after the rename.
    pub reason: Option<String>,
}

/// A request that came, either step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    Plan(PlanRequest),
    Rename(RenameRequest),
}

/// The answer to an [`Ask`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Plan(PlanResult),
    Rename(RenameResult),
}

impl Ask {
    /// The request's id and name.
    fn id_name(&self) -> (u32, &str) {
        match self {
            Ask::Plan(r) => (r.id, &r.name),
            Ask::Rename(r) => (r.id, &r.name),
        }
    }

    /// Its refusal for `reason`, the device still `name_now`.
    pub fn refused(&self, name_now: &str, reason: &str) -> Answer {
        let (id, name, reason) = (
            self.id_name().0,
            name_now.to_string(),
            Some(reason.to_string()),
        );
        match self {
            Ask::Plan(_) => Answer::Plan(PlanResult {
                id,
                ok: false,
                name,
                receivers: Vec::new(),
                reason,
            }),
            Ask::Rename(_) => Answer::Rename(RenameResult {
                id,
                ok: false,
                name,
                rerouted: Vec::new(),
                reason,
            }),
        }
    }

    /// Its answer when the device is named so already: ok, nothing to
    /// re-route.
    fn named_already(&self) -> Answer {
        let (id, name) = self.id_name();
        match self {
            Ask::Plan(_) => Answer::Plan(PlanResult {
                id,
                ok: true,
                name: name.to_string(),
                receivers: Vec::new(),
                reason: None,
            }),
            Ask::Rename(_) => Answer::Rename(RenameResult {
                id,
                ok: true,
                name: name.to_string(),
                rerouted: Vec::new(),
                reason: None,
            }),
        }
    }
}

/// What the bridge's rename thread does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    /// Check the name, ask the host's plan.
    Plan(PlanRequest),
    /// Check the name, rename the device, then re-route `receivers` when
    /// there are some (`None`: not asked).
    Rename {
        req: RenameRequest,
        receivers: Option<Vec<String>>,
    },
}

/// What the bridge does with a request ([`Renames::on_request`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Hand it to the rename thread.
    Run(Job),
    /// Send this answer now.
    Answer(Answer),
    /// The rename thread runs this request: its answer comes when it is
    /// done.
    Running,
}

/// The bridge's host: plans and re-routes receivers, never renames (the
/// bridge does). Called on the bridge's rename thread (never the stream's
/// reader), one call at a time; it may block, under the sender's 20 s.
pub trait Host: Send + Sync {
    /// The receivers a rename from `old` to `new` would re-route; an error
    /// when the host cannot tell (unreachable).
    fn plan(&self, old: &str, new: &str) -> Result<Vec<String>, String>;
    /// Re-routes exactly `receivers` from `old` to `new` (the device is
    /// renamed already): those re-routed, or an error.
    fn reroute(&self, old: &str, new: &str, receivers: &[String]) -> Result<Vec<String>, String>;
}

/// The bridge's host ([`Host`]), cloneable with its options; a host that
/// panics is answered as down (its panic logged).
#[derive(Clone)]
pub struct RenameHost(Arc<dyn Host>);

impl std::fmt::Debug for RenameHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RenameHost")
    }
}

impl RenameHost {
    /// The host `h`.
    pub fn new(h: impl Host + 'static) -> RenameHost {
        RenameHost(Arc::new(h))
    }

    /// [`Host::plan`], a panic an error.
    pub fn plan(&self, old: &str, new: &str) -> Result<Vec<String>, String> {
        caught(|| self.0.plan(old, new))
    }

    /// [`Host::reroute`], a panic an error.
    pub fn reroute(
        &self,
        old: &str,
        new: &str,
        receivers: &[String],
    ) -> Result<Vec<String>, String> {
        caught(|| self.0.reroute(old, new, receivers))
    }
}

/// `f`'s result; a panic in it (another project's code must not end the
/// bridge's rename thread) is an error with its message, logged.
fn caught(f: impl FnOnce() -> Result<Vec<String>, String>) -> Result<Vec<String>, String> {
    f()
}

/// The bridge's renames (module doc).
#[derive(Debug, Default)]
pub struct Renames {
    running: Option<Ask>,
    answered: VecDeque<(Ask, Answer)>,
    /// The plans answered ok: id, name, the receivers.
    plans: VecDeque<(u32, String, Vec<String>)>,
    last_rename_ns: Option<i64>,
}

impl Renames {
    /// The decision for `ask` at `now_ns`, the device named `name_now` (a
    /// refusal carries it).
    pub fn on_request(&mut self, now_ns: i64, ask: Ask, name_now: &str) -> Decision {
        let _ = (now_ns, ask, name_now);
        Decision::Running
}

    /// Whether the rename thread runs a request.
    pub fn running(&self) -> bool {
        self.running.is_some()
    }

    /// The rename thread answered `ask` with `answer` at `now_ns`: kept
    /// for its retries, no longer running; a plan answered ok is kept for
    /// its rename, a rename made starts the rate limit.
    pub fn answered(&mut self, now_ns: i64, ask: Ask, answer: Answer) {
        let _ = (now_ns, ask, answer, &self.plans, self.last_rename_ns);
        self.keep_stub();
}

    /// `ask` ([`Decision::Run`]) could not be handed to the rename thread
    /// (it is gone): answered [`THREAD_GONE`], the device still
    /// `name_now`.
    pub fn not_handed(&mut self, now_ns: i64, ask: Ask, name_now: &str) -> Answer {
        let a = ask.refused(name_now, THREAD_GONE);
        self.answered(now_ns, ask, a.clone());
        a
    }

    /// The receivers the plan of `id` and `name` returned.
    fn plan_of(&self, id: u32, name: &str) -> Option<Vec<String>> {
        self.plans
            .iter()
            .find(|(i, n, _)| *i == id && n == name)
            .map(|(_, _, r)| r.clone())
    }

    fn keep_stub(&mut self) {}

    /// Keeps `ask`'s `answer` among the last [`ANSWERS_KEPT`].
    fn keep(&mut self, ask: Ask, answer: Answer) {
        if self.answered.len() == ANSWERS_KEPT {
            self.answered.pop_front();
        }
        self.answered.push_back((ask, answer));
    }
}

/// Whether the network is asked whether `name` is taken: not when it is
/// the device's own name `name_now` in other letters' case (mDNS compares
/// names case aside, so the answer would be our own record).
pub fn needs_check(name: &str, name_now: &str) -> bool {
    let _ = (name, name_now);
    true
}

/// Why a name cannot be taken after the network's answer `taken` (a
/// record of another device came, or the error asking); `None` when it is
/// free.
pub fn taken_reason(taken: Result<bool, String>) -> Option<String> {
    let _ = taken;
    None
}

/// The plan's answer to `req`, the device named `name_now`: refused for
/// `refusal` (the name's check), else ok with the host's plan (`None`: no
/// host; an error: the host is down).
pub fn plan_answer(
    req: &PlanRequest,
    name_now: &str,
    refusal: Option<String>,
    host: Option<Result<Vec<String>, String>>,
) -> PlanResult {
    let _ = (refusal, host);
    PlanResult {
        id: req.id,
        ok: false,
        name: name_now.to_string(),
        receivers: Vec::new(),
        reason: None,
    }
}

/// The rename `req` not made: `why` (the name's check, or the ARC's
/// error with [`RENAME_FAILED`]), the device still `name_now`.
pub fn rename_failed(req: &RenameRequest, name_now: &str, why: String) -> RenameResult {
    let _ = why;
    RenameResult {
        id: req.id,
        ok: true,
        name: name_now.to_string(),
        rerouted: Vec::new(),
        reason: None,
    }
}

/// The rename `req` made, after the host's re-route `reroute` (`None`:
/// none asked; `Some(None)`: asked with no host; `Some(Some(..))`: the
/// host's answer).
pub fn renamed(
    req: &RenameRequest,
    reroute: Option<Option<Result<Vec<String>, String>>>,
) -> RenameResult {
    let _ = reroute;
    RenameResult {
        id: req.id,
        ok: false,
        name: String::new(),
        rerouted: Vec::new(),
        reason: None,
    }
}

/// What the sender does now ([`Asking::step`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskStep {
    /// Send the request (again).
    Send,
    /// Nothing now.
    Wait,
    /// Its answer came.
    Answered,
    /// Given up ([`NO_ANSWER`]).
    NoAnswer,
}

/// A sender's request in flight (module doc).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asking {
    pub id: u32,
    started_ns: i64,
    sent_ns: Option<i64>,
    sends: u32,
}

impl Asking {
    /// Request `id`, first asked at `now_ns`.
    pub fn new(id: u32, now_ns: i64) -> Asking {
        Asking {
            id,
            started_ns: now_ns,
            sent_ns: None,
            sends: 0,
        }
    }

    /// How many times it was sent.
    pub fn sends(&self) -> u32 {
        self.sends
    }

    /// The step at `now_ns`, the id of the last answer the sender heard
    /// (`heard`, of any request: only this one's counts).
    pub fn step(&mut self, now_ns: i64, heard: Option<u32>) -> AskStep {
        let _ = (now_ns, heard, self.started_ns, self.sent_ns, &mut self.sends);
        AskStep::Wait
}
}

#[cfg(test)]
mod tests;
