use std::convert::Infallible;
use std::future::IntoFuture;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as Segment, RawQuery, State};
use axum::http::{Method, StatusCode, Uri, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use futures_util::stream;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use tokio::net::UnixListener;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, Interval, MissedTickBehavior};

use super::{checks, status};
use crate::api::{
    Caller, Core, DetailOptions, Error, ErrorCode, SendOptions, SessionChange, StartInput, StopMode,
};
use crate::config::Config;
use crate::link::{Add, Links};
use crate::mcp::{Handled, Mcp};
use crate::types::{AttachmentInput, HistoryQuery, HistoryResult};

const COALESCE: Duration = Duration::from_millis(250);
/// For what changes without an event, such as a machine's reachability or someone asking to control this one.
const RECHECK: Duration = Duration::from_secs(5);
const KEEPALIVE: Duration = Duration::from_secs(15);
const CLOSE_GRACE: Duration = Duration::from_secs(2);
/// `sun_path` holds 104 bytes on macOS with the final NUL, and longer paths get cut short without a word.
const SOCKET_PATH_MAX: usize = 103;
/// Attachments travel inline.
const BODY_CAP: usize = 16 * 1024 * 1024;

pub struct Options {
    pub config: Arc<Config>,
    pub config_path: PathBuf,
    pub core: Arc<dyn Core>,
    pub links: Arc<dyn Links>,
    /// What of this engine does not work, other than its links.
    pub problems: Box<dyn Fn() -> Vec<String> + Send + Sync>,
    /// Whether a service manager runs this engine (`SWITCHBOARD_SERVICE=1`).
    pub service: bool,
    /// Called for `POST /v1/restart`, possibly more than once.
    pub restart: Box<dyn Fn() + Send + Sync>,
}

struct App {
    options: Options,
    mcp: Mcp,
    engine: status::Engine,
    /// Bumped by `publish`; closing drops it.
    publish: watch::Sender<u64>,
    closing: watch::Sender<bool>,
}

impl App {
    fn status(&self) -> String {
        let problems = (self.options.problems)();
        let status = self
            .engine
            .status(&*self.options.core, &*self.options.links, problems);
        serde_json::to_string(&status).unwrap_or_default()
    }

    fn caller(&self) -> Caller {
        Caller {
            email: self.options.config.owner.clone(),
            program: None,
        }
    }
}

pub struct Control {
    app: Arc<App>,
    socket: PathBuf,
    server: JoinHandle<()>,
}

impl Control {
    /// Sends the status now, for a change that cannot wait or has no event.
    pub fn publish(&self) {
        self.app.publish.send_modify(|n| *n += 1);
    }

