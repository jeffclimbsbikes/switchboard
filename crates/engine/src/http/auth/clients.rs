//! OAuth clients: the ones that registered, and the ones whose id is the URL of their own description
//! (Client ID Metadata Documents). Only public clients, and only redirect URIs that stay with the person.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use http::HeaderValue;
use http::header::{ACCEPT, LOCATION};
use serde_json::Value;
use tokio::sync::Semaphore;
use url::Url;

use super::Clock;
use super::store::{self, Client};
use crate::db::Db;
use crate::fetch::{Fetch, FetchError, Request, Response};

const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_DOCUMENT: usize = 64 * 1024;
const CACHE_MS: i64 = 3_600_000;
const MAX_CACHED: usize = 64;
const MAX_REDIRECTS: usize = 3;
const MAX_FETCHES: usize = 4;
const MAX_ID: usize = 2048;

const FIXED_CALLBACKS: [&str; 2] = [
    "https://claude.ai/api/mcp/auth_callback",
    "https://claude.com/api/mcp/auth_callback",
];

#[derive(Debug)]
pub(super) struct ClientError {
    pub code: &'static str,
    pub message: String,
}

impl ClientError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn invalid(message: &str) -> Self {
        Self::new("invalid_client", message)
    }
}

impl From<rusqlite::Error> for ClientError {
    fn from(error: rusqlite::Error) -> Self {
        tracing::error!("the client store failed: {error}");
        Self::new("server_error", "internal error")
    }
}

fn is_metadata_url(id: &str) -> bool {
    id.len() <= MAX_ID
        && Url::parse(id).is_ok_and(|u| {
            u.scheme() == "https"
                && u.path() != "/"
                && u.fragment().is_none_or(str::is_empty)
                && u.username().is_empty()
                && u.password().is_none()
        })
}

fn is_loopback(url: &Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("localhost" | "127.0.0.1"))
}

pub(super) fn redirect_allowed(uri: &str) -> bool {
    FIXED_CALLBACKS.contains(&uri)
        || (uri.len() <= MAX_ID
            && Url::parse(uri).is_ok_and(|u| {
                is_loopback(&u) && u.fragment().is_none_or(str::is_empty) && u.username().is_empty()
            }))
}

/// A loopback redirect may use any port.
fn same_redirect(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (Ok(x), Ok(y)) = (Url::parse(a), Url::parse(b)) else {
        return false;
    };
    is_loopback(&x)
        && is_loopback(&y)
        && x.host_str() == y.host_str()
        && x.path() == y.path()
        && x.query() == y.query()
}

pub(super) fn redirect_registered(client: &Client, uri: &str) -> bool {
    redirect_allowed(uri) && client.redirect_uris.iter().any(|r| same_redirect(r, uri))
}

/// A name as it may be shown: no control characters and nothing that reorders or hides text.
pub(super) fn plain(name: &str) -> String {
    let odd = |c: char| {
        c.is_control()
            || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
    };
    name.chars()
        .filter(|c| !odd(*c))
        .collect::<String>()
        .trim()
        .chars()
        .take(100)
        .collect()
}

fn short_name(value: &Value) -> String {
    plain(value.as_str().unwrap_or_default())
}

/// For a client that describes itself at a URL, who serves that description.
pub(super) fn published_by(id: &str) -> Option<String> {
    let url = Url::parse(id).ok().filter(|_| is_metadata_url(id))?;
    url.host_str().map(str::to_string)
}

pub(super) fn returns_to_this_computer(redirect_uri: &str) -> bool {
    Url::parse(redirect_uri).is_ok_and(|u| is_loopback(&u))
}

fn string_list(value: &Value) -> Option<Vec<String>> {
    let list: Option<Vec<String>> = value
        .as_array()?
        .iter()
        .map(|u| u.as_str().map(str::to_string))
        .collect();
    list.filter(|l| !l.is_empty() && l.len() <= 20)
}

fn public_method(body: &Value) -> bool {
    body.get("token_endpoint_auth_method")
        .is_none_or(|m| m == "none")
}

pub(super) fn register(db: &Db, body: &Value, now: i64) -> Result<Client, ClientError> {
    let mut uris = string_list(&body["redirect_uris"]).ok_or_else(|| {
        ClientError::new(
            "invalid_redirect_uri",
            "redirect_uris must be a non-empty array of strings",
        )
    })?;
    if let Some(bad) = uris.iter().find(|u| !redirect_allowed(u)) {
        return Err(ClientError::new(
            "invalid_redirect_uri",
            format!("redirect_uri not allowed: {bad}"),
        ));
    }
    if !public_method(body) {
        return Err(ClientError::new(
            "invalid_client_metadata",
            "only public clients (token_endpoint_auth_method none)",
        ));
    }
    let mut seen = std::collections::HashSet::new();
    uris.retain(|u| seen.insert(u.clone()));
    let client = Client {
        id: store::random_token(16)
            .map_err(|_| ClientError::new("temporarily_unavailable", "try again later"))?,
        name: short_name(&body["client_name"]),
        redirect_uris: uris,
    };
    if !store::register(db, &client, now)? {
        return Err(ClientError::new(
            "temporarily_unavailable",
            "too many registered clients; try again later",
        ));
    }
    Ok(client)
}

