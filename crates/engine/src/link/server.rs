//! The machine's side: it waits for its main switchboard, and listens only while there is one or a code is open.
//! Anyone on the network can connect then, so all they get before a key is known is a short, small, single request.

use std::collections::{HashSet, VecDeque};
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode, header};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

use super::events::{Event, Events, KEPT};
use super::keys::{KeyHash, Keys};
use super::pair::{Denied, PairTimes, Pairing};
use super::slots::{Room, Slots};
use super::store::{self, Peer, Role};
use super::wire::{
    Address, BODY_LIMIT, CodeBody, DEFAULT_PORT, Decision, ErrorBody, FOR_HEADER, Hello, List,
    ModelBody, NOT_OPEN, NOT_PAIRED, OTHERS_LIMIT, PAIR_LIMIT, PREFIX, PROTOCOL, PairProof,
    PairState, RespondBody, SLOW_DOWN, SendBody, StopBody, UsageAnswer, WRONG_CODE, Who, code_name,
    machine_name, plain_text, unsegment,
};
use super::{ControlRequest, Invitation, Sibling, Upstream, UpstreamState, tls};
use crate::api::{
    AccountError, AccountErrorCode, Accounts, Caller, Core, DetailOptions, Error, ErrorCode,
    Program, SendOptions, StartInput, WaitOptions,
};
use crate::config::LinkConfig;
use crate::db::Db;
use crate::net;
use crate::types::HistoryQuery;

#[derive(Debug, Clone)]
pub struct Limits {
    pub handshake: Duration,
    pub headers: Duration,
    pub body: Duration,
    /// How long a connection of someone unknown may last, whatever it does.
    pub stranger: Duration,
    /// The same for the main one, except for its event stream.
    pub request: Duration,
    /// How long `pair/<id>` waits for a decision.
    pub poll: Duration,
    pub ping: Duration,
    /// Connections at once; the oldest unknown one makes room for a new one.
    pub room: Room,
    /// Before trying again to listen on a port that was taken.
    pub listen_again: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            handshake: Duration::from_secs(5),
            headers: Duration::from_secs(5),
            body: Duration::from_secs(60),
            stranger: Duration::from_secs(30),
            request: Duration::from_secs(15 * 60),
            poll: Duration::from_secs(20),
            ping: Duration::from_secs(15),
            room: Room {
                strangers: 64,
                per_address: 16,
                main: 64,
            },
            listen_again: Duration::from_secs(10),
        }
    }
}

const MAX_WAIT_MS: u64 = 5 * 60 * 1000;
const FAREWELL: Duration = Duration::from_secs(1);

pub struct ServerOptions {
    pub config: LinkConfig,
    pub keys: Arc<Keys>,
    pub db: Db,
    pub core: Arc<dyn Core>,
    pub accounts: Arc<dyn Accounts>,
    pub limits: Limits,
    pub times: PairTimes,
}

struct State {
    upstream: Option<Peer>,
    /// The other machines of the main one, as it said on the connection that is open now.
    others: Option<Vec<Sibling>>,
    pairing: Pairing,
    slots: Slots,
    listening: Option<SocketAddr>,
}

impl State {
    fn controls(&self, key: KeyHash) -> bool {
        self.upstream.as_ref().is_some_and(|u| u.key == key)
    }
}

struct Listener {
    /// What it shows, which changes when this switchboard makes a new one.
    key: KeyHash,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

pub struct Server {
    o: ServerOptions,
    state: Mutex<State>,
    /// Bumped when pairing or the upstream changes.
    changed: watch::Sender<u64>,
    events: Events,
    listener: tokio::sync::Mutex<Option<Listener>>,
    cancel: CancellationToken,
}

impl Server {
    pub fn new(o: ServerOptions) -> anyhow::Result<Arc<Self>> {
        let upstream = store::list(&o.db, Role::Upstream)?.into_iter().next();
        let home = upstream.as_ref().and_then(|u| u.address.parse().ok());
        Ok(Arc::new(Self {
            state: Mutex::new(State {
                upstream,
                others: None,
                pairing: Pairing::new(o.times),
                slots: Slots::new(o.limits.room, home),
                listening: None,
            }),
            changed: watch::Sender::new(0),
            events: Events::new(KEPT),
            listener: tokio::sync::Mutex::new(None),
            cancel: CancellationToken::new(),
            o,
        }))
    }