    /// Ends the event streams after one last status and removes the socket.
    pub async fn close(mut self) {
        self.app.closing.send_replace(true);
        if tokio::time::timeout(CLOSE_GRACE, &mut self.server)
            .await
            .is_err()
        {
            self.server.abort();
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.app.closing.send_replace(true);
        let _ = std::fs::remove_file(&self.socket);
    }
}

fn bind(socket: &Path) -> anyhow::Result<UnixListener> {
    anyhow::ensure!(
        socket.as_os_str().len() <= SOCKET_PATH_MAX,
        "{} is longer than a socket path may be ({SOCKET_PATH_MAX} bytes)",
        socket.display()
    );
    if let Some(dir) = socket.parent() {
        // Closed to others before the socket exists, so it is never reachable by them.
        crate::files::private_directory(dir)?;
    }
    match std::fs::remove_file(socket) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let listener = UnixListener::bind(socket)?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

pub async fn open(options: Options) -> anyhow::Result<Control> {
    let socket = options.config.control_socket();
    let listener = bind(&socket)?;
    let engine = status::Engine::new(&options.config, options.service);
    let app = Arc::new(App {
        mcp: Mcp::new(options.core.clone(), options.config.max_wait),
        options,
        engine,
        publish: watch::Sender::new(0),
        closing: watch::Sender::new(false),
    });
    let mut closing = app.closing.subscribe();
    let serve = axum::serve(listener, router(app.clone()))
        .with_graceful_shutdown(async move {
            let _ = closing.wait_for(|c| *c).await;
        })
        .into_future();
    let server = tokio::spawn(async move {
        if let Err(e) = serve.await {
            eprintln!("[switchboard] warning: the control socket stopped: {e}");
        }
    });
    Ok(Control {
        app,
        socket,
        server,
    })
}

type Shared = State<Arc<App>>;

fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/v1/status", get(read_status))
        .route("/v1/mcp", post(mcp))
        .route("/v1/events", get(events))
        .route("/v1/checks", get(read_checks))
        .route("/v1/restart", post(restart))
        .route("/v1/dashboard", get(dashboard))
        .route("/v1/sessions", post(start))
        .route("/v1/sessions/{name}", get(detail))
        .route("/v1/sessions/{name}/send", post(send))
        .route("/v1/sessions/{name}/respond", post(respond))
        .route("/v1/sessions/{name}/stop", post(stop))
        .route("/v1/history", get(history))
        .route("/v1/machines", get(machines).post(add_machine))
        .route("/v1/machines/added/{id}", get(added))
        .route("/v1/machines/{name}", delete(remove_machine))
        .route("/v1/upstream", get(upstream).delete(leave))
        .route("/v1/upstream/invitation", post(invite).delete(uninvite))
        .route("/v1/upstream/answer", post(answer))
        .fallback(nothing)
        .method_not_allowed_fallback(nothing)
        .layer(DefaultBodyLimit::max(BODY_CAP))
        .with_state(app)
}

fn reply(status: StatusCode, body: &impl serde::Serialize) -> Response {
    (status, axum::Json(body)).into_response()
}

fn failure(status: StatusCode, code: &str, message: &str) -> Response {
    reply(status, &json!({ "error": code, "message": message }))
}

fn refused(error: Error) -> Response {
    let status = match error.code {
        ErrorCode::NotFound => StatusCode::NOT_FOUND,
        ErrorCode::BadAnswer | ErrorCode::BadInput => StatusCode::BAD_REQUEST,
        ErrorCode::Forbidden => StatusCode::FORBIDDEN,
        ErrorCode::Unreachable => StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::Busy
        | ErrorCode::NoPendingRequest
        | ErrorCode::Capacity
        | ErrorCode::Closed
        | ErrorCode::NameTaken => StatusCode::CONFLICT,
        ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    let code = serde_json::to_value(error.code).unwrap_or_default();
    failure(status, code.as_str().unwrap_or("internal"), &error.message)
}

fn answered<T: serde::Serialize>(result: Result<T, Error>) -> Response {
    match result {
        Ok(body) => reply(StatusCode::OK, &body),
        Err(error) => refused(error),
    }
}

fn done(result: Result<(), Error>) -> Response {
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => refused(error),
    }
}

fn body<T: DeserializeOwned>(bytes: &Bytes) -> Result<T, Response> {
    serde_json::from_slice(bytes).map_err(|e| {
        failure(
            StatusCode::BAD_REQUEST,
            "bad_input",
            &format!("That request body could not be read: {e}."),
        )
    })
}

macro_rules! body {
    ($bytes:expr) => {
        match body(&$bytes) {
            Ok(body) => body,
            Err(response) => return response,
        }
    };
}

/// The query as `name → value`; a name given twice keeps the last.
fn query(raw: Option<String>) -> std::collections::BTreeMap<String, String> {
    url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes())
        .into_owned()
        .collect()
}

async fn nothing(method: Method, uri: Uri) -> Response {
    failure(
        StatusCode::NOT_FOUND,
        "not_found",
        &format!("There is no {method} {uri} here."),
    )
}

async fn read_status(State(app): Shared) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], app.status()).into_response()
}

