// SPDX-License-Identifier: MIT OR Apache-2.0

//! The contract's routes, driven without a socket (`Router::oneshot`), and
//! one real TCP round trip through [`serve`].

use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

use axum::body::Body;
use axum::http::Request as HttpRequest;
use http_body_util::BodyExt;
use tower::ServiceExt;

use super::*;

/// A service whose state and config live in memory; `gate`, when set,
/// holds `set_state` until the test lets it go.
struct Fake {
    on: Mutex<bool>,
    config: Mutex<Value>,
    switchable: bool,
    refuse: Option<String>,
    gate: Mutex<Option<mpsc::Receiver<()>>>,
    entered: Mutex<Option<mpsc::Sender<()>>>,
    callers: Mutex<Vec<String>>,
    /// The next write panics once.
    panic_once: std::sync::atomic::AtomicBool,
}

impl Fake {
    fn new() -> Self {
        Fake {
            on: Mutex::new(true),
            config: Mutex::new(json!({"output": "Headphones", "mono": false})),
            switchable: true,
            refuse: None,
            gate: Mutex::new(None),
            entered: Mutex::new(None),
            callers: Mutex::new(Vec::new()),
            panic_once: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl Service for Fake {
    fn status(&self) -> Map<String, Value> {
        let on = *self.on.lock().unwrap();
        let mut m = Map::new();
        m.insert("state".into(), json!(if on { "on" } else { "off" }));
        m.insert("depth_ms".into(), json!(7.5));
        // A service that tries to set a fixed field is overridden.
        m.insert("app".into(), json!("not-the-app"));
        m.insert("contract".into(), json!(1));
        m
    }
    fn config(&self) -> Value {
        self.config.lock().unwrap().clone()
    }
    fn apply_config(&self, config: Value, caller: &str) -> Result<Value, String> {
        self.callers.lock().unwrap().push(caller.to_string());
        assert!(
            !self
                .panic_once
                .swap(false, std::sync::atomic::Ordering::SeqCst),
            "a test panic"
        );
        if let Some(why) = &self.refuse {
            return Err(why.clone());
        }
        *self.config.lock().unwrap() = config.clone();
        Ok(config)
    }
    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"output": {"type": "string", "x-options": "outputs"}}})
    }
    fn sources(&self) -> Value {
        json!({"outputs": ["Headphones", "Speakers"], "errors": []})
    }
    fn switchable(&self) -> bool {
        self.switchable
    }
    fn set_state(&self, on: bool, caller: &str) -> Result<(), String> {
        self.callers.lock().unwrap().push(caller.to_string());
        assert!(
            !self
                .panic_once
                .swap(false, std::sync::atomic::Ordering::SeqCst),
            "a test panic"
        );
        if let Some(tx) = self.entered.lock().unwrap().take() {
            let _ = tx.send(());
        }
        if let Some(rx) = self.gate.lock().unwrap().take() {
            let _ = rx.recv_timeout(Duration::from_secs(10));
        }
        if let Some(why) = &self.refuse {
            return Err(why.clone());
        }
        *self.on.lock().unwrap() = on;
        Ok(())
    }
}

