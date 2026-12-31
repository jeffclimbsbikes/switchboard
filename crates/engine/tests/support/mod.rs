//! A stand-in engine behind the MCP and HTTP surfaces, and what the tests need to reach them over sockets.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use ::http::{HeaderMap, HeaderValue, Request, StatusCode};
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use switchboard::api::*;
use switchboard::config::*;
use switchboard::db::Db;
use switchboard::fetch::{Fetch, FetchError};
use switchboard::http::auth::Outside;
use switchboard::http::{self as front, Deps};
use switchboard::link::*;
use switchboard::types::*;
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

pub const PUBLIC_URL: &str = "https://switchboard.test";
pub const RESOURCE: &str = "https://switchboard.test/mcp";
pub const TEAM: &str = "acme";
pub const AUD: &str = "aud-tag-123";
pub const OWNER: &str = "owner@example.com";
pub const CALLBACK: &str = "https://claude.ai/api/mcp/auth_callback";
const AT: &str = "2026-11-14T00:00:00.000Z";

pub fn view(session: &str, state: SessionState) -> SessionView {
    SessionView {
        session: session.into(),
        agent: "claude".into(),
        workspace: "app".into(),
        title: "packing list".into(),
        state,
        created_at: AT.into(),
        updated_at: AT.into(),
        queued: None,
        unreachable: None,
    }
}

/// Records what it was asked and answers with what the test put in it.
#[derive(Default)]
pub struct Stub {
    pub calls: Mutex<Vec<String>>,
    pub history: AtomicBool,
    pub waited: Mutex<Option<WaitResult>>,
    /// The error the next calls that can fail return.
    pub fails: Mutex<Option<Error>>,
    pub queued: AtomicBool,
    pub usage: Mutex<Option<String>>,
    pub agent_list: Mutex<Vec<AgentInfo>>,
}

impl Stub {
    pub fn took(&self) -> Vec<String> {
        std::mem::take(&mut self.calls.lock().unwrap())
    }

    fn note(&self, call: String) -> Result<()> {
        self.calls.lock().unwrap().push(call);
        match self.fails.lock().unwrap().clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn who(caller: &Caller) -> String {
        caller.owner_tag().unwrap_or_else(|| "owner".into())
    }
}

pub fn agent(id: &str) -> AgentInfo {
    AgentInfo {
        id: id.into(),
        driver: DriverKind::Claude,
        model: None,
        description: None,
        models: None,
        host: None,
        workspace: None,
        unreachable: None,
        default: false,
    }
}

#[async_trait]
impl Core for Stub {
    fn agents(&self, _: &Caller) -> Vec<AgentInfo> {
        self.agent_list.lock().unwrap().clone()
    }

    fn workspaces(&self, _: &Caller) -> Vec<WorkspaceInfo> {
        vec![
            WorkspaceInfo {
                id: "app".into(),
                path: "/srv/app".into(),
                host: None,
                description: Some("The main repo".into()),
                unreachable: None,
                default: true,
            },
            WorkspaceInfo {
                id: "mini/dev".into(),
                path: "/home/dev".into(),
                host: Some("mini".into()),
                description: None,
                unreachable: Some(true),
                default: false,
            },
        ]
    }

    async fn start(&self, input: StartInput, caller: &Caller) -> Result<SessionView> {
        self.note(format!(
            "start {} by {} files {}",
            input.prompt,
            Self::who(caller),
            input.attachments.len()
        ))?;
        Ok(view("otter", SessionState::Working))
    }

    async fn send(
        &self,
        session: &str,
        message: &str,
        options: SendOptions,
        _: &Caller,
    ) -> Result<SendResult> {
        self.note(format!(
            "send {session} {message} now={} files={}",
            options.now,
            options.attachments.len()
        ))?;
        let queued = self.queued.load(Ordering::Relaxed);
        Ok(SendResult {
            view: view(session, SessionState::Working),
            delivery: queued.then_some(Delivery::Queued),
            position: queued.then_some(2),
        })
    }

