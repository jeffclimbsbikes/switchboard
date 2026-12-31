//! The engine's outgoing HTTP(S) requests: small, whole answers, with a size limit and a deadline.

use std::time::Duration;

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use http::header::{ACCEPT, CONTENT_LENGTH, HOST, LOCATION, USER_AGENT};
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use url::Url;

const DEFAULT_LIMIT: usize = 4 * 1024 * 1024;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
    pub body: Bytes,
    /// The largest answer body accepted, in bytes.
    pub limit: usize,
    /// For the whole exchange, redirects and body included.
    pub timeout: Duration,
    /// How many redirects a GET follows; otherwise the redirect itself is the answer.
    pub redirects: u32,
}

impl Request {
    pub fn get(url: &str) -> Result<Self, FetchError> {
        Self::new(Method::GET, url, Bytes::new())
    }

    pub fn post(url: &str, body: impl Into<Bytes>) -> Result<Self, FetchError> {
        Self::new(Method::POST, url, body.into())
    }

    fn new(method: Method, url: &str, body: Bytes) -> Result<Self, FetchError> {
        let url = Url::parse(url).map_err(|_| FetchError::BadRequest)?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return Err(FetchError::BadRequest);
        }
        Ok(Self {
            method,
            url,
            headers: HeaderMap::new(),
            body,
            limit: DEFAULT_LIMIT,
            timeout: DEFAULT_TIMEOUT,
            redirects: 0,
        })
    }

    pub fn header(mut self, name: HeaderName, value: &str) -> Result<Self, FetchError> {
        let value = HeaderValue::from_str(value).map_err(|_| FetchError::BadRequest)?;
        self.headers.insert(name, value);
        Ok(self)
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

/// Never holds more of the address than its host: a path or query can carry a token.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    #[error("not a valid http or https request")]
    BadRequest,
    #[error("{host} could not be reached: {reason}")]
    Network { host: String, reason: String },
    #[error("{host} did not answer in time")]
    Timeout { host: String },
    #[error("{host} sent more than {limit} bytes")]
    TooLarge { host: String, limit: usize },
    #[error("{host} redirected somewhere this cannot follow")]
    BadRedirect { host: String },
}

/// Any HTTP status is an answer; an error means there was none.
#[async_trait]
pub trait Fetch: Send + Sync {
    async fn fetch(&self, request: Request) -> Result<Response, FetchError>;
}

/// The TLS provider for everything in the engine.
#[expect(
    deprecated,
    reason = "deprecated for lacking post-quantum key exchange, which nothing here needs yet"
)]
pub fn crypto_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

pub struct HttpsFetch(Client<HttpsConnector<HttpConnector>, Full<Bytes>>);

impl HttpsFetch {
    pub fn new() -> Result<Self, rustls::Error> {
        let connector = HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(crypto_provider())?
            .https_or_http()
            .enable_http1()
            .build();
        // Requests are rare, so a kept connection would only cost memory.
        let client = Client::builder(TokioExecutor::new())
            .pool_max_idle_per_host(0)
            .build(connector);
        Ok(Self(client))
    }

