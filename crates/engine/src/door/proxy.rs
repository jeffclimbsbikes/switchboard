//! From a signed-in email to the engine in that person's account, and back.

use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::request::Parts;
use http::{StatusCode, Uri, Version};
use hyper::body::{Frame, Incoming, SizeHint};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::json;
use tokio::net::UnixStream;
use tokio::time::timeout;
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::warn;

use super::EMAIL_HEADER;
use super::people::{Pass, People};
use super::room::{Place, Seat};
use super::sign_in::SignIn;
use crate::api::Caller;

const CONNECT_WITHIN: Duration = Duration::from_secs(5);
/// Until an engine starts to answer. Longer than any call that waits on purpose.
const ANSWER_WITHIN: Duration = Duration::from_secs(300);
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// What an engine may say about its answer. A person decides what runs in their account, while everyone shares this
/// web address: nothing here can reach beyond the one answer it belongs to.
const ANSWER_HEADERS: [HeaderName; 16] = [
    header::ALLOW,
    header::CONTENT_DISPOSITION,
    header::CONTENT_ENCODING,
    header::CONTENT_LANGUAGE,
    header::CONTENT_LENGTH,
    header::CONTENT_SECURITY_POLICY,
    header::CONTENT_TYPE,
    header::LOCATION,
    header::REFERRER_POLICY,
    header::RETRY_AFTER,
    header::VARY,
    header::X_CONTENT_TYPE_OPTIONS,
    header::X_FRAME_OPTIONS,
    HeaderName::from_static("mcp-protocol-version"),
    HeaderName::from_static("mcp-session-id"),
    HeaderName::from_static("x-accel-buffering"),
];

/// They belong to one connection, not to the request.
const HOP_BY_HOP: [HeaderName; 10] = [
    header::CONNECTION,
    HeaderName::from_static("keep-alive"),
    HeaderName::from_static("proxy-connection"),
    header::PROXY_AUTHENTICATE,
    header::PROXY_AUTHORIZATION,
    header::TE,
    header::TRAILER,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
    header::EXPECT,
];

/// Decides how the door words its own answers.
#[derive(Debug, Clone, Copy)]
enum Way {
    Mcp,
    Dashboard,
}

struct Door {
    people: Arc<People>,
    host: HeaderValue,
}

/// Everything the front door answers, signing in included.
pub fn router(
    people: Arc<People>,
    sign_in: &dyn SignIn,
    public_url: &str,
) -> anyhow::Result<Router> {
    let url = public_url.parse::<Uri>()?;
    let host = url.authority().map_or("", |a| a.as_str());
    let door = Arc::new(Door {
        people,
        host: HeaderValue::from_str(host)?,
    });
    let mcp = |State(door): State<Arc<Door>>, request: Request| door.pass_on(request, Way::Mcp);
    let dashboard =
        |State(door): State<Arc<Door>>, request: Request| door.pass_on(request, Way::Dashboard);
    let engines = Router::new()
        .route("/mcp", any(mcp))
        .route("/dashboard", any(dashboard))
        .route("/dashboard/", any(dashboard))
        .route("/dashboard/{*rest}", any(dashboard))
        .with_state(door);
    Ok(sign_in.protect(engines).merge(sign_in.routes()))
}

impl Door {
    async fn pass_on(self: Arc<Self>, request: Request, way: Way) -> Response {
        let (parts, body) = request.into_parts();
        // One person's page must not stay behind in the browser and answer for the next person's.
        if parts.headers.contains_key("service-worker") {
            return StatusCode::FORBIDDEN.into_response();
        }
        let pass = match parts.extensions.get::<Caller>() {
            Some(Caller {
                email: Some(email),
                program: None,
            }) => self.people.enter(email),
            _ => None,
        };
        // Signing in checked the same list, so without a pass it is someone who was removed a moment ago.
        let Some(pass) = pass else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        let Some(seat) = parts.extensions.get::<Seat>().cloned() else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        let Ok(place) = seat.claim(&pass.person.email) else {
            return Trouble::Full.answer(&parts, way);
        };
        let shown = parts.clone();
        self.forward(pass, seat, place, parts, body)
            .await
            .unwrap_or_else(|trouble| trouble.answer(&shown, way))
    }

