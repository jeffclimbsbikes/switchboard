//! The authorization server: metadata, registration, consent and tokens. Public clients with PKCE only.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use base64::Engine;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use url::Url;

use super::clients::{self, redirect_registered};
use super::store::{self, Pending, TokenPair};
use super::{Inner, limit, pages};
use crate::http::body::{self, BodyError, is_type};

const SCOPES: [&str; 2] = ["mcp", "offline_access"];
const MAX_FORM: usize = 32 * 1024;
const MAX_STATE: usize = 4096;
/// Requests of people not signed in whose bodies may be on their way at once: a slow sender holds one of
/// these and not one of the server's connections for each request it starts.
pub(super) const MAX_OPEN_BODIES: usize = 32;

pub(super) struct Server {
    pub issuer: String,
    pub resource: String,
    pub host: String,
}

pub(super) fn canonical_resource(value: &str) -> Option<String> {
    let url = Url::parse(value).ok()?;
    let plain = url.fragment().is_none_or(str::is_empty) && url.query().is_none_or(str::is_empty);
    (plain && matches!(url.scheme(), "https" | "http")).then(|| {
        format!(
            "{}{}",
            url.origin().ascii_serialization(),
            url.path().trim_end_matches('/')
        )
    })
}

pub(super) fn routes(inner: Arc<Inner>) -> Router {
    Router::new()
        .route(
            "/.well-known/oauth-protected-resource",
            get(resource_metadata),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(resource_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(server_metadata),
        )
        .route("/.well-known/openid-configuration", get(server_metadata))
        .route("/register", post(register))
        .route("/authorize", get(authorize).post(decide))
        .route("/token", post(token))
        .with_state(inner)
}

fn json_response(status: StatusCode, value: &Value, cache: &'static str) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, cache),
        ],
        value.to_string(),
    )
        .into_response()
}

fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    let body = json!({ "error": error, "error_description": description });
    json_response(status, &body, "no-store")
}

fn busy() -> Response {
    oauth_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "temporarily_unavailable",
        "too many requests at once; try again",
    )
}

fn internal(error: impl std::fmt::Display) -> Response {
    tracing::error!("signing in failed: {error}");
    oauth_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "internal error",
    )
}

async fn resource_metadata(State(inner): State<Arc<Inner>>) -> Response {
    let Some(server) = &inner.server else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let body = json!({
        "resource": server.resource,
        "authorization_servers": [server.issuer],
        "scopes_supported": SCOPES,
        "bearer_methods_supported": ["header"],
    });
    json_response(StatusCode::OK, &body, "public, max-age=300")
}

async fn server_metadata(State(inner): State<Arc<Inner>>) -> Response {
    let Some(server) = &inner.server else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let issuer = &server.issuer;
    let body = json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"),
        "registration_endpoint": format!("{issuer}/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "client_id_metadata_document_supported": true,
        "scopes_supported": SCOPES,
    });
    json_response(StatusCode::OK, &body, "public, max-age=300")
}

/// Form or query fields. A name given twice counts as not given.
fn fields(encoded: &[u8]) -> HashMap<String, String> {
    let mut seen: HashMap<String, Option<String>> = HashMap::new();
    for (name, value) in url::form_urlencoded::parse(encoded).take(100) {
        seen.entry(name.into_owned())
            .and_modify(|v| *v = None)
            .or_insert_with(|| Some(value.into_owned()));
    }
    seen.into_iter()
        .filter_map(|(k, v)| Some((k, v.filter(|v| !v.is_empty())?)))
        .collect()
}

fn unreadable(error: BodyError) -> Response {
    oauth_error(
        error.status(),
        "invalid_request",
        "the request could not be read",
    )
}

/// The fields of a form or JSON body; other content types give none.
async fn form(headers: &HeaderMap, body: Body) -> Result<HashMap<String, String>, Response> {
    let bytes = body::read(body, MAX_FORM, body::SHORT)
        .await
        .map_err(unreadable)?;
    if is_type(headers, "application/x-www-form-urlencoded") {
        Ok(fields(&bytes))
    } else if is_type(headers, "application/json") {
        let object: Map<String, Value> =
            serde_json::from_slice(&bytes).map_err(|_| unreadable(BodyError::Broken))?;
        Ok(object
            .into_iter()
            .filter_map(|(k, v)| match v {
                Value::String(s) if !s.is_empty() => Some((k, s)),
                _ => None,
            })
            .collect())
    } else {
        Ok(HashMap::new())
    }
}