    /// From now on it listens whenever this machine has a main switchboard or a code is open.
    pub fn open(self: &Arc<Self>) {
        tokio::spawn(self.clone().housekeeping());
        tokio::spawn(self.clone().follow(self.o.core.changes()));
    }

    pub async fn shutdown(&self) {
        self.cancel.cancel();
        self.stop_listening(&mut *self.listener.lock().await).await;
        self.lock().slots.end_all();
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n += 1);
    }

    async fn follow(self: Arc<Self>, mut changes: broadcast::Receiver<crate::api::SessionChange>) {
        loop {
            let change = tokio::select! {
                () = self.cancel.cancelled() => return,
                change = changes.recv() => change,
            };
            match change {
                Ok(change) => self.events.push(change),
                Err(RecvError::Lagged(_)) => self.events.gap(),
                Err(RecvError::Closed) => return,
            }
        }
    }

    async fn housekeeping(self: Arc<Self>) {
        let mut changed = self.changed.subscribe();
        let mut complained = false;
        loop {
            let listening = self.settle().await;
            if let Err(e) = &listening
                && !complained
            {
                tracing::warn!("cannot listen for the main switchboard: {e}");
            }
            complained = listening.is_err();
            let mut next = self.lock().pairing.next();
            if listening.is_err() {
                next = Some(next.map_or(self.o.limits.listen_again, |n| {
                    n.min(self.o.limits.listen_again)
                }));
            }
            tokio::select! {
                () = self.cancel.cancelled() => return,
                _ = changed.changed() => {}
                () = async {
                    match next {
                        Some(next) => sleep(next + Duration::from_millis(1)).await,
                        None => std::future::pending().await,
                    }
                } => {}
            }
            if self.lock().pairing.expire() {
                self.bump();
            }
        }
    }

    /// Listens exactly while there is someone to listen for.
    async fn settle(self: &Arc<Self>) -> anyhow::Result<()> {
        let mut listener = self.listener.lock().await;
        let wanted = {
            let state = self.lock();
            !self.cancel.is_cancelled() && (state.upstream.is_some() || state.pairing.active())
        };
        if !wanted {
            self.stop_listening(&mut listener).await;
            return Ok(());
        }
        let identity = self.o.keys.get()?;
        if listener.as_ref().is_some_and(|l| l.key != identity.hash()) {
            self.stop_listening(&mut listener).await;
        }
        if listener.is_none() {
            let acceptor = TlsAcceptor::from(tls::server(&identity)?);
            let socket = TcpListener::bind(self.o.config.listen)
                .await
                .map_err(|e| anyhow::anyhow!("{}: {e}", self.o.config.listen))?;
            self.lock().listening = Some(socket.local_addr()?);
            let cancel = self.cancel.child_token();
            let task = tokio::spawn(self.clone().accept(socket, acceptor, cancel.clone()));
            *listener = Some(Listener {
                key: identity.hash(),
                cancel,
                task,
            });
        }
        Ok(())
    }

    async fn stop_listening(&self, listener: &mut Option<Listener>) {
        if let Some(Listener { cancel, task, .. }) = listener.take() {
            cancel.cancel();
            let _ = task.await;
            self.lock().listening = None;
        }
    }

    async fn accept(
        self: Arc<Self>,
        socket: TcpListener,
        acceptor: TlsAcceptor,
        cancel: CancellationToken,
    ) {
        loop {
            let accepted = tokio::select! {
                () = cancel.cancelled() => return,
                accepted = socket.accept() => accepted,
            };
            match accepted {
                Ok((tcp, from)) => {
                    let connection = self.admit(from.ip());
                    tokio::spawn(connection.serve(tcp, acceptor.clone()));
                }
                // Out of file descriptors, most likely: give others time to finish.
                Err(_) => sleep(Duration::from_millis(200)).await,
            }
        }
    }

    fn admit(self: &Arc<Self>, from: IpAddr) -> Connection {
        let from = from.to_canonical();
        // Asking for the own addresses is only worth it where the answer matters.
        let near = from.is_ipv6() && net::own_addresses().is_ok_and(|own| net::is_near(from, &own));
        let (id, cancel) = self.lock().slots.admit(from, near);
        Connection {
            server: self.clone(),
            id,
            from,
            cancel,
        }
    }

