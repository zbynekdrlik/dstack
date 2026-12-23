// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rig-service contract, version 2 (dstack #602; dcontroller's
//! `docs/rig-service-contract.md`, the owner's ruling of 14.12.2026 on
//! airuleset#1484): the HTTP API dcontroller's Map reads and sets every rig
//! service through.
//!
//! - `GET /api/status`: `{app, version, run_id, health, problems, contract:
//!   2, machine, state, switchable, ...the service's fields}`.
//! - `GET /api/config` with an `ETag`; `PUT /api/config` with `If-Match`
//!   (412 stale or missing, 400 `{"error"}` refused, 409 while another
//!   change runs, else the applied config).
//! - `GET /api/schema`, `GET /api/sources`.
//! - `PUT /api/state` `{"state": "on"|"off"}`: 202 + the status read back,
//!   400 refused or not switchable, 409 while another change runs. Nothing
//!   queues.
//!
//! The server holds no app logic: the app implements [`Service`], whose
//! writes may block (they run on a blocking thread). Every write is logged
//! with its caller's address, the state before and after (contract §5).
//! The server runs on a thread of its own ([`serve`]), so a slow request
//! never touches the app's audio or its main loop.

use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::ListenerExt as _;
use serde_json::{Map, Value, json};

pub mod machine;

pub use machine::Machine;

/// The contract version this server speaks.
pub const CONTRACT: u64 = 2;

/// The largest request body taken, bytes (a config is a few hundred).
pub const MAX_BODY: usize = 64 * 1024;

/// What the app gives the contract (its logic; the server is transport).
pub trait Service: Send + Sync + 'static {
    /// The service's own status fields, with `health` ("ok", "warn",
    /// "bad"), `problems` (texts) and `state` ("on", "off").
    fn status(&self) -> Map<String, Value>;
    /// The whole config object.
    fn config(&self) -> Value;
    /// Applies a whole config (`caller` for the log); the applied config,
    /// or why it was refused (`"<field> ..."`).
    fn apply_config(&self, config: Value, caller: &str) -> Result<Value, String>;
    /// The config's JSON Schema.
    fn schema(&self) -> Value;
    /// The picker lists (`x-options` keys) plus `errors`.
    fn sources(&self) -> Value;
    /// Whether the service takes `PUT /api/state` at all.
    fn switchable(&self) -> bool;
    /// Switches the service on or off (`caller` for the log); returns once
    /// the change is applied, or why it was refused.
    fn set_state(&self, on: bool, caller: &str) -> Result<(), String>;
}

/// The fixed part of every status.
#[derive(Debug, Clone)]
pub struct Info {
    /// The app's name (`dlisten`).
    pub app: String,
    pub version: String,
    /// This run's id (a new one each start).
    pub run_id: String,
    /// The machine it runs on; `None` leaves `machine` out (contract §7:
    /// grouped by address), logged at the start.
    pub machine: Option<Machine>,
}

struct Shared {
    info: Info,
    /// The bearer token a write must carry (contract §5); `None`: writes
    /// are open to the rig's LAN. Never logged.
    token: Option<String>,
    service: Arc<dyn Service>,
    /// A write runs (a second answers 409).
    changing: AtomicBool,
}

/// Held while a write runs; frees the slot when dropped.
struct Changing<'a>(&'a AtomicBool);

impl Drop for Changing<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Shared {
    fn begin(&self) -> Option<Changing<'_>> {
        self.changing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Changing(&self.changing))
    }

    fn status(&self) -> Value {
        status_of(&self.info, self.service.switchable(), self.service.status())
    }
}

/// The status: the service's fields under the contract's fixed ones (the
/// service cannot override `app`, `version`, `run_id`, `contract`,
/// `machine` or `switchable`).
pub fn status_of(info: &Info, switchable: bool, fields: Map<String, Value>) -> Value {
    let mut out = fields;
    out.insert("app".into(), json!(info.app));
    out.insert("version".into(), json!(info.version));
    out.insert("run_id".into(), json!(info.run_id));
    out.insert("contract".into(), json!(CONTRACT));
    out.insert("switchable".into(), json!(switchable));
    match &info.machine {
        Some(m) => {
            out.insert("machine".into(), m.to_json());
        }
        None => {
            out.remove("machine");
        }
    }
    for (key, default) in [
        ("health", json!("ok")),
        ("problems", json!([])),
        ("state", json!("on")),
    ] {
        out.entry(key).or_insert(default);
    }
    Value::Object(out)
}