async fn register(
    State(inner): State<Arc<Inner>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    inner.tick();
    let peer = peer.map(|Extension(ConnectInfo(peer))| peer.ip());
    let address = limit::address(peer, &headers);
    if !inner.registrations.admit(address, (inner.clock)()) {
        return oauth_error(
            StatusCode::TOO_MANY_REQUESTS,
            "temporarily_unavailable",
            "too many registrations from this address; try again later",
        );
    }
    let bytes = {
        let Ok(_place) = inner.open_bodies.try_acquire() else {
            return busy();
        };
        match body::read(body, MAX_FORM, body::SHORT).await {
            Ok(bytes) => bytes,
            Err(error) => return unreadable(error),
        }
    };
    let request: Value = if is_type(&headers, "application/json") && !bytes.is_empty() {
        match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            Err(_) => return unreadable(BodyError::Broken),
        }
    } else {
        Value::Null
    };
    let now = (inner.clock)();
    match clients::register(&inner.db, &request, now) {
        Ok(client) => {
            let mut body = json!({
                "client_id": client.id,
                "redirect_uris": client.redirect_uris,
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
                "client_id_issued_at": now / 1000,
            });
            if !client.name.is_empty() {
                body["client_name"] = json!(client.name);
            }
            json_response(StatusCode::CREATED, &body, "no-store")
        }
        Err(error) => {
            let status = match error.code {
                "temporarily_unavailable" => StatusCode::SERVICE_UNAVAILABLE,
                "server_error" => StatusCode::INTERNAL_SERVER_ERROR,
                _ => StatusCode::BAD_REQUEST,
            };
            oauth_error(status, error.code, &error.message)
        }
    }
}

fn redirect_with(redirect_uri: &str, params: &[(&str, Option<&str>)]) -> Response {
    let Ok(mut url) = Url::parse(redirect_uri) else {
        return pages::error(StatusCode::BAD_REQUEST, "The redirect URI is not valid.");
    };
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| !params.iter().any(|(name, v)| v.is_some() && k == name))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut query = url.query_pairs_mut();
        query.clear().extend_pairs(kept);
        for (name, value) in params {
            if let Some(value) = value {
                query.append_pair(name, value);
            }
        }
    }
    (
        StatusCode::FOUND,
        [
            (header::LOCATION, url.as_str()),
            (header::CACHE_CONTROL, "no-store"),
        ],
    )
        .into_response()
}

