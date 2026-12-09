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
//!    true, why the host could not plan ([`NO_HOST`], [`HOST_DOWN`],
//!    [`HOST_NO_PLAN`]): the user can then only rename, or cancel.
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
/// A plan is kept for its rename's re-route this long (the user's
/// confirmation is of the receivers as they were then).
pub const PLAN_KEEP_NS: i64 = 60_000_000_000;
/// A step the rename thread has not answered this long is no longer
/// waited for (a host that hangs, a thread that died): the next request
/// is decided anew: 10 s past the sender's timeout. A literal, not a sum
/// (the sum's `-` mutant keeps every test's relation and survives).
pub const RUNNING_LIMIT_NS: i64 = 30_000_000_000;
const _: () = assert!(RUNNING_LIMIT_NS > ASK_TIMEOUT_NS);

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
/// A re-route whose plan is older than [`PLAN_KEEP_NS`], or made while the
/// device had another name.
pub const PLAN_STALE: &str =
    "the plan is too old or the device was renamed since: ask the plan again";
/// A re-route asked for the name the device has already.
pub const ALREADY_NAMED: &str =
    "the device has this name already: nothing re-routed (re-route the receivers in dcontroller)";
/// The host's plan cannot be carried whole (more receivers than a plan
/// carries, or a name too long).
pub const TOO_MANY: &str = "the host would re-route more receivers than a plan carries (16), or a receiver's name is over 63 bytes: re-route them in dcontroller";
/// The rename thread's step failed (a panic outside the host).
pub const STEP_FAILED: &str = "the bridge's rename step failed";
/// The bridge stopped during the step.
pub const STOPPED: &str = "the bridge stopped";
/// A step that waited behind a held one past the sender's timeout.
pub const NOT_RUN: &str = "not run: the bridge's rename thread was held past 20 s";
/// The bridge has no host to plan or re-route.
pub const NO_HOST: &str = "the bridge has no host to re-route receivers";
/// The host could not be reached to plan or re-route ([`HostError::Down`]).
pub const HOST_DOWN: &str = "the host is unreachable";
/// The host was reached and did not plan ([`HostError::Refused`]): its
/// reason follows.
pub const HOST_NO_PLAN: &str = "the host did not plan";
/// The host was reached and re-routed none ([`HostError::Refused`]), or
/// the bridge stopped before it was asked: the reason follows.
pub const NOT_REROUTED: &str = "not re-routed";
/// The bridge's rename thread is gone.
pub const THREAD_GONE: &str = "the bridge's rename thread is gone";
/// The sender's give-up after [`ASK_TIMEOUT_NS`].
pub const NO_ANSWER: &str =
    "no answer from the bridge in 20 s (an older bridge cannot rename, or its host held the step)";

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
        /// Why the plan had no receivers (the host down, none, a list too
        /// long): the answer says nothing was re-routed.
        plan_reason: Option<String>,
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

/// Why the host gave no plan or re-route (dstack #577): the user is told
/// which, never "unreachable" for a host that answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// The host could not be reached (or did not answer): shown after
    /// [`HOST_DOWN`].
    Down(String),
    /// The host was reached and refused, with its reason (e.g. the
    /// receivers changed since the plan, or a name two boxes answer to):
    /// shown after [`HOST_NO_PLAN`] for a plan, [`NOT_REROUTED`] for a
    /// re-route.
    Refused(String),
}

/// A host's re-route ([`Host::reroute`]): the receivers it re-routed, and
/// why not all of the plan's when fewer came through (dstack #577; carried
/// in RENAMED's reason after "renamed; ").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rerouted {
    pub receivers: Vec<String>,
    pub reason: Option<String>,
}

impl Rerouted {
    /// All of `receivers` re-routed, nothing to say.
    pub fn all(receivers: Vec<String>) -> Rerouted {
        Rerouted {
            receivers,
            reason: None,
        }
    }
}

