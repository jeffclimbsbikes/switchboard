//! `POST /mcp`: Streamable HTTP without sessions, one JSON answer per request.

use axum::Extension;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::body::{self, BodyError};
use crate::api::Caller;
use crate::mcp::{Handled, Mcp, PROTOCOL_VERSIONS};

/// Ten attachments of 8 MiB in all, as base64, and the prompt.
const MAX_BODY: usize = 12 * 1024 * 1024;

fn answer(status: StatusCode, value: &Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        value.to_string(),
    )
        .into_response()
}

fn refuse(status: StatusCode, code: i64, message: &str) -> Response {
    answer(
        status,
        &json!({ "jsonrpc": "2.0", "error": { "code": code, "message": message }, "id": null }),
    )
}

fn unreadable(error: BodyError) -> Response {
    answer(
        error.status(),
        &json!({ "error": "invalid_request", "error_description": "the request could not be read" }),
    )
}

pub(crate) async fn method_not_allowed() -> Response {
    let mut response = refuse(StatusCode::METHOD_NOT_ALLOWED, -32000, "Method not allowed");
    response
        .headers_mut()
        .insert(header::ALLOW, header::HeaderValue::from_static("POST"));
    response
}

pub(crate) async fn handle(
    State(mcp): State<Mcp>,
    Extension(caller): Extension<Caller>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let text = |name| {
        headers
            .get(name)
            .and_then(|v: &header::HeaderValue| v.to_str().ok())
            .unwrap_or_default()
    };
    let accept = text(header::ACCEPT);
    if !accept.contains("application/json") || !accept.contains("text/event-stream") {
        return refuse(
            StatusCode::NOT_ACCEPTABLE,
            -32000,
            "Not Acceptable: Client must accept both application/json and text/event-stream",
        );
    }
    if !text(header::CONTENT_TYPE).contains("application/json") {
        return refuse(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            -32000,
            "Unsupported Media Type: Content-Type must be application/json",
        );
    }
    let bytes = match body::read(body, MAX_BODY, body::LONG).await {
        Ok(bytes) => bytes,
        Err(error) => return unreadable(error),
    };
    let Ok(message) = serde_json::from_slice::<Value>(&bytes) else {
        return unreadable(BodyError::Broken);
    };
    drop(bytes);
    let version = headers
        .get("mcp-protocol-version")
        .map(|v| v.to_str().unwrap_or_default());
    if let Some(version) = version
        && message["method"] != "initialize"
        && !PROTOCOL_VERSIONS.contains(&version)
    {
        let shown: String = version.chars().take(40).collect();
        return refuse(
            StatusCode::BAD_REQUEST,
            -32000,
            &format!(
                "Bad Request: Unsupported protocol version: {shown} (supported versions: {})",
                PROTOCOL_VERSIONS.join(", ")
            ),
        );
    }
    // On its own task: a client that hangs up must not leave a half-started session behind.
    match tokio::spawn(async move { mcp.handle(message, &caller).await }).await {
        Ok(Handled::Nothing) => StatusCode::ACCEPTED.into_response(),
        Ok(Handled::Reply(reply)) => answer(StatusCode::OK, &reply),
        Ok(Handled::Invalid(error)) => answer(StatusCode::BAD_REQUEST, &error),
        Err(error) => {
            tracing::error!("an MCP request failed: {error}");
            refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                -32603,
                "Internal server error",
            )
        }
    }
}