    async fn respond(
        &self,
        session: &str,
        request_id: &str,
        answer: &str,
        caller: &Caller,
    ) -> Result<SessionView> {
        self.note(format!(
            "respond {session} {request_id} {answer} by {}",
            Self::who(caller)
        ))?;
        Ok(view(session, SessionState::Working))
    }

    async fn wait(&self, session: &str, options: WaitOptions, _: &Caller) -> Result<WaitResult> {
        self.note(format!(
            "wait {session} cursor={:?} ms={:?}",
            options.cursor, options.max_wait_ms
        ))?;
        Ok(self.waited.lock().unwrap().clone().unwrap_or(WaitResult {
            session: session.into(),
            state: SessionState::Working,
            cursor: 3,
            activity: vec!["running: Bash: npm test".into()],
            pending: None,
            reply: None,
            error: None,
        }))
    }

    fn list(&self, _: Option<SessionState>, _: &Caller) -> Vec<SessionSummary> {
        vec![SessionSummary {
            view: view("otter", SessionState::Working),
            last_activity: None,
            pending: None,
            subagents: Some(SubagentCounts {
                running: 2,
                total: 2,
            }),
        }]
    }

    async fn stop(&self, session: &str, mode: StopMode, _: &Caller) -> Result<SessionView> {
        self.note(format!("stop {session} {mode:?}"))?;
        Ok(view(session, SessionState::Closed))
    }

    async fn refresh(&self, session: &str, _: &Caller) -> Result<SessionView> {
        self.note(format!("refresh {session}"))?;
        Ok(view(session, SessionState::Idle))
    }

    async fn refresh_all(&self, _: &Caller) -> Result<RefreshReport> {
        self.note("refresh_all".into())?;
        Ok(RefreshReport {
            refreshed: vec![view("otter", SessionState::Idle)],
            skipped: vec![Skipped {
                session: "mink".into(),
                state: SessionState::Working,
                reason: "busy".into(),
            }],
        })
    }

    fn has_history(&self) -> bool {
        self.history.load(Ordering::Relaxed)
    }

    async fn history(&self, query: HistoryQuery, _: &Caller) -> Result<HistoryResult> {
        self.note(format!(
            "history {:?} {:?} {:?}",
            query.query, query.session, query.limit
        ))?;
        Ok(HistoryResult {
            entries: vec![HistoryEntry {
                id: "2026-01-01-otter-claude".into(),
                session: "otter".into(),
                agent: "claude".into(),
                title: "packing list".into(),
                created: "2026-01-01T00:00:00.000Z".into(),
                updated: "2026-01-02T00:00:00.000Z".into(),
                state: HistoryState::Archived,
                session_state: None,
                summary_line: Some("Built a packing list app.".into()),
                path: Some("/a/otter.md".into()),
            }],
            unreachable: None,
            summary: None,
        })
    }

    fn usage_hint(&self, _: &Caller) -> Option<String> {
        self.usage.lock().unwrap().clone()
    }

    fn snapshot(&self, caller: &Caller) -> DashboardSnapshot {
        DashboardSnapshot {
            viewer: Viewer {
                email: caller.email.clone(),
                restricted: caller.restricted(),
            },
            agents: Vec::new(),
            catalog: BTreeMap::new(),
            benchmarks: None,
            usage: UsageSnapshot::default(),
            workspaces: Vec::new(),
            sessions: Vec::new(),
            draining: None,
            counts: DashboardCounts::default(),
            archive: None,
        }
    }

