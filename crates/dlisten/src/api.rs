// SPDX-License-Identifier: MIT OR Apache-2.0

//! dlisten's rig-service contract API (dstack #602): the glue between
//! `dstack_endpoint::contract` (the HTTP server, on its own thread) and the
//! main loop that owns the session. The API reads the main loop's last
//! view ([`View`], refreshed each second) and asks for changes through the
//! main loop's event channel, waiting for its reply: the session (cpal's
//! stream, the dlink device) never leaves the main thread. What the
//! status, config and sources say is `dlisten::contract`'s.

use std::net::SocketAddr;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use dlisten::contract as said;
use dstack_endpoint::contract::{self, Info, Service};
use serde_json::{Map, Value};

use crate::session::Event;

/// The longest a change waits for the main loop (a start of the Dante
/// device takes seconds; a slower one is reported, never left hanging).
const WAIT: Duration = Duration::from_secs(30);

/// What the main loop last saw.
#[derive(Debug, Default)]
pub struct View {
    /// The status fields ([`said::fields_on`] / [`said::fields_off`]).
    pub fields: Map<String, Value>,
    /// The output played, or that would play.
    pub output: Option<String>,
    /// The outputs' names (empty while off).
    pub outputs: Vec<String>,
    pub on: bool,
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
    fn ask(&self, make: impl FnOnce(Sender<Result<(), String>>) -> Event) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .send(make(tx))
            .map_err(|_| "dlisten is stopping".to_string())?;
        rx.recv_timeout(WAIT)
            .map_err(|_| format!("dlisten did not answer within {} s", WAIT.as_secs()))?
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
        let (on, outputs) = {
            let v = lock(&self.view);
            (v.on, v.outputs.clone())
        };
        if !on {
            return Err("dlisten is off: switch it on first".into());
        }
        let index = said::output_asked(&config, &outputs)?;
        let caller = caller.to_string();
        self.ask(|reply| Event::Config {
            index,
            caller,
            reply,
        })?;
        Ok(said::config_of(Some(&outputs[index])))
    }

    fn schema(&self) -> Value {
        said::schema()
    }

    fn sources(&self) -> Value {
        let v = lock(&self.view);
        said::sources(&v.outputs, v.on)
    }

    fn switchable(&self) -> bool {
        true
    }

    fn set_state(&self, on: bool, caller: &str) -> Result<(), String> {
        let caller = caller.to_string();
        self.ask(|reply| Event::State { on, caller, reply })
    }
}

/// Serves the contract on `addr` for the main loop's `view` and `events`.
pub fn start(
    addr: SocketAddr,
    machine: Option<&str>,
    view: Shared,
    events: Sender<Event>,
) -> Result<(), String> {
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
    contract::serve(addr, info, Arc::new(api)).map(|_| ())
}
