//! What the engine serves over HTTP: `/mcp`, the web dashboard and, for a single person, signing in.
//!
//! [`pages`] is for a caller somebody else already identified (the front door, over its socket);
//! [`app`] adds [`auth`] for an engine that signs its owner in itself. [`serve`] runs either one.

pub mod auth;
mod body;
mod dashboard;
pub(crate) mod mcp;
mod origin;
mod serve;

use std::sync::Arc;

use anyhow::bail;
use axum::Router;
use axum::middleware;
use axum::routing::post;

use crate::api::{Accounts, Core};
use crate::config::{Auth, Config};
use crate::db::Db;
use crate::link::Links;
use crate::mcp::Mcp;

pub(crate) use serve::Unstalled;
pub use serve::{serve, serve_connection};

#[derive(Clone)]
pub struct Deps {
    pub config: Arc<Config>,
    pub db: Db,
    pub core: Arc<dyn Core>,
    pub accounts: Arc<dyn Accounts>,
    pub links: Arc<dyn Links>,
}

/// `/mcp` and `/dashboard*`. Every request needs an `Extension<Caller>`; put nothing that is reachable by
/// others in front of this without a layer that sets it.
pub fn pages(deps: Deps) -> Router {
    let server = Mcp::new(deps.core.clone(), deps.config.max_wait);
    Router::new()
        .route(
            "/mcp",
            post(mcp::handle)
                .fallback(mcp::method_not_allowed)
                .with_state(server.clone()),
        )
        .merge(dashboard::routes(deps, server))
}

/// A whole single-person engine: [`pages`] behind the configured sign-in, answering only requests that
/// name it. `config.listen` must be the address it is served on.
pub fn app(deps: Deps) -> anyhow::Result<Router> {
    app_with(deps, auth::Outside::real()?)
}

pub fn app_with(deps: Deps, outside: auth::Outside) -> anyhow::Result<Router> {
    let config = deps.config.clone();
    let (login, allowed): (_, auth::Allowed) = match &config.auth {
        Auth::None => ("none", Arc::new(|_| true)),
        Auth::Dev { email } => {
            let email = email.to_ascii_lowercase();
            ("dev", Arc::new(move |e| e == email))
        }
        Auth::CloudflareAccess { allow, .. } => {
            let allow: Vec<String> = allow.iter().map(|e| e.to_ascii_lowercase()).collect();
            (
                "cloudflare-access",
                Arc::new(move |e| allow.iter().any(|a| a == e)),
            )
        }
    };
    if !matches!(config.auth, Auth::CloudflareAccess { .. })
        && !config.listen.ip().to_canonical().is_loopback()
    {
        bail!(
            "auth.login = \"{login}\" is only allowed when listening on loopback (listen = {})",
            config.listen
        );
    }
    if config.auth != Auth::None && config.public_url.is_none() {
        bail!("public_url is required when auth.login = \"{login}\"");
    }
    // As with the door: taken off the list means signed out for good, also if put back later.
    if config.auth != Auth::None {
        auth::revoke_others(&deps.db, &*allowed)?;
    }
    let sign_in = auth::SignIn::new(auth::Options {
        db: deps.db.clone(),
        public_url: config.public_url.clone(),
        login: config.auth.clone(),
        allowed,
        machine_clients: config.machine_clients.clone(),
        outside,
    })?;
    let ours = origin::Ours::new(
        config.listen,
        config.public_url.as_deref(),
        config.auth != Auth::None,
    );
    Ok(sign_in
        .protect(pages(deps))
        .merge(sign_in.routes())
        .layer(middleware::from_fn_with_state(ours, origin::check)))
}