    async fn detail(
        &self,
        session: &str,
        options: DetailOptions,
        _: &Caller,
    ) -> Result<SessionDetail> {
        self.note(format!(
            "detail {session} since={:?} limit={:?}",
            options.since, options.limit
        ))?;
        Ok(SessionDetail {
            session: DashboardSession {
                name: session.into(),
                agent: "claude".into(),
                workspace: "app".into(),
                title: "packing list".into(),
                state: SessionState::Idle,
                created_at: AT.into(),
                updated_at: AT.into(),
                queued: None,
                unreachable: None,
                cwd: "/srv/app".into(),
                model: None,
                owner: None,
                live: false,
                state_since: None,
                last_activity: None,
                activity: Vec::new(),
                pending: None,
                subagents: SubagentCounts::default(),
                running_subagents: None,
            },
            subagents: Vec::new(),
            queue: Vec::new(),
            events: Vec::new(),
            last_seq: 7,
            has_more: false,
            truncated: false,
        })
    }

    fn touch_usage(&self) {}

    async fn set_default_model(
        &self,
        id: &str,
        model: Option<&str>,
        caller: &Caller,
    ) -> Result<AgentInfo> {
        self.note(format!(
            "default_model {id} {model:?} by {}",
            Self::who(caller)
        ))?;
        Ok(AgentInfo {
            model: Some(model.unwrap_or("large").into()),
            ..agent(id)
        })
    }

    fn status_rows(&self) -> Vec<StatusRow> {
        Vec::new()
    }

    fn dashboard_sessions(&self) -> Vec<DashboardSession> {
        Vec::new()
    }

    fn usage(&self) -> UsageSnapshot {
        UsageSnapshot::default()
    }

    fn draining(&self) -> bool {
        false
    }

    fn changes(&self) -> broadcast::Receiver<SessionChange> {
        broadcast::channel(1).1
    }
}

#[derive(Default)]
pub struct Logins {
    pub submitted: Mutex<Vec<String>>,
}

#[async_trait]
impl Accounts for Logins {
    fn accounts(&self) -> Vec<Account> {
        let account = |id: &str, agents: &[&str], host: Option<&str>| Account {
            id: id.into(),
            executable: "claude".into(),
            agents: agents.iter().map(|a| a.to_string()).collect(),
            host: host.map(str::to_string),
        };
        vec![
            account("self", &["claude"], None),
            account("mini/self", &["mini/claude"], Some("mini")),
        ]
    }

    async fn status(&self, id: &str) -> AccountResult<AccountInfo> {
        if id == "mini/self" {
            return Err(AccountError {
                code: AccountErrorCode::Unreachable,
                message: "mini is not answering".into(),
            });
        }
        Ok(AccountInfo {
            account: id.into(),
            agents: vec!["claude".into()],
            status: AccountStatus::LoggedOut,
            expires_at: None,
            subscription_type: None,
        })
    }

    async fn start_login(&self, id: &str) -> AccountResult<LoginStart> {
        self.submitted.lock().unwrap().push(format!("start {id}"));
        Ok(LoginStart {
            login_id: "l1".into(),
            url: "https://claude.com/cai/oauth/authorize?x=1".into(),
        })
    }

    async fn submit_code(&self, id: &str, login: &str, code: &str) -> AccountResult<LoginOutcome> {
        let fail = |code, message: &str| {
            Err(AccountError {
                code,
                message: message.into(),
            })
        };
        self.submitted
            .lock()
            .unwrap()
            .push(format!("submit {id} {login}"));
        match code {
            "stale" => fail(AccountErrorCode::Expired, "start again"),
            "bad shape" => fail(AccountErrorCode::BadInput, "that is not a code"),
            "wrong" => Ok(LoginOutcome {
                ok: false,
                info: None,
                error: Some("the code was refused".into()),
            }),
            _ => Ok(LoginOutcome {
                ok: true,
                info: Some(self.status(id).await?),
                error: None,
            }),
        }
    }
}

#[derive(Default)]
pub struct Fleet {
    pub calls: Mutex<Vec<String>>,
}

impl Fleet {
    fn machine() -> Machine {
        Machine {
            name: "mini".into(),
            address: "mini.example.com:8788".into(),
            reachable: true,
            reason: None,
            version: Some("0.1.0".into()),
            agents: vec!["mini/claude".into()],
        }
    }
}

#[async_trait]
impl Links for Fleet {
    fn machines(&self) -> Vec<Machine> {
        vec![Self::machine()]
    }

