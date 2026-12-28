// SPDX-License-Identifier: MIT OR Apache-2.0

//! dlisten's side of the rig-service contract (dstack #602,
//! `dstack_endpoint::contract`): what its status, config, schema and
//! sources say. Pure; the binary's `api` module is the glue between these
//! and the running session.
//!
//! - Status: dtray's app status ([`crate::status::app_status`]) with its
//!   `state` (dtray's ok/warn/bad) as the contract's `health`, its line the
//!   one problem when not ok, and `state` the contract's on/off. Off, it is
//!   `health: ok` (off and fine), no problems, and the output it would play.
//!   Not started ([`Phase::Failed`], tried again), it is on and `bad` with
//!   the start's error.
//! - Config: `{"output": <the output's name>}`, the output it plays on
//!   (tray's choice, kept for the next start); the other options are the
//!   command line's.
//! - Sources: `outputs`, the names a config may give.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use serde_json::{Map, Value, json};

use crate::settings::{self, Settings};

/// The contract fields of a running dlisten, from its dtray app status
/// JSON (`app_status`).
pub fn fields_on(app_status: &str) -> Map<String, Value> {
    let mut m = match serde_json::from_str::<Value>(app_status) {
        Ok(Value::Object(m)) => m,
        _ => {
            let mut m = Map::new();
            m.insert("health".into(), json!("bad"));
            m.insert(
                "problems".into(),
                json!(["dlisten's own status could not be read"]),
            );
            m.insert("state".into(), json!("on"));
            return m;
        }
    };
    let health = m
        .remove("state")
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "ok".into());
    let problems: Vec<Value> = if health == "ok" {
        Vec::new()
    } else {
        m.get("line").cloned().into_iter().collect()
    };
    m.insert("health".into(), json!(health));
    m.insert("problems".into(), Value::Array(problems));
    m.insert("state".into(), json!("on"));
    m
}

/// The contract fields of a dlisten switched off: fine and off, with the
/// output it would play on (`None`: the default output); `problem` makes it
/// `bad` (off because its settings could not be read).
pub fn fields_off(output: Option<&str>, problem: Option<&str>) -> Map<String, Value> {
    let mut m = Map::new();
    match problem {
        Some(p) => {
            m.insert("health".into(), json!("bad"));
            m.insert("problems".into(), json!([p]));
        }
        None => {
            m.insert("health".into(), json!("ok"));
            m.insert("problems".into(), json!([]));
        }
    }
    m.insert("state".into(), json!("off"));
    let why = if problem.is_some() {
        "off (its settings could not be read)"
    } else {
        "off (switched off through the contract API)"
    };
    m.insert(
        "line".into(),
        json!(format!("{why}: no output, no Dante device")),
    );
    m.insert("output".into(), json!(output));
    m
}

/// The status while dlisten starts (before its first reading).
pub fn fields_starting() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("health".into(), json!("warn"));
    m.insert("problems".into(), json!(["starting"]));
    m.insert("state".into(), json!("on"));
    m.insert("line".into(), json!("starting"));
    m
}

/// What dlisten is, for the API's thread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Phase {
    /// Starting or running.
    #[default]
    On,
    /// Switched off.
    Off,
    /// Its start failed with this error; it is tried again.
    Failed(String),
}

/// The contract fields of a dlisten whose start failed with `why`, with
/// the output it would play on.
pub fn fields_failed(output: Option<&str>, why: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("health".into(), json!("bad"));
    m.insert("problems".into(), json!([why]));
    m.insert("state".into(), json!("on"));
    m.insert(
        "line".into(),
        json!(format!("not started, tried again every 5 s: {why}")),
    );
    m.insert("output".into(), json!(output));
    m
}

/// Why nothing can be asked of a dlisten in `phase`, if so.
pub fn refusal(phase: &Phase) -> Option<String> {
    match phase {
        Phase::On => None,
        Phase::Off => Some("dlisten is off: switch it on first".into()),
        Phase::Failed(why) => Some(format!("dlisten did not start: {why}")),
    }
}