/// The bridge's host: plans and re-routes receivers, never renames (the
/// bridge does). Called on the bridge's rename thread (never the stream's
/// reader), one call at a time; it may block, under the sender's 20 s.
pub trait Host: Send + Sync {
    /// The receivers a rename from `old` to `new` would re-route; why not
    /// ([`HostError`]: unreachable, or reached and refused).
    fn plan(&self, old: &str, new: &str) -> Result<Vec<String>, HostError>;
    /// Re-routes exactly `receivers` from `old` to `new` (the device is
    /// renamed already): those re-routed, with a reason when fewer than
    /// `receivers` ([`Rerouted`]), or why none ([`HostError`]). Only a
    /// subscription that still points at `old` moves (the user confirmed
    /// the plan's list; a receiver re-patched since is the user's new
    /// choice).
    fn reroute(&self, old: &str, new: &str, receivers: &[String]) -> Result<Rerouted, HostError>;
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

    /// [`Host::plan`], a panic refused with its message.
    pub fn plan(&self, old: &str, new: &str) -> Result<Vec<String>, HostError> {
        caught(|| self.0.plan(old, new))
    }

    /// [`Host::reroute`], a panic refused with its message.
    pub fn reroute(
        &self,
        old: &str,
        new: &str,
        receivers: &[String],
    ) -> Result<Rerouted, HostError> {
        caught(|| self.0.reroute(old, new, receivers))
    }
}

/// `f`'s result; a panic in it (another project's code must not end the
/// bridge's rename thread) is [`HostError::Refused`] with its message (the
/// host was reached), logged.
fn caught<T>(f: impl FnOnce() -> Result<T, HostError>) -> Result<T, HostError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|panic| {
        let why = panic
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "no message".to_string());
        tracing::error!("far bridge: the rename host panicked: {why}");
        Err(HostError::Refused(format!("the host panicked: {why}")))
    })
}

/// The bridge's renames (module doc).
#[derive(Debug, Default)]
pub struct Renames {
    /// The step the thread runs, and since when.
    running: Option<(Ask, i64)>,
    answered: VecDeque<(Ask, Answer)>,
    plans: VecDeque<Plan>,
    last_rename_ns: Option<i64>,
}

/// A plan answered ok, kept for its rename's re-route.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Plan {
    id: u32,
    name: String,
    /// The device's name when it was planned.
    from: String,
    receivers: Vec<String>,
    /// Why it has no receivers, when it says.
    reason: Option<String>,
    at_ns: i64,
}

impl Renames {
    /// The decision for `ask` at `now_ns`, the device named `name_now` (a
    /// refusal carries it).
    pub fn on_request(&mut self, now_ns: i64, ask: Ask, name_now: &str) -> Decision {
        if let Some((_, a)) = self.answered.iter().find(|(asked, _)| *asked == ask) {
            return Decision::Answer(a.clone());
        }
        if let Some((running, since)) = &self.running {
            if *running == ask {
                return Decision::Running;
            }
            if now_ns - since >= RUNNING_LIMIT_NS {
                tracing::warn!(step = ?running, "far bridge: a rename step unanswered past its limit is no longer waited for");
                self.running = None;
            }
        }
        let (id, name) = ask.id_name();
        let refusal = if !dstack::device::valid_device_name(name) {
            Some(NOT_A_NAME)
        } else if name == name_now {
            let mut a = ask.named_already();
            if let (Answer::Rename(r), Ask::Rename(req)) = (&mut a, &ask)
                && req.reroute
            {
                r.reason = Some(ALREADY_NAMED.to_string());
            }
            self.keep(ask, a.clone());
            return Decision::Answer(a);
        } else if self.running.is_some() {
            Some(BUSY)
        } else {
            match &ask {
                Ask::Plan(_) => None,
                Ask::Rename(_)
                    if self
                        .last_rename_ns
                        .is_some_and(|at| now_ns - at < RENAME_EVERY_NS) =>
                {
                    Some(TOO_SOON)
                }
                Ask::Rename(r) if r.reroute => self.plan_refusal(now_ns, id, name, name_now),
                Ask::Rename(_) => None,
            }
        };
        if let Some(why) = refusal {
            let a = ask.refused(name_now, why);
            // Busy and too soon pass: a retry of the request decides again
            // (its plan's rename must not stay refused for good).
            if !matches!(why, BUSY | TOO_SOON) {
                self.keep(ask, a.clone());
            }
            return Decision::Answer(a);
        }
        let job = match &ask {
            Ask::Plan(r) => Job::Plan(r.clone()),
            Ask::Rename(r) => Job::Rename {
                plan_reason: r
                    .reroute
                    .then(|| self.plan_of(id, name).and_then(|p| p.reason.clone()))
                    .flatten(),
                req: r.clone(),
                receivers: r.reroute.then(|| {
                    self.plan_of(id, name)
                        .map(|p| p.receivers.clone())
                        .unwrap_or_default()
                }),
            },
        };
        self.running = Some((ask, now_ns));
        Decision::Run(job)
    }