    // ---- what a person here does ---------------------------------------------------------------------------

    pub fn view(&self) -> UpstreamState {
        let address = self.address();
        let state = self.lock();
        UpstreamState {
            upstream: state.upstream.as_ref().map(|u| Upstream {
                name: u.name.clone(),
                owner: u.owner.clone(),
                account: u.account.clone().unwrap_or_default(),
                since: u.added_at.clone(),
                connected: state.slots.has_stream(u.key),
                others: state
                    .others
                    .clone()
                    .filter(|_| state.slots.has_stream(u.key)),
            }),
            invitation: state.pairing.invitation().map(|(code, until)| Invitation {
                address,
                code: code.to_string(),
                expires_at: crate::time::iso(until),
            }),
            request: state.pairing.waiting().map(|r| ControlRequest {
                id: r.id,
                name: r.who.name,
                owner: r.who.owner,
                account: r.who.account,
                from: r.from,
            }),
        }
    }

    fn address(&self) -> String {
        let listen = self.lock().listening.unwrap_or(self.o.config.listen);
        address_to_show(self.o.config.address.as_deref(), listen)
    }

    pub async fn invite(self: &Arc<Self>) -> Result<Invitation, Error> {
        if machine_name(&self.o.config.name).is_none() {
            return Err(Error::new(
                ErrorCode::BadInput,
                "This machine needs a name with only letters, digits, - and _: set name under [link] in the config.",
            ));
        }
        {
            let mut state = self.lock();
            if let Some(upstream) = &state.upstream {
                return Err(Error::new(
                    ErrorCode::Busy,
                    format!(
                        "{} already controls this machine. Remove it here first.",
                        upstream.name
                    ),
                ));
            }
            state.pairing.open().map_err(internal)?;
        }
        self.bump();
        if let Err(e) = self.settle().await {
            self.lock().pairing.close();
            self.bump();
            return Err(Error::new(
                ErrorCode::BadInput,
                format!("This machine cannot listen for a main switchboard: {e}"),
            ));
        }
        self.view().invitation.ok_or_else(|| {
            Error::new(
                ErrorCode::Busy,
                "Another code was made just now; try again.",
            )
        })
    }

    pub async fn uninvite(self: &Arc<Self>) -> Result<(), Error> {
        self.lock().pairing.close();
        self.bump();
        self.settle().await.map_err(internal)
    }

    pub async fn answer(self: &Arc<Self>, id: &str, allow: bool) -> Result<UpstreamState, Error> {
        {
            let mut state = self.lock();
            state.pairing.expire();
            let asking = state.pairing.waiting().filter(|r| r.id == id);
            let Some(asking) = asking else {
                return Err(Error::new(
                    ErrorCode::NotFound,
                    "That request is no longer waiting. Make a new code and try again.",
                ));
            };
            if allow {
                let peer = Peer {
                    name: asking.who.name,
                    address: asking.from,
                    key: asking.key,
                    owner: asking.who.owner,
                    account: Some(asking.who.account),
                    added_at: crate::time::now(),
                };
                store::add(&self.o.db, Role::Upstream, &peer).map_err(internal)?;
                state.upstream = Some(peer);
            }
            state.pairing.decide(id, allow);
        }
        self.bump();
        Ok(self.view())
    }

    /// Ends all access of the main one now. `except` is the connection it asked on, which still gets its answer.
    pub async fn leave(self: &Arc<Self>, except: Option<u64>) -> Result<(), Error> {
        let stored = {
            let mut state = self.lock();
            let Some(upstream) = state.upstream.take() else {
                return Err(Error::new(
                    ErrorCode::NotFound,
                    "No other switchboard controls this machine.",
                ));
            };
            state.others = None;
            state.pairing.forget();
            self.events.removed();
            let streams = state.slots.end(upstream.key, except);
            tokio::spawn(async move {
                sleep(FAREWELL).await;
                streams.iter().for_each(CancellationToken::cancel);
            });
            store::remove(&self.o.db, Role::Upstream, upstream.key)
        };
        self.renew_key();
        self.bump();
        stored.map_err(|e| {
            Error::new(
                ErrorCode::BadInput,
                format!("It is out for now, but that could not be saved and it would be back after a restart: {e}"),
            )
        })
    }
}

