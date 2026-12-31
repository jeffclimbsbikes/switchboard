//! Fetching a document from an address a stranger named: HTTPS to public addresses only, and not to this
//! computer's own or its IPv6 network. The checks are made on the addresses the connection then uses, so a
//! name cannot answer differently the second time.

use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::task::{Context, Poll};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::future::BoxFuture;
use http_body_util::{BodyExt, Empty, Limited};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::dns::Name;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::TcpStream;

use crate::core::attachments::OwnAddresses;
use crate::fetch::{Fetch, FetchError, Request, Response, crypto_provider};
use crate::net;

pub(super) fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || a == 0
                || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 198 && (18..=19).contains(&b)))
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            // Only global unicast, and not the ranges that carry an IPv4 address inside.
            (first & 0xe000) == 0x2000 && first != 0x2002
        }
    }
}

#[derive(Clone)]
struct PublicNames;

impl tower::Service<Name> for PublicNames {
    type Response = std::vec::IntoIter<SocketAddr>;
    type Error = io::Error;
    type Future = BoxFuture<'static, io::Result<Self::Response>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, name: Name) -> Self::Future {
        Box::pin(async move {
            let found: Vec<SocketAddr> =
                tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            if found.is_empty() || !found.iter().all(|a| is_public(a.ip())) {
                return Err(io::Error::other("not a public address"));
            }
            Ok(found.into_iter())
        })
    }
}

/// Connects, and hands the connection on only if it did not end up here. A public address of this computer
/// or its network looks like any other, and behind it are services that trust their neighbours.
#[derive(Clone)]
struct Elsewhere {
    http: HttpConnector<PublicNames>,
    own: OwnAddresses,
}

impl Elsewhere {
    fn new(own: OwnAddresses) -> Self {
        let mut http = HttpConnector::new_with_resolver(PublicNames);
        http.enforce_http(false);
        Self { http, own }
    }
}

impl tower::Service<http::Uri> for Elsewhere {
    type Response = TokioIo<TcpStream>;
    type Error = io::Error;
    type Future = BoxFuture<'static, io::Result<Self::Response>>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.http.poll_ready(context).map_err(io::Error::other)
    }

    fn call(&mut self, uri: http::Uri) -> Self::Future {
        let connecting = self.http.call(uri);
        let own = self.own.clone();
        Box::pin(async move {
            let stream = connecting.await.map_err(io::Error::other)?;
            if net::is_near(stream.inner().peer_addr()?.ip(), &own()?) {
                return Err(io::Error::other("it is on this computer or its network"));
            }
            Ok(stream)
        })
    }
}

/// A GET without redirects. Everything else is refused.
pub(super) struct PublicFetch(Client<HttpsConnector<Elsewhere>, Empty<Bytes>>);

impl PublicFetch {
    pub fn new() -> Result<Self, rustls::Error> {
        let connector = HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(crypto_provider())?
            .https_only()
            .enable_http1()
            .wrap_connector(Elsewhere::new(Arc::new(net::own_addresses)));
        Ok(Self(
            Client::builder(TokioExecutor::new())
                .pool_max_idle_per_host(0)
                .build(connector),
        ))
    }
}

#[async_trait]
impl Fetch for PublicFetch {
    async fn fetch(&self, request: Request) -> Result<Response, FetchError> {
        let host = request.url.host_str().unwrap_or_default().to_string();
        let refused = |reason: &str| FetchError::Network {
            host: host.clone(),
            reason: reason.to_string(),
        };
        // An address written out is connected to without asking the resolver.
        let literal = host.trim_start_matches('[').trim_end_matches(']');
        if literal.parse().is_ok_and(|a: IpAddr| !is_public(a)) {
            return Err(refused("not a public address"));
        }
        let mut built = http::Request::get(request.url.as_str())
            .body(Empty::new())
            .map_err(|_| FetchError::BadRequest)?;
        *built.headers_mut() = request.headers;
        let exchange = async {
            let response = self
                .0
                .request(built)
                .await
                .map_err(|_| refused("could not connect"))?;
            let (parts, body) = response.into_parts();
            let body = Limited::new(body, request.limit)
                .collect()
                .await
                .map_err(|_| FetchError::TooLarge {
                    host: host.clone(),
                    limit: request.limit,
                })?;
            Ok(Response {
                status: parts.status,
                headers: parts.headers,
                body: body.to_bytes(),
            })
        };
        tokio::time::timeout(request.timeout, exchange)
            .await
            .unwrap_or(Err(FetchError::Timeout { host: host.clone() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::Service as _;

    #[test]
    fn only_addresses_on_the_public_internet_count() {
        for private in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "::1",
            "::",
            "fd00::1",
            "fe80::1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "2002:a00:1::",
        ] {
            assert!(!is_public(private.parse().unwrap()), "{private}");
        }
        for public in ["8.8.8.8", "104.16.0.1", "2606:4700::1"] {
            assert!(is_public(public.parse().unwrap()), "{public}");
        }
    }

    #[tokio::test]
    async fn a_connection_that_ended_up_on_this_computer_is_dropped() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let uri: http::Uri = format!("https://127.0.0.1:{port}/x").parse().unwrap();
        // The real addresses of this computer, which 127.0.0.1 always is one of.
        let mut here = Elsewhere::new(Arc::new(net::own_addresses));
        let refused = here.call(uri.clone()).await.err().unwrap();
        assert!(refused.to_string().contains("this computer"), "{refused}");
        let mut elsewhere = Elsewhere::new(Arc::new(|| Ok(Vec::new())));
        assert!(elsewhere.call(uri).await.is_ok());
    }

    #[tokio::test]
    async fn refuses_a_private_address_by_number_and_by_name() {
        let fetch = PublicFetch::new().unwrap();
        for url in [
            "https://127.0.0.1:1/x",
            "https://[::1]:1/x",
            "https://localhost:1/x",
        ] {
            assert!(
                fetch.fetch(Request::get(url).unwrap()).await.is_err(),
                "{url}"
            );
        }
    }
}