/// A start that failed and is tried again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failed {
    why: String,
    tries: u32,
}

/// Every how many failed tries one is logged though nothing changed (a
/// minute at one try in 5 s).
pub const LOG_TRIES: u32 = 12;

impl Failed {
    pub fn new(why: String) -> Self {
        Self { why, tries: 1 }
    }

    /// The last start's error.
    pub fn why(&self) -> &str {
        &self.why
    }

    /// One more start failed, with `why`: whether to log it.
    pub fn again(&mut self, why: String) -> bool {
        let log = self.why != why || self.tries.is_multiple_of(LOG_TRIES);
        self.tries = self.tries.wrapping_add(1);
        self.why = why;
        log
    }
}

/// The config: the output it plays on, or would (`None`: the default).
pub fn config_of(output: Option<&str>) -> Value {
    json!({ "output": output })
}

/// The config's JSON Schema.
pub fn schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "dlisten",
        "type": "object",
        "properties": {
            "output": {
                "title": "Output",
                "description": "The output dlisten plays on; kept for the next start",
                "type": ["string", "null"],
                "x-options": "outputs"
            }
        },
        "required": ["output"],
        "additionalProperties": false
    })
}

/// The picker lists: the output names a config may give. Off or not
/// started, dlisten reads no output list: an empty list and why.
pub fn sources(outputs: &[String], phase: &Phase) -> Value {
    match phase {
        Phase::On => json!({ "outputs": outputs, "errors": [] }),
        Phase::Off => {
            json!({ "outputs": [], "errors": ["dlisten is off: no output list is read"] })
        }
        Phase::Failed(why) => {
            json!({ "outputs": [], "errors": [format!("dlisten did not start: {why}")] })
        }
    }
}

/// The output name a config asks for (checked against the live list on
/// the main thread: [`output_index`]).
pub fn output_asked(config: &Value) -> Result<String, String> {
    let Some(obj) = config.as_object() else {
        return Err("config: an object expected".into());
    };
    if let Some(key) = obj.keys().find(|k| k.as_str() != "output") {
        return Err(format!("{key}: not a dlisten setting"));
    }
    obj.get("output")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "output: an output's name expected".into())
}

/// The index of the output named exactly `name` in the live list.
pub fn output_index(name: &str, outputs: &[String]) -> Result<usize, String> {
    outputs
        .iter()
        .position(|o| o == name)
        .ok_or_else(|| format!("output: no output named {name:?}"))
}

/// One asked change's fate, shared by the API (which asks and waits) and
/// the main loop (which applies): taken up, or abandoned by the API after
/// its wait, never both. A change the API gave up on is never applied; a
/// change taken up is waited for to its end, however long the apply.
#[derive(Debug, Clone, Default)]
pub struct Ticket(Arc<AtomicU8>);

const PENDING: u8 = 0;
const TAKEN: u8 = 1;
const ABANDONED: u8 = 2;

