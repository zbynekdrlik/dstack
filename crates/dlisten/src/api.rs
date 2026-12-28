// SPDX-License-Identifier: MIT OR Apache-2.0

//! dlisten's rig-service contract API (dstack #602): the glue between
//! `dstack_endpoint::contract` (the HTTP server, on its own thread) and the
//! main loop that owns the session. The API reads the main loop's last
//! view ([`View`], refreshed each second) and asks for changes through the
//! main loop's event channel, waiting for its reply: the session (cpal's
//! stream, the dlink device) never leaves the main thread. What the
//! status, config and sources say is `dlisten::contract`'s.

use std::net::SocketAddr;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use dlisten::contract::{self as said, Phase, Ticket};
use dstack_endpoint::contract::{self, Info, Service};
use serde_json::{Map, Value};

use crate::session::Event;

/// How long the main loop may take a change up after it was asked (it is
/// busy for a start's few seconds at most): later the API gives the change
/// up and it is never applied. A change taken up is waited for to its end.
const TAKE_UP: Duration = Duration::from_secs(10);
/// The longest a taken change is waited for (a start that hangs): then its
/// outcome is unknown, and the status tells what happened.
const OUTCOME: Duration = Duration::from_secs(120);

/// What the main loop last saw.
#[derive(Debug, Default)]
pub struct View {
    /// The status fields ([`said::fields_on`], [`said::fields_off`],
    /// [`said::fields_failed`]).
    pub fields: Map<String, Value>,
    /// The output played, or that would play.
    pub output: Option<String>,
    /// The outputs' names (empty with no session).
    pub outputs: Vec<String>,
    pub phase: Phase,
}

/// The view shared by the main loop and the API's thread.
pub type Shared = Arc<Mutex<View>>;

fn lock(v: &Shared) -> std::sync::MutexGuard<'_, View> {
    v.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Api {
    view: Shared,
    events: Mutex<Sender<Event>>,
}

impl Api {
    /// Sends `make(reply)` to the main loop and waits for its outcome.
    fn ask(
        &self,
        make: impl FnOnce(Ticket, Sender<Result<(), String>>) -> Event,
    ) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        let ticket = Ticket::default();
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .send(make(ticket.clone(), tx))
            .map_err(|_| "dlisten is stopping".to_string())?;
        match rx.recv_timeout(TAKE_UP) {
            Ok(done) => done,
            Err(RecvTimeoutError::Disconnected) => Err("dlisten is stopping".into()),
            Err(RecvTimeoutError::Timeout) => {
                if ticket.abandon() {
                    return Err(format!(
                        "dlisten did not take the change up within {} s: not applied",
                        TAKE_UP.as_secs()
                    ));
                }
                // Taken up: its outcome comes, or the loop ends.
                rx.recv_timeout(OUTCOME).unwrap_or_else(|e| match e {
                    RecvTimeoutError::Disconnected => Err("dlisten is stopping".into()),
                    RecvTimeoutError::Timeout => Err(format!(
                        "taken up, but no outcome within {} s: read the status",
                        OUTCOME.as_secs()
                    )),
                })
            }
        }
    }
}

impl Service for Api {
    fn status(&self) -> Map<String, Value> {
        lock(&self.view).fields.clone()
    }

    fn config(&self) -> Value {
        said::config_of(lock(&self.view).output.as_deref())
    }

    fn apply_config(&self, config: Value, caller: &str) -> Result<Value, String> {
        if let Some(why) = said::refusal(&lock(&self.view).phase) {
            return Err(why);
        }
        let output = said::output_asked(&config)?;
        let caller = caller.to_string();
        let asked = output.clone();
        self.ask(|ticket, reply| Event::Config {
            output: asked,
            caller,
            ticket,
            reply,
        })?;
        Ok(said::config_of(Some(&output)))
    }

    fn schema(&self) -> Value {
        said::schema()
    }

    fn sources(&self) -> Value {
        let v = lock(&self.view);
        said::sources(&v.outputs, &v.phase)
    }

    fn switchable(&self) -> bool {
        true
    }

    fn set_state(&self, on: bool, caller: &str) -> Result<(), String> {
        let caller = caller.to_string();
        self.ask(|ticket, reply| Event::State {
            on,
            caller,
            ticket,
            reply,
        })
    }
}

/// Serves the contract on `addr` for the main loop's `view` and `events`;
/// writes need the token in `token_file` (its first line) when given.
pub fn start(
    addr: SocketAddr,
    machine: Option<&str>,
    token_file: Option<&std::path::Path>,
    view: Shared,
    events: Sender<Event>,
) -> Result<(), String> {
    let token = match token_file {
        Some(f) => {
            let text = std::fs::read_to_string(f)
                .map_err(|e| format!("--api-token-file {}: {e}", f.display()))?;
            let t = text.lines().next().unwrap_or("").trim().to_string();
            if t.is_empty() {
                return Err(format!("--api-token-file {}: empty", f.display()));
            }
            Some(t)
        }
        None => None,
    };
    let machine = contract::machine::this_machine(machine)?;
    let run_id = format!(
        "{}-{:x}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis())
    );
    let info = Info {
        app: "dlisten".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        run_id,
        machine,
    };
    let api = Api {
        view,
        events: Mutex::new(events),
    };
    contract::serve(addr, info, token, Arc::new(api)).map(|_| ())
}