fn info(machine: bool) -> Info {
    Info {
        app: "dlisten".into(),
        version: "0.6.290".into(),
        run_id: "run-1".into(),
        machine: machine.then(|| Machine {
            name: "mbc-snv".into(),
            addresses: vec!["10.77.7.32".parse().unwrap()],
        }),
    }
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (StatusCode, Option<String>, Value) {
    let mut b = HttpRequest::builder().method(method).uri(path);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = app
        .clone()
        .oneshot(b.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let code = resp.status();
    let etag = resp
        .headers()
        .get(header::ETAG)
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (code, etag, v)
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn the_status_carries_the_contract_s_fixed_fields_over_the_service_s() {
    rt().block_on(async {
        let app = router(info(true), None, Arc::new(Fake::new()));
        let (code, _, v) = call(&app, "GET", "/api/status", &[], "").await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(v["app"], "dlisten");
        assert_eq!(v["version"], "0.6.290");
        assert_eq!(v["run_id"], "run-1");
        assert_eq!(v["contract"], 2);
        assert_eq!(v["switchable"], true);
        assert_eq!(
            v["machine"],
            json!({"name": "mbc-snv", "addresses": ["10.77.7.32"]})
        );
        assert_eq!(v["state"], "on");
        assert_eq!(v["health"], "ok");
        assert_eq!(v["problems"], json!([]));
        assert_eq!(v["depth_ms"], 7.5);
    });
}

#[test]
fn a_status_without_a_machine_leaves_machine_out() {
    let mut fields = Map::new();
    fields.insert("machine".into(), json!("made up"));
    fields.insert("health".into(), json!("warn"));
    fields.insert("problems".into(), json!(["x"]));
    fields.insert("state".into(), json!("off"));
    let v = status_of(&info(false), false, fields);
    assert!(v.get("machine").is_none(), "{v}");
    // The service's own health, problems and state stay.
    assert_eq!(v["health"], "warn");
    assert_eq!(v["problems"], json!(["x"]));
    assert_eq!(v["state"], "off");
    assert_eq!(v["switchable"], false);
}

#[test]
fn the_config_round_trip_needs_the_current_etag() {
    rt().block_on(async {
        let fake = Arc::new(Fake::new());
        let app = router(info(true), None, fake.clone());
        let (code, etag, v) = call(&app, "GET", "/api/config", &[], "").await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(v["output"], "Headphones");
        let etag = etag.expect("an ETag");
        assert_eq!(etag, etag_of(&v));
        let new = r#"{"output": "Speakers", "mono": false}"#;
        // Missing and stale If-Match: 412, nothing applied.
        let (code, _, v) = call(&app, "PUT", "/api/config", &[], new).await;
        assert_eq!(code, StatusCode::PRECONDITION_FAILED, "{v}");
        let (code, _, _) = call(&app, "PUT", "/api/config", &[("if-match", "\"0\"")], new).await;
        assert_eq!(code, StatusCode::PRECONDITION_FAILED);
        assert_eq!(fake.config()["output"], "Headphones");
        // The current one: applied, the new ETag back.
        let (code, etag2, v) = call(&app, "PUT", "/api/config", &[("if-match", &etag)], new).await;
        assert_eq!(code, StatusCode::OK, "{v}");
        assert_eq!(v["output"], "Speakers");
        assert_eq!(etag2.unwrap(), etag_of(&v));
        assert_eq!(fake.config()["output"], "Speakers");
        // The old ETag is stale now.
        let (code, _, _) = call(&app, "PUT", "/api/config", &[("if-match", &etag)], new).await;
        assert_eq!(code, StatusCode::PRECONDITION_FAILED);
    });
}

#[test]
fn a_refused_or_unreadable_config_is_a_400_with_its_error() {
    rt().block_on(async {
        let mut fake = Fake::new();
        fake.refuse = Some("output: no such output".into());
        let fake = Arc::new(fake);
        let app = router(info(true), None, fake.clone());
        let tag = etag_of(&fake.config());
        let (code, _, v) = call(
            &app,
            "PUT",
            "/api/config",
            &[("if-match", &tag)],
            r#"{"output": "X"}"#,
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert_eq!(v["error"], "output: no such output");
        let (code, _, v) = call(&app, "PUT", "/api/config", &[("if-match", &tag)], "{nope").await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(
            v["error"].as_str().unwrap().starts_with("config: not JSON"),
            "{v}"
        );
    });
}

#[test]
fn schema_and_sources_are_the_service_s() {
    rt().block_on(async {
        let app = router(info(true), None, Arc::new(Fake::new()));
        let (_, _, v) = call(&app, "GET", "/api/schema", &[], "").await;
        assert_eq!(v["properties"]["output"]["x-options"], "outputs");
        let (_, _, v) = call(&app, "GET", "/api/sources", &[], "").await;
        assert_eq!(v["outputs"], json!(["Headphones", "Speakers"]));
        let (code, _, v) = call(&app, "GET", "/api/nothing", &[], "").await;
        assert_eq!(code, StatusCode::NOT_FOUND);
        assert_eq!(v["error"], "no such route");
    });
}

#[test]
fn off_and_on_answer_202_with_the_status_read_back() {
    rt().block_on(async {
        let fake = Arc::new(Fake::new());
        let app = router(info(true), None, fake.clone());
        let (code, _, v) = call(&app, "PUT", "/api/state", &[], r#"{"state": "off"}"#).await;
        assert_eq!(code, StatusCode::ACCEPTED, "{v}");
        assert_eq!(v["state"], "off");
        assert_eq!(v["contract"], 2);
        let (_, _, v) = call(&app, "GET", "/api/status", &[], "").await;
        assert_eq!(v["state"], "off");
        let (code, _, v) = call(&app, "PUT", "/api/state", &[], r#"{"state": "on"}"#).await;
        assert_eq!(code, StatusCode::ACCEPTED);
        assert_eq!(v["state"], "on");
        // No socket: the caller is unknown, and still passed on.
        assert_eq!(*fake.callers.lock().unwrap(), vec!["unknown", "unknown"]);
    });
}

#[test]
fn a_bad_state_body_a_refusal_and_a_service_that_is_not_switchable_are_400() {
    rt().block_on(async {
        let app = router(info(true), None, Arc::new(Fake::new()));
        for body in ["{}", r#"{"state": "standby"}"#, "nope"] {
            let (code, _, v) = call(&app, "PUT", "/api/state", &[], body).await;
            assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
            assert!(v["error"].as_str().unwrap().starts_with("state:"), "{v}");
        }
        let mut fixed = Fake::new();
        fixed.switchable = false;
        let fixed = Arc::new(fixed);
        let app = router(info(true), None, fixed.clone());
        let (code, _, v) = call(&app, "PUT", "/api/state", &[], r#"{"state": "off"}"#).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert_eq!(v["error"], "this service is not switchable");
        assert!(*fixed.on.lock().unwrap(), "never switched");
        assert!(fixed.callers.lock().unwrap().is_empty());
        let mut refusing = Fake::new();
        refusing.refuse = Some("the output is gone".into());
        let app = router(info(true), None, Arc::new(refusing));
        let (code, _, v) = call(&app, "PUT", "/api/state", &[], r#"{"state": "off"}"#).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert_eq!(v["error"], "the output is gone");
    });
}

#[test]
fn a_second_change_while_one_runs_is_a_409_and_nothing_queues() {
    rt().block_on(async {
        let fake = Arc::new(Fake::new());
        let (release, gate) = mpsc::channel();
        let (entered_tx, entered) = mpsc::channel();
        *fake.gate.lock().unwrap() = Some(gate);
        *fake.entered.lock().unwrap() = Some(entered_tx);
        let app = router(info(true), None, fake.clone());
        let first = {
            let app = app.clone();
            tokio::spawn(async move {
                call(&app, "PUT", "/api/state", &[], r#"{"state": "off"}"#).await
            })
        };
        tokio::task::spawn_blocking(move || entered.recv_timeout(Duration::from_secs(10)).unwrap())
            .await
            .unwrap();
        let (code, _, v) = call(&app, "PUT", "/api/state", &[], r#"{"state": "on"}"#).await;
        assert_eq!(code, StatusCode::CONFLICT);
        assert_eq!(v["error"], "another change runs");
        let tag = etag_of(&fake.config());
        let (code, _, _) = call(&app, "PUT", "/api/config", &[("if-match", &tag)], "{}").await;
        assert_eq!(code, StatusCode::CONFLICT);
        release.send(()).unwrap();
        let (code, _, v) = first.await.unwrap();
        assert_eq!(code, StatusCode::ACCEPTED);
        assert_eq!(v["state"], "off");
        // The slot is free again, and the refused change never ran.
        assert_eq!(fake.callers.lock().unwrap().len(), 1);
        let (code, _, v) = call(&app, "PUT", "/api/state", &[], r#"{"state": "on"}"#).await;
        assert_eq!(code, StatusCode::ACCEPTED);
        assert_eq!(v["state"], "on");
    });
}

#[test]
fn a_write_that_panics_answers_500_and_frees_the_slot() {
    rt().block_on(async {
        let fake = Arc::new(Fake::new());
        let app = router(info(true), None, fake.clone());
        fake.panic_once
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let (code, _, v) = call(&app, "PUT", "/api/state", &[], r#"{"state": "off"}"#).await;
        assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(v["error"], "the change failed");
        let (code, _, v) = call(&app, "PUT", "/api/state", &[], r#"{"state": "off"}"#).await;
        assert_eq!(code, StatusCode::ACCEPTED, "the slot is free again: {v}");
        fake.panic_once
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let tag = etag_of(&fake.config());
        let new = r#"{"output": "Speakers", "mono": false}"#;
        let (code, _, _) = call(&app, "PUT", "/api/config", &[("if-match", &tag)], new).await;
        assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
        let (code, _, v) = call(&app, "PUT", "/api/config", &[("if-match", &tag)], new).await;
        assert_eq!(code, StatusCode::OK, "the slot is free again: {v}");
    });
}

#[test]
fn with_a_token_a_write_needs_it_and_a_read_does_not() {
    rt().block_on(async {
        let fake = Arc::new(Fake::new());
        let app = router(info(true), Some("s3cret".into()), fake.clone());
        let off = r#"{"state": "off"}"#;
        for headers in [
            vec![],
            vec![("authorization", "Bearer wrong!")],
            vec![("authorization", "s3cret")],
        ] {
            let (code, _, v) = call(&app, "PUT", "/api/state", &headers, off).await;
            assert_eq!(code, StatusCode::UNAUTHORIZED, "{headers:?}");
            assert_eq!(v["error"], "a write needs the bearer token");
        }
        let tag = etag_of(&fake.config());
        let (code, _, _) = call(&app, "PUT", "/api/config", &[("if-match", &tag)], "{}").await;
        assert_eq!(code, StatusCode::UNAUTHORIZED);
        assert!(
            fake.callers.lock().unwrap().is_empty(),
            "nothing reached the service"
        );
        let (code, _, _) = call(&app, "GET", "/api/status", &[], "").await;
        assert_eq!(code, StatusCode::OK, "reads need no token");
        let (code, _, v) = call(
            &app,
            "PUT",
            "/api/state",
            &[("authorization", "Bearer s3cret")],
            off,
        )
        .await;
        assert_eq!(code, StatusCode::ACCEPTED, "{v}");
        assert_eq!(v["state"], "off");
    });
}

#[test]
fn authorized_compares_the_whole_bearer_token() {
    assert!(authorized(None, None));
    assert!(authorized(None, Some("anything")));
    assert!(authorized(Some("abc"), Some("Bearer abc")));
    assert!(!authorized(Some("abc"), None));
    assert!(!authorized(Some("abc"), Some("Bearer abd")));
    assert!(!authorized(Some("abc"), Some("Bearer ab")));
    assert!(!authorized(Some("abc"), Some("Bearer abcd")));
    assert!(!authorized(Some("abc"), Some("bearer abc")));
    assert!(!authorized(Some("abc"), Some("abc")));
    // Two differences that would cancel in an XOR fold.
    assert!(!authorized(Some("ab"), Some("Bearer ba")));
}

#[test]
fn the_etag_follows_the_config_s_content() {
    let a = json!({"output": "Headphones"});
    assert_eq!(etag_of(&a), etag_of(&json!({"output": "Headphones"})));
    assert_ne!(etag_of(&a), etag_of(&json!({"output": "Speakers"})));
    let t = etag_of(&a);
    assert!(
        t.starts_with('"') && t.ends_with('"') && t.len() == 18,
        "{t}"
    );
}

#[test]
fn the_etag_is_fnv_1a_of_the_json_text() {
    // FNV-1a 64 of `{"output":"Headphones"}`, computed outside the crate.
    assert_eq!(
        etag_of(&json!({"output": "Headphones"})),
        "\"6cb5393ccd44216b\""
    );
}

#[test]
fn a_body_up_to_the_bound_is_taken_and_a_larger_one_refused() {
    rt().block_on(async {
        let fake = Arc::new(Fake::new());
        let app = router(info(true), None, fake.clone());
        let tag = etag_of(&fake.config());
        // 8 KiB of config: inside the 64 KiB bound.
        let big = json!({"output": "x".repeat(8 * 1024)}).to_string();
        let (code, _, v) = call(&app, "PUT", "/api/config", &[("if-match", &tag)], &big).await;
        assert_eq!(code, StatusCode::OK, "{v}");
        let tag = etag_of(&fake.config());
        let huge = json!({"output": "x".repeat(MAX_BODY)}).to_string();
        let (code, _, v) = call(&app, "PUT", "/api/config", &[("if-match", &tag)], &huge).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert!(v["error"].as_str().unwrap().starts_with("body:"), "{v}");
        assert_eq!(MAX_BODY, 65_536);
    });
}

#[test]
fn state_asked_reads_on_and_off_only() {
    assert_eq!(state_asked(br#"{"state": "on"}"#), Ok(true));
    assert_eq!(state_asked(br#"{"state": "off"}"#), Ok(false));
    assert!(state_asked(br#"{"state": "On"}"#).is_err());
    assert!(state_asked(br#"{"state": 1}"#).is_err());
    assert!(state_asked(b"[]").is_err());
}

#[test]
fn serve_answers_over_tcp_and_names_the_caller() {
    use std::io::{Read, Write};
    let fake = Arc::new(Fake::new());
    let (_thread, addr) = serve(
        "127.0.0.1:0".parse().unwrap(),
        info(true),
        None,
        fake.clone(),
    )
    .unwrap();
    let mut s = std::net::TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let body = r#"{"state": "off"}"#;
    write!(
        s,
        "PUT /api/state HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).unwrap();
    assert!(text.starts_with("HTTP/1.1 202"), "{text}");
    assert!(text.contains("\"state\":\"off\""), "{text}");
    let callers = fake.callers.lock().unwrap();
    assert_eq!(callers.len(), 1);
    assert!(callers[0].starts_with("127.0.0.1:"), "{callers:?}");
}

#[test]
fn serve_fails_at_once_on_a_taken_port() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = taken.local_addr().unwrap();
    let e = serve(addr, info(true), None, Arc::new(Fake::new())).unwrap_err();
    assert!(e.starts_with(&format!("the contract API on {addr}")), "{e}");
}
