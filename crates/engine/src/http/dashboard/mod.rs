//! The web dashboard: one page and the JSON it polls. Every caller has already been identified.

mod accounts;
mod machines;

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use base64::Engine;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::Deps;
use super::auth::store;
use super::body::{self, BodyError};
use crate::api::{Caller, DetailOptions, Error, ErrorCode};
use crate::config::{Auth, Config};
use crate::mcp::Mcp;
use crate::types::HistoryQuery;

const PAGE: &str = include_str!("page.html");
/// Only the page's own script runs: it is named by its hash.
static PAGE_CSP: LazyLock<String> = LazyLock::new(|| {
    let script = PAGE
        .split_once("<script>")
        .and_then(|(_, rest)| rest.split_once("</script>"))
        .map_or("", |(script, _)| script);
    let hash = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(script.as_bytes()));
    format!(
        "default-src 'none'; style-src 'unsafe-inline'; script-src 'sha256-{hash}'; img-src data:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    )
});

static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);

struct Dashboard {
    deps: Deps,
    mcp: Mcp,
}

type Shared = State<Arc<Dashboard>>;

pub(super) fn routes(deps: Deps, mcp: Mcp) -> Router {
    LazyLock::force(&STARTED);
    let state = Arc::new(Dashboard { deps, mcp });
    Router::new()
        .route("/dashboard", get(page))
        .route("/dashboard/api/state", get(snapshot))
        .route("/dashboard/api/sessions/{name}", get(detail))
        .route("/dashboard/api/sessions/{name}/respond", post(respond))
        .route(
            "/dashboard/api/agents/{id}/default-model",
            post(default_model),
        )
        .route("/dashboard/api/history", get(history))
        .merge(accounts::routes())
        .merge(machines::routes())
        .layer(middleware::map_response(|response: Response| async {
            secured(response)
        }))
        .with_state(state)
}

/// The headers every dashboard answer carries.
pub(crate) fn secured(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

fn reply(status: StatusCode, value: &impl Serialize) -> Response {
    match serde_json::to_vec(value) {
        Ok(body) => (
            status,
            [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
            body,
        )
            .into_response(),
        Err(error) => {
            tracing::error!("writing an answer failed: {error}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn refuse(status: StatusCode, error: &str, message: &str) -> Response {
    reply(status, &json!({ "error": error, "message": message }))
}

fn core_refusal(status: StatusCode, error: &Error) -> Response {
    reply(
        status,
        &json!({ "error": error.code, "message": error.message }),
    )
}

fn internal(error: &Error) -> Response {
    tracing::error!("a dashboard request failed: {}", error.message);
    reply(
        StatusCode::INTERNAL_SERVER_ERROR,
        &json!({ "error": "server_error", "error_description": "internal error" }),
    )
}

fn unreadable(error: BodyError) -> Response {
    reply(
        error.status(),
        &json!({ "error": "invalid_request", "error_description": "the request could not be read" }),
    )
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(HeaderName::try_from(name).ok()?)?.to_str().ok()
}

fn sends_json(headers: &HeaderMap) -> bool {
    header_text(headers, "content-type")
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
}

/// For posts that change something: only the page itself may send them.
fn same_origin(config: &Config, headers: &HeaderMap) -> bool {
    if header_text(headers, "sec-fetch-site").is_some_and(|s| s != "same-origin" && s != "none") {
        return false;
    }
    let Some(claimed) = header_text(headers, "origin").or_else(|| header_text(headers, "referer"))
    else {
        return false;
    };
    let Ok(claimed) = url::Url::parse(claimed) else {
        return false;
    };
    let public = config
        .public_url
        .as_deref()
        .and_then(|u| url::Url::parse(u).ok());
    if public.is_some_and(|p| p.origin() == claimed.origin()) {
        return true;
    }
    let Some(host) = claimed.host_str() else {
        return false;
    };
    let host = match claimed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    header_text(headers, "host") == Some(host.as_str())
}

/// The whole guard of the posts that start a login or add a machine.
fn guard(config: &Config, headers: &HeaderMap) -> Option<Response> {
    if !same_origin(config, headers) {
        return Some(refuse(
            StatusCode::FORBIDDEN,
            "forbidden",
            "cross-origin request refused",
        ));
    }
    (!sends_json(headers)).then(|| {
        refuse(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "bad_input",
            "send application/json",
        )
    })
}

/// A JSON object from a small body; anything else readable is an empty one.
async fn object(body: Body, limit: usize) -> Result<Map<String, Value>, BodyError> {
    let bytes = body::read(body, limit, body::SHORT).await?;
    if bytes.is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_slice(&bytes) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(Value::Array(_)) => Ok(Map::new()),
        _ => Err(BodyError::Broken),
    }
}

fn query(uri: &Uri) -> HashMap<String, Vec<String>> {
    let mut all: HashMap<String, Vec<String>> = HashMap::new();
    let pairs = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes());
    for (name, value) in pairs.take(100) {
        all.entry(name.into_owned())
            .or_default()
            .push(value.into_owned());
    }
    all
}

/// Digits, given once or not at all.
fn number(query: &HashMap<String, Vec<String>>, name: &str) -> Result<Option<u64>, ()> {
    match query.get(name).map(Vec::as_slice) {
        None => Ok(None),
        Some([v]) if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) => {
            Ok(Some(v.parse().unwrap_or(u64::MAX)))
        }
        _ => Err(()),
    }
}

async fn page() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CONTENT_SECURITY_POLICY, PAGE_CSP.as_str()),
        ],
        PAGE,
    )
        .into_response()
}

