//! The front door and the engine's end of it over real sockets. What needs several real accounts is in `test/door`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::middleware::{Next, from_fn};
use axum::response::IntoResponse;
use axum::routing::any;
use futures_util::StreamExt;
use http::header::HeaderMap;
use http::{Method, StatusCode};
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::accept::DoorListener;
use super::config::own_uid;
use super::people::{People, Person};
use super::room::Room;
use super::sign_in::SignIn;
use super::{EMAIL_HEADER, proxy, wire};
use crate::api::Caller;
use crate::config::DoorSocket;
use crate::db::Db;

/// Connections nobody signed in on, and those of one person: small, so that a test can use them up.
const WAITING: usize = 8;
const EACH: usize = 4;
const SOON: Duration = Duration::from_secs(10);

/// `token-alex` is Alex's token, and so on for any name.
struct Tokens;

impl SignIn for Tokens {
    fn protect(&self, router: Router) -> Router {
        router.layer(from_fn(|mut request: Request, next: Next| async move {
            let token = request.headers().get("authorization");
            let name = token.and_then(|t| t.to_str().ok()?.strip_prefix("Bearer token-"));
            let Some(name) = name.filter(|name| *name != "wrong") else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            let caller = Caller {
                email: Some(format!("{name}@example.com")),
                program: None,
            };
            request.extensions_mut().insert(caller);
            next.run(request).await
        }))
    }
    fn routes(&self) -> Router {
        let token = |request: Request| async {
            let _ = request.into_body().collect().await;
            "signing in"
        };
        Router::new().route("/token", any(token))
    }
    fn end(&self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

struct Computer {
    dir: TempDir,
    people: Arc<People>,
    stop: CancellationToken,
}

impl Drop for Computer {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Computer {
    /// A front door for Alex and Sam. All accounts are the one the test runs in.
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let people = Arc::new(People::new(Db::in_memory().unwrap()).unwrap());
        let computer = Self {
            people,
            stop: CancellationToken::new(),
            dir,
        };
        computer.list(&["alex", "sam"]);
        let app = proxy::router(
            computer.people.clone(),
            &Tokens,
            "https://switchboard.example.com",
        )
        .unwrap();
        let listener = wire::OpenSocket::bind(&computer.door()).unwrap();
        let stop = computer.stop.clone();
        tokio::spawn(async move {
            let accept = || async {
                let stream: wire::Stream = Box::new(listener.accept().await?);
                Ok(Some((stream, app.clone())))
            };
            wire::serve(accept, Room::new(WAITING, EACH), stop).await;
        });
        computer
    }

    fn person(&self, name: &str, uid: u32) -> Person {
        Person {
            email: format!("{name}@example.com"),
            account: name.into(),
            uid: Some(uid),
            socket: self.socket(name),
        }
    }

    fn list(&self, names: &[&str]) {
        let list = names.iter().map(|n| self.person(n, own_uid())).collect();
        self.people.replace(list, &Tokens).unwrap();
    }

    fn door(&self) -> PathBuf {
        self.dir.path().join("door.sock")
    }

    fn socket(&self, name: &str) -> PathBuf {
        self.dir.path().join(format!("{name}.sock"))
    }

    fn engine(&self, name: &str, app: Router) -> CancellationToken {
        let me = super::config::account_of(own_uid());
        let listener = DoorListener::bind(&DoorSocket {
            socket: self.socket(name),
            user: me,
        })
        .unwrap();
        let stop = self.stop.child_token();
        tokio::spawn(listener.serve(app, stop.clone()));
        stop
    }

    async fn ask(&self, request: Request) -> http::Response<Incoming> {
        send(&self.door(), request).await
    }
}

async fn send(socket: &Path, request: Request) -> http::Response<Incoming> {
    let stream = UnixStream::connect(socket).await.unwrap();
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(connection);
    let answer = timeout(SOON, sender.send_request(request)).await;
    answer.expect("an answer in time").unwrap()
}

fn request(who: &str, method: Method, path: &str, body: impl Into<Body>) -> Request {
    Request::builder()
        .method(method)
        .uri(path)
        .header("host", "elsewhere.example.com")
        .header("authorization", format!("Bearer token-{who}"))
        .body(body.into())
        .unwrap()
}

fn get_as(who: &str, path: &str) -> Request {
    request(who, Method::GET, path, Body::empty())
}

async fn text(answer: http::Response<Incoming>) -> String {
    let body = timeout(SOON, answer.into_body().collect()).await.unwrap();
    String::from_utf8(body.unwrap().to_bytes().to_vec()).unwrap()
}

async fn chunk(body: &mut Incoming) -> Option<Result<Bytes, hyper::Error>> {
    let frame = timeout(SOON, body.frame())
        .await
        .expect("a chunk in time")?;
    Some(frame.map(|f| f.into_data().unwrap()))
}

/// Answers with who asked, and keeps the headers it saw.
fn telling(name: &'static str) -> (Router, Arc<Mutex<Vec<HeaderMap>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let keep = seen.clone();
    let tell = move |request: Request| {
        let caller = request.extensions().get::<Caller>().unwrap().clone();
        assert!(caller.program.is_none());
        keep.lock().unwrap().push(request.headers().clone());
        let uri = request.uri().to_string();
        async move { format!("{name}: {} {uri}", caller.email.unwrap_or_default()) }
    };
    (Router::new().fallback(any(tell)), seen)
}

/// Sends `first` and then nothing, until the sender is dropped.
fn streaming() -> (
    Router,
    mpsc::UnboundedReceiver<mpsc::UnboundedSender<Bytes>>,
) {
    let (opened, streams) = mpsc::unbounded_channel();
    let open = move || {
        let (tx, mut rx) = mpsc::unbounded_channel::<Bytes>();
        tx.send("first".into()).unwrap();
        opened.send(tx).unwrap();
        let body = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
        async move { Body::from_stream(body.map(Ok::<_, std::convert::Infallible>)) }
    };
    (Router::new().fallback(any(open)), streams)
}

#[tokio::test]
async fn each_person_reaches_their_own_engine() {
    let computer = Computer::new().await;
    let (alex, _) = telling("alex's");
    let (sam, _) = telling("sam's");
    computer.engine("alex", alex);
    computer.engine("sam", sam);
    let answer = computer
        .ask(get_as("alex", "/dashboard/api/state?tools=0"))
        .await;
    assert_eq!(
        text(answer).await,
        "alex's: alex@example.com /dashboard/api/state?tools=0"
    );
    let answer = computer
        .ask(request("SAM", Method::POST, "/mcp", "{}"))
        .await;
    assert_eq!(text(answer).await, "sam's: sam@example.com /mcp");
    assert_eq!(
        text(computer.ask(get_as("x", "/token")).await).await,
        "signing in"
    );
    let other = computer.ask(get_as("alex", "/dashboardx")).await;
    assert_eq!(other.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_engine_sees_no_secrets_and_no_forged_sender() {
    let computer = Computer::new().await;
    let (alex, seen) = telling("alex's");
    computer.engine("alex", alex);
    let mut forged = get_as("alex", "/mcp");
    for (name, value) in [
        ("x-switchboard-email", "sam@example.com"),
        ("X-Switchboard-Email", "sam@example.com"),
        ("x-switchboard-other", "1"),
        ("cookie", "CF_Authorization=secret"),
        ("cf-access-jwt-assertion", "secret"),
        ("cf-access-client-secret", "secret"),
        ("connection", "close, x-switchboard-email, x-named"),
        ("x-named", "1"),
        ("upgrade", "websocket"),
        ("te", "trailers"),
        ("proxy-authorization", "secret"),
        ("mcp-protocol-version", "2025-11-25"),
        ("origin", "https://switchboard.example.com"),
    ] {
        forged.headers_mut().append(
            http::HeaderName::try_from(name).unwrap(),
            value.parse().unwrap(),
        );
    }
    let answer = computer.ask(forged).await;
    assert_eq!(text(answer).await, "alex's: alex@example.com /mcp");

    let seen = seen.lock().unwrap();
    let mut names: Vec<_> = seen[0].keys().map(|n| n.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["host", "mcp-protocol-version", "origin"]);
    assert_eq!(seen[0]["host"], "switchboard.example.com");
}

#[tokio::test]
async fn trailers_do_not_reach_the_engine() {
    let computer = Computer::new().await;
    let trailers = Arc::new(Mutex::new(None));
    let keep = trailers.clone();
    let app = Router::new().fallback(any(move |request: Request| async move {
        let body = request.into_body().collect().await.unwrap();
        *keep.lock().unwrap() = Some(body.trailers().cloned());
        body.to_bytes()
    }));
    computer.engine("alex", app);
    let mut raw = UnixStream::connect(computer.door()).await.unwrap();
    raw.write_all(
        b"POST /mcp HTTP/1.1\r\nhost: x\r\nauthorization: Bearer token-alex\r\ntrailer: x-switchboard-email\r\n\
          transfer-encoding: chunked\r\nconnection: close\r\n\r\n2\r\nhi\r\n0\r\nx-switchboard-email: sam@example.com\r\n\r\n",
    )
    .await
    .unwrap();
    let mut answer = String::new();
    timeout(SOON, raw.read_to_string(&mut answer))
        .await
        .unwrap()
        .unwrap();
    assert!(
        answer.starts_with("HTTP/1.1 200") && answer.contains("hi"),
        "{answer}"
    );
    assert_eq!(*trailers.lock().unwrap(), Some(None));
}

#[tokio::test]
async fn someone_who_is_signed_in_but_not_listed_is_refused_like_a_wrong_login() {
    let computer = Computer::new().await;
    let mut wrong = get_as("alex", "/mcp");
    wrong
        .headers_mut()
        .insert("authorization", "Bearer wrong".parse().unwrap());
    let mut answers = Vec::new();
    for request in [wrong, get_as("kim", "/mcp")] {
        let answer = computer.ask(request).await;
        let mut headers = answer.headers().clone();
        headers.remove("date");
        answers.push((answer.status(), headers, text(answer).await));
    }
    assert_eq!(answers[0].0, StatusCode::UNAUTHORIZED);
    assert_eq!(answers[0], answers[1]);
}

#[tokio::test]
async fn what_an_engine_says_reaches_no_further_than_its_answer() {
    let computer = Computer::new().await;
    let app = Router::new().fallback(any(|| async {
        let headers = [
            ("set-cookie", "a=b"),
            ("clear-site-data", "\"*\""),
            ("alt-svc", "h3=\":1\""),
            ("service-worker-allowed", "/"),
            ("cache-control", "public, max-age=9999"),
            ("cdn-cache-control", "public"),
            ("access-control-allow-origin", "*"),
            ("content-type", "text/javascript"),
            ("content-security-policy", "default-src 'none'"),
        ];
        (headers, "x")
    }));
    computer.engine("alex", app);
    let answer = computer.ask(get_as("alex", "/dashboard/x.js")).await;
    let mut names: Vec<_> = answer.headers().keys().map(|n| n.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "cache-control",
            "content-length",
            "content-security-policy",
            "content-type",
            "date"
        ]
    );
    assert_eq!(answer.headers()["cache-control"], "no-store");

    let mut worker = get_as("alex", "/dashboard/x.js");
    worker
        .headers_mut()
        .insert("service-worker", "script".parse().unwrap());
    assert_eq!(computer.ask(worker).await.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn both_directions_stream() {
    let computer = Computer::new().await;
    let echo = Router::new().fallback(any(|request: Request| async { request.into_body() }));
    computer.engine("alex", echo);
    let (up, mut chunks) = mpsc::unbounded_channel::<Bytes>();
    let body = futures_util::stream::poll_fn(move |cx| chunks.poll_recv(cx));
    let body = Body::from_stream(body.map(Ok::<_, std::convert::Infallible>));
    up.send("one".into()).unwrap();
    let answer = computer
        .ask(request("alex", Method::POST, "/mcp", body))
        .await;
    let mut down = answer.into_body();
    assert_eq!(chunk(&mut down).await.unwrap().unwrap(), "one");
    up.send("two".into()).unwrap();
    assert_eq!(chunk(&mut down).await.unwrap().unwrap(), "two");
    drop(up);
    assert!(chunk(&mut down).await.is_none());
}

#[tokio::test]
async fn removing_someone_ends_their_open_stream_and_nobody_elses() {
    let computer = Computer::new().await;
    let (app, mut streams) = streaming();
    computer.engine("alex", app.clone());
    computer.engine("sam", app);
    let mut alex = computer.ask(get_as("alex", "/mcp")).await.into_body();
    let alexs = streams.recv().await.unwrap();
    let mut sam = computer.ask(get_as("sam", "/mcp")).await.into_body();
    let sams = streams.recv().await.unwrap();
    assert_eq!(chunk(&mut alex).await.unwrap().unwrap(), "first");
    assert_eq!(chunk(&mut sam).await.unwrap().unwrap(), "first");

    computer.list(&["alex"]);
    assert!(
        chunk(&mut sam).await.unwrap().is_err(),
        "cut off, not complete"
    );
    timeout(SOON, sams.closed())
        .await
        .expect("the engine is told");
    assert_eq!(
        computer.ask(get_as("sam", "/mcp")).await.status(),
        StatusCode::UNAUTHORIZED
    );
    alexs.send("second".into()).unwrap();
    assert_eq!(chunk(&mut alex).await.unwrap().unwrap(), "second");
}

#[tokio::test]
async fn removing_someone_works_when_their_client_stopped_reading() {
    let computer = Computer::new().await;
    let sent = Arc::new(AtomicUsize::new(0));
    let count = sent.clone();
    let endless = Router::new().fallback(any(move || async move {
        let block = Bytes::from(vec![b'x'; 64 * 1024]);
        let blocks = futures_util::stream::repeat_with(move || {
            count.fetch_add(1, Ordering::Relaxed);
            Ok::<_, std::convert::Infallible>(block.clone())
        });
        Body::from_stream(blocks)
    }));
    computer.engine("alex", endless);
    let mut client = UnixStream::connect(computer.door()).await.unwrap();
    client
        .write_all(b"GET /mcp HTTP/1.1\r\nhost: x\r\nauthorization: Bearer token-alex\r\n\r\n")
        .await
        .unwrap();
    client.read_u8().await.unwrap();
    // Until everything between the engine and the client is full.
    let mut before = 0;
    while before != sent.load(Ordering::Relaxed) || before == 0 {
        before = sent.load(Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    computer.list(&["sam"]);
    // It still does not read, so only a closed connection makes writing fail.
    let closed = async { while client.write_all(b"x").await.is_ok() {} };
    timeout(SOON, closed).await.expect("the connection ends");
}

#[tokio::test]
async fn an_engine_that_is_not_there_gives_a_plain_sentence() {
    let computer = Computer::new().await;
    let answer = computer
        .ask(request("alex", Method::POST, "/mcp", "{}"))
        .await;
    assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: serde_json::Value = serde_json::from_str(&text(answer).await).unwrap();
    assert_eq!(body["jsonrpc"], "2.0");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not running")
    );

    let answer = computer.ask(get_as("alex", "/dashboard/api/state")).await;
    assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(text(answer).await.starts_with("{\"error\":\"unreachable\""));
    let answer = computer.ask(get_as("alex", "/dashboard")).await;
    assert!(text(answer).await.starts_with("Your switchboard"));
}

#[tokio::test]
async fn a_socket_of_another_account_gets_nothing() {
    let computer = Computer::new().await;
    let (app, seen) = telling("someone else's");
    computer.engine("alex", app);
    let elsewhere = computer.person("alex", own_uid() + 1);
    computer.people.replace(vec![elsewhere], &Tokens).unwrap();
    let answer = computer.ask(get_as("alex", "/mcp")).await;
    assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(!text(answer).await.contains("account"));
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_engine_that_dies_halfway_is_not_a_complete_answer() {
    let computer = Computer::new().await;
    let listener = tokio::net::UnixListener::bind(computer.socket("alex")).unwrap();
    tokio::spawn(async move {
        for answer in [
            "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n2\r\nhi\r\n",
            "what?",
        ] {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut some = [0; 1024];
            let _ = stream.read(&mut some).await;
            stream.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    let mut body = computer.ask(get_as("alex", "/mcp")).await.into_body();
    assert_eq!(chunk(&mut body).await.unwrap().unwrap(), "hi");
    assert!(chunk(&mut body).await.unwrap().is_err());
    assert_eq!(
        computer.ask(get_as("alex", "/mcp")).await.status(),
        StatusCode::BAD_GATEWAY
    );
}

#[tokio::test]
async fn one_person_cannot_use_up_the_door_for_another() {
    let computer = Computer::new().await;
    let (app, mut streams) = streaming();
    computer.engine("alex", app.clone());
    computer.engine("sam", app);
    let mut open = Vec::new();
    let mut engine = Vec::new();
    for _ in 0..EACH {
        open.push(computer.ask(get_as("alex", "/mcp")).await);
        engine.push(streams.recv().await.unwrap());
    }
    let full = computer.ask(get_as("alex", "/mcp")).await;
    assert_eq!(full.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        computer.ask(get_as("sam", "/mcp")).await.status(),
        StatusCode::OK
    );

    // A client that went away gives its place back, and its engine hears about it.
    drop(open.pop());
    timeout(SOON, engine.pop().unwrap().closed()).await.unwrap();
    timeout(SOON, async {
        while computer.ask(get_as("alex", "/mcp")).await.status() != StatusCode::OK {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

/// Sends a request and never reads what comes back.
async fn ask_and_leave(computer: &Computer, request: &str) -> UnixStream {
    let mut client = UnixStream::connect(computer.door()).await.unwrap();
    client.write_all(request.as_bytes()).await.unwrap();
    client
}

/// Waits until at most `most` of these are still connected. They do not read, so only writing tells.
async fn until_open(clients: &mut Vec<UnixStream>, most: usize) {
    let fewer = async {
        while clients.len() > most {
            clients.retain(|c| !matches!(c.try_write(b"\r\n"), Err(e) if e.kind() != std::io::ErrorKind::WouldBlock));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let done = timeout(SOON, fewer).await;
    assert!(done.is_ok(), "{} are still open", clients.len());
}

#[tokio::test]
async fn a_person_whose_clients_never_read_keeps_only_their_own_connections() {
    let computer = Computer::new().await;
    let sized = |request: Request| async move {
        let size = request.uri().query().unwrap().parse().unwrap();
        vec![b'x'; size]
    };
    computer.engine("alex", Router::new().fallback(any(sized)));
    let (sam, _) = telling("sam's");
    computer.engine("sam", sam);
    for size in [200, 16_000, 30_000, 60_000, 120_000] {
        let ask = format!(
            "GET /mcp?{size} HTTP/1.1\r\nhost: x\r\nauthorization: Bearer token-alex\r\n\r\n"
        );
        let mut clients = Vec::new();
        for _ in 0..5 * EACH {
            clients.push(ask_and_leave(&computer, &ask).await);
        }
        until_open(&mut clients, EACH).await;
        assert_eq!(
            computer.ask(get_as("sam", "/mcp")).await.status(),
            StatusCode::OK
        );
    }
}

#[tokio::test]
async fn strangers_who_hold_on_make_room_for_everyone_else() {
    let computer = Computer::new().await;
    let (app, mut streams) = streaming();
    computer.engine("alex", app);
    let mut alex = computer.ask(get_as("alex", "/mcp")).await.into_body();
    let engine = streams.recv().await.unwrap();
    assert_eq!(chunk(&mut alex).await.unwrap().unwrap(), "first");

    for slow in [
        "",
        "GET /mcp HTTP/1.1\r\nhost: ",
        "POST /token HTTP/1.1\r\nhost: x\r\ncontent-length: 100\r\n\r\nx",
        "GET /mcp HTTP/1.1\r\nhost: x\r\n\r\n",
    ] {
        let mut clients = Vec::new();
        for _ in 0..5 * WAITING {
            clients.push(ask_and_leave(&computer, slow).await);
        }
        let answer = computer.ask(get_as("alex", "/token")).await;
        assert_eq!(text(answer).await, "signing in");
        let more = computer.ask(get_as("alex", "/mcp")).await;
        assert_eq!(more.status(), StatusCode::OK);
        until_open(&mut clients, WAITING).await;
    }
    engine.send("second".into()).unwrap();
    assert_eq!(chunk(&mut alex).await.unwrap().unwrap(), "second");
}

#[tokio::test]
async fn the_engine_needs_exactly_one_sender_from_the_door() {
    let computer = Computer::new().await;
    let (app, seen) = telling("alex's");
    computer.engine("alex", app);
    let socket = computer.socket("alex");
    let ask = |emails: &'static [&'static str]| {
        let mut request = Request::new(Body::empty());
        for email in emails {
            request
                .headers_mut()
                .append(EMAIL_HEADER, email.parse().unwrap());
        }
        send(&socket, request)
    };
    for bad in [
        &[][..],
        &["alex@example.com", "sam@example.com"],
        &["alex"],
        &[""],
    ] {
        assert_eq!(ask(bad).await.status(), StatusCode::BAD_REQUEST, "{bad:?}");
    }
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(
        text(ask(&["alex@example.com"]).await).await,
        "alex's: alex@example.com /"
    );
}

#[tokio::test]
async fn a_leftover_socket_is_replaced_and_a_live_one_is_not() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("engine.sock");
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
    assert!(path.exists());

    let live = wire::OpenSocket::bind(&path).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o666
    );
    let second = wire::OpenSocket::bind(&path).err().unwrap().to_string();
    assert!(second.contains("already listens"), "{second}");
    UnixStream::connect(&path).await.unwrap();
    drop(live);
    assert!(!path.exists());

    std::fs::write(&path, "mine").unwrap();
    let why = wire::OpenSocket::bind(&path).err().unwrap().to_string();
    assert!(why.contains("not a socket"), "{why}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");

    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(wire::OpenSocket::bind(&dir.path().join("other.sock")).is_err());
}

/// Serves `app` on one connection until it ends.
async fn serve_one(server: tokio::io::DuplexStream, app: Router, stop: CancellationToken) {
    let server = Mutex::new(Some(server));
    let accept = || {
        let next = server.lock().unwrap().take();
        let app = app.clone();
        async move {
            match next {
                Some(stream) => Ok(Some((Box::new(stream) as wire::Stream, app))),
                None => std::future::pending().await,
            }
        }
    };
    wire::serve(accept, Room::new(1, 1), stop).await;
}

#[tokio::test(start_paused = true)]
async fn a_client_that_never_finishes_its_headers_is_dropped() {
    let (mut client, server) = tokio::io::duplex(1024);
    let stop = CancellationToken::new();
    let talk = async {
        client
            .write_all(b"GET /mcp HTTP/1.1\r\nhost: ")
            .await
            .unwrap();
        let mut rest = Vec::new();
        client.read_to_end(&mut rest).await.unwrap();
        stop.cancel();
    };
    tokio::join!(serve_one(server, Router::new(), stop.clone()), talk);
}

#[tokio::test(start_paused = true)]
async fn a_client_that_does_not_take_its_answer_is_dropped() {
    let (mut client, server) = tokio::io::duplex(1024);
    let app = Router::new().fallback(any(|| async { vec![b'x'; 16_000] }));
    let stop = CancellationToken::new();
    let talk = async {
        client
            .write_all(b"GET / HTTP/1.1\r\nhost: x\r\n\r\n")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(90)).await;
        let mut rest = Vec::new();
        client.read_to_end(&mut rest).await.unwrap();
        assert!(rest.len() <= 1024, "{}", rest.len());
        stop.cancel();
    };
    tokio::join!(serve_one(server, app, stop.clone()), talk);
}