impl Server {
    /// Takes the main one's list of its other machines. None may pass for this machine, for the main one or for
    /// another in the list.
    fn learn(&self, key: KeyHash, mut others: Vec<Sibling>) -> Result<(), Failure> {
        let mut state = self.lock();
        let Some(main) = state.upstream.as_ref().filter(|u| u.key == key) else {
            return Err(Failure::NotPaired);
        };
        let taken = [&self.o.config.name, &main.name].map(|name| name.to_ascii_lowercase());
        let mut taken = HashSet::from(taken);
        others.retain(|s| taken.insert(s.name.to_ascii_lowercase()));
        state.others = Some(others);
        Ok(())
    }

    /// Whoever controlled this machine could read its key. Machines below know this one by it, so with any of
    /// those it has to stay.
    fn renew_key(&self) {
        let alone = || store::list(&self.o.db, Role::Machine).is_ok_and(|below| below.is_empty());
        if let Err(e) = self.o.keys.renew_if(alone) {
            tracing::warn!("this switchboard keeps its old link key: {e:#}");
        }
    }
}

/// Where a main one finds this machine. Nobody gets by its host name to one that listens only on loopback.
fn address_to_show(configured: Option<&str>, listen: SocketAddr) -> String {
    let text = match configured {
        Some(address) => address.to_owned(),
        None if net::is_loopback(listen.ip()) => return listen.to_string(),
        None => own_host_name(),
    };
    match Address::parse(&text) {
        Some(address) if address.port == DEFAULT_PORT && !text.ends_with(":8788") => Address {
            port: listen.port(),
            ..address
        }
        .to_string(),
        _ => text,
    }
}

fn own_host_name() -> String {
    let uname = rustix::system::uname();
    let full = uname.nodename().to_string_lossy();
    if cfg!(target_os = "macos") {
        let short = full.split('.').next().unwrap_or_default();
        return format!("{short}.local");
    }
    full.into_owned()
}

fn internal(error: impl std::fmt::Display) -> Error {
    tracing::error!("link: {error}");
    Error::new(ErrorCode::BadInput, format!("That did not work: {error}"))
}

// ---- one connection ----------------------------------------------------------------------------------------

type Body = UnsyncBoxBody<Bytes, Infallible>;

struct Connection {
    server: Arc<Server>,
    id: u64,
    from: IpAddr,
    cancel: CancellationToken,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.server.lock().slots.close(self.id);
    }
}

impl Connection {
    async fn serve(self, tcp: TcpStream, acceptor: TlsAcceptor) {
        let connection = Arc::new(self);
        let cancel = connection.cancel.clone();
        tokio::select! {
            () = cancel.cancelled() => {}
            () = connection.talk(tcp, acceptor) => {}
        }
    }

    async fn talk(self: Arc<Self>, tcp: TcpStream, acceptor: TlsAcceptor) {
        let limits = &self.server.o.limits;
        let _ = tcp.set_nodelay(true);
        let Ok(Ok(stream)) = timeout(limits.handshake, acceptor.accept(tcp)).await else {
            return;
        };
        let Some(key) = tls::peer_key(stream.get_ref().1) else {
            return;
        };
        let Some(known) = self.identify(key) else {
            return;
        };
        let progress = Arc::new(Progress::new());
        let service = {
            let (this, progress) = (self.clone(), progress.clone());
            service_fn(move |request| {
                let (this, progress) = (this.clone(), progress.clone());
                async move { Ok::<_, Infallible>(this.handle(key, request, &progress).await) }
            })
        };
        let served = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(limits.headers)
            .max_headers(32)
            .max_buf_size(16 * 1024)
            .keep_alive(false)
            .serve_connection(TokioIo::new(stream), service);
        let life = if known {
            limits.request
        } else {
            limits.stranger
        };
        tokio::select! {
            _ = served => {}
            () = progress.end(life, limits.ping) => {}
        }
    }

    /// Whether it is the main one, or one that proved the code; `None` when the connection has to end.
    fn identify(&self, key: KeyHash) -> Option<bool> {
        let mut state = self.server.lock();
        let known = state.controls(key) || state.pairing.asks(key);
        state.slots.identify(self.id, key, known).then_some(known)
    }