    async fn forward(
        &self,
        pass: Pass,
        seat: Seat,
        place: Place,
        parts: Parts,
        body: Body,
    ) -> Result<Response, Trouble> {
        let Pass { person, ended } = pass;
        let uid = person.uid.ok_or(Trouble::Away)?;
        let request = self.for_engine(&person.email, parts, body)?;
        let stream = connect(&person.socket, uid).await.map_err(|refusal| {
            if let Refusal::NotTheirs(found) = refusal {
                warn!(
                    "did not connect to {}: {found} is there instead of {}",
                    person.socket.display(),
                    person.account
                );
            }
            Trouble::Away
        })?;

        let (mut sender, connection) = http1::Builder::new()
            .max_header_size(MAX_HEADER_BYTES)
            .handshake(TokioIo::new(stream))
            .await
            .map_err(|_| Trouble::Broken)?;
        // One connection for one request. It ends with the answer, or when either side goes away, and at once when
        // the person's access does, even if the client has stopped reading.
        let open = CancellationToken::new();
        let over = open.clone();
        let removed = ended.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = connection => {}
                () = over.cancelled() => {}
                () = removed.cancelled() => seat.hang_up(),
            }
        });
        let guard = open.drop_guard();

        let answer = timeout(ANSWER_WITHIN, sender.send_request(request))
            .await
            .map_err(|_| Trouble::Slow)?
            .map_err(|_| Trouble::Broken)?;
        from_engine(answer, guard, place, ended)
    }

    fn for_engine(
        &self,
        email: &str,
        parts: Parts,
        body: Body,
    ) -> Result<http::Request<DataOnly>, Trouble> {
        let path = parts
            .uri
            .path_and_query()
            .map_or("/", |p| p.as_str())
            .to_owned();
        let mut request = http::Request::new(DataOnly(body));
        *request.method_mut() = parts.method;
        *request.uri_mut() = path.parse().map_err(|_| Trouble::Broken)?;
        *request.version_mut() = Version::HTTP_11;
        *request.headers_mut() = without_secrets(parts.headers);
        let headers = request.headers_mut();
        headers.insert(header::HOST, self.host.clone());
        headers.insert(
            EMAIL_HEADER,
            HeaderValue::from_str(email).map_err(|_| Trouble::Broken)?,
        );
        Ok(request)
    }
}

/// The headers an engine gets, before the door adds its own.
fn without_secrets(mut headers: HeaderMap) -> HeaderMap {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|name| name.trim().parse().ok())
        .collect();
    for name in named.iter().chain(&HOP_BY_HOP) {
        headers.remove(name);
    }
    let secret: Vec<HeaderName> = headers
        .keys()
        .filter(|name| {
            matches!(
                **name,
                header::AUTHORIZATION | header::COOKIE | header::CONTENT_LENGTH
            ) || name.as_str().starts_with("x-switchboard-")
                || name.as_str().starts_with("cf-access-")
        })
        .cloned()
        .collect();
    for name in secret {
        headers.remove(name);
    }
    headers
}