pub(super) struct Resolver {
    db: Db,
    clock: Clock,
    fetch: Arc<dyn Fetch>,
    cache: Mutex<HashMap<String, (Client, i64)>>,
    fetches: Semaphore,
}

impl Resolver {
    pub fn new(db: Db, clock: Clock, fetch: Arc<dyn Fetch>) -> Self {
        Self {
            db,
            clock,
            fetch,
            cache: Mutex::default(),
            fetches: Semaphore::new(MAX_FETCHES),
        }
    }

    fn cached(&self, id: &str) -> Option<Client> {
        let cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let (client, expires) = cache.get(id)?;
        (*expires > (self.clock)()).then(|| client.clone())
    }

    /// Whether resolving `id` would mean a request to somewhere else.
    pub fn would_fetch(&self, id: &str) -> bool {
        is_metadata_url(id) && self.cached(id).is_none()
    }

    pub async fn resolve(&self, id: &str) -> Result<Client, ClientError> {
        if !is_metadata_url(id) {
            return store::find_client(&self.db, id)?
                .ok_or_else(|| ClientError::invalid("unknown client_id"));
        }
        if let Some(client) = self.cached(id) {
            return Ok(client);
        }
        let client = {
            let _turn = self.fetches.try_acquire().map_err(|_| {
                ClientError::new("temporarily_unavailable", "try again in a moment")
            })?;
            tokio::time::timeout(TIMEOUT, self.document(id))
                .await
                .map_err(|_| ClientError::invalid("could not fetch client metadata document"))??
        };
        let now = (self.clock)();
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        cache.retain(|_, (_, expires)| *expires > now);
        if cache.len() >= MAX_CACHED {
            cache.clear();
        }
        cache.insert(id.to_string(), (client.clone(), now + CACHE_MS));
        Ok(client)
    }

    async fn get(&self, url: &Url) -> Result<Response, ClientError> {
        let unavailable = || ClientError::invalid("could not fetch client metadata document");
        let mut request = Request::get(url.as_str()).map_err(|_| unavailable())?;
        request.limit = MAX_DOCUMENT;
        request.timeout = TIMEOUT;
        request
            .headers
            .insert(ACCEPT, HeaderValue::from_static("application/json"));
        self.fetch
            .fetch(request)
            .await
            .map_err(|error| match error {
                FetchError::TooLarge { .. } => {
                    ClientError::invalid("client metadata document too large")
                }
                _ => unavailable(),
            })
    }

    async fn document(&self, id: &str) -> Result<Client, ClientError> {
        let origin = Url::parse(id).map_err(|_| ClientError::invalid("unknown client_id"))?;
        let mut url = origin.clone();
        let mut hops = 0;
        let response = loop {
            let host = url.host_str().unwrap_or_default().trim_end_matches('.');
            if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") {
                return Err(ClientError::invalid("client metadata host is not public"));
            }
            let response = self.get(&url).await?;
            if !response.status.is_redirection() || hops == MAX_REDIRECTS {
                break response;
            }
            hops += 1;
            url = response
                .headers
                .get(LOCATION)
                .and_then(|to| url.join(to.to_str().ok()?).ok())
                .filter(|to| {
                    to.scheme() == "https"
                        && to.host_str() == origin.host_str()
                        && to.port_or_known_default() == origin.port_or_known_default()
                })
                .ok_or_else(|| {
                    ClientError::invalid("client metadata redirected to another host")
                })?;
        };
        if !response.status.is_success() {
            return Err(ClientError::invalid("client metadata document unavailable"));
        }
        if response.body.len() > MAX_DOCUMENT {
            return Err(ClientError::invalid("client metadata document too large"));
        }
        let document: Value = serde_json::from_slice(&response.body)
            .map_err(|_| ClientError::invalid("client metadata document is not JSON"))?;
        if document["client_id"] != id {
            return Err(ClientError::invalid(
                "client_id in metadata document does not match its URL",
            ));
        }
        let redirect_uris = string_list(&document["redirect_uris"])
            .ok_or_else(|| ClientError::invalid("client metadata has no redirect_uris"))?;
        if !public_method(&document) {
            return Err(ClientError::invalid(
                "client metadata must declare a public client",
            ));
        }
        Ok(Client {
            id: id.to_string(),
            name: short_name(&document["client_name"]),
            redirect_uris,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_that_cannot_write_is_the_servers_error() {
        let db = Db::in_memory().unwrap();
        super::store::migrate(&db.lock()).unwrap();
        db.lock().execute_batch("PRAGMA query_only = ON").unwrap();
        let body =
            serde_json::json!({ "redirect_uris": ["https://claude.ai/api/mcp/auth_callback"] });
        let error = register(&db, &body, 0).err().unwrap();
        assert_eq!(error.code, "server_error");
    }
}
