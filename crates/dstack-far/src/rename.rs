// SPDX-License-Identifier: MIT OR Apache-2.0

//! Renaming a far bridge's Dante device from its sender (dstack #543, the
//! shape of dcontroller#217). The sender asks with a RENAME datagram
//! ([`crate::wire::KIND_RENAME`]: an id and the name wanted); the bridge
//! hands it to its HOST (dcontroller, [`RenameHost`] on the bridge's
//! [`Options`](crate::bridge::Options)) and sends back exactly what the
//! host answers ([`crate::wire::KIND_RENAMED`]: the id, ok, the name now,
//! a reason). dstack-far never renames anything itself.
//!
//! - [`Renames`]: the bridge's decision per request, before the host: a
//!   retry of a request already answered (its id AND name) gets that
//!   answer again, a retry of the request the host is running gets
//!   nothing, a bridge with no host
//!   answers [`NOT_SUPPORTED`], a name that is not a Dante device name
//!   ([`dstack::device::valid_device_name`]) is refused, as is a new
//!   request while another runs or within [`RENAME_EVERY_NS`] of the last
//!   one handed to the host (the rate limit).
//! - [`Asking`]: the sender's retry: the request at once, again every
//!   [`ASK_EVERY_NS`] until its answer comes, given up after
//!   [`ASK_TIMEOUT_NS`] ([`NO_ANSWER`]: an older bridge ignores the
//!   datagram).
//!
//! Both are pure (the caller's clock, no socket); the bridge's reader and
//! host thread (`bridge/run.rs`) and dsend's far session apply them.
//!
//! - **The id is the asker's and must be new for each request** (dtray's:
//!   a number it never reused, such as the time in ms): an answer is
//!   matched to its request by the id. The bridge keys its kept answers
//!   by id and name, so a reused id with another name is a new request
//!   there; an asker that reuses an id for the same name gets the kept
//!   answer.
//! - **Trust:** a request is taken only from the bridge's configured
//!   sender address (the same filter as the stream and its NACKs), the
//!   wire's only check (version 1 has no authentication). It is the first
//!   datagram on this path that changes state: whoever can send from the
//!   sender's address can ask a rename. The host applies its own policy
//!   (names it refuses, a log of who asked) on top.
//! - **The host's time:** an asker gives up after [`ASK_TIMEOUT_NS`]; a
//!   host that takes longer renames while the asker shows no answer.

use std::collections::VecDeque;
use std::sync::Arc;

/// A new request reaches the host at most this often (the rate limit).
pub const RENAME_EVERY_NS: i64 = 5_000_000_000;
/// The answers a bridge keeps for retries of their ids.
pub const ANSWERS_KEPT: usize = 8;
/// The sender asks again this often until the answer comes: a little
/// under dsend's 1 s wake, so each wake asks again (a wake a few ms early
/// must not skip one).
pub const ASK_EVERY_NS: i64 = 900_000_000;
/// The sender gives a request up this long after its first ask.
pub const ASK_TIMEOUT_NS: i64 = 20_000_000_000;

/// A bridge with no host's answer.
pub const NOT_SUPPORTED: &str = "rename not supported by this bridge";
/// A name that is not a Dante device name.
pub const NOT_A_NAME: &str =
    "not a valid Dante device name (1 to 31 of A-Z a-z 0-9 and '-', no '-' at either end)";
/// A new request while the host runs another.
pub const BUSY: &str = "another rename is still running";
/// A new request within [`RENAME_EVERY_NS`] of the last one.
pub const TOO_SOON: &str = "renamed less than 5 s ago: try again in a few seconds";
/// The host panicked, or its thread is gone.
pub const HOST_FAILED: &str = "the bridge's rename host failed";
/// The sender's give-up after [`ASK_TIMEOUT_NS`].
pub const NO_ANSWER: &str = "no answer from the bridge in 20 s (an older bridge cannot rename)";

/// A sender's request: the bridge's Dante device to be named `name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameRequest {
    /// The asker's id, which its answer carries back.
    pub id: u32,
    pub name: String,
}

/// The answer to a [`RenameRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameResult {
    /// The request's id.
    pub id: u32,
    /// Renamed.
    pub ok: bool,
    /// The device's name now (the new one when `ok`).
    pub name: String,
    /// Why not, or a note.
    pub reason: Option<String>,
}

impl RenameResult {
    /// A refusal of request `id` for `reason`, the device still `name_now`.
    pub fn refused(id: u32, name_now: &str, reason: &str) -> RenameResult {
        RenameResult {
            id,
            ok: false,
            name: name_now.to_string(),
            reason: Some(reason.to_string()),
        }
    }
}

/// The host's rename handler's type ([`RenameHost`]).
type HostFn = dyn Fn(&RenameRequest) -> RenameResult + Send + Sync;

/// The host's rename handler, cloneable with the bridge's options: called
/// on the bridge's own thread (never the stream's reader), one request at
/// a time; it may block for as long as the rename takes, under
/// [`ASK_TIMEOUT_NS`] (the asker gives up then). The bridge sends its
/// `ok`, `name` and `reason` back with the request's id the moment it
/// returns, from that thread.
#[derive(Clone)]
pub struct RenameHost(Arc<HostFn>);