    /// Why a re-route of `id` and `name` cannot go (no plan, or one too old
    /// or made under another name than `name_now`); `None` when its plan
    /// holds.
    fn plan_refusal(
        &self,
        now_ns: i64,
        id: u32,
        name: &str,
        name_now: &str,
    ) -> Option<&'static str> {
        match self.plan_of(id, name) {
            None => Some(NO_PLAN),
            Some(p) if p.from != name_now || now_ns - p.at_ns >= PLAN_KEEP_NS => Some(PLAN_STALE),
            Some(_) => None,
        }
    }

    /// Whether the rename thread runs a request.
    pub fn running(&self) -> bool {
        self.running.is_some()
    }

    /// The rename thread answered `ask` with `answer` at `now_ns`: kept
    /// for its retries, no longer running; a plan answered ok is kept for
    /// its rename, a rename made starts the rate limit.
    pub fn answered(&mut self, now_ns: i64, ask: Ask, answer: Answer) {
        if self.running.as_ref().is_some_and(|(r, _)| *r == ask) {
            self.running = None;
        }
        match &answer {
            Answer::Plan(p) if p.ok => {
                if self.plans.len() == ANSWERS_KEPT {
                    self.plans.pop_front();
                }
                let (id, name) = ask.id_name();
                self.plans.push_back(Plan {
                    id,
                    name: name.to_string(),
                    from: p.name.clone(),
                    receivers: p.receivers.clone(),
                    reason: p.reason.clone(),
                    at_ns: now_ns,
                });
            }
            Answer::Rename(r) if r.ok => self.last_rename_ns = Some(now_ns),
            _ => {}
        }
        self.keep(ask, answer);
    }

    /// `ask` ([`Decision::Run`]) could not be handed to the rename thread
    /// (it is gone): answered [`THREAD_GONE`], the device still
    /// `name_now`.
    pub fn not_handed(&mut self, now_ns: i64, ask: Ask, name_now: &str) -> Answer {
        let a = ask.refused(name_now, THREAD_GONE);
        self.answered(now_ns, ask, a.clone());
        a
    }

    /// The plan of `id` and `name`, the newest.
    fn plan_of(&self, id: u32, name: &str) -> Option<&Plan> {
        self.plans
            .iter()
            .rev()
            .find(|p| p.id == id && p.name == name)
    }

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
    !name.eq_ignore_ascii_case(name_now)
}

/// Why a name cannot be taken after the network's answer `taken` (a
/// record of another device came, or the error asking); `None` when it is
/// free.
pub fn taken_reason(taken: Result<bool, String>) -> Option<String> {
    match taken {
        Ok(false) => None,
        Ok(true) => Some(TAKEN.to_string()),
        Err(e) => Some(format!("{NOT_CHECKED}: {e}")),
    }
}