async fn mcp(State(app): Shared, bytes: Bytes) -> Response {
    let message: serde_json::Value = body!(bytes);
    let (mcp, caller) = (app.mcp.clone(), app.caller());
    // On its own task: a client that hangs up must not leave a half-started session behind.
    match tokio::spawn(async move { mcp.handle(message, &caller).await }).await {
        Ok(Handled::Nothing) => StatusCode::ACCEPTED.into_response(),
        Ok(Handled::Reply(answer)) => reply(StatusCode::OK, &answer),
        Ok(Handled::Invalid(error)) => reply(StatusCode::BAD_REQUEST, &error),
        Err(error) => failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            &error.to_string(),
        ),
    }
}

async fn read_checks(State(app): Shared) -> Response {
    let checks = checks::run(&app.options.config, &app.options.config_path).await;
    reply(StatusCode::OK, &checks)
}

async fn restart(State(app): Shared) -> Response {
    (app.options.restart)();
    reply(StatusCode::ACCEPTED, &json!({ "state": "finishing" }))
}

struct Feed {
    app: Arc<App>,
    changes: Option<broadcast::Receiver<SessionChange>>,
    publish: watch::Receiver<u64>,
    closing: watch::Receiver<bool>,
    recheck: Interval,
    last: String,
    sent: Instant,
    stale: bool,
    ended: bool,
}

impl Feed {
    fn status_event(&mut self) -> Option<Event> {
        self.stale = false;
        let body = self.app.status();
        if body == self.last {
            return None;
        }
        self.sent = Instant::now();
        self.last = body;
        Some(Event::default().event("status").data(&self.last))
    }