fn config_summary(config: &Config, restricted: bool) -> Value {
    let mut auth = Map::new();
    let login = match &config.auth {
        Auth::None => "none",
        Auth::CloudflareAccess { .. } => "cloudflare-access",
        Auth::Dev { .. } => "dev",
    };
    auth.insert("login".into(), json!(login));
    match &config.auth {
        Auth::CloudflareAccess { team, allow, .. } if !restricted => {
            auth.insert("team".into(), json!(team));
            auth.insert("allowed".into(), json!(allow.len()));
        }
        Auth::Dev { email } if !restricted => {
            auth.insert("email".into(), json!(email));
        }
        _ => {}
    }
    let notify = &config.notify;
    let channels: Vec<&str> = [
        notify.telegram.as_ref().map(|_| "telegram"),
        notify.ntfy_url.as_ref().map(|_| "ntfy"),
        notify.command.as_ref().map(|_| "command"),
    ]
    .into_iter()
    .flatten()
    .collect();
    json!({
        "listen": config.listen.to_string(),
        "publicUrl": config.public_url,
        "maxWaitMs": config.max_wait.as_millis() as u64,
        "idleParkAfterMs": config.idle_park_after.as_millis() as u64,
        "maxLiveSessions": config.max_live_sessions,
        "auth": auth,
        "notify": { "channels": channels, "nagAfterMs": notify.nag_after.as_millis() as u64 },
    })
}

async fn snapshot(State(app): Shared, Extension(caller): Extension<Caller>, uri: Uri) -> Response {
    let config = &app.deps.config;
    app.deps.core.touch_usage();
    let snapshot = app.deps.core.snapshot(&caller);
    let restricted = snapshot.viewer.restricted;
    let grants: Vec<Value> = if restricted || config.auth == Auth::None {
        Vec::new()
    } else {
        match store::list_grants(&app.deps.db) {
            Ok(grants) => grants
                .into_iter()
                .map(|g| {
                    json!({
                        "clientName": g.client_name,
                        "clientId": g.client_id,
                        "email": g.email,
                        "createdAt": g.created_at,
                        "expiresAt": g.expires_at,
                    })
                })
                .collect(),
            Err(error) => {
                tracing::warn!("listing grants failed: {error}");
                Vec::new()
            }
        }
    };
    let mut body = Map::new();
    body.insert("version".into(), json!(crate::VERSION));
    body.insert("now".into(), json!(crate::time::now()));
    body.insert("uptimeSeconds".into(), json!(STARTED.elapsed().as_secs()));
    body.insert("config".into(), config_summary(config, restricted));
    if let Ok(Value::Object(fields)) = serde_json::to_value(&snapshot) {
        body.extend(fields);
    }
    body.insert("grants".into(), Value::Array(grants));
    if query(&uri).get("tools").is_none_or(|t| t != &["0"]) {
        body.insert("mcp".into(), app.mcp.contract());
    }
    reply(StatusCode::OK, &body)
}