impl Ticket {
    /// The main loop takes the change up: false when the API gave up.
    pub fn take(&self) -> bool {
        self.0
            .compare_exchange(PENDING, TAKEN, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// The API gives up: false when the main loop already took it up (then
    /// the API waits for the outcome).
    pub fn abandon(&self) -> bool {
        self.0
            .compare_exchange(PENDING, ABANDONED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

/// Whether a start is off, and why it is bad, from the settings file's
/// read (`loaded`) with or without the contract API (`api`). Unreadable
/// with the API: off and bad (an owner's off must never fail open into a
/// device that sends); without the API: on, as before #602 (nothing could
/// have switched it off).
pub fn start_off(loaded: &Result<Settings, String>, api: bool) -> (bool, Option<String>) {
    match loaded {
        Ok(s) => (s.off, None),
        Err(e) if api => (
            true,
            Some(format!("{e}: kept off until the file is readable")),
        ),
        Err(_) => (false, None),
    }
}

/// Switches dlisten on or off (dstack #602): `start` makes a running
/// session, `stop` ends one; `current` holds it. The state is kept in
/// `settings_file` (`state=off`), its output choice untouched:
/// - off: the file first; a failed save refuses and keeps the session;
/// - on: the start first, then the file; a failed save stops the new
///   session again and refuses;
/// - a settings file that cannot be read refuses before anything changes.
///
/// `failed` is a start tried again (dstack #713), so dlisten is on with no
/// session: off keeps the file and ends the tries, on tries now.
pub fn switch<S>(
    on: bool,
    current: &mut Option<S>,
    failed: &mut Option<Failed>,
    settings_file: &Path,
    start: impl FnOnce() -> Result<S, String>,
    stop: impl FnOnce(S),
) -> Result<(), String> {
    // Read first, also for no change: an Ok always means a readable file.
    let mut saved = settings::load(settings_file)?;
    if on == current.is_some() && (on || failed.is_none()) {
        return Ok(());
    }
    saved.off = !on;
    if on {
        let started = start().map_err(|e| {
            let said = format!("the start failed: {e}");
            if let Some(f) = failed.as_mut() {
                f.again(e);
            }
            said
        })?;
        // A failed start's file says on already: nothing to save.
        if failed.is_none()
            && let Err(e) = settings::save(settings_file, &saved)
        {
            stop(started);
            return Err(format!("not kept for the next start: {e}"));
        }
        *current = Some(started);
        *failed = None;
    } else {
        settings::save(settings_file, &saved)
            .map_err(|e| format!("not kept for the next start: {e}"))?;
        *failed = None;
        if let Some(s) = current.take() {
            stop(s);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<String> {
        vec![
            "Speakers (Realtek(R) Audio)".into(),
            "Headphones (Realtek(R) Audio)".into(),
        ]
    }

    #[test]
    fn a_running_dlisten_s_dtray_state_is_its_health_and_its_state_is_on() {
        let m = fields_on(
            r#"{"line": "Headphones (48000 Hz): audio flowing", "state": "ok", "depth_ms": 7.4, "underruns": 1}"#,
        );
        assert_eq!(m["health"], "ok");
        assert_eq!(m["problems"], json!([]));
        assert_eq!(m["state"], "on");
        assert_eq!(m["depth_ms"], 7.4);
        assert_eq!(m["underruns"], 1);
        assert_eq!(m["line"], "Headphones (48000 Hz): audio flowing");
    }

    #[test]
    fn a_warn_or_bad_dlisten_names_its_line_as_the_problem() {
        for health in ["warn", "bad"] {
            let m = fields_on(&format!(
                r#"{{"line": "waiting for an output holding \"Headphones\"", "state": "{health}"}}"#
            ));
            assert_eq!(m["health"], health);
            assert_eq!(
                m["problems"],
                json!(["waiting for an output holding \"Headphones\""])
            );
            assert_eq!(m["state"], "on");
        }
    }

    #[test]
    fn an_unreadable_app_status_is_bad_and_says_so() {
        for text in ["", "[1]", "not json"] {
            let m = fields_on(text);
            assert_eq!(m["health"], "bad", "{text}");
            assert_eq!(
                m["problems"],
                json!(["dlisten's own status could not be read"])
            );
            assert_eq!(m["state"], "on");
        }
        // No dtray state at all reads as ok.
        assert_eq!(fields_on("{}")["health"], "ok");
    }

    #[test]
    fn off_is_fine_and_off_with_the_output_it_would_play() {
        let m = fields_off(Some("Headphones"), None);
        assert_eq!(m["health"], "ok");
        assert_eq!(m["problems"], json!([]));
        assert_eq!(m["state"], "off");
        assert_eq!(m["output"], "Headphones");
        assert!(m["line"].as_str().unwrap().starts_with("off"));
        assert_eq!(fields_off(None, None)["output"], Value::Null);
        let bad = fields_off(None, Some("the settings x: denied"));
        assert_eq!(bad["health"], "bad");
        assert_eq!(bad["problems"], json!(["the settings x: denied"]));
        assert_eq!(bad["state"], "off");
        assert!(
            bad["line"]
                .as_str()
                .unwrap()
                .starts_with("off (its settings could not be read)"),
            "{bad:?}"
        );
        assert!(
            m["line"]
                .as_str()
                .unwrap()
                .starts_with("off (switched off through the contract API)"),
            "{m:?}"
        );
    }

    #[test]
    fn a_starting_dlisten_is_on_and_warns_starting() {
        let m = fields_starting();
        assert_eq!(m["health"], "warn");
        assert_eq!(m["problems"], json!(["starting"]));
        assert_eq!(m["state"], "on");
        assert_eq!(m["line"], "starting");
    }

    #[test]
    fn config_schema_and_sources_agree_on_the_output() {
        assert_eq!(
            config_of(Some("Headphones")),
            json!({"output": "Headphones"})
        );
        assert_eq!(config_of(None), json!({"output": null}));
        let s = schema();
        assert_eq!(s["properties"]["output"]["x-options"], "outputs");
        assert_eq!(s["additionalProperties"], false);
        let on = sources(&names(), &Phase::On);
        assert_eq!(on["outputs"], json!(names()));
        assert_eq!(on["errors"], json!([]));
        let off = sources(&names(), &Phase::Off);
        assert_eq!(off["outputs"], json!([]));
        assert_eq!(
            off["errors"],
            json!(["dlisten is off: no output list is read"])
        );
    }

    #[test]
    fn a_config_names_one_output_and_the_live_list_finds_it_exactly() {
        assert_eq!(
            output_asked(&json!({"output": "Headphones (Realtek(R) Audio)"})),
            Ok("Headphones (Realtek(R) Audio)".into())
        );
        assert_eq!(
            output_asked(&json!({"output": null})),
            Err("output: an output's name expected".into())
        );
        assert_eq!(
            output_asked(&json!({"output": "x", "mono": true})),
            Err("mono: not a dlisten setting".into())
        );
        assert_eq!(
            output_asked(&json!(["x"])),
            Err("config: an object expected".into())
        );
        let n = names();
        assert_eq!(output_index("Headphones (Realtek(R) Audio)", &n), Ok(1));
        assert_eq!(output_index("Speakers (Realtek(R) Audio)", &n), Ok(0));
        assert_eq!(
            output_index("Headphones", &n),
            Err("output: no output named \"Headphones\"".into())
        );
    }

    #[test]
    fn an_unreadable_settings_file_keeps_an_api_run_off_and_bad() {
        let off = Ok(Settings {
            off: true,
            ..Settings::default()
        });
        assert_eq!(start_off(&off, true), (true, None));
        assert_eq!(start_off(&off, false), (true, None));
        assert_eq!(start_off(&Ok(Settings::default()), true), (false, None));
        let broken: Result<Settings, String> = Err("the settings x: denied".into());
        assert_eq!(
            start_off(&broken, true),
            (
                true,
                Some("the settings x: denied: kept off until the file is readable".into())
            )
        );
        assert_eq!(start_off(&broken, false), (false, None));
    }

    #[test]
    fn a_ticket_is_taken_up_or_abandoned_never_both() {
        let t = Ticket::default();
        let api = t.clone();
        assert!(t.take());
        assert!(!api.abandon(), "taken: the API waits for the outcome");
        assert!(!t.take(), "taken once");
        let t = Ticket::default();
        assert!(t.clone().abandon());
        assert!(!t.take(), "abandoned: never applied");
        assert!(!t.abandon(), "abandoned once");
    }

    /// A session stand-in: its number, and the stops it saw.
    #[derive(Debug, PartialEq)]
    struct Fake(u32);

    #[test]
    fn off_saves_first_and_stops_on_starts_first_and_saves() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pc-dlisten.settings");
        settings::save(
            &file,
            &Settings {
                output: Some("Headphones".into()),
                off: false,
            },
        )
        .unwrap();
        let mut current = Some(Fake(1));
        let mut stopped = Vec::new();
        switch(
            false,
            &mut current,
            &mut None,
            &file,
            || panic!("no start"),
            |s| stopped.push(s),
        )
        .unwrap();
        assert_eq!(current, None);
        assert_eq!(stopped, vec![Fake(1)]);
        let kept = settings::load(&file).unwrap();
        assert!(kept.off);
        assert_eq!(
            kept.output.as_deref(),
            Some("Headphones"),
            "the choice stays"
        );
        // Off again: nothing happens.
        switch(
            false,
            &mut current,
            &mut None,
            &file,
            || panic!("no start"),
            |_| panic!("no stop"),
        )
        .unwrap();
        switch(
            true,
            &mut current,
            &mut None,
            &file,
            || Ok(Fake(2)),
            |_| panic!("no stop"),
        )
        .unwrap();
        assert_eq!(current, Some(Fake(2)));
        let kept = settings::load(&file).unwrap();
        assert!(!kept.off);
        assert_eq!(kept.output.as_deref(), Some("Headphones"));
        switch(
            true,
            &mut current,
            &mut None,
            &file,
            || panic!("no start"),
            |_| panic!("no stop"),
        )
        .unwrap();
    }

    #[test]
    fn a_failed_start_stays_off_with_the_file_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pc-dlisten.settings");
        let off = Settings {
            output: None,
            off: true,
        };
        settings::save(&file, &off).unwrap();
        let mut current: Option<Fake> = None;
        let e = switch(
            true,
            &mut current,
            &mut None,
            &file,
            || Err("no output".into()),
            |_| panic!("no stop"),
        )
        .unwrap_err();
        assert_eq!(e, "the start failed: no output");
        assert_eq!(current, None);
        assert_eq!(settings::load(&file).unwrap(), off);
    }

    #[test]
    fn a_settings_file_that_cannot_be_read_or_written_refuses_and_keeps_the_state() {
        let dir = tempfile::tempdir().unwrap();
        // A folder where the file should be: unreadable and unwritable.
        let file = dir.path().join("pc-dlisten.settings");
        std::fs::create_dir(&file).unwrap();
        let mut current = Some(Fake(1));
        let e = switch(
            false,
            &mut current,
            &mut None,
            &file,
            || panic!("no start"),
            |_| panic!("no stop"),
        )
        .unwrap_err();
        assert!(e.starts_with("the settings "), "{e}");
        assert_eq!(current, Some(Fake(1)), "never stopped");
        // No change asked, and still no Ok on an unreadable file.
        let e = switch(
            true,
            &mut current,
            &mut None,
            &file,
            || panic!("no start"),
            |_| panic!("no stop"),
        )
        .unwrap_err();
        assert!(e.starts_with("the settings "), "{e}");
        // Readable but not writable: a folder where the save's temp file
        // goes (fails for root too).
        let under = dir.path().join("ro-dlisten.settings");
        settings::save(&under, &Settings::default()).unwrap();
        std::fs::create_dir(settings::temp_for(&under)).unwrap();
        let e = switch(
            false,
            &mut current,
            &mut None,
            &under,
            || panic!("no start"),
            |_| panic!("no stop"),
        )
        .unwrap_err();
        assert!(e.starts_with("not kept for the next start"), "{e}");
        assert_eq!(current, Some(Fake(1)), "off refused: the session stays");
        let mut off: Option<Fake> = None;
        let mut stopped = Vec::new();
        let e = switch(
            true,
            &mut off,
            &mut None,
            &under,
            || Ok(Fake(3)),
            |s| stopped.push(s),
        )
        .unwrap_err();
        assert!(e.starts_with("not kept for the next start"), "{e}");
        assert_eq!(off, None);
        assert_eq!(stopped, vec![Fake(3)], "the new session is stopped again");
    }

    const TAKEN: &str = "the Dante device pc-dlisten did not start: ARC on UDP 4442: in use";

    /// dstack #713, mbc 28.12.2026: dlisten's ports were another app's, and
    /// its status said "starting" for five minutes.
    #[test]
    fn a_failed_start_is_bad_and_names_the_reason() {
        let m = fields_failed(Some("Headphones"), TAKEN);
        assert_eq!(m["health"], "bad");
        assert_eq!(m["problems"], json!([TAKEN]));
        assert_eq!(m["state"], "on");
        assert_eq!(m["output"], "Headphones");
        let line = m["line"].as_str().unwrap();
        assert!(line.contains(TAKEN), "{line}");
        assert_eq!(fields_failed(None, TAKEN)["output"], Value::Null);
        let failed = Phase::Failed(TAKEN.into());
        assert_eq!(refusal(&Phase::On), None);
        assert_eq!(
            refusal(&Phase::Off).as_deref(),
            Some("dlisten is off: switch it on first")
        );
        assert_eq!(
            refusal(&failed),
            Some(format!("dlisten did not start: {TAKEN}"))
        );
        assert_eq!(
            sources(&[], &failed),
            json!({"outputs": [], "errors": [format!("dlisten did not start: {TAKEN}")]})
        );
    }

    #[test]
    fn a_repeated_failure_is_logged_when_it_changes_and_once_a_minute() {
        let mut f = Failed::new("a".into());
        let logged: Vec<bool> = (0..2 * LOG_TRIES).map(|_| f.again("a".into())).collect();
        let at: Vec<usize> = (0..logged.len()).filter(|&i| logged[i]).collect();
        // The first failure was logged by its maker: tries 13 and 25.
        assert_eq!(at, [11, 23]);
        assert!(f.again("b".into()));
        assert_eq!(f.why(), "b");
        assert!(!f.again("b".into()));
    }

    /// Off while the start keeps failing: kept for the next start and tried
    /// no more; on tries at once and keeps the newest reason.
    #[test]
    fn a_dlisten_that_did_not_start_switches_off_and_on() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pc-dlisten.settings");
        let mut current: Option<Fake> = None;
        let mut failed = Some(Failed::new("taken".into()));
        let e = switch(
            true,
            &mut current,
            &mut failed,
            &file,
            || Err("still taken".into()),
            |_| panic!("no stop"),
        )
        .unwrap_err();
        assert_eq!(e, "the start failed: still taken");
        assert_eq!(failed.as_ref().map(Failed::why), Some("still taken"));
        switch(
            true,
            &mut current,
            &mut failed,
            &file,
            || Ok(Fake(1)),
            |_| panic!("no stop"),
        )
        .unwrap();
        assert_eq!((current.take(), failed), (Some(Fake(1)), None));
        let mut failed = Some(Failed::new("taken".into()));
        switch(
            false,
            &mut current,
            &mut failed,
            &file,
            || panic!("no start"),
            |_| panic!("no stop"),
        )
        .unwrap();
        assert_eq!((current, failed), (None, None));
        assert!(settings::load(&file).unwrap().off);
        // On again after a failed start saves nothing (its file says on), so
        // a file that cannot be written does not refuse it.
        settings::save(&file, &Settings::default()).unwrap();
        std::fs::create_dir(settings::temp_for(&file)).unwrap();
        let mut current = None;
        switch(
            true,
            &mut current,
            &mut Some(Failed::new("taken".into())),
            &file,
            || Ok(Fake(2)),
            |_| panic!("no stop"),
        )
        .unwrap();
        assert_eq!(current, Some(Fake(2)));
    }
}