    async fn add(&self, address: &str, code: &str) -> Result<Added> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("add {address} {code}"));
        if code == "wrong" {
            return Err(Error::new(ErrorCode::BadInput, "The code is not right."));
        }
        Ok(Added::WaitingForApproval {
            id: "p1".into(),
            name: "mini".into(),
        })
    }

    async fn added(&self, id: &str) -> Result<Added> {
        if id != "p1" {
            return Err(Error::new(ErrorCode::NotFound, "No such pairing."));
        }
        Ok(Added::Connected {
            machine: Self::machine(),
        })
    }

    async fn remove(&self, machine: &str) -> Result<()> {
        self.calls.lock().unwrap().push(format!("remove {machine}"));
        Ok(())
    }

    fn upstream(&self) -> UpstreamState {
        UpstreamState::default()
    }

    async fn invite(&self) -> Result<Invitation> {
        Err(Error::new(ErrorCode::Forbidden, "no"))
    }

    async fn uninvite(&self) -> Result<()> {
        Ok(())
    }

    async fn answer(&self, _: &str, _: bool) -> Result<UpstreamState> {
        Ok(UpstreamState::default())
    }

    async fn leave(&self) -> Result<()> {
        Ok(())
    }
}

pub fn access_login() -> Auth {
    Auth::CloudflareAccess {
        team: TEAM.into(),
        aud: AUD.into(),
        allow: vec![OWNER.into(), "Other@Example.com".into()],
    }
}

pub fn config(auth: Auth) -> Config {
    Config {
        listen: "127.0.0.1:8787".parse().unwrap(),
        public_url: Some(PUBLIC_URL.into()),
        owner: None,
        state_dir: PathBuf::from("/nonexistent"),
        max_wait: Duration::from_secs(25),
        idle_park_after: Duration::from_secs(3600),
        max_live_sessions: 10,
        agents: Vec::new(),
        workspaces: Vec::new(),
        http_enabled: true,
        auth,
        door: None,
        link: LinkConfig {
            name: "homeserver".into(),
            listen: "127.0.0.1:8788".parse().unwrap(),
            address: None,
        },
        notify: Notify {
            telegram: Some(Telegram {
                token_env: "TELEGRAM_BOT_TOKEN".into(),
                chat: "99887766".into(),
            }),
            ntfy_url: Some("https://ntfy.example.com/secret-topic".into()),
            command: None,
            nag_after: Duration::from_secs(600),
        },
        usage: UsageConfig::default(),
        artificial_analysis_key_env: None,
        archive: None,
        machine_clients: BTreeMap::new(),
    }
}

/// Cloudflare's side: a key pair, the key set it publishes, and tokens signed with it.
pub struct Cloudflare {
    pub fetched: Mutex<usize>,
    pub kid: Mutex<String>,
}

/// Made for this run, so that no private key is kept in the repository.
fn new_key() -> ring::signature::RsaKeyPair {
    let made = std::process::Command::new("openssl")
        .args(["genpkey", "-algorithm", "RSA", "-outform", "DER"])
        .args(["-pkeyopt", "rsa_keygen_bits:2048"])
        .output()
        .expect("the tests need the openssl command");
    ring::signature::RsaKeyPair::from_pkcs8(&made.stdout)
        .or_else(|_| ring::signature::RsaKeyPair::from_der(&made.stdout))
        .unwrap()
}

static KEYS: LazyLock<[ring::signature::RsaKeyPair; 2]> = LazyLock::new(|| [new_key(), new_key()]);

#[derive(Clone)]
pub struct Claims {
    pub header: Value,
    pub claims: Value,
    pub signed_by_another: bool,
}