async fn detail(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    Path(name): Path<String>,
    uri: Uri,
) -> Response {
    let query = query(&uri);
    let (Ok(since), Ok(limit)) = (number(&query, "since"), number(&query, "limit")) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_input",
            "since and limit must be integers",
        );
    };
    let options = DetailOptions {
        since,
        limit: limit.map(|n| n.try_into().unwrap_or(u32::MAX)),
    };
    match app.deps.core.detail(&name, options, &caller).await {
        Ok(detail) => reply(StatusCode::OK, &detail),
        Err(e) if e.code == ErrorCode::NotFound => core_refusal(StatusCode::NOT_FOUND, &e),
        Err(e) if e.code == ErrorCode::Unreachable => {
            core_refusal(StatusCode::SERVICE_UNAVAILABLE, &e)
        }
        Err(e) => internal(&e),
    }
}

fn not_from_the_page(headers: &HeaderMap) -> Option<Response> {
    (!sends_json(headers) || header_text(headers, "sec-fetch-site") == Some("cross-site"))
        .then(|| refuse(StatusCode::FORBIDDEN, "forbidden", "same-origin JSON only"))
}

async fn respond(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Some(refusal) = not_from_the_page(&headers) {
        return refusal;
    }
    let fields = match object(body, 16 * 1024).await {
        Ok(fields) => fields,
        Err(error) => return unreadable(error),
    };
    let text = |key| {
        fields
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let (Some(request), Some(answer)) = (text("request"), text("answer")) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_input",
            "request and answer must be strings",
        );
    };
    match app.deps.core.respond(&name, request, answer, &caller).await {
        Ok(session) => reply(StatusCode::OK, &json!({ "session": session })),
        Err(e) => {
            let status = match e.code {
                ErrorCode::NotFound => StatusCode::NOT_FOUND,
                ErrorCode::BadAnswer | ErrorCode::BadInput => StatusCode::BAD_REQUEST,
                ErrorCode::Unreachable => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::CONFLICT,
            };
            core_refusal(status, &e)
        }
    }
}

async fn default_model(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Some(refusal) = not_from_the_page(&headers) {
        return refusal;
    }
    let fields = match object(body, 4 * 1024).await {
        Ok(fields) => fields,
        Err(error) => return unreadable(error),
    };
    let model = match fields.get("model") {
        Some(Value::Null) => None,
        Some(Value::String(model)) if !model.is_empty() => Some(model.as_str()),
        _ => {
            return refuse(
                StatusCode::BAD_REQUEST,
                "bad_input",
                "model must be a string or null",
            );
        }
    };
    match app.deps.core.set_default_model(&id, model, &caller).await {
        Ok(agent) => reply(
            StatusCode::OK,
            &json!({ "model": agent.model, "agent": agent }),
        ),
        Err(e) => {
            let status = match e.code {
                ErrorCode::NotFound => StatusCode::NOT_FOUND,
                ErrorCode::Forbidden => StatusCode::FORBIDDEN,
                ErrorCode::BadInput => StatusCode::BAD_REQUEST,
                ErrorCode::Unreachable => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::CONFLICT,
            };
            core_refusal(status, &e)
        }
    }
}

async fn history(State(app): Shared, Extension(caller): Extension<Caller>, uri: Uri) -> Response {
    let query = query(&uri);
    let plain = |name| match query.get(name).map(Vec::as_slice) {
        None => Ok(None),
        Some([v]) => Ok(Some(v.clone())),
        _ => Err(()),
    };
    let (Ok(words), Ok(session), Ok(limit)) =
        (plain("q"), plain("session"), number(&query, "limit"))
    else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_input",
            "q, session and limit must be plain strings",
        );
    };
    if !app.deps.core.has_history() {
        return reply(StatusCode::OK, &json!({ "entries": [] }));
    }
    let asked = HistoryQuery {
        query: words,
        session,
        limit: limit.map(|n| n.try_into().unwrap_or(u32::MAX)),
    };
    match app.deps.core.history(asked, &caller).await {
        Ok(found) => reply(StatusCode::OK, &found),
        Err(e) if e.code == ErrorCode::NotFound => core_refusal(StatusCode::NOT_FOUND, &e),
        Err(e) => internal(&e),
    }
}