    async fn handle(
        &self,
        key: KeyHash,
        request: Request<Incoming>,
        progress: &Arc<Progress>,
    ) -> Response<Body> {
        let answered = self.route(key, request, progress).await;
        answered.unwrap_or_else(|failure| failure.response())
    }

    async fn route(
        &self,
        key: KeyHash,
        request: Request<Incoming>,
        progress: &Arc<Progress>,
    ) -> Result<Response<Body>, Failure> {
        let (head, body) = request.into_parts();
        let path = head
            .uri
            .path()
            .strip_prefix(PREFIX)
            .and_then(|rest| rest.split('/').map(unsegment).collect::<Option<Vec<_>>>())
            .ok_or(Failure::NoRoute)?;
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        if path[0] == "pair" {
            return self.pair(key, &head.method, &path[1..], body).await;
        }
        if !self.server.lock().controls(key) {
            return Err(Failure::NotPaired);
        }
        let server = &self.server;
        let core = server.o.core.clone();
        let accounts = server.o.accounts.clone();
        let query = Query(head.uri.query().unwrap_or_default());
        let caller = caller(&head, core.as_ref())?;
        let owner = Caller::owner();
        let read = Upload {
            body,
            time: server.o.limits.body,
        };

        match (head.method.as_str(), path.as_slice()) {
            ("GET", ["hello"]) => json(&Hello {
                protocol: PROTOCOL,
                version: crate::VERSION.into(),
                boot: server.events.boot.clone(),
                name: server.o.config.name.clone(),
            }),
            ("GET", ["agents"]) => json(&core.agents(&owner)),
            ("GET", ["workspaces"]) => json(&core.workspaces(&owner)),
            ("GET", ["sessions"]) => json(&core.dashboard_sessions()),
            ("GET", ["usage"]) => json(&UsageAnswer {
                usage: core.usage(),
                hint: core.usage_hint(&owner),
            }),
            ("GET", ["accounts"]) => json(&accounts.accounts()),
            ("GET", ["accounts", id]) => json(&accounts.status(id).await?),
            ("GET", ["events"]) => {
                let last = head.headers.get("last-event-id");
                self.stream(key, last.map(|v| v.to_str().unwrap_or("?")), progress)
            }
            ("GET", ["sessions", session, "wait"]) => {
                let options = WaitOptions {
                    cursor: query.number("cursor"),
                    max_wait_ms: query.number("max_wait_ms").map(|ms| ms.min(MAX_WAIT_MS)),
                };
                json(&core.wait(session, options, &caller).await?)
            }
            ("GET", ["sessions", session, "detail"]) => {
                let options = DetailOptions {
                    since: query.number("since"),
                    limit: query.number("limit").and_then(|n| n.try_into().ok()),
                };
                json(&core.detail(session, options, &caller).await?)
            }
            ("POST", ["start"]) => {
                let input: StartInput = read.json().await?;
                if input.prompt.is_empty() {
                    return Err(bad("What should the agent do? The prompt is empty."));
                }
                finish(async move { core.start(input, &caller).await }).await
            }
            ("POST", ["others"]) => {
                let others: List<Sibling> = read.up_to(OTHERS_LIMIT).await?;
                server.learn(key, others.0)?;
                json(&serde_json::json!({}))
            }
            ("POST", ["refresh"]) => finish(async move { core.refresh_all(&caller).await }).await,
            ("POST", ["history"]) => {
                let input: HistoryQuery = read.json().await?;
                json(&core.history(input, &caller).await?)
            }
            ("POST", ["sessions", session, action]) => {
                let session = (*session).to_owned();
                match *action {
                    "send" => {
                        let input: SendBody = read.json().await?;
                        if input.message.is_empty() {
                            return Err(bad("There is no message to send."));
                        }
                        let options = SendOptions {
                            now: input.now,
                            attachments: input.attachments,
                        };
                        finish(async move {
                            core.send(&session, &input.message, options, &caller).await
                        })
                        .await
                    }
                    "respond" => {
                        let input: RespondBody = read.json().await?;
                        finish(async move {
                            core.respond(&session, &input.request_id, &input.answer, &caller)
                                .await
                        })
                        .await
                    }
                    "stop" => {
                        let input: StopBody = read.json().await?;
                        finish(async move { core.stop(&session, input.mode, &caller).await }).await
                    }
                    "refresh" => finish(async move { core.refresh(&session, &caller).await }).await,
                    _ => Err(Failure::NoRoute),
                }
            }
            ("POST", ["agents", agent, "model"]) => {
                let input: ModelBody = read.json().await?;
                let agent = (*agent).to_owned();
                finish(async move {
                    core.set_default_model(&agent, input.model.as_deref(), &caller)
                        .await
                })
                .await
            }
            ("POST", ["accounts", id, "login"]) => json(&accounts.start_login(id).await?),
            ("POST", ["accounts", id, "code"]) => {
                let input: CodeBody = read.json().await?;
                json(
                    &accounts
                        .submit_code(id, &input.login_id, &input.code)
                        .await?,
                )
            }
            ("DELETE", ["me"]) => {
                server.leave(Some(self.id)).await?;
                json(&serde_json::json!({}))
            }
            _ => Err(Failure::NoRoute),
        }
    }