impl std::fmt::Debug for RenameHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RenameHost")
    }
}

impl RenameHost {
    /// The handler `f`.
    pub fn new(f: impl Fn(&RenameRequest) -> RenameResult + Send + Sync + 'static) -> RenameHost {
        RenameHost(Arc::new(f))
    }

    /// The host's answer to `req`, with `req`'s id; a host that panics
    /// answers [`HOST_FAILED`] with the device's name before the call
    /// (`name_now`), and its panic is logged.
    pub fn call(&self, req: &RenameRequest, name_now: &str) -> RenameResult {
        // The host is another project's code: a panic in it must not end
        // the bridge's rename thread (later requests would read "still
        // running" for ever).
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (self.0)(req))) {
            Ok(answer) => RenameResult {
                id: req.id,
                ..answer
            },
            Err(panic) => {
                let why = panic
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_string())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "no message".to_string());
                tracing::error!(id = req.id, "far bridge: the rename host panicked: {why}");
                RenameResult::refused(req.id, name_now, HOST_FAILED)
            }
        }
    }
}

/// What the bridge does with a request ([`Renames::on_request`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Hand it to the host.
    Ask(RenameRequest),
    /// Send this answer now.
    Answer(RenameResult),
    /// The host is running this request: its answer comes when it is done.
    Running,
}

/// The bridge's renames (module doc).
#[derive(Debug, Default)]
pub struct Renames {
    running: Option<RenameRequest>,
    answered: VecDeque<(RenameRequest, RenameResult)>,
    last_ask_ns: Option<i64>,
}

impl Renames {
    /// The decision for `req` at `now_ns`; `hosted` whether the bridge has
    /// a host, `name_now` the device's name (a refusal carries it).
    pub fn on_request(
        &mut self,
        now_ns: i64,
        req: RenameRequest,
        hosted: bool,
        name_now: &str,
    ) -> Decision {
        if let Some((_, a)) = self.answered.iter().find(|(asked, _)| *asked == req) {
            return Decision::Answer(a.clone());
        }
        if self.running.as_ref() == Some(&req) {
            return Decision::Running;
        }
        let refusal = if !hosted {
            Some(NOT_SUPPORTED)
        } else if !dstack::device::valid_device_name(&req.name) {
            Some(NOT_A_NAME)
        } else if self.running.is_some() {
            Some(BUSY)
        } else if self
            .last_ask_ns
            .is_some_and(|at| now_ns - at < RENAME_EVERY_NS)
        {
            Some(TOO_SOON)
        } else {
            None
        };
        if let Some(why) = refusal {
            let r = RenameResult::refused(req.id, name_now, why);
            self.keep(req, r.clone());
            return Decision::Answer(r);
        }
        self.running = Some(req.clone());
        self.last_ask_ns = Some(now_ns);
        Decision::Ask(req)
    }

    /// The host answered `req` with `result`: kept for its retries, and no
    /// longer running.
    pub fn answered(&mut self, req: RenameRequest, result: RenameResult) {
        if self.running.as_ref() == Some(&req) {
            self.running = None;
        }
        self.keep(req, result);
    }

    /// `req` ([`Decision::Ask`]) could not be handed to the host (its
    /// thread is gone): answered [`HOST_FAILED`], the device still
    /// `name_now`, as if the host had.
    pub fn not_handed(&mut self, req: RenameRequest, name_now: &str) -> RenameResult {
        let r = RenameResult::refused(req.id, name_now, HOST_FAILED);
        self.answered(req, r.clone());
        r
    }

    /// Keeps `req`'s `result` among the last [`ANSWERS_KEPT`].
    fn keep(&mut self, req: RenameRequest, result: RenameResult) {
        if self.answered.len() == ANSWERS_KEPT {
            self.answered.pop_front();
        }
        self.answered.push_back((req, result));
    }
}

/// What the sender does now ([`Asking::step`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskStep {
    /// Send the request (again).
    Send,
    /// Nothing now.
    Wait,
    /// Its answer came.
    Answered(RenameResult),
    /// Given up ([`NO_ANSWER`]).
    NoAnswer,
}

/// A sender's request in flight (module doc).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asking {
    pub id: u32,
    pub name: String,
    started_ns: i64,
    sent_ns: Option<i64>,
    sends: u32,
}

impl Asking {
    /// Request `id` for `name`, first asked at `now_ns`.
    pub fn new(id: u32, name: String, now_ns: i64) -> Asking {
        Asking {
            id,
            name,
            started_ns: now_ns,
            sent_ns: None,
            sends: 0,
        }
    }

    /// How many times it was sent.
    pub fn sends(&self) -> u32 {
        self.sends
    }

    /// The step at `now_ns`, the last answer the sender `heard` (of any
    /// id: only this one's counts).
    pub fn step(&mut self, now_ns: i64, heard: Option<&RenameResult>) -> AskStep {
        if let Some(r) = heard.filter(|r| r.id == self.id) {
            return AskStep::Answered(r.clone());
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