    async fn once(&self, request: &Request, host: &str) -> Result<Response, FetchError> {
        let network = |reason: String| FetchError::Network {
            host: host.to_owned(),
            reason,
        };
        let too_large = || FetchError::TooLarge {
            host: host.to_owned(),
            limit: request.limit,
        };
        let mut built = http::Request::builder()
            .method(request.method.clone())
            .uri(request.url.as_str())
            .body(Full::new(request.body.clone()))
            .map_err(|_| FetchError::BadRequest)?;
        *built.headers_mut() = request.headers.clone();
        built
            .headers_mut()
            .entry(USER_AGENT)
            .or_insert(HeaderValue::from_static("switchboard"));
        let response = self
            .0
            .request(built)
            .await
            .map_err(|err| network(root_cause(&err)))?;
        let (parts, mut body) = response.into_parts();
        let declared = parts
            .headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
        if request.method != Method::HEAD && declared.is_some_and(|n| n > request.limit as u64) {
            return Err(too_large());
        }
        let mut collected = BytesMut::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|err| network(root_cause(&err)))?;
            let Ok(data) = frame.into_data() else {
                continue;
            };
            if collected.len() + data.len() > request.limit {
                return Err(too_large());
            }
            collected.extend_from_slice(&data);
        }
        Ok(Response {
            status: parts.status,
            headers: parts.headers,
            body: collected.freeze(),
        })
    }

    async fn follow(&self, mut request: Request) -> Result<Response, FetchError> {
        loop {
            let host = host_of(&request.url);
            let response = self.once(&request, &host).await?;
            if !response.status.is_redirection()
                || request.method != Method::GET
                || request.redirects == 0
            {
                return Ok(response);
            }
            let Some(location) = response.headers.get(LOCATION) else {
                return Ok(response);
            };
            let next = location
                .to_str()
                .ok()
                .and_then(|to| request.url.join(to).ok())
                .filter(|to| {
                    to.scheme() == "https"
                        || (to.scheme() == "http" && request.url.scheme() == "http")
                })
                .ok_or(FetchError::BadRedirect { host })?;
            if next.origin() != request.url.origin() {
                let kept = [ACCEPT, USER_AGENT];
                let old = std::mem::take(&mut request.headers);
                for name in kept {
                    if let Some(value) = old.get(&name) {
                        request.headers.insert(name, value.clone());
                    }
                }
            }
            request.headers.remove(HOST);
            request.url = next;
            request.redirects -= 1;
        }
    }
}

#[async_trait]
impl Fetch for HttpsFetch {
    async fn fetch(&self, request: Request) -> Result<Response, FetchError> {
        let host = host_of(&request.url);
        tokio::time::timeout(request.timeout, self.follow(request))
            .await
            .unwrap_or(Err(FetchError::Timeout { host }))
    }
}

fn host_of(url: &Url) -> String {
    url.host_str().unwrap_or("the server").to_owned()
}