    async fn pair(
        &self,
        key: KeyHash,
        method: &Method,
        path: &[&str],
        body: Incoming,
    ) -> Result<Response<Body>, Failure> {
        let server = &self.server;
        let read = Upload {
            body,
            time: server.o.limits.headers,
        };
        match (method.as_str(), path) {
            ("POST", []) => {
                let proof: PairProof = read.small_json().await?;
                let mine = server.o.keys.get().map_err(internal)?.hash();
                let answer = {
                    let mut state = server.lock();
                    let name = &server.o.config.name;
                    state.pairing.prove(mine, name, key, self.from, &proof)
                };
                server.bump();
                json(&answer.map_err(Failure::Denied)?)
            }
            ("POST", [id]) => {
                let who: Who = read.small_json().await?;
                let who = who.checked().ok_or_else(|| {
                    bad("That name, owner or account is not one a person could read.")
                })?;
                if !server.lock().pairing.introduce(id, key, who) {
                    return Err(Failure::NotPaired);
                }
                server.bump();
                json(&PairState {
                    state: Decision::Waiting,
                })
            }
            ("GET", [id]) => {
                let mut changed = server.changed.subscribe();
                let end = tokio::time::Instant::now() + server.o.limits.poll;
                loop {
                    let decision = {
                        let mut state = server.lock();
                        if state.controls(key) {
                            Decision::Allowed
                        } else {
                            let known = state.pairing.decision(id, key);
                            known.ok_or(Failure::NotPaired)?
                        }
                    };
                    let waited = tokio::time::timeout_at(end, changed.changed());
                    if decision != Decision::Waiting || waited.await.is_err() {
                        return json(&PairState { state: decision });
                    }
                }
            }
            _ => Err(Failure::NoRoute),
        }
    }

    fn stream(
        &self,
        key: KeyHash,
        last_id: Option<&str>,
        progress: &Arc<Progress>,
    ) -> Result<Response<Body>, Failure> {
        let (missed, live) = self.server.events.subscribe(last_id);
        {
            let mut state = self.server.lock();
            // Removed between the first look and the subscription.
            if !state.controls(key) {
                return Err(Failure::NotPaired);
            }
            state.slots.stream(self.id);
            state.others = None;
        }
        progress.stream();
        let feed = Feed {
            missed,
            live,
            ping: self.server.o.limits.ping,
            progress: progress.clone(),
            greeted: false,
            done: false,
        };
        let frames = futures_util::stream::unfold(feed, |mut feed| async move {
            let bytes = feed.next().await?;
            Some((Ok(Frame::data(bytes)), feed))
        });
        let mut response = Response::new(StreamBody::new(frames).boxed_unsync());
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("text/event-stream"),
        );
        Ok(response)
    }
}

/// Notices an event stream whose other end has stopped reading: hyper then no longer asks for the next piece.
struct Progress {
    start: Instant,
    /// Milliseconds since `start` when a stream last moved; 0 while this is no stream.
    moved: AtomicU64,
}

