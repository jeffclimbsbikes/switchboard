//! Refusing requests that are not for us: the answer to DNS rebinding, where a page from elsewhere gets
//! its own name to resolve to this computer, and to cross-origin requests.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::uri::Authority;
use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use url::Url;

/// Web clients of Anthropic, which may reach the MCP and OAuth endpoints from a browser.
const CLIENT_ORIGINS: [&str; 2] = ["https://claude.ai", "https://claude.com"];

pub(super) struct Ours {
    listen: SocketAddr,
    public: Option<Url>,
    /// With nobody signing in, another site has no business here at all.
    signs_in: bool,
}

/// The one value of a header; `Err` when it is repeated or not text.
fn single(headers: &HeaderMap, name: HeaderName) -> Result<Option<&str>, ()> {
    let mut values = headers.get_all(name).iter();
    let first = values
        .next()
        .map(|v| v.to_str().map_err(|_| ()))
        .transpose()?;
    match values.next() {
        None => Ok(first),
        Some(_) => Err(()),
    }
}

fn authority(text: &str) -> Option<(String, Option<u16>)> {
    let authority: Authority = text.parse().ok()?;
    let host = authority.host();
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let port = authority.port_u16();
    // Anything besides host and port, such as `user@`, is not a Host.
    let length = host.len() + port.map_or(0, |p| p.to_string().len() + 1);
    (length == text.len()).then(|| (bare.to_ascii_lowercase(), port))
}

impl Ours {
    pub fn new(listen: SocketAddr, public_url: Option<&str>, signs_in: bool) -> Arc<Self> {
        Arc::new(Self {
            signs_in,
            listen,
            public: public_url.and_then(|u| Url::parse(u).ok()),
        })
    }

    fn is_public(&self, host: &str, port: Option<u16>) -> bool {
        self.public.as_ref().is_some_and(|public| {
            let name = public.host_str().unwrap_or_default();
            let usual = public.port_or_known_default();
            name.trim_start_matches('[').trim_end_matches(']') == host && port.or(usual) == usual
        })
    }

    fn is_ours(&self, text: &str) -> bool {
        let Some((host, port)) = authority(text) else {
            return false;
        };
        let here = port.unwrap_or(80) == self.listen.port()
            && (host == "localhost"
                || host
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.to_canonical().is_loopback() || ip == self.listen.ip()));
        here || self.is_public(&host, port)
    }

    /// A browser says where a page is from; one of ours, or a client we know on the paths clients use.
    fn origin_allowed(&self, origin: &str, host: &str, path: &str) -> bool {
        let for_clients =
            matches!(path, "/mcp" | "/register" | "/token") || path.starts_with("/.well-known/");
        if self.signs_in && for_clients && CLIENT_ORIGINS.contains(&origin) {
            return true;
        }
        let Ok(url) = Url::parse(origin) else {
            return false;
        };
        if self
            .public
            .as_ref()
            .is_some_and(|p| p.origin() == url.origin())
        {
            return true;
        }
        matches!(url.scheme(), "http" | "https")
            && origin
                .split_once("://")
                .is_some_and(|(_, at)| at.eq_ignore_ascii_case(host))
    }

    fn admits(&self, headers: &HeaderMap, path: &str) -> bool {
        let Ok(Some(host)) = single(headers, header::HOST) else {
            return false;
        };
        if !self.is_ours(host) {
            return false;
        }
        match single(headers, header::ORIGIN) {
            Ok(None) => true,
            Ok(Some(origin)) => self.origin_allowed(origin, host, path),
            Err(()) => false,
        }
    }
}

pub(super) async fn check(State(ours): State<Arc<Ours>>, request: Request, next: Next) -> Response {
    if ours.admits(request.headers(), request.uri().path()) {
        return next.run(request).await;
    }
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "forbidden", "message": "this request is not for this server" })),
    )
        .into_response()
}
