//! The page's list of the machines this switchboard controls.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Router};
use serde_json::{Value, json};

use super::{Dashboard, Shared, core_refusal, guard, object, refuse, reply, unreadable};
use crate::api::{Caller, Error, ErrorCode};
use crate::link::Add;

pub(super) fn routes() -> Router<Arc<Dashboard>> {
    Router::new()
        .route("/dashboard/api/machines", get(list).post(add))
        .route("/dashboard/api/machines/{name}/remove", post(remove))
        .route("/dashboard/api/pairing/{id}", get(added))
}

/// Machines are the person's, not a program's.
fn owners_only(caller: &Caller) -> Option<Response> {
    caller
        .restricted()
        .then(|| refuse(StatusCode::FORBIDDEN, "forbidden", "not for programs"))
}

fn failed(error: &Error) -> Response {
    let status = match error.code {
        ErrorCode::NotFound => StatusCode::NOT_FOUND,
        ErrorCode::BadInput => StatusCode::BAD_REQUEST,
        ErrorCode::Forbidden => StatusCode::FORBIDDEN,
        ErrorCode::Unreachable => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::CONFLICT,
    };
    core_refusal(status, error)
}

async fn list(State(app): Shared, Extension(caller): Extension<Caller>) -> Response {
    owners_only(&caller).unwrap_or_else(|| reply(StatusCode::OK, &app.deps.links.machines()))
}

async fn add(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Some(refusal) = guard(&app.deps.config, &headers).or_else(|| owners_only(&caller)) {
        return refusal;
    }
    let fields = match object(body, 4 * 1024).await {
        Ok(fields) => fields,
        Err(error) => return unreadable(error),
    };
    let text = |key| {
        fields
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 300)
    };
    let Some(address) = text("address") else {
        return refuse(StatusCode::BAD_REQUEST, "bad_input", "give an address");
    };
    let asked = Add {
        address: address.to_owned(),
        code: text("code").map(str::to_owned),
        replace: fields.get("replace").and_then(Value::as_bool) == Some(true),
    };
    match app.deps.links.add(asked).await {
        Ok(added) => reply(StatusCode::OK, &added),
        Err(error) => failed(&error),
    }
}

async fn added(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Response {
    if let Some(refusal) = owners_only(&caller) {
        return refusal;
    }
    match app.deps.links.added(&id).await {
        Ok(added) => reply(StatusCode::OK, &added),
        Err(error) => failed(&error),
    }
}

async fn remove(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(refusal) = guard(&app.deps.config, &headers).or_else(|| owners_only(&caller)) {
        return refusal;
    }
    match app.deps.links.remove(&name).await {
        Ok(()) => reply(StatusCode::OK, &json!({ "removed": name })),
        Err(error) => failed(&error),
    }
}
