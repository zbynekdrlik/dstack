// SPDX-License-Identifier: MIT OR Apache-2.0

//! The hub's contract API (dstack #612): its status read from a real hub
//! (no link: no mDNS socket is opened), every write refused, and one real
//! TCP round trip through [`start`].

use std::io::{Read, Write};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use tower::ServiceExt;

use super::*;

fn hub() -> dstack::announce::link::hub::Hub {
    dstack::announce::link::cli::bind(0).expect("a hub on a port of the OS's")
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// `method path` with `headers` and `body`: the code and the JSON body.
async fn call(
    app: &axum::Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(path);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = app
        .clone()
        .oneshot(b.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let code = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (code, serde_json::from_slice(&bytes).unwrap())
}

fn info_for_test() -> Info {
    Info {
        app: APP.into(),
        version: "0.6.306".into(),
        run_id: "run-1".into(),
        machine: None,
    }
}

#[test]
fn the_status_is_the_hub_s_facts_under_the_contract_s_fields() {
    let hub = hub();
    let app = contract::router(info_for_test(), None, Arc::new(Hub::new(hub.watch())));
    rt().block_on(async {
        let (code, v) = call(&app, "GET", "/api/status", &[], "").await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(v["app"], "dmdns");
        assert_eq!(v["version"], "0.6.306");
        assert_eq!(v["contract"], 2);
        assert_eq!(v["switchable"], false);
        assert_eq!(v["state"], "on");
        assert_eq!(v["health"], "ok");
        assert_eq!(v["problems"], json!([]));
        assert_eq!(v["links"], 0);
        assert_eq!(v["line"], "no device linked");
        assert_eq!(v["listening"], hub.addr().to_string().as_str());
        assert_eq!(v["counts"]["relayed"], 0);
    });
}

#[test]
fn every_write_is_refused_and_the_config_is_empty() {
    let hub = hub();
    let app = contract::router(info_for_test(), None, Arc::new(Hub::new(hub.watch())));
    rt().block_on(async {
        let (code, config) = call(&app, "GET", "/api/config", &[], "").await;
        assert_eq!((code, &config), (StatusCode::OK, &json!({})));
        let etag = contract::etag_of(&config);
        let (code, v) = call(
            &app,
            "PUT",
            "/api/config",
            &[(header::IF_MATCH.as_str(), etag.as_str())],
            "{}",
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        assert_eq!(v["error"], READ_ONLY);
        let (code, v) = call(&app, "PUT", "/api/state", &[], r#"{"state": "off"}"#).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{v}");
        let (code, v) = call(&app, "GET", "/api/schema", &[], "").await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(v["title"], "dmdns");
        assert_eq!(v["properties"], json!({}));
        assert_eq!(v["additionalProperties"], false);
        let (code, v) = call(&app, "GET", "/api/sources", &[], "").await;
        assert_eq!((code, v), (StatusCode::OK, json!({ "errors": [] })));
    });
    // The writes the server would pass on are refused by the hub too.
    let h = Hub::new(hub.watch());
    assert_eq!(h.apply_config(json!({}), "t"), Err(READ_ONLY.to_string()));
    assert_eq!(h.set_state(true, "t"), Err(READ_ONLY.to_string()));
}

#[test]
fn start_serves_the_status_over_tcp_with_the_machine_named() {
    let hub = hub();
    let api = Api {
        addr: "127.0.0.1:0".parse().unwrap(),
        machine: Some("dmdns-test-pc".into()),
    };
    let at = start(&api, hub.watch()).expect("served");
    assert!(at.ip().is_loopback() && at.port() != 0, "{at}");
    let mut s = std::net::TcpStream::connect(at).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    write!(
        s,
        "GET /api/status HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).unwrap();
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    let body: Value = serde_json::from_str(text.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(body["app"], "dmdns");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(body["health"], "ok");
    let run = body["run_id"].as_str().unwrap();
    assert!(
        run.starts_with(&format!("{}-", std::process::id())),
        "{run}"
    );
    // A machine name unless the box's identity file names it.
    let name = body["machine"]["name"].as_str().unwrap();
    if !std::path::Path::new(contract::machine::MEDIABOX_FILE).exists() {
        assert_eq!(name, "dmdns-test-pc");
    }
    // A taken port is the starter's error (the hub keeps serving).
    let again = Api {
        addr: at,
        machine: None,
    };
    let e = start(&again, hub.watch()).unwrap_err();
    assert!(e.contains(&at.to_string()), "{e}");
}