/// The ETag of a config: a quoted FNV-1a hash of its JSON text (stable
/// for one value within a version of serde_json).
pub fn etag_of(config: &Value) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in config.to_string().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("\"{h:016x}\"")
}

/// What a `PUT /api/state` body asks: on (true), off (false), or why it is
/// not a state request.
pub fn state_asked(body: &[u8]) -> Result<bool, String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("state: not JSON ({e})"))?;
    match v.get("state").and_then(Value::as_str) {
        Some("on") => Ok(true),
        Some("off") => Ok(false),
        _ => Err("state: \"on\" or \"off\" expected".into()),
    }
}

/// Whether a write's `Authorization` header (`header`) carries `token`
/// (`Bearer <token>`); any write passes when no token is set. The bytes are
/// compared in full, whatever differs first.
pub fn authorized(token: Option<&str>, header: Option<&str>) -> bool {
    let Some(token) = token else {
        return true;
    };
    let Some(given) = header.and_then(|h| h.strip_prefix("Bearer ")) else {
        return false;
    };
    let (a, b) = (given.as_bytes(), token.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A write's refusal when it lacks the token (401), else `None`.
fn unauthorized(s: &Shared, req: &Request, caller: &str, route: &str) -> Option<Response> {
    let header = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if authorized(s.token.as_deref(), header) {
        return None;
    }
    tracing::warn!(
        caller,
        route,
        "contract: a write without the bearer token refused"
    );
    Some(error(
        StatusCode::UNAUTHORIZED,
        "a write needs the bearer token",
    ))
}

fn error(code: StatusCode, text: &str) -> Response {
    (code, axum::Json(json!({ "error": text }))).into_response()
}

fn caller_of(req: &Request) -> String {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map_or_else(|| "unknown".to_string(), |c| c.0.to_string())
}

async fn body_of(req: Request) -> Result<axum::body::Bytes, Response> {
    axum::body::to_bytes(req.into_body(), MAX_BODY)
        .await
        .map_err(|e| error(StatusCode::BAD_REQUEST, &format!("body: {e}")))
}

async fn get_status(State(s): State<Arc<Shared>>) -> Response {
    axum::Json(s.status()).into_response()
}

fn with_etag(config: &Value, code: StatusCode) -> Response {
    let mut r = (code, axum::Json(config.clone())).into_response();
    if let Ok(v) = HeaderValue::from_str(&etag_of(config)) {
        r.headers_mut().insert(header::ETAG, v);
    }
    r
}

async fn get_config(State(s): State<Arc<Shared>>) -> Response {
    with_etag(&s.service.config(), StatusCode::OK)
}

async fn get_schema(State(s): State<Arc<Shared>>) -> Response {
    axum::Json(s.service.schema()).into_response()
}

async fn get_sources(State(s): State<Arc<Shared>>) -> Response {
    axum::Json(s.service.sources()).into_response()
}

async fn put_config(State(s): State<Arc<Shared>>, req: Request) -> Response {
    let caller = caller_of(&req);
    if let Some(r) = unauthorized(&s, &req, &caller, "/api/config") {
        return r;
    }
    let asked = req
        .headers()
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = match body_of(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(_guard) = s.begin() else {
        tracing::warn!(
            caller,
            "contract: PUT /api/config refused: another change runs"
        );
        return error(StatusCode::CONFLICT, "another change runs");
    };
    let before = s.service.config();
    if asked.as_deref() != Some(etag_of(&before).as_str()) {
        tracing::warn!(
            caller,
            ?asked,
            "contract: PUT /api/config refused: stale or missing If-Match"
        );
        return error(
            StatusCode::PRECONDITION_FAILED,
            "If-Match: stale or missing",
        );
    }
    let config: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, &format!("config: not JSON ({e})")),
    };
    let service = Arc::clone(&s.service);
    let who = caller.clone();
    let asked_config = config.clone();
    let applied = tokio::task::spawn_blocking(move || service.apply_config(config, &who)).await;
    match applied {
        Ok(Ok(after)) => {
            tracing::info!(caller, %before, asked = %asked_config, %after, "contract: config applied");
            with_etag(&after, StatusCode::OK)
        }
        Ok(Err(why)) => {
            tracing::warn!(caller, %before, asked = %asked_config, why, "contract: config refused");
            error(StatusCode::BAD_REQUEST, &why)
        }
        Err(e) => {
            tracing::error!(caller, error = %e, "contract: the config change panicked");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the change failed")
        }
    }
}

async fn put_state(State(s): State<Arc<Shared>>, req: Request) -> Response {
    let caller = caller_of(&req);
    if let Some(r) = unauthorized(&s, &req, &caller, "/api/state") {
        return r;
    }
    let body = match body_of(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let on = match state_asked(&body) {
        Ok(on) => on,
        Err(why) => return error(StatusCode::BAD_REQUEST, &why),
    };
    let asked = if on { "on" } else { "off" };
    if !s.service.switchable() {
        tracing::warn!(
            caller,
            asked,
            "contract: PUT /api/state refused: not switchable"
        );
        return error(StatusCode::BAD_REQUEST, "this service is not switchable");
    }
    let Some(_guard) = s.begin() else {
        tracing::warn!(
            caller,
            asked,
            "contract: PUT /api/state refused: another change runs"
        );
        return error(StatusCode::CONFLICT, "another change runs");
    };
    let before = s
        .service
        .status()
        .get("state")
        .cloned()
        .unwrap_or(json!("on"));
    let service = Arc::clone(&s.service);
    let who = caller.clone();
    let done = tokio::task::spawn_blocking(move || service.set_state(on, &who)).await;
    match done {
        Ok(Ok(())) => {
            let status = s.status();
            tracing::info!(
                caller,
                %before,
                asked,
                after = %status.get("state").cloned().unwrap_or(serde_json::Value::Null),
                "contract: state applied"
            );
            (StatusCode::ACCEPTED, axum::Json(status)).into_response()
        }
        Ok(Err(why)) => {
            tracing::warn!(caller, %before, asked, why, "contract: state refused");
            error(StatusCode::BAD_REQUEST, &why)
        }
        Err(e) => {
            tracing::error!(caller, error = %e, "contract: the state change panicked");
            error(StatusCode::INTERNAL_SERVER_ERROR, "the change failed")
        }
    }
}

/// The contract's routes over `service`; writes need `token` when set.
pub fn router(info: Info, token: Option<String>, service: Arc<dyn Service>) -> Router {
    let shared = Arc::new(Shared {
        info,
        token,
        service,
        changing: AtomicBool::new(false),
    });
    Router::new()
        .route("/api/status", get(get_status))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/schema", get(get_schema))
        .route("/api/sources", get(get_sources))
        .route("/api/state", axum::routing::put(put_state))
        .fallback(|| async { error(StatusCode::NOT_FOUND, "no such route") })
        .with_state(shared)
}

/// Serves the contract on `addr` from a thread of its own (a current-thread
/// tokio runtime). The bind happens here, so a taken port fails the start;
/// returns the thread and the address bound (port 0 gives the OS's).
pub fn serve(
    addr: SocketAddr,
    info: Info,
    token: Option<String>,
    service: Arc<dyn Service>,
) -> Result<(std::thread::JoinHandle<()>, SocketAddr), String> {
    let listener =
        TcpListener::bind(addr).map_err(|e| format!("the contract API on {addr}: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("the contract API on {addr}: {e}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("the contract API on {addr}: {e}"))?;
    match &info.machine {
        Some(m) => {
            tracing::info!(%addr, machine = %m.name, addresses = ?m.addresses, "contract: serving the rig-service API")
        }
        None => tracing::warn!(
            %addr,
            "contract: serving the rig-service API without a machine name (no /etc/mediabox/machine.json, no --machine): dcontroller groups it by address"
        ),
    }
    if token.is_none() {
        tracing::info!(%addr, "contract: writes are open (no bearer token set)");
    }
    let app = router(info, token, service);
    std::thread::Builder::new()
        .name("dstack-contract".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_io()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    tracing::error!(error = %e, "contract: no runtime for the API");
                    return;
                }
            };
            rt.block_on(async move {
                let listener = match tokio::net::TcpListener::from_std(listener) {
                    Ok(l) => l,
                    Err(e) => {
                        tracing::error!(error = %e, "contract: the API socket");
                        return;
                    }
                };
                // A program this one starts holds no connection (dstack #664).
                let listener = listener.tap_io(|stream| {
                    if let Err(e) = dstack::winsock::not_inherited(stream) {
                        tracing::warn!(error = %e, "contract: a started program inherits a connection");
                    }
                });
                let made = app.into_make_service_with_connect_info::<SocketAddr>();
                if let Err(e) = axum::serve(listener, made).await {
                    tracing::error!(error = %e, "contract: the API stopped");
                }
            });
        })
        .map(|h| (h, addr))
        .map_err(|e| format!("the contract API's thread: {e}"))
}

#[cfg(test)]
mod tests;
