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
//! - Config: `{"output": <the output's name>}`, the output it plays on
//!   (tray's choice, kept for the next start); the other options are the
//!   command line's.
//! - Sources: `outputs`, the names a config may give.

use serde_json::{Map, Value, json};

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
/// output it would play on (`None`: the default output).
pub fn fields_off(output: Option<&str>) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("health".into(), json!("ok"));
    m.insert("problems".into(), json!([]));
    m.insert("state".into(), json!("off"));
    m.insert(
        "line".into(),
        json!("off (switched off through the contract API): no output, no Dante device"),
    );
    m.insert("output".into(), json!(output));
    m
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

/// The picker lists: the output names a config may give. Off, dlisten
/// reads no output list (it holds no device): an empty list and why.
pub fn sources(outputs: &[String], on: bool) -> Value {
    if on {
        json!({ "outputs": outputs, "errors": [] })
    } else {
        json!({ "outputs": [], "errors": ["dlisten is off: no output list is read"] })
    }
}

/// The output a config asks for: its index in `outputs` (an exact name).
pub fn output_asked(config: &Value, outputs: &[String]) -> Result<usize, String> {
    let Some(obj) = config.as_object() else {
        return Err("config: an object expected".into());
    };
    if let Some(key) = obj.keys().find(|k| k.as_str() != "output") {
        return Err(format!("{key}: not a dlisten setting"));
    }
    let Some(name) = obj.get("output").and_then(Value::as_str) else {
        return Err("output: an output's name expected".into());
    };
    outputs
        .iter()
        .position(|o| o == name)
        .ok_or_else(|| format!("output: no output named {name:?}"))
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
        let m = fields_off(Some("Headphones"));
        assert_eq!(m["health"], "ok");
        assert_eq!(m["problems"], json!([]));
        assert_eq!(m["state"], "off");
        assert_eq!(m["output"], "Headphones");
        assert!(m["line"].as_str().unwrap().starts_with("off"));
        assert_eq!(fields_off(None)["output"], Value::Null);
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
        let on = sources(&names(), true);
        assert_eq!(on["outputs"], json!(names()));
        assert_eq!(on["errors"], json!([]));
        let off = sources(&names(), false);
        assert_eq!(off["outputs"], json!([]));
        assert_eq!(
            off["errors"],
            json!(["dlisten is off: no output list is read"])
        );
    }

    #[test]
    fn a_config_names_one_listed_output_exactly() {
        let n = names();
        assert_eq!(
            output_asked(&json!({"output": "Headphones (Realtek(R) Audio)"}), &n),
            Ok(1)
        );
        assert_eq!(
            output_asked(&json!({"output": "Speakers (Realtek(R) Audio)"}), &n),
            Ok(0)
        );
        assert_eq!(
            output_asked(&json!({"output": "Headphones"}), &n),
            Err("output: no output named \"Headphones\"".into())
        );
        assert_eq!(
            output_asked(&json!({"output": null}), &n),
            Err("output: an output's name expected".into())
        );
        assert_eq!(
            output_asked(
                &json!({"output": "Speakers (Realtek(R) Audio)", "mono": true}),
                &n
            ),
            Err("mono: not a dlisten setting".into())
        );
        assert_eq!(
            output_asked(&json!(["x"]), &n),
            Err("config: an object expected".into())
        );
    }
}
