// SPDX-License-Identifier: MIT OR Apache-2.0

//! The PC's mDNS hub's side of the rig-service contract (dstack #612, the
//! ROZHODNUTÉ of 17.12.2026: `dmdns` serves `GET /api/status` like dsync
//! and dlisten, so dcontroller sees the PC's hub itself). The `dmdns`
//! binary lives in this crate for that: the hub is the dstack crate's
//! (`dstack::announce::link`), which cannot use [`crate::contract`] (this
//! crate depends on it); the binary hands [`start`] to its command line.
//!
//! Read only: the status is the hub's facts in its own words
//! ([`dstack::announce::link::status::fields`]); there is no config (an
//! empty object, its schema allowing nothing), no picker, no switch
//! (`switchable: false`), and every write is refused with 400.

use std::net::SocketAddr;
use std::sync::Arc;

use dstack::announce::link::cli::Api;
use dstack::announce::link::hub::Watch;
use dstack::announce::link::status;
use serde_json::{Map, Value, json};

use crate::contract::{self, Info, Service};

/// The app's name in the status.
pub const APP: &str = "dmdns";

/// Why a write is refused.
pub const READ_ONLY: &str = "dmdns has no settings and is never switched off: its API reads only";

/// The hub as a contract service.
pub struct Hub {
    watch: Watch,
}

impl Hub {
    pub fn new(watch: Watch) -> Hub {
        Hub { watch }
    }
}

impl Service for Hub {
    fn status(&self) -> Map<String, Value> {
        status::fields(&self.watch.facts())
    }

    fn config(&self) -> Value {
        json!({})
    }

    fn apply_config(&self, _config: Value, caller: &str) -> Result<Value, String> {
        tracing::warn!(caller, "dmdns: a config write refused (read only)");
        Err(READ_ONLY.to_string())
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "dmdns",
            "description": "The PC's mDNS hub for dstack devices: no settings",
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    fn sources(&self) -> Value {
        json!({ "errors": [] })
    }

    fn switchable(&self) -> bool {
        false
    }

    fn set_state(&self, _on: bool, caller: &str) -> Result<(), String> {
        tracing::warn!(caller, "dmdns: a state write refused (never switched off)");
        Err(READ_ONLY.to_string())
    }
}

/// This run's id: the process and its start in ms.
fn run_id() -> String {
    format!(
        "{}-{:x}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis())
    )
}

/// The status's fixed part: `dmdns`, this version, a run id, the machine
/// (`/etc/mediabox/machine.json`, else `machine` and the PC's addresses).
pub fn info(machine: Option<&str>) -> Result<Info, String> {
    Ok(Info {
        app: APP.into(),
        version: env!("CARGO_PKG_VERSION").into(),
        run_id: run_id(),
        machine: contract::machine::this_machine(machine)?,
    })
}

/// Serves the hub's status on `api` from a thread of its own (the
/// `dmdns` binary's [`dstack::announce::link::cli::StartApi`]): the
/// address bound, or why not. No token: it takes no write.
pub fn start(api: &Api, watch: Watch) -> Result<SocketAddr, String> {
    let info = info(api.machine.as_deref())?;
    contract::serve(api.addr, info, None, Arc::new(Hub::new(watch))).map(|(_, at)| at)
}

#[cfg(test)]
mod tests;
