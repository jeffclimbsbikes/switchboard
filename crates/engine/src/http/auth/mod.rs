//! Signing in: the OAuth 2.1 authorization server, the bearer tokens it gives out, Cloudflare Access for
//! browsers, and the layer that turns either into a [`Caller`]. The engine uses it for its one person;
//! the front door uses it for its list of people.

mod clients;
mod identity;
mod limit;
mod oauth;
pub(crate) mod pages;
mod public;
pub mod store;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use anyhow::Context;
use axum::Router;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use url::Url;

use crate::api::{Caller, Program};
use crate::config::{Auth, MachineClient};
use crate::db::Db;
use crate::fetch::{Fetch, HttpsFetch};
use crate::files;
pub use store::{Grant, list_grants, revoke_all, revoke_email, revoke_others};

/// Whether this person may sign in. Emails arrive lower-cased.
pub type Allowed = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Milliseconds since 1970.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| jiff::Timestamp::now().as_millisecond())
}

const SWEEP_EVERY_MS: i64 = 60_000;
const MAX_TOKEN_FILE: u64 = 4096;
const MIN_MACHINE_TOKEN: usize = 32;

/// What signing in reaches outside for.
#[derive(Clone)]
pub struct Outside {
    /// Cloudflare Access's signing keys.
    pub keys: Arc<dyn Fetch>,
    /// Client metadata documents: addresses that strangers name, so it must refuse private ones.
    pub clients: Arc<dyn Fetch>,
    pub clock: Clock,
}

impl Outside {
    pub fn real() -> anyhow::Result<Self> {
        Ok(Self {
            keys: Arc::new(HttpsFetch::new()?),
            clients: Arc::new(public::PublicFetch::new()?),
            clock: system_clock(),
        })
    }
}

pub struct Options {
    pub db: Db,
    /// Required unless `login` is [`Auth::None`].
    pub public_url: Option<String>,
    pub login: Auth,
    pub allowed: Allowed,
    pub machine_clients: BTreeMap<String, MachineClient>,
    pub outside: Outside,
}

pub(crate) struct Inner {
    db: Db,
    allowed: Allowed,
    identity: identity::Identity,
    server: Option<oauth::Server>,
    clients: clients::Resolver,
    machine_clients: BTreeMap<String, MachineClient>,
    clock: Clock,
    swept: AtomicI64,
    registrations: limit::PerAddress,
    open_bodies: Semaphore,
}

impl Inner {
    /// Drops what has expired, at most once a minute.
    fn tick(&self) {
        let now = (self.clock)();
        let last = self.swept.load(Ordering::Relaxed);
        if now - last > SWEEP_EVERY_MS
            && self
                .swept
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            && let Err(error) = store::sweep(&self.db, now)
        {
            tracing::warn!("dropping expired sign-ins failed: {error}");
        }
    }

    /// The signed-in person behind a browser request.
    async fn browser_email(&self, headers: &HeaderMap) -> Option<String> {
        let email = self.identity.email(headers).await?;
        (self.allowed)(&email).then_some(email)
    }

    async fn machine(
        &self,
        peer: Option<SocketAddr>,
        headers: &HeaderMap,
        token: &str,
    ) -> Option<Program> {
        let loopback = peer.is_some_and(|p| p.ip().to_canonical().is_loopback());
        // What the tunnel forwards also arrives from this computer.
        if !loopback || headers.contains_key("cf-ray") || headers.contains_key("cf-connecting-ip") {
            return None;
        }
        for (name, client) in &self.machine_clients {
            let file = client.token_file.clone();
            let read = tokio::task::spawn_blocking(move || {
                files::read_guarded(&file, files::Kind::Token, MAX_TOKEN_FILE)
            });
            let held = match read.await {
                Ok(Ok(held)) => held,
                Ok(Err(error)) => {
                    tracing::warn!("machine client {name}: {error:#}");
                    continue;
                }
                Err(_) => continue,
            };
            let want = held.trim().as_bytes();
            if want.len() >= MIN_MACHINE_TOKEN && bool::from(want.ct_eq(token.as_bytes())) {
                return Some(Program {
                    name: name.clone(),
                    agents: client.agents.clone(),
                    workspaces: client.workspaces.clone(),
                });
            }
        }
        None
    }

    fn challenge(&self, error: Option<&str>) -> Response {
        let Some(server) = &self.server else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        let metadata = format!("{}/.well-known/oauth-protected-resource/mcp", server.issuer);
        let mut parts = Vec::new();
        let body = match error {
            Some(error) => {
                parts.push(format!("error=\"{error}\""));
                json!({ "error": error, "error_description": "invalid or expired access token" })
            }
            None => json!({ "error": "unauthorized" }),
        };
        parts.push(format!("resource_metadata=\"{metadata}\""));
        (
            StatusCode::UNAUTHORIZED,
            [
                (
                    header::WWW_AUTHENTICATE,
                    format!("Bearer {}", parts.join(", ")),
                ),
                (
                    header::CONTENT_TYPE,
                    "application/json; charset=utf-8".into(),
                ),
            ],
            body.to_string(),
        )
            .into_response()
    }