/// hyper's own message is only "client error (Connect)"; the reason is at the end of the chain.
fn root_cause(err: &dyn std::error::Error) -> String {
    let mut cause = err;
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

#[cfg(test)]
pub mod fake {
    use std::sync::{Mutex, PoisonError};

    use super::*;

    type Answer = dyn Fn(&Request) -> Result<Response, FetchError> + Send + Sync;

    /// Answers from a function and remembers what it was asked.
    pub struct FakeFetch {
        answer: Box<Answer>,
        requests: Mutex<Vec<Request>>,
    }

    impl FakeFetch {
        pub fn new(
            answer: impl Fn(&Request) -> Result<Response, FetchError> + Send + Sync + 'static,
        ) -> Self {
            Self {
                answer: Box::new(answer),
                requests: Mutex::default(),
            }
        }

        pub fn requests(&self) -> Vec<Request> {
            self.requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    pub fn answer(status: u16, body: impl Into<Bytes>) -> Response {
        Response {
            status: StatusCode::from_u16(status).unwrap(),
            headers: HeaderMap::new(),
            body: body.into(),
        }
    }

    #[async_trait]
    impl Fetch for FakeFetch {
        async fn fetch(&self, request: Request) -> Result<Response, FetchError> {
            self.requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(request.clone());
            (self.answer)(&request)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use http::header::AUTHORIZATION;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    use super::*;

    /// Serves each connection one of `answers` in turn, then holds it open, and reports what was asked.
    async fn server(answers: Vec<String>) -> (String, mpsc::UnboundedReceiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut held = Vec::new();
            for answer in answers {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut asked = Vec::new();
                while !asked.windows(4).any(|w| w == b"\r\n\r\n") {
                    if socket.read_buf(&mut asked).await.unwrap() == 0 {
                        break;
                    }
                }
                let _ = tx.send(String::from_utf8_lossy(&asked).into_owned());
                socket.write_all(answer.as_bytes()).await.unwrap();
                held.push(socket);
            }
            std::future::pending::<()>().await;
        });
        (url, rx)
    }

    fn fetcher() -> HttpsFetch {
        HttpsFetch::new().unwrap()
    }

    #[tokio::test]
    async fn returns_status_and_body_and_sends_what_it_was_given() {
        let (url, mut asked) = server(vec![
            "HTTP/1.1 404 No\r\ncontent-length: 5\r\n\r\nnope!".into(),
        ])
        .await;
        let request = Request::get(&format!("{url}/a?b=c"))
            .unwrap()
            .header(AUTHORIZATION, "Bearer t")
            .unwrap();
        let response = fetcher().fetch(request).await.unwrap();
        assert_eq!(response.status, 404);
        assert_eq!(&response.body[..], b"nope!");
        let asked = asked.recv().await.unwrap().to_lowercase();
        assert!(asked.starts_with("get /a?b=c http/1.1\r\n"), "{asked}");
        assert!(asked.contains("authorization: bearer t\r\n"), "{asked}");
        assert!(asked.contains("host: 127.0.0.1:"), "{asked}");
    }

    #[tokio::test]
    async fn stops_at_the_size_limit_whether_or_not_the_length_was_declared() {
        let (url, _asked) = server(vec![
            "HTTP/1.1 200 OK\r\ncontent-length: 99999999999\r\n\r\n".into(),
            format!(
                "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\nc8\r\n{}\r\n",
                "x".repeat(200)
            ),
        ])
        .await;
        for _ in 0..2 {
            let mut request = Request::get(&url).unwrap();
            request.limit = 100;
            let err = fetcher().fetch(request).await.unwrap_err();
            assert!(
                matches!(err, FetchError::TooLarge { limit: 100, .. }),
                "{err:?}"
            );
        }
    }

    #[tokio::test]
    async fn gives_up_on_a_server_that_stalls_in_the_body() {
        let (url, _asked) = server(vec![
            "HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\nhalf".into(),
        ])
        .await;
        let mut request = Request::get(&url).unwrap();
        request.timeout = Duration::from_millis(100);
        let err = fetcher().fetch(request).await.unwrap_err();
        assert!(matches!(err, FetchError::Timeout { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn follows_redirects_only_when_asked_and_keeps_credentials_at_home() {
        let (there, mut asked_there) = server(vec![
            "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok".into(),
        ])
        .await;
        let redirect =
            format!("HTTP/1.1 302 Found\r\nlocation: {there}/x\r\ncontent-length: 0\r\n\r\n");
        let (url, _asked) = server(vec![redirect.clone(), redirect]).await;
        let mut request = Request::get(&url)
            .unwrap()
            .header(AUTHORIZATION, "Bearer t")
            .unwrap();
        assert_eq!(fetcher().fetch(request.clone()).await.unwrap().status, 302);
        request.redirects = 1;
        assert_eq!(fetcher().fetch(request).await.unwrap().status, 200);
        let asked = asked_there.recv().await.unwrap().to_lowercase();
        assert!(asked.starts_with("get /x "), "{asked}");
        assert!(!asked.contains("bearer"), "{asked}");
    }

    #[tokio::test]
    async fn errors_name_the_host_and_never_the_path() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let request =
            Request::post(&format!("http://127.0.0.1:{port}/botSECRET/send"), "x").unwrap();
        let err = fetcher().fetch(request).await.unwrap_err();
        assert!(err.to_string().contains("127.0.0.1"), "{err}");
        assert!(!format!("{err} {err:?}").contains("SECRET"));
        assert!(Request::get("file:///etc/passwd").is_err());
    }

    #[tokio::test]
    async fn refuses_a_certificate_no_public_authority_signed() {
        let made = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let key = rustls::pki_types::PrivateKeyDer::try_from(made.signing_key.serialize_der());
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(crypto_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![made.cert.der().clone()], key.unwrap())
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
            while let Ok((socket, _)) = listener.accept().await {
                let _ = acceptor.accept(socket).await;
            }
        });
        let request = Request::get(&format!("https://localhost:{port}/")).unwrap();
        let err = fetcher().fetch(request).await.unwrap_err();
        assert!(matches!(err, FetchError::Network { .. }), "{err:?}");
        assert!(
            err.to_string().to_lowercase().contains("certificate"),
            "{err}"
        );
    }
}