    /// Status is only worked out when the reader asks for more, so a slow one is sent less, not queued for.
    async fn next(&mut self) -> Option<Event> {
        if self.ended {
            return None;
        }
        if self.last.is_empty() {
            return self.status_event();
        }
        loop {
            tokio::select! {
                () = async { let _ = self.closing.wait_for(|c| *c).await; } => {
                    self.ended = true;
                    return self.status_event();
                }
                Ok(()) = self.publish.changed() => {
                    if let Some(event) = self.status_event() {
                        return Some(event);
                    }
                }
                change = async {
                    match &mut self.changes {
                        Some(changes) => changes.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.stale = true;
                    match change {
                        Ok(change) => {
                            let data = serde_json::to_string(&change).unwrap_or_default();
                            return Some(Event::default().event("session").data(data));
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => self.changes = None,
                    }
                }
                _ = self.recheck.tick() => self.stale = true,
                () = tokio::time::sleep_until(self.sent + COALESCE), if self.stale => {
                    if let Some(event) = self.status_event() {
                        return Some(event);
                    }
                }
            }
        }
    }
}

async fn events(State(app): Shared) -> Response {
    let mut recheck = tokio::time::interval(RECHECK);
    recheck.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let feed = Feed {
        changes: Some(app.options.core.changes()),
        publish: app.publish.subscribe(),
        closing: app.closing.subscribe(),
        app,
        recheck,
        last: String::new(),
        sent: Instant::now(),
        stale: false,
        ended: false,
    };
    let events = stream::unfold(feed, |mut feed| async move {
        let event = feed.next().await?;
        Some((Ok::<_, Infallible>(event), feed))
    });
    let keep_alive = KeepAlive::new().interval(KEEPALIVE).text("keepalive");
    (
        [(header::CACHE_CONTROL, "no-store")],
        Sse::new(events).keep_alive(keep_alive),
    )
        .into_response()
}

async fn dashboard(State(app): Shared) -> Response {
    app.options.core.touch_usage();
    reply(StatusCode::OK, &app.options.core.snapshot(&app.caller()))
}

async fn start(State(app): Shared, bytes: Bytes) -> Response {
    let input: StartInput = body!(bytes);
    answered(app.options.core.start(input, &app.caller()).await)
}

async fn detail(
    State(app): Shared,
    Segment(name): Segment<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let query = query(raw);
    let number = |key: &str| query.get(key).map(|v| v.parse::<u64>()).transpose();
    let (Ok(since), Ok(limit)) = (number("since"), number("limit")) else {
        return failure(
            StatusCode::BAD_REQUEST,
            "bad_input",
            "since and limit must be integers",
        );
    };
    let options = DetailOptions {
        since,
        limit: limit.map(|l| u32::try_from(l).unwrap_or(u32::MAX)),
    };
    answered(app.options.core.detail(&name, options, &app.caller()).await)
}

#[derive(Deserialize)]
struct Message {
    message: String,
    #[serde(default)]
    now: bool,
    #[serde(default)]
    attachments: Vec<AttachmentInput>,
}

async fn send(State(app): Shared, Segment(name): Segment<String>, bytes: Bytes) -> Response {
    let message: Message = body!(bytes);
    let options = SendOptions {
        now: message.now,
        attachments: message.attachments,
    };
    answered(
        app.options
            .core
            .send(&name, &message.message, options, &app.caller())
            .await,
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Given {
    request_id: String,
    answer: String,
}

async fn respond(State(app): Shared, Segment(name): Segment<String>, bytes: Bytes) -> Response {
    let given: Given = body!(bytes);
    answered(
        app.options
            .core
            .respond(&name, &given.request_id, &given.answer, &app.caller())
            .await,
    )
}

#[derive(Deserialize)]
struct Stop {
    mode: StopMode,
}

async fn stop(State(app): Shared, Segment(name): Segment<String>, bytes: Bytes) -> Response {
    let stop: Stop = body!(bytes);
    answered(app.options.core.stop(&name, stop.mode, &app.caller()).await)
}

async fn history(State(app): Shared, RawQuery(raw): RawQuery) -> Response {
    let mut query = query(raw);
    let Ok(limit) = query.get("limit").map(|v| v.parse::<u32>()).transpose() else {
        return failure(
            StatusCode::BAD_REQUEST,
            "bad_input",
            "limit must be an integer",
        );
    };
    if !app.options.core.has_history() {
        return reply(StatusCode::OK, &HistoryResult::default());
    }
    let asked = HistoryQuery {
        query: query.remove("query"),
        session: query.remove("session"),
        limit,
    };
    answered(app.options.core.history(asked, &app.caller()).await)
}

async fn machines(State(app): Shared) -> Response {
    reply(StatusCode::OK, &app.options.links.machines())
}

async fn add_machine(State(app): Shared, bytes: Bytes) -> Response {
    let add: Add = body!(bytes);
    answered(app.options.links.add(add).await)
}

async fn added(State(app): Shared, Segment(id): Segment<String>) -> Response {
    answered(app.options.links.added(&id).await)
}

async fn remove_machine(State(app): Shared, Segment(name): Segment<String>) -> Response {
    let result = app.options.links.remove(&name).await;
    app.publish.send_modify(|n| *n += 1);
    done(result)
}

async fn upstream(State(app): Shared) -> Response {
    reply(StatusCode::OK, &app.options.links.upstream())
}

async fn invite(State(app): Shared) -> Response {
    answered(app.options.links.invite().await)
}

async fn uninvite(State(app): Shared) -> Response {
    done(app.options.links.uninvite().await)
}

#[derive(Deserialize)]
struct Verdict {
    id: String,
    allow: bool,
}

async fn answer(State(app): Shared, bytes: Bytes) -> Response {
    let verdict: Verdict = body!(bytes);
    let result = app.options.links.answer(&verdict.id, verdict.allow).await;
    app.publish.send_modify(|n| *n += 1);
    answered(result)
}

async fn leave(State(app): Shared) -> Response {
    let result = app.options.links.leave().await;
    app.publish.send_modify(|n| *n += 1);
    done(result)
}