    async fn bearer(
        &self,
        peer: Option<SocketAddr>,
        headers: &HeaderMap,
    ) -> Result<Caller, Response> {
        let Some(header) = headers.get(header::AUTHORIZATION) else {
            return Err(self.challenge(None));
        };
        let token = header.to_str().ok().and_then(|value| {
            let (scheme, rest) = value.split_once(' ')?;
            let token = rest.trim_start_matches(' ');
            (scheme.eq_ignore_ascii_case("bearer")
                && !token.is_empty()
                && !token.contains(char::is_whitespace))
            .then_some(token)
        });
        let Some(token) = token else {
            return Err(self.challenge(Some("invalid_token")));
        };
        if let Some(program) = self.machine(peer, headers, token).await {
            return Ok(Caller {
                email: None,
                program: Some(Arc::new(program)),
            });
        }
        let resource = self.server.as_ref().map(|s| s.resource.as_str());
        match store::verify_access(&self.db, token, (self.clock)()) {
            Ok(Some(access))
                if Some(access.resource.as_str()) == resource && (self.allowed)(&access.email) =>
            {
                Ok(Caller {
                    email: Some(access.email),
                    program: None,
                })
            }
            Ok(_) => Err(self.challenge(Some("invalid_token"))),
            Err(error) => {
                tracing::error!("checking a token failed: {error}");
                Err(StatusCode::INTERNAL_SERVER_ERROR.into_response())
            }
        }
    }
}

/// Puts an `Extension<Caller>` on `/mcp` and `/dashboard*`, or refuses. Other paths pass untouched.
async fn identify(State(inner): State<Arc<Inner>>, mut request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let mcp = path == "/mcp";
    let dashboard = path == "/dashboard" || path.starts_with("/dashboard/");
    if !mcp && !dashboard {
        return next.run(request).await;
    }
    if mcp && request.method() != Method::POST {
        return crate::http::mcp::method_not_allowed().await;
    }
    let api = path.starts_with("/dashboard/api/");
    let caller = if inner.server.is_none() {
        Caller::owner()
    } else if mcp {
        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0);
        let headers = request.headers().clone();
        match inner.bearer(peer, &headers).await {
            Ok(caller) => caller,
            Err(refusal) => return refusal,
        }
    } else {
        let headers = request.headers().clone();
        match inner.browser_email(&headers).await {
            Some(email) => Caller {
                email: Some(email),
                program: None,
            },
            None if api => {
                return crate::http::dashboard::secured(
                    (
                        StatusCode::FORBIDDEN,
                        axum::Json(json!({ "error": "forbidden" })),
                    )
                        .into_response(),
                );
            }
            None => return pages::access_required(),
        }
    };
    request.extensions_mut().insert(caller);
    next.run(request).await
}

#[derive(Clone)]
pub struct SignIn(Arc<Inner>);

impl SignIn {
    pub fn new(options: Options) -> anyhow::Result<Self> {
        let Options {
            db,
            public_url,
            login,
            allowed,
            machine_clients,
            outside,
        } = options;
        let identity = match &login {
            Auth::None => identity::Identity::Nobody,
            Auth::Dev { email } => identity::Identity::Dev(email.clone()),
            Auth::CloudflareAccess { team, aud, .. } => identity::Identity::Access(Box::new(
                identity::Access::new(team, aud, outside.keys.clone(), outside.clock.clone()),
            )),
        };
        let server = if login == Auth::None {
            None
        } else {
            let public_url = public_url.context("public_url is required to sign people in")?;
            let issuer = public_url.trim_end_matches('/').to_string();
            let resource = oauth::canonical_resource(&format!("{issuer}/mcp"))
                .context("public_url must be an http or https address")?;
            let url = Url::parse(&issuer).context("public_url is not a URL")?;
            let host = url.host_str().context("public_url has no host")?;
            let host = match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_string(),
            };
            store::migrate(&db.lock())?;
            Some(oauth::Server {
                issuer,
                resource,
                host,
            })
        };
        Ok(Self(Arc::new(Inner {
            clients: clients::Resolver::new(db.clone(), outside.clock.clone(), outside.clients),
            db,
            allowed,
            identity,
            server,
            machine_clients,
            clock: outside.clock,
            swept: AtomicI64::new(0),
            registrations: limit::PerAddress::default(),
            open_bodies: Semaphore::new(oauth::MAX_OPEN_BODIES),
        })))
    }

    /// The authorization server and its metadata; empty when nobody has to sign in.
    pub fn routes(&self) -> Router {
        if self.0.server.is_none() {
            return Router::new();
        }
        oauth::routes(self.0.clone())
    }

    /// `router` behind the check: its `/mcp` and `/dashboard*` handlers get an `Extension<Caller>`. A
    /// fallback that forwards requests must require that extension, since other paths pass through.
    pub fn protect(&self, router: Router) -> Router {
        router.layer(middleware::from_fn_with_state(self.0.clone(), identify))
    }
}