impl Progress {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            moved: AtomicU64::new(0),
        }
    }

    fn stream(&self) {
        let now = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.moved.store(now.max(1), Ordering::Relaxed);
    }

    async fn end(&self, life: Duration, ping: Duration) {
        let started = tokio::time::Instant::now();
        loop {
            sleep(life.min(ping * 3)).await;
            match self.moved.load(Ordering::Relaxed) {
                0 if started.elapsed() >= life => return,
                0 => {}
                moved => {
                    let still = self
                        .start
                        .elapsed()
                        .saturating_sub(Duration::from_millis(moved));
                    if still > ping * 3 {
                        return;
                    }
                }
            }
        }
    }
}

struct Feed {
    missed: VecDeque<Event>,
    live: broadcast::Receiver<Event>,
    ping: Duration,
    progress: Arc<Progress>,
    greeted: bool,
    done: bool,
}

impl Feed {
    async fn next(&mut self) -> Option<Bytes> {
        self.progress.stream();
        if self.done {
            return None;
        }
        if !self.greeted {
            self.greeted = true;
            return Some(Bytes::from_static(b": connected\n\n"));
        }
        let event = match self.missed.pop_front() {
            Some(event) => event,
            None => match timeout(self.ping, self.live.recv()).await {
                Err(_) => return Some(Bytes::from_static(b": ping\n\n")),
                Ok(Ok(event)) => event,
                Ok(Err(RecvError::Lagged(_))) => Event::Resync,
                Ok(Err(RecvError::Closed)) => return None,
            },
        };
        Some(match event {
            Event::Session(frame) => Bytes::copy_from_slice(frame.as_bytes()),
            Event::Resync => Bytes::from_static(b"event: resync\ndata: {}\n\n"),
            Event::Removed => {
                self.done = true;
                Bytes::from_static(b"event: removed\ndata: {}\n\n")
            }
        })
    }
}

/// Who the main one asks for. One of its programs becomes a program here that sees only what it started itself.
fn caller(head: &http::request::Parts, core: &dyn Core) -> Result<Caller, Failure> {
    let Some(asked) = head.headers.get(FOR_HEADER) else {
        return Ok(Caller::owner());
    };
    let asked = asked
        .to_str()
        .ok()
        .and_then(unsegment)
        .and_then(|text| plain_text(&text, 300))
        .ok_or_else(|| bad("It is not clear who is asking."))?;
    let Some(program) = asked.strip_prefix("program:") else {
        return Ok(Caller {
            email: Some(asked),
            program: None,
        });
    };
    let owner = Caller::owner();
    Ok(Caller {
        email: None,
        program: Some(Arc::new(Program {
            name: format!("main/{program}"),
            agents: core.agents(&owner).into_iter().map(|a| a.id).collect(),
            workspaces: core.workspaces(&owner).into_iter().map(|w| w.id).collect(),
        })),
    })
}

/// Runs a change to its end also when the main one hangs up in the middle.
async fn finish<T: Serialize + Send + 'static>(
    call: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> Result<Response<Body>, Failure> {
    match tokio::spawn(call).await {
        Ok(result) => json(&result?),
        Err(_) => Err(Failure::Internal),
    }
}

struct Query<'a>(&'a str);

impl Query<'_> {
    fn number(&self, name: &str) -> Option<u64> {
        self.0
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value.parse().ok())
    }
}

struct Upload {
    body: Incoming,
    time: Duration,
}

impl Upload {
    async fn small_json<T: DeserializeOwned>(self) -> Result<T, Failure> {
        self.up_to(PAIR_LIMIT).await
    }

    async fn json<T: DeserializeOwned>(self) -> Result<T, Failure> {
        self.up_to(BODY_LIMIT).await
    }

    async fn up_to<T: DeserializeOwned>(self, limit: usize) -> Result<T, Failure> {
        let read = timeout(self.time, Limited::new(self.body, limit).collect());
        let bytes = match read.await {
            Ok(Ok(body)) => body.to_bytes(),
            Ok(Err(e)) if e.is::<http_body_util::LengthLimitError>() => {
                return Err(Failure::TooLarge);
            }
            _ => return Err(bad("The request did not arrive completely.")),
        };
        serde_json::from_slice(&bytes)
            .map_err(|e| bad(&format!("The request could not be read: {e}")))
    }
}

enum Failure {
    NoRoute,
    NotPaired,
    TooLarge,
    Internal,
    Denied(Denied),
    Api(Error),
    Account(AccountError),
}