/// The plan's answer to `req`, the device named `name_now`: refused for
/// `refusal` (the name's check), else ok with the host's plan (`None`: no
/// host; an error: the host down, or its refusal, said as which).
pub fn plan_answer(
    req: &PlanRequest,
    name_now: &str,
    refusal: Option<String>,
    host: Option<Result<Vec<String>, HostError>>,
) -> PlanResult {
    let (ok, receivers, reason) = match (refusal, host) {
        (Some(why), _) => (false, Vec::new(), Some(why)),
        (None, None) => (true, Vec::new(), Some(NO_HOST.to_string())),
        (None, Some(Err(HostError::Down(e)))) => {
            (true, Vec::new(), Some(format!("{HOST_DOWN}: {e}")))
        }
        (None, Some(Err(HostError::Refused(e)))) => {
            (true, Vec::new(), Some(format!("{HOST_NO_PLAN}: {e}")))
        }
        (None, Some(Ok(r))) if !carried(&r) => (true, Vec::new(), Some(TOO_MANY.to_string())),
        (None, Some(Ok(r))) => (true, r, None),
    };
    PlanResult {
        id: req.id,
        ok,
        name: name_now.to_string(),
        receivers,
        reason,
    }
}

/// Whether a list of receivers goes on the wire whole: at most
/// [`crate::wire::MAX_NAMES`] names, each 1 to [`crate::wire::MAX_NAME`]
/// bytes (a plan that is cut would re-route receivers the user never saw).
pub fn carried(receivers: &[String]) -> bool {
    receivers.len() <= crate::wire::MAX_NAMES
        && receivers
            .iter()
            .all(|r| (1..=crate::wire::MAX_NAME).contains(&r.len()))
}

/// The rename `req` not made: `why` (the name's check, or the ARC's
/// error with [`RENAME_FAILED`]), the device still `name_now`.
pub fn rename_failed(req: &RenameRequest, name_now: &str, why: String) -> RenameResult {
    RenameResult {
        id: req.id,
        ok: false,
        name: name_now.to_string(),
        rerouted: Vec::new(),
        reason: Some(why),
    }
}

/// The rename `req` made, after the host's re-route `reroute` (`None`:
/// none asked; `Some(None)`: asked with no host; `Some(Some(..))`: the
/// host's answer: those re-routed and why not all, or why none, the host
/// down said apart from its refusal).
pub fn renamed(
    req: &RenameRequest,
    reroute: Option<Option<Result<Rerouted, HostError>>>,
) -> RenameResult {
    let (rerouted, reason) = match reroute {
        None => (Vec::new(), None),
        Some(None) => (Vec::new(), Some(format!("renamed; {NO_HOST}"))),
        Some(Some(Err(HostError::Down(e)))) => {
            (Vec::new(), Some(format!("renamed; {HOST_DOWN}: {e}")))
        }
        Some(Some(Err(HostError::Refused(e)))) => {
            (Vec::new(), Some(format!("renamed; {NOT_REROUTED}: {e}")))
        }
        Some(Some(Ok(r))) if !carried(&r.receivers) => {
            let more = format!(
                "renamed; the host re-routed {} receivers, more than an answer shows",
                r.receivers.len()
            );
            (Vec::new(), Some(more))
        }
        Some(Some(Ok(r))) => (r.receivers, r.reason.map(|why| format!("renamed; {why}"))),
    };
    RenameResult {
        id: req.id,
        ok: true,
        name: req.name.clone(),
        rerouted,
        reason,
    }
}

/// Whether another device has the name, after the network's query:
/// `heard` its record; with nothing heard and `send_errors` > 0 the query
/// never went out, so the name was NOT checked (an error, never "free").
pub fn taken_of(heard: bool, send_errors: u64) -> Result<bool, String> {
    if heard {
        return Ok(true);
    }
    if send_errors > 0 {
        return Err(format!(
            "its query could not be sent ({send_errors} send errors)"
        ));
    }
    Ok(false)
}