impl Cloudflare {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            fetched: Mutex::new(0),
            kid: Mutex::new("k1".into()),
        })
    }

    pub fn claims(&self, email: &str, now_ms: i64) -> Claims {
        Claims {
            header: json!({ "alg": "RS256", "kid": *self.kid.lock().unwrap() }),
            claims: json!({
                "email": email,
                "iss": format!("https://{TEAM}.cloudflareaccess.com"),
                "aud": [AUD],
                "iat": now_ms / 1000,
                "nbf": now_ms / 1000 - 5,
                "exp": now_ms / 1000 + 3600,
            }),
            signed_by_another: false,
        }
    }

    pub fn sign(&self, token: &Claims) -> String {
        let part = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
        let signed = format!("{}.{}", part(&token.header), part(&token.claims));
        let pair = &KEYS[usize::from(token.signed_by_another)];
        let mut signature = vec![0; pair.public().modulus_len()];
        pair.sign(
            &ring::signature::RSA_PKCS1_SHA256,
            &ring::rand::SystemRandom::new(),
            signed.as_bytes(),
            &mut signature,
        )
        .unwrap();
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature))
    }
}

#[async_trait]
impl Fetch for Cloudflare {
    async fn fetch(
        &self,
        request: switchboard::fetch::Request,
    ) -> Result<switchboard::fetch::Response, FetchError> {
        assert_eq!(
            request.url.as_str(),
            "https://acme.cloudflareaccess.com/cdn-cgi/access/certs"
        );
        *self.fetched.lock().unwrap() += 1;
        let public = ring::signature::RsaPublicKeyComponents::<Vec<u8>>::from(KEYS[0].public());
        let body = json!({ "keys": [{
            "kid": *self.kid.lock().unwrap(),
            "kty": "RSA",
            "alg": "RS256",
            "n": URL_SAFE_NO_PAD.encode(public.n),
            "e": URL_SAFE_NO_PAD.encode(public.e),
        }] });
        Ok(switchboard::fetch::Response {
            status: StatusCode::OK,
            headers: HeaderMap::new(),
            body: body.to_string().into(),
        })
    }
}

/// The web a client metadata document comes from.
pub struct Documents {
    pub status: u16,
    pub location: Option<&'static str>,
    pub body: String,
    pub asked: Mutex<Vec<String>>,
}

impl Documents {
    pub fn new(body: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            status: 200,
            location: None,
            body: body.into(),
            asked: Mutex::default(),
        })
    }
}

#[async_trait]
impl Fetch for Documents {
    async fn fetch(
        &self,
        request: switchboard::fetch::Request,
    ) -> Result<switchboard::fetch::Response, FetchError> {
        self.asked.lock().unwrap().push(request.url.to_string());
        if self.body.len() > request.limit {
            return Err(FetchError::TooLarge {
                host: "claude.ai".into(),
                limit: request.limit,
            });
        }
        let mut headers = HeaderMap::new();
        if let Some(to) = self.location {
            headers.insert(::http::header::LOCATION, HeaderValue::from_static(to));
        }
        Ok(switchboard::fetch::Response {
            status: StatusCode::from_u16(self.status).unwrap(),
            headers,
            body: self.body.clone().into(),
        })
    }
}

#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub headers: HeaderMap,
    pub text: String,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or_else(|_| panic!("not JSON: {self:?}"))
    }

    pub fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    }

    pub fn location(&self) -> url::Url {
        url::Url::parse(self.header("location")).unwrap_or_else(|_| panic!("{self:?}"))
    }
}

#[derive(Clone)]
pub struct Web {
    pub addr: SocketAddr,
    client: Client<HttpConnector, Full<Bytes>>,
}

