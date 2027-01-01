//! The page's Claude login card.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Router};
use futures_util::future::join_all;
use serde_json::{Value, json};

use super::{Dashboard, Shared, guard, object, refuse, reply};
use crate::api::{Account, AccountError, AccountErrorCode, AccountInfo, AccountStatus, Caller};

pub(super) fn routes() -> Router<Arc<Dashboard>> {
    Router::new()
        .route("/dashboard/api/accounts", get(list))
        .route("/dashboard/api/accounts/{account}/login", post(start))
        .route(
            "/dashboard/api/accounts/{account}/login/{login}",
            post(submit),
        )
}

/// A program sees only the accounts its own agents run on here.
fn visible(app: &Dashboard, caller: &Caller) -> Vec<Account> {
    let mut accounts = app.deps.accounts.accounts();
    if let Some(program) = &caller.program {
        accounts
            .retain(|a| a.host.is_none() && a.agents.iter().any(|id| program.agents.contains(id)));
    }
    accounts
}

async fn list(State(app): Shared, Extension(caller): Extension<Caller>) -> Response {
    let all = visible(&app, &caller);
    let statuses: Vec<AccountInfo> = join_all(all.into_iter().map(|account| {
        let app = app.clone();
        async move {
            app.deps
                .accounts
                .status(&account.id)
                .await
                .unwrap_or(AccountInfo {
                    account: account.id,
                    agents: account.agents,
                    status: AccountStatus::Unknown,
                    expires_at: None,
                    subscription_type: None,
                })
        }
    }))
    .await;
    reply(StatusCode::OK, &statuses)
}

/// The checks before either post; the id of the account when they pass.
fn admit(
    app: &Dashboard,
    caller: &Caller,
    headers: &HeaderMap,
    account: &str,
) -> Result<String, Box<Response>> {
    if let Some(refusal) = guard(&app.deps.config, headers) {
        return Err(Box::new(refusal));
    }
    visible(app, caller)
        .into_iter()
        .find(|a| a.id == account)
        .map(|a| a.id)
        .ok_or_else(|| {
            Box::new(refuse(
                StatusCode::NOT_FOUND,
                "not_found",
                "no such account",
            ))
        })
}

fn failed(error: &AccountError) -> Response {
    let status = match error.code {
        AccountErrorCode::BadInput => StatusCode::BAD_REQUEST,
        AccountErrorCode::Expired => StatusCode::CONFLICT,
        _ => StatusCode::BAD_GATEWAY,
    };
    reply(
        status,
        &json!({ "error": error.code, "message": error.message }),
    )
}

fn invalid_body() -> Response {
    refuse(StatusCode::BAD_REQUEST, "bad_input", "invalid JSON body")
}

async fn start(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    Path(account): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let id = match admit(&app, &caller, &headers, &account) {
        Ok(id) => id,
        Err(refusal) => return *refusal,
    };
    if object(body, 4 * 1024).await.is_err() {
        return invalid_body();
    }
    match app.deps.accounts.start_login(&id).await {
        Ok(login) => reply(StatusCode::OK, &login),
        Err(error) => failed(&error),
    }
}

async fn submit(
    State(app): Shared,
    Extension(caller): Extension<Caller>,
    Path((account, login)): Path<(String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let id = match admit(&app, &caller, &headers, &account) {
        Ok(id) => id,
        Err(refusal) => return *refusal,
    };
    let Ok(fields) = object(body, 4 * 1024).await else {
        return invalid_body();
    };
    let Some(code) = fields.get("code").and_then(Value::as_str) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "bad_input",
            "code must be a string",
        );
    };
    match app.deps.accounts.submit_code(&id, &login, code).await {
        Ok(outcome) if outcome.ok => reply(
            StatusCode::OK,
            &json!({ "ok": true, "account": outcome.info }),
        ),
        Ok(outcome) => reply(StatusCode::UNPROCESSABLE_ENTITY, &outcome),
        Err(error) => failed(&error),
    }
}