fn bad(message: &str) -> Failure {
    Failure::Api(Error::new(ErrorCode::BadInput, message))
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Self::Api(e)
    }
}

impl From<AccountError> for Failure {
    fn from(e: AccountError) -> Self {
        Self::Account(e)
    }
}

impl Failure {
    fn response(self) -> Response<Body> {
        let plain = |status, code: &str, error: &str| {
            let body = ErrorBody {
                error: error.into(),
                code: code.into(),
                account: false,
            };
            (status, body)
        };
        let (status, body) = match self {
            Self::NoRoute => plain(StatusCode::NOT_FOUND, "not_found", "not found"),
            Self::NotPaired => plain(
                StatusCode::FORBIDDEN,
                NOT_PAIRED,
                "This machine is not controlled by your switchboard.",
            ),
            Self::TooLarge => plain(
                StatusCode::PAYLOAD_TOO_LARGE,
                "bad_input",
                "That is too large to send to this machine.",
            ),
            Self::Internal => plain(
                StatusCode::INTERNAL_SERVER_ERROR,
                "bad_input",
                "Something went wrong on that machine.",
            ),
            Self::Denied(Denied::NotOpen) => plain(
                StatusCode::FORBIDDEN,
                NOT_OPEN,
                "No code is open on this machine.",
            ),
            Self::Denied(Denied::WrongCode) => {
                plain(StatusCode::FORBIDDEN, WRONG_CODE, "That code is not right.")
            }
            Self::Denied(Denied::TooFast) => plain(
                StatusCode::TOO_MANY_REQUESTS,
                SLOW_DOWN,
                "Too many codes are being tried on this machine. Try again in a moment.",
            ),
            Self::Api(e) => {
                let status = match e.code {
                    ErrorCode::NotFound => StatusCode::NOT_FOUND,
                    ErrorCode::BadInput | ErrorCode::BadAnswer => StatusCode::BAD_REQUEST,
                    ErrorCode::Forbidden => StatusCode::FORBIDDEN,
                    ErrorCode::Unreachable => StatusCode::SERVICE_UNAVAILABLE,
                    _ => StatusCode::CONFLICT,
                };
                (
                    status,
                    ErrorBody {
                        code: code_name(e.code),
                        error: e.message,
                        account: false,
                    },
                )
            }
            Self::Account(e) => {
                let status = match e.code {
                    AccountErrorCode::NotFound => StatusCode::NOT_FOUND,
                    AccountErrorCode::BadInput => StatusCode::BAD_REQUEST,
                    AccountErrorCode::Expired => StatusCode::CONFLICT,
                    AccountErrorCode::NoUrl => StatusCode::BAD_GATEWAY,
                    AccountErrorCode::Unreachable => StatusCode::SERVICE_UNAVAILABLE,
                };
                (
                    status,
                    ErrorBody {
                        code: code_name(e.code),
                        error: e.message,
                        account: true,
                    },
                )
            }
        };
        let mut response = to_json(&body);
        *response.status_mut() = status;
        response
    }
}

fn json(value: &impl Serialize) -> Result<Response<Body>, Failure> {
    Ok(to_json(value))
}

fn to_json(value: &impl Serialize) -> Response<Body> {
    let mut response = match serde_json::to_vec(value) {
        Ok(text) => Response::new(Full::new(Bytes::from(text)).boxed_unsync()),
        Err(_) => {
            let mut failed = Response::new(Full::default().boxed_unsync());
            *failed.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            failed
        }
    };
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_shown_is_one_that_answers() {
        let show = |configured, listen: &str| address_to_show(configured, listen.parse().unwrap());
        assert_eq!(show(None, "127.0.0.1:9100"), "127.0.0.1:9100");
        assert_eq!(show(None, "[::1]:9100"), "[::1]:9100");
        let named = show(None, "0.0.0.0:9100");
        assert!(named.starts_with(&own_host_name()), "{named}");
        assert!(named.ends_with(":9100"), "{named}");

        // A tunnel may lead here, so what the config says counts.
        let tunnel = Some("mini.example.com");
        assert_eq!(show(tunnel, "127.0.0.1:9100"), "mini.example.com:9100");
        let tunnel = Some("mini.example.com:443");
        assert_eq!(show(tunnel, "127.0.0.1:9100"), "mini.example.com:443");
    }
}