impl Web {
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            client: Client::builder(TokioExecutor::new()).build_http(),
        }
    }

    pub async fn send(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: impl Into<Bytes>,
    ) -> Reply {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("http://{}{path}", self.addr));
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = self
            .client
            .request(request.body(Full::new(body.into())).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let body = body.collect().await.unwrap().to_bytes();
        Reply {
            status: parts.status.as_u16(),
            headers: parts.headers,
            text: String::from_utf8_lossy(&body).into_owned(),
        }
    }

    pub async fn get(&self, path: &str, headers: &[(&str, &str)]) -> Reply {
        self.send("GET", path, headers, "").await
    }

    pub async fn post_json(&self, path: &str, headers: &[(&str, &str)], body: &Value) -> Reply {
        let mut all = vec![("content-type", "application/json")];
        all.extend_from_slice(headers);
        self.send("POST", path, &all, body.to_string()).await
    }

    pub async fn post_form(
        &self,
        path: &str,
        headers: &[(&str, &str)],
        fields: &[(&str, &str)],
    ) -> Reply {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(fields)
            .finish();
        let mut all = vec![("content-type", "application/x-www-form-urlencoded")];
        all.extend_from_slice(headers);
        self.send("POST", path, &all, body).await
    }

    pub async fn mcp(&self, headers: &[(&str, &str)], message: &Value) -> Reply {
        let mut all = vec![("accept", "application/json, text/event-stream")];
        all.extend_from_slice(headers);
        self.post_json("/mcp", &all, message).await
    }

    /// The status of `tools/list` with this access token, or with none.
    pub async fn mcp_status(&self, token: Option<&str>) -> u16 {
        let bearer = token.map(|t| format!("Bearer {t}"));
        let headers: Vec<(&str, &str)> = bearer
            .iter()
            .map(|b| ("authorization", b.as_str()))
            .collect();
        self.mcp(&headers, &rpc("tools/list", json!({})))
            .await
            .status
    }
}

pub fn rpc(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
}

pub fn pkce() -> (String, String) {
    let mut bytes = [0; 32];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes).unwrap();
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

/// The value of a hidden field of the consent form.
pub fn field(html: &str, name: &str) -> String {
    let start = format!("name=\"{name}\" value=\"");
    html.split_once(&start)
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(value, _)| value.to_string())
        .unwrap_or_else(|| panic!("no {name} field in {html}"))
}

pub struct Served {
    pub web: Web,
    pub db: Db,
    pub stub: Arc<Stub>,
    pub logins: Arc<Logins>,
    pub fleet: Arc<Fleet>,
    pub cloudflare: Arc<Cloudflare>,
    pub now: Arc<AtomicI64>,
    stop: CancellationToken,
}

impl Drop for Served {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

pub async fn listen(router: axum::Router, stop: CancellationToken) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(front::serve(listener, router, stop));
    addr
}

pub struct Setup {
    pub config: Config,
    pub db: Db,
    pub documents: Arc<Documents>,
}

impl Setup {
    pub fn new(auth: Auth) -> Self {
        Self {
            config: config(auth),
            db: Db::in_memory().unwrap(),
            documents: Documents::new("{}"),
        }
    }

    pub fn deps(&self, stub: &Arc<Stub>, logins: &Arc<Logins>, fleet: &Arc<Fleet>) -> Deps {
        Deps {
            config: Arc::new(self.config.clone()),
            db: self.db.clone(),
            core: stub.clone(),
            accounts: logins.clone(),
            links: fleet.clone(),
        }
    }

    pub async fn serve(self) -> Served {
        let stub = Arc::new(Stub::default());
        let logins = Arc::new(Logins::default());
        let fleet = Arc::new(Fleet::default());
        let cloudflare = Cloudflare::new();
        let now = Arc::new(AtomicI64::new(jiff::Timestamp::now().as_millisecond()));
        let clock = now.clone();
        let outside = Outside {
            keys: cloudflare.clone(),
            clients: self.documents.clone(),
            clock: Arc::new(move || clock.load(Ordering::Relaxed)),
        };
        let router = front::app_with(self.deps(&stub, &logins, &fleet), outside).unwrap();
        let stop = CancellationToken::new();
        let addr = listen(router, stop.clone()).await;
        Served {
            web: Web::new(addr),
            db: self.db,
            stub,
            logins,
            fleet,
            cloudflare,
            now,
            stop,
        }
    }
}

