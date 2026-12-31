//! Who a browser is: the configured email in development, or the JWT Cloudflare Access adds.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::http::HeaderMap;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use super::Clock;
use crate::fetch::{Fetch, Request};

const REFETCH_AFTER_MS: i64 = 60_000;
const KEYS_STALE_AFTER_MS: i64 = 3_600_000;
const MAX_JWT: usize = 16 * 1024;
const MAX_JWKS: usize = 64 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

type RsaKey = (Vec<u8>, Vec<u8>);

#[derive(Default)]
struct Keys {
    by_id: HashMap<String, RsaKey>,
    fetched_at: Option<i64>,
    tried_at: Option<i64>,
    fetching: Option<Shared<BoxFuture<'static, ()>>>,
}

pub(super) struct Access {
    issuer: String,
    audience: String,
    certs: Option<Url>,
    keys: Arc<Mutex<Keys>>,
    fetch: Arc<dyn Fetch>,
    clock: Clock,
}

#[derive(Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct Jwk {
    kid: Option<String>,
    kty: String,
    n: Option<String>,
    e: Option<String>,
}

fn parse_keys(body: &[u8]) -> Option<HashMap<String, RsaKey>> {
    let jwks: Jwks = serde_json::from_slice(body).ok()?;
    let keys: HashMap<String, RsaKey> = jwks
        .keys
        .into_iter()
        .filter(|k| k.kty == "RSA")
        .filter_map(|k| {
            let n = URL_SAFE_NO_PAD.decode(k.n?).ok()?;
            let e = URL_SAFE_NO_PAD.decode(k.e?).ok()?;
            Some((k.kid?, (n, e)))
        })
        .collect();
    (!keys.is_empty()).then_some(keys)
}

fn json_part(part: &str) -> Option<Value> {
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).ok()?).ok()
}

impl Access {
    pub fn new(team: &str, audience: &str, fetch: Arc<dyn Fetch>, clock: Clock) -> Self {
        let issuer = format!("https://{team}.cloudflareaccess.com");
        Self {
            certs: Url::parse(&format!("{issuer}/cdn-cgi/access/certs")).ok(),
            issuer,
            audience: audience.to_string(),
            keys: Arc::default(),
            fetch,
            clock,
        }
    }

    fn lock(keys: &Mutex<Keys>) -> std::sync::MutexGuard<'_, Keys> {
        keys.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Cached; fetched again for an unknown id or old keys, at most once a minute and once at a time.
    async fn key(&self, id: &str) -> Option<RsaKey> {
        let now = (self.clock)();
        let fetching = {
            let mut keys = Self::lock(&self.keys);
            let fresh = keys
                .fetched_at
                .is_some_and(|at| now - at < KEYS_STALE_AFTER_MS);
            if fresh && let Some(key) = keys.by_id.get(id) {
                return Some(key.clone());
            }
            match &keys.fetching {
                Some(running) => running.clone(),
                None if keys.tried_at.is_some_and(|at| now - at < REFETCH_AFTER_MS) => {
                    return keys.by_id.get(id).cloned();
                }
                None => {
                    let url = self.certs.clone()?;
                    let (cache, fetch) = (self.keys.clone(), self.fetch.clone());
                    let running = async move {
                        let found = match Request::get(url.as_str()) {
                            Ok(mut request) => {
                                request.limit = MAX_JWKS;
                                request.timeout = FETCH_TIMEOUT;
                                fetch
                                    .fetch(request)
                                    .await
                                    .ok()
                                    .filter(|r| r.status.as_u16() == 200)
                                    .and_then(|r| parse_keys(&r.body))
                            }
                            Err(_) => None,
                        };
                        let mut keys = Self::lock(&cache);
                        keys.fetching = None;
                        match found {
                            Some(found) => {
                                keys.by_id = found;
                                keys.fetched_at = Some(now);
                            }
                            None => tracing::warn!("could not fetch the Cloudflare Access keys"),
                        }
                    }
                    .boxed()
                    .shared();
                    keys.tried_at = Some(now);
                    keys.fetching = Some(running.clone());
                    running
                }
            }
        };
        fetching.await;
        Self::lock(&self.keys).by_id.get(id).cloned()
    }

    /// The email of a valid token, lower-cased. RS256 only.
    async fn verify(&self, jwt: &str) -> Option<String> {
        if jwt.len() > MAX_JWT {
            return None;
        }
        let (signed, signature) = jwt.rsplit_once('.')?;
        let (head, claims) = signed.split_once('.')?;
        let head = json_part(head)?;
        if head["alg"] != "RS256" || head.get("crit").is_some() {
            return None;
        }
        let (n, e) = self.key(head["kid"].as_str()?).await?;
        let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
        RsaPublicKeyComponents { n, e }
            .verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &signature)
            .ok()?;
        let claims = json_part(claims)?;
        let now = (self.clock)() as f64 / 1000.0;
        let for_us = match &claims["aud"] {
            Value::String(aud) => *aud == self.audience,
            Value::Array(auds) => auds.iter().any(|a| a.as_str() == Some(&self.audience)),
            _ => false,
        };
        let started = match claims.get("nbf") {
            None => true,
            Some(nbf) => nbf.as_f64().is_some_and(|nbf| nbf <= now),
        };
        if claims["iss"] != self.issuer.as_str()
            || !for_us
            || !started
            || !claims["exp"].as_f64().is_some_and(|exp| exp > now)
        {
            return None;
        }
        claims["email"].as_str().map(str::to_ascii_lowercase)
    }
}

pub(super) enum Identity {
    Nobody,
    Dev(String),
    Access(Box<Access>),
}

impl Identity {
    pub async fn email(&self, headers: &HeaderMap) -> Option<String> {
        match self {
            Self::Nobody => None,
            Self::Dev(email) => Some(email.to_ascii_lowercase()),
            Self::Access(access) => {
                let jwt = headers.get("cf-access-jwt-assertion")?.to_str().ok()?;
                access.verify(jwt).await
            }
        }
    }
}