/// What the rename thread does to the world ([`run_job`]): the bridge's
/// `bridge/run.rs` (the network, the device's ARC, the host), a test's
/// fakes.
pub trait Effects {
    /// Whether another device on the network has `name` (an error: not
    /// asked).
    fn taken(&mut self, name: &str) -> Result<bool, String>;
    /// Renames the device `name`.
    fn rename(&mut self, name: &str) -> Result<(), String>;
    /// The host's plan; `None`: no host.
    fn plan(&mut self, old: &str, new: &str) -> Option<Result<Vec<String>, HostError>>;
    /// The host's re-route of exactly `receivers`; `None`: no host.
    fn reroute(
        &mut self,
        old: &str,
        new: &str,
        receivers: &[String],
    ) -> Option<Result<Rerouted, HostError>>;
    /// The bridge stopped: nothing more is changed.
    fn stopped(&self) -> bool;
}

/// Why `name` cannot be had (taken, or not checked); `None` when it can or
/// is the device's own `name_now` in other case (not asked).
fn name_check(fx: &mut impl Effects, name: &str, name_now: &str) -> Option<String> {
    if !needs_check(name, name_now) {
        return None;
    }
    taken_reason(fx.taken(name))
}

/// The rename thread's step `job`, the device named `name_now`: a plan
/// checks the name and asks the host's plan; a rename checks the name,
/// renames the device, then (asked, with receivers) the host re-routes
/// them. Nothing is renamed or re-routed after the bridge stopped, or
/// after a check refused.
pub fn run_job(job: &Job, name_now: &str, fx: &mut impl Effects) -> Answer {
    match job {
        Job::Plan(req) => {
            let refusal = name_check(fx, &req.name, name_now)
                .or_else(|| fx.stopped().then(|| STOPPED.to_string()));
            let host = match refusal {
                None => fx.plan(name_now, &req.name),
                Some(_) => None,
            };
            Answer::Plan(plan_answer(req, name_now, refusal, host))
        }
        Job::Rename {
            req,
            receivers,
            plan_reason,
        } => {
            if let Some(why) = name_check(fx, &req.name, name_now) {
                return Answer::Rename(rename_failed(req, name_now, why));
            }
            if fx.stopped() {
                return Answer::Rename(rename_failed(req, name_now, STOPPED.to_string()));
            }
            if let Err(e) = fx.rename(&req.name) {
                return Answer::Rename(rename_failed(
                    req,
                    name_now,
                    format!("{RENAME_FAILED}: {e}"),
                ));
            }
            let reroute = receivers.as_ref().map(|rs| {
                if rs.is_empty() {
                    Some(Ok(Rerouted::default()))
                } else if fx.stopped() {
                    Some(Err(HostError::Refused(STOPPED.to_string())))
                } else {
                    fx.reroute(name_now, &req.name, rs)
                }
            });
            let mut made = renamed(req, reroute);
            // A host that re-routed fewer than asked must say why; one
            // that did not is said for it (dstack #577).
            if let Some(rs) = receivers
                && made.reason.is_none()
                && made.rerouted.len() < rs.len()
            {
                made.reason = Some(format!(
                    "renamed; the host re-routed {} of {} receivers and gave no reason",
                    made.rerouted.len(),
                    rs.len()
                ));
            }
            if let Some(why) = plan_reason
                && made.reason.is_none()
                && made.rerouted.is_empty()
            {
                made.reason = Some(format!("renamed; nothing re-routed: {why}"));
            }
            Answer::Rename(made)
        }
    }
}

/// Whether a step handed to the rename thread at `handed_ns` is too old to
/// run at `now_ns` (it waited behind a held step past the sender's
/// [`ASK_TIMEOUT_NS`]: the sender gave up and its checks are old): it is
/// answered [`NOT_RUN`] with no effect.
pub fn expired(handed_ns: i64, now_ns: i64) -> bool {
    now_ns - handed_ns >= ASK_TIMEOUT_NS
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
        if heard == Some(self.id) {
            return AskStep::Answered;
        }
        if now_ns - self.started_ns >= ASK_TIMEOUT_NS {
            return AskStep::NoAnswer;
        }
        if self.sent_ns.is_some_and(|at| now_ns - at < ASK_EVERY_NS) {
            return AskStep::Wait;
        }
        self.sent_ns = Some(now_ns);
        self.sends += 1;
        AskStep::Send
    }
}

#[cfg(test)]
mod tests;