impl Served {
    pub fn now_ms(&self) -> i64 {
        self.now.load(Ordering::Relaxed)
    }

    pub fn later(&self, ms: i64) {
        self.now.fetch_add(ms, Ordering::Relaxed);
    }

    pub fn jwt(&self, email: &str) -> String {
        self.cloudflare
            .sign(&self.cloudflare.claims(email, self.now_ms()))
    }

    pub async fn register(&self) -> String {
        let reply = self
            .web
            .post_json(
                "/register",
                &[],
                &json!({
                    "client_name": "Claude",
                    "redirect_uris": [CALLBACK],
                    "token_endpoint_auth_method": "none",
                }),
            )
            .await;
        assert_eq!(reply.status, 201, "{reply:?}");
        reply.json()["client_id"].as_str().unwrap().into()
    }

    pub async fn authorize(
        &self,
        jwt: Option<&str>,
        client: &str,
        challenge: &str,
        over: &[(&str, &str)],
    ) -> Reply {
        let mut query: BTreeMap<&str, &str> = BTreeMap::from([
            ("response_type", "code"),
            ("client_id", client),
            ("redirect_uri", CALLBACK),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
            ("state", "xyz"),
        ]);
        query.extend(over.iter().copied());
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(query)
            .finish();
        let headers: Vec<(&str, &str)> = jwt
            .iter()
            .map(|j| ("cf-access-jwt-assertion", *j))
            .collect();
        self.web.get(&format!("/authorize?{query}"), &headers).await
    }

    pub async fn decide(&self, jwt: Option<&str>, page: &Reply, decision: &str) -> Reply {
        let headers: Vec<(&str, &str)> = jwt
            .iter()
            .map(|j| ("cf-access-jwt-assertion", *j))
            .collect();
        let pending = field(&page.text, "pending");
        let csrf = field(&page.text, "csrf");
        self.web
            .post_form(
                "/authorize",
                &headers,
                &[
                    ("pending", &pending),
                    ("csrf", &csrf),
                    ("decision", decision),
                ],
            )
            .await
    }

    pub async fn code(&self, email: &str, client: &str, challenge: &str, redirect: &str) -> String {
        let jwt = self.jwt(email);
        let page = self
            .authorize(Some(&jwt), client, challenge, &[("redirect_uri", redirect)])
            .await;
        let done = self.decide(Some(&jwt), &page, "allow").await;
        assert_eq!(done.status, 302, "{done:?}");
        done.location()
            .query_pairs()
            .find(|(k, _)| k == "code")
            .map(|(_, v)| v.into_owned())
            .unwrap()
    }

    pub async fn exchange(
        &self,
        client: &str,
        code: &str,
        verifier: &str,
        over: &[(&str, &str)],
    ) -> Reply {
        let mut fields: BTreeMap<&str, &str> = BTreeMap::from([
            ("grant_type", "authorization_code"),
            ("client_id", client),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", CALLBACK),
        ]);
        fields.extend(over.iter().copied());
        let fields: Vec<(&str, &str)> = fields.into_iter().collect();
        self.web.post_form("/token", &[], &fields).await
    }

    pub async fn refresh(&self, client: &str, token: &str) -> Reply {
        self.web
            .post_form(
                "/token",
                &[],
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", client),
                    ("refresh_token", token),
                ],
            )
            .await
    }

    /// Client id, access token and refresh token of a finished sign-in.
    pub async fn sign_in(&self, email: &str) -> (String, String, String) {
        let client = self.register().await;
        let (verifier, challenge) = pkce();
        let code = self.code(email, &client, &challenge, CALLBACK).await;
        let tokens = self.exchange(&client, &code, &verifier, &[]).await.json();
        let text = |key: &str| tokens[key].as_str().unwrap().to_string();
        (client, text("access_token"), text("refresh_token"))
    }
}