fn from_engine(
    answer: http::Response<Incoming>,
    open: DropGuard,
    place: Place,
    ended: CancellationToken,
) -> Result<Response, Trouble> {
    let (parts, body) = answer.into_parts();
    if parts.status.is_informational() {
        return Err(Trouble::Broken);
    }
    let mut response = Response::new(Body::new(Answer {
        body,
        ended,
        _open: open,
        _place: place,
    }));
    *response.status_mut() = parts.status;
    let headers = response.headers_mut();
    for name in ANSWER_HEADERS {
        for value in parts.headers.get_all(&name) {
            headers.append(name.clone(), value.clone());
        }
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// A request body without its trailers, which would be headers that nobody looked at.
struct DataOnly(Body);

impl HttpBody for DataOnly {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        loop {
            match ready!(Pin::new(&mut self.0).poll_frame(cx)) {
                Some(Ok(frame)) if !frame.is_data() => {}
                other => return Poll::Ready(other),
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.0.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.0.size_hint()
    }
}

/// An engine's answer on its way to the client. Dropping it ends the connection to the engine.
struct Answer {
    body: Incoming,
    ended: CancellationToken,
    _open: DropGuard,
    _place: Place,
}

impl HttpBody for Answer {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        loop {
            let frame = ready!(Pin::new(&mut self.body).poll_frame(cx));
            // The connection was dropped: say that the answer was cut off, not that it was complete.
            if self.ended.is_cancelled() {
                return Poll::Ready(Some(Err(io::Error::other("access ended"))));
            }
            match frame {
                Some(Ok(frame)) if !frame.is_data() => {}
                other => return Poll::Ready(other.map(|f| f.map_err(io::Error::other))),
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

#[derive(Debug)]
enum Refusal {
    NotRunning,
    /// The account that is there instead.
    NotTheirs(String),
}

/// Connects to the engine of the account with this uid, and to nobody else.
async fn connect(socket: &Path, uid: u32) -> Result<UnixStream, Refusal> {
    let not_theirs = |found| Refusal::NotTheirs(super::config::account_of(found));
    let meta = std::fs::symlink_metadata(socket).map_err(|_| Refusal::NotRunning)?;
    if meta.uid() != uid {
        return Err(not_theirs(meta.uid()));
    }
    if !meta.file_type().is_socket() {
        return Err(Refusal::NotRunning);
    }
    let stream = timeout(CONNECT_WITHIN, UnixStream::connect(socket))
        .await
        .map_err(|_| Refusal::NotRunning)?
        .map_err(|_| Refusal::NotRunning)?;
    // The file can be replaced after the look at it. What the system says about the other end cannot.
    let peer = stream.peer_cred().map_err(|_| Refusal::NotRunning)?.uid();
    if peer != uid {
        return Err(not_theirs(peer));
    }
    Ok(stream)
}

#[derive(Debug, Clone, Copy)]
enum Trouble {
    /// No engine of this person answers.
    Away,
    Broken,
    Slow,
    Full,
}

impl Trouble {
    fn answer(self, request: &Parts, way: Way) -> Response {
        let (status, code, message) = match self {
            Self::Away => (
                StatusCode::SERVICE_UNAVAILABLE,
                "unreachable",
                "Your switchboard on this computer is not running. Start it, or log in there, and try again.",
            ),
            Self::Broken => (
                StatusCode::BAD_GATEWAY,
                "unreachable",
                "Your switchboard stopped before it answered. Try again in a moment.",
            ),
            Self::Slow => (
                StatusCode::GATEWAY_TIMEOUT,
                "unreachable",
                "Your switchboard took too long to answer. Try again in a moment.",
            ),
            Self::Full => (
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "Too many of your requests are open at once. Close some and try again.",
            ),
        };
        let no_store = [(header::CACHE_CONTROL, "no-store")];
        let mut answer = match way {
            Way::Mcp => {
                let error = json!({ "code": -32000, "message": message });
                let body = json!({ "jsonrpc": "2.0", "error": error, "id": null });
                (status, no_store, Json(body)).into_response()
            }
            Way::Dashboard if request.uri.path().starts_with("/dashboard/api/") => {
                let body = json!({ "error": code, "message": message });
                (status, no_store, Json(body)).into_response()
            }
            Way::Dashboard => (status, no_store, format!("{message}\n")).into_response(),
        };
        if matches!(self, Self::Full) {
            answer
                .headers_mut()
                .insert(header::CONNECTION, HeaderValue::from_static("close"));
        }
        answer
    }
}