fn pkce_shaped(text: &str) -> bool {
    (43..=128).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn same(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

async fn authorize(State(inner): State<Arc<Inner>>, headers: HeaderMap, uri: Uri) -> Response {
    inner.tick();
    let Some(server) = &inner.server else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(email) = inner.browser_email(&headers).await else {
        return pages::access_required();
    };
    let query = fields(uri.query().unwrap_or_default().as_bytes());
    let (Some(client_id), Some(redirect_uri)) = (query.get("client_id"), query.get("redirect_uri"))
    else {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "Missing client_id or redirect_uri.",
        );
    };
    let client = match inner.clients.resolve(client_id).await {
        Ok(client) => client,
        Err(error) => {
            let message = format!("Unknown or invalid client: {}.", error.message);
            return pages::error(StatusCode::BAD_REQUEST, &message);
        }
    };
    if !redirect_registered(&client, redirect_uri) {
        return pages::error(
            StatusCode::BAD_REQUEST,
            "This redirect URI is not registered for the client or not permitted.",
        );
    }

    let state = query.get("state").map(String::as_str);
    let fail = |error: &str, description: &str| {
        redirect_with(
            redirect_uri,
            &[
                ("error", Some(error)),
                ("error_description", Some(description)),
                ("state", state),
            ],
        )
    };
    if query.get("response_type").map(String::as_str) != Some("code") {
        return fail("unsupported_response_type", "response_type must be code");
    }
    let challenge = query.get("code_challenge").filter(|c| pkce_shaped(c));
    let Some(challenge) = challenge
        .filter(|_| query.get("code_challenge_method").map(String::as_str) == Some("S256"))
    else {
        return fail(
            "invalid_request",
            "PKCE with code_challenge_method=S256 is required",
        );
    };
    if let Some(asked) = query.get("resource")
        && canonical_resource(asked).as_deref() != Some(server.resource.as_str())
    {
        return fail("invalid_target", "resource does not match this server");
    }
    if state.is_some_and(|s| s.len() > MAX_STATE) {
        return fail("invalid_request", "state is too long");
    }
    let mut scopes: Vec<&str> = Vec::new();
    for scope in query
        .get("scope")
        .map_or("", String::as_str)
        .split_whitespace()
    {
        if SCOPES.contains(&scope) && !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    if scopes.is_empty() {
        scopes.push("mcp");
    }

    let csrf = match store::random_token(16) {
        Ok(csrf) => csrf,
        Err(error) => return internal(error),
    };
    let pending = Pending {
        client_id: client_id.clone(),
        redirect_uri: redirect_uri.clone(),
        state: state.map(str::to_string),
        challenge: challenge.clone(),
        resource: server.resource.clone(),
        scope: scopes.join(" "),
        email: email.clone(),
        csrf,
    };
    let id = match store::create_pending(&inner.db, &pending, (inner.clock)()) {
        Ok(id) => id,
        Err(error) => return internal(error),
    };
    let redirect_host = Url::parse(redirect_uri)
        .ok()
        .and_then(|u| {
            let host = u.host_str()?.to_string();
            Some(match u.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        })
        .unwrap_or_default();
    pages::consent(&pages::Consent {
        client_name: &clients::plain(&client.name),
        published_by: clients::published_by(client_id).as_deref(),
        to_this_computer: clients::returns_to_this_computer(redirect_uri),
        redirect_host: &redirect_host,
        server_host: &server.host,
        email: &email,
        pending: &id,
        csrf: &pending.csrf,
    })
}

async fn decide(State(inner): State<Arc<Inner>>, headers: HeaderMap, body: Body) -> Response {
    inner.tick();
    let Some(email) = inner.browser_email(&headers).await else {
        return pages::access_required();
    };
    let form = match form(&headers, body).await {
        Ok(form) => form,
        Err(response) => return response,
    };
    let now = (inner.clock)();
    let stale = || {
        pages::error(
            StatusCode::BAD_REQUEST,
            "This authorization request expired or is invalid. Start again from your client.",
        )
    };
    let Some(id) = form.get("pending") else {
        return stale();
    };
    let pending = match store::find_pending(&inner.db, id, now) {
        Ok(Some(pending)) => pending,
        Ok(None) => return stale(),
        Err(error) => return internal(error),
    };
    if !form
        .get("csrf")
        .is_some_and(|csrf| same(&pending.csrf, csrf))
    {
        return stale();
    }
    if pending.email != email {
        return pages::error(
            StatusCode::FORBIDDEN,
            "You are not signed in as the account that started this request.",
        );
    }
    match store::delete_pending(&inner.db, id) {
        Ok(true) => {}
        Ok(false) => {
            return pages::error(
                StatusCode::BAD_REQUEST,
                "This authorization request was already used.",
            );
        }
        Err(error) => return internal(error),
    }
    let state = pending.state.as_deref();
    if form.get("decision").map(String::as_str) != Some("allow") {
        return redirect_with(
            &pending.redirect_uri,
            &[("error", Some("access_denied")), ("state", state)],
        );
    }
    match store::issue_code(&inner.db, &pending, now) {
        Ok(code) => redirect_with(
            &pending.redirect_uri,
            &[("code", Some(&code)), ("state", state)],
        ),
        Err(error) => internal(error),
    }
}

fn tokens(pair: &TokenPair) -> Response {
    let body = json!({
        "access_token": pair.access,
        "token_type": "Bearer",
        "expires_in": store::ACCESS_TTL_MS / 1000,
        "refresh_token": pair.refresh,
        "scope": pair.scope,
    });
    json_response(StatusCode::OK, &body, "no-store")
}

async fn token(State(inner): State<Arc<Inner>>, headers: HeaderMap, body: Body) -> Response {
    inner.tick();
    let Some(server) = &inner.server else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let read = {
        let Ok(_place) = inner.open_bodies.try_acquire() else {
            return busy();
        };
        form(&headers, body).await
    };
    let form = match read {
        Ok(form) => form,
        Err(response) => return response,
    };
    let bad =
        |error: &str, description: &str| oauth_error(StatusCode::BAD_REQUEST, error, description);
    let Some(grant_type) = form.get("grant_type") else {
        return bad("invalid_request", "grant_type is required");
    };
    let by_code = match grant_type.as_str() {
        "authorization_code" => true,
        "refresh_token" => false,
        _ => return bad("unsupported_grant_type", "unsupported grant_type"),
    };
    let Some(client_id) = form.get("client_id") else {
        return bad("invalid_request", "client_id is required");
    };
    // Anyone can send this; only a client that was given something is worth a request elsewhere.
    if inner.clients.would_fetch(client_id) {
        match store::client_has_grants(&inner.db, client_id) {
            Ok(true) => {}
            Ok(false) => return bad("invalid_grant", "nothing was granted to this client"),
            Err(error) => return internal(error),
        }
    }
    if let Err(error) = inner.clients.resolve(client_id).await {
        if error.code == "server_error" {
            return internal(error.message);
        }
        return oauth_error(StatusCode::UNAUTHORIZED, "invalid_client", &error.message);
    }
    if let Some(asked) = form.get("resource")
        && canonical_resource(asked).as_deref() != Some(server.resource.as_str())
    {
        return bad("invalid_target", "resource does not match this server");
    }
    let now = (inner.clock)();

    let outcome = if by_code {
        let (Some(code), Some(verifier), Some(redirect_uri)) = (
            form.get("code"),
            form.get("code_verifier"),
            form.get("redirect_uri"),
        ) else {
            return bad(
                "invalid_request",
                "code, code_verifier and redirect_uri are required",
            );
        };
        let computed = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        store::redeem_code(&inner.db, code, now, |g| {
            g.client_id == *client_id
                && g.redirect_uri == *redirect_uri
                && pkce_shaped(verifier)
                && same(&computed, &g.challenge)
                && (inner.allowed)(&g.email)
        })
        .map(|pair| (pair, "invalid, expired or already-used authorization code"))
    } else {
        let Some(refresh) = form.get("refresh_token") else {
            return bad("invalid_request", "refresh_token is required");
        };
        store::refresh(&inner.db, refresh, client_id, now, |email| {
            (inner.allowed)(email)
        })
        .map(|pair| (pair, "invalid, expired or revoked refresh token"))
    };
    match outcome {
        Ok((Some(pair), _)) => tokens(&pair),
        Ok((None, why)) => bad("invalid_grant", why),
        Err(error) => internal(error),
    }
}
