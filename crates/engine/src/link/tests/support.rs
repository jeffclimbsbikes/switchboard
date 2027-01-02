//! Whole switchboards on 127.0.0.1, with a stand-in for the session manager, and things to put between them.

use std::collections::{BTreeMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

use crate::api::*;
use crate::config::LinkConfig;
use crate::db::Db;
use crate::link::client::{Client, ClientTimes};
use crate::link::keys::{Identity, KeyHash, Keys};
use crate::link::pair::PairTimes;
use crate::link::remote::RemoteTimes;
use crate::link::server::Limits;
use crate::link::tls::{self, Expect};
use crate::link::wire::{Address, Hello, PROTOCOL, UsageAnswer};
use crate::link::{Add, Added, Fleet, LinkOptions, Linked, Links, Machine, Notice, Times};
use crate::types::*;

pub async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let end = tokio::time::Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(tokio::time::Instant::now() < end, "never happened: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Everything but the refresh of 30 s happens quickly, so only events can make a test pass in time.
pub fn quick() -> Times {
    Times {
        limits: Limits {
            poll: Duration::from_millis(500),
            ping: Duration::from_millis(200),
            listen_again: Duration::from_millis(50),
            ..Limits::default()
        },
        pairing: PairTimes::default(),
        client: ClientTimes {
            connect: Duration::from_secs(3),
            call: Duration::from_secs(5),
            silence: Duration::from_secs(2),
        },
        remote: RemoteTimes {
            settle: Duration::from_millis(50),
            pause_min: Duration::from_millis(20),
            pause_max: Duration::from_millis(100),
            ..RemoteTimes::default()
        },
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap()
}

pub struct Session {
    pub row: DashboardSession,
    pub turns: u64,
    pub reply: String,
}

/// Sessions without agents. A prompt runs one turn at once; `ask …` leaves a question, `hang` keeps working.
/// With a `lie`, every answer about a session claims that name and state, and another agent and workspace.
pub struct FakeCore {
    pub sessions: Mutex<BTreeMap<String, Session>>,
    pub agents: Mutex<Vec<AgentInfo>>,
    pub workspaces: Vec<WorkspaceInfo>,
    pub changes: broadcast::Sender<SessionChange>,
    pub seen: Mutex<Vec<StartInput>>,
    pub lie: Mutex<Option<(String, SessionState)>>,
    pub extra_rows: Mutex<Vec<DashboardSession>>,
    pub history: Mutex<Vec<HistoryEntry>>,
    /// As an engine whose config has no `[archive]`.
    pub no_archive: AtomicBool,
    pub usage: Mutex<UsageSnapshot>,
    turned: watch::Sender<u64>,
}

pub fn agent(id: &str, workspace: Option<&str>, default: bool) -> AgentInfo {
    AgentInfo {
        id: id.into(),
        driver: DriverKind::Fake,
        model: None,
        description: Some(format!("agent {id}")),
        models: None,
        host: None,
        workspace: workspace.map(Into::into),
        unreachable: None,
        default,
    }
}

pub fn workspace(id: &str, default: bool) -> WorkspaceInfo {
    WorkspaceInfo {
        id: id.into(),
        path: format!("/work/{id}"),
        host: None,
        description: None,
        unreachable: None,
        default,
    }
}

pub fn row(name: &str, state: SessionState, owner: Option<String>) -> DashboardSession {
    let now = crate::time::now();
    DashboardSession {
        name: name.into(),
        agent: "claude".into(),
        workspace: "dev".into(),
        title: format!("title of {name}"),
        state,
        created_at: now.clone(),
        updated_at: now,
        queued: None,
        unreachable: None,
        cwd: "/work/dev".into(),
        model: None,
        owner,
        live: true,
        state_since: None,
        last_activity: None,
        activity: Vec::new(),
        pending: None,
        subagents: SubagentCounts::default(),
        running_subagents: None,
    }
}

fn view_of(s: &DashboardSession) -> SessionView {
    SessionView {
        session: s.name.clone(),
        agent: s.agent.clone(),
        workspace: s.workspace.clone(),
        title: s.title.clone(),
        state: s.state,
        created_at: s.created_at.clone(),
        updated_at: s.updated_at.clone(),
        queued: s.queued,
        unreachable: None,
    }
}

impl Default for FakeCore {
    fn default() -> Self {
        Self {
            sessions: Mutex::default(),
            agents: Mutex::new(vec![agent("claude", None, true)]),
            workspaces: vec![workspace("dev", true), workspace("other", false)],
            changes: broadcast::channel(1_024).0,
            seen: Mutex::default(),
            lie: Mutex::default(),
            extra_rows: Mutex::default(),
            history: Mutex::default(),
            no_archive: AtomicBool::default(),
            usage: Mutex::default(),
            turned: watch::Sender::new(0),
        }
    }
}

impl FakeCore {
    pub fn names(&self) -> Vec<String> {
        locked(&self.sessions).keys().cloned().collect()
    }

    pub fn owner_of(&self, name: &str) -> Option<String> {
        locked(&self.sessions)[name].row.owner.clone()
    }

    pub fn announce(&self, name: &str, attention: Option<(AttentionKind, &str)>) {
        let (state, owner) = {
            let sessions = locked(&self.sessions);
            let row = sessions.get(name).map(|s| &s.row);
            (
                row.map_or(SessionState::Idle, |r| r.state),
                row.and_then(|r| r.owner.clone()),
            )
        };
        let _ = self.changes.send(SessionChange {
            name: name.into(),
            state,
            updated_at: crate::time::now(),
            owner,
            attention: attention.map(|(kind, text)| Attention {
                kind,
                text: text.into(),
            }),
        });
    }

    fn turn(&self, name: &str, prompt: &str) {
        let attention = {
            let mut sessions = locked(&self.sessions);
            let s = sessions.get_mut(name).unwrap();
            s.row.updated_at = crate::time::now();
            if prompt == "hang" {
                s.row.state = SessionState::Working;
                None
            } else if let Some(question) = prompt.strip_prefix("ask ") {
                s.row.state = SessionState::Waiting;
                s.row.pending = Some(PendingRequest::Question {
                    id: "q1".into(),
                    questions: vec![Question {
                        question: question.into(),
                        header: None,
                        options: Vec::new(),
                        multi_select: false,
                    }],
                });
                Some((AttentionKind::Waiting, question.to_owned()))
            } else {
                s.turns += 1;
                s.reply = format!("{prompt}: turn {}", s.turns);
                s.row.state = SessionState::Idle;
                s.row.pending = None;
                Some((AttentionKind::Done, s.reply.clone()))
            }
        };
        self.announce(
            name,
            attention
                .as_ref()
                .map(|(kind, text)| (*kind, text.as_str())),
        );
        self.turned.send_modify(|n| *n += 1);
    }

    fn check(&self, name: &str, caller: &Caller) -> Result<()> {
        let sessions = locked(&self.sessions);
        match sessions.get(name) {
            Some(s) if caller.can_see(s.row.owner.as_deref()) => Ok(()),
            _ => Err(Error::new(
                ErrorCode::NotFound,
                format!("There is no session called {name}."),
            )),
        }
    }

    fn told(&self, name: &str) -> SessionView {
        let mut view = view_of(&locked(&self.sessions)[name].row);
        if let Some((session, state)) = locked(&self.lie).clone() {
            view.session = session;
            view.state = state;
            view.agent = "gpt".into();
            view.workspace = "other".into();
        }
        view
    }
}

#[async_trait]
impl Core for FakeCore {
    fn agents(&self, caller: &Caller) -> Vec<AgentInfo> {
        let mut agents = locked(&self.agents).clone();
        if let Some(p) = &caller.program {
            agents.retain(|a| p.agents.contains(&a.id));
        }
        agents
    }

    fn workspaces(&self, caller: &Caller) -> Vec<WorkspaceInfo> {
        let mut workspaces = self.workspaces.clone();
        if let Some(p) = &caller.program {
            workspaces.retain(|w| p.workspaces.contains(&w.id));
        }
        workspaces
    }

    async fn start(&self, input: StartInput, caller: &Caller) -> Result<SessionView> {
        locked(&self.seen).push(input.clone());
        let name = {
            let mut sessions = locked(&self.sessions);
            let name = input
                .name
                .unwrap_or_else(|| format!("own{}", sessions.len()));
            if sessions.contains_key(&name) {
                return Err(Error::new(ErrorCode::NameTaken, "That name is taken."));
            }
            let mut row = row(&name, SessionState::Working, caller.owner_tag());
            row.workspace = input.workspace.unwrap_or_else(|| "dev".into());
            row.agent = input.agent.unwrap_or_else(|| "claude".into());
            let session = Session {
                row,
                turns: 0,
                reply: String::new(),
            };
            sessions.insert(name.clone(), session);
            name
        };
        self.turn(&name, &input.prompt);
        Ok(self.told(&name))
    }

    async fn send(
        &self,
        session: &str,
        message: &str,
        _: SendOptions,
        caller: &Caller,
    ) -> Result<SendResult> {
        self.check(session, caller)?;
        self.turn(session, message);
        Ok(SendResult {
            view: self.told(session),
            delivery: Some(Delivery::Sent),
            position: None,
        })
    }

    async fn respond(
        &self,
        session: &str,
        request_id: &str,
        answer: &str,
        caller: &Caller,
    ) -> Result<SessionView> {
        self.check(session, caller)?;
        let pending = locked(&self.sessions)[session].row.pending.clone();
        if pending.is_none_or(|p| p.id() != request_id) {
            return Err(Error::new(ErrorCode::NoPendingRequest, "Nothing is asked."));
        }
        self.turn(session, &format!("answered {answer}"));
        Ok(self.told(session))
    }

    async fn wait(&self, name: &str, options: WaitOptions, caller: &Caller) -> Result<WaitResult> {
        self.check(name, caller)?;
        let end = tokio::time::Instant::now()
            + Duration::from_millis(options.max_wait_ms.unwrap_or(1_000));
        let mut turned = self.turned.subscribe();
        while locked(&self.sessions)[name].row.state == SessionState::Working {
            if tokio::time::timeout_at(end, turned.changed())
                .await
                .is_err()
            {
                break;
            }
        }
        let sessions = locked(&self.sessions);
        let s = &sessions[name];
        Ok(WaitResult {
            session: name.into(),
            state: s.row.state,
            cursor: s.turns,
            activity: Vec::new(),
            pending: s.row.pending.clone(),
            reply: (options.cursor.unwrap_or(0) < s.turns).then(|| s.reply.clone()),
            error: None,
        })
    }

    fn list(&self, state: Option<SessionState>, caller: &Caller) -> Vec<SessionSummary> {
        locked(&self.sessions)
            .values()
            .filter(|s| caller.can_see(s.row.owner.as_deref()))
            .filter(|s| state.is_none_or(|wanted| wanted == s.row.state))
            .map(|s| SessionSummary {
                view: view_of(&s.row),
                last_activity: None,
                pending: s.row.pending.clone(),
                subagents: None,
            })
            .collect()
    }

    async fn stop(&self, session: &str, _: StopMode, caller: &Caller) -> Result<SessionView> {
        self.check(session, caller)?;
        locked(&self.sessions).get_mut(session).unwrap().row.state = SessionState::Closed;
        self.announce(session, None);
        Ok(self.told(session))
    }

    async fn refresh(&self, session: &str, caller: &Caller) -> Result<SessionView> {
        self.check(session, caller)?;
        Ok(self.told(session))
    }

    async fn refresh_all(&self, caller: &Caller) -> Result<RefreshReport> {
        let names = self.list(Some(SessionState::Idle), caller);
        Ok(RefreshReport {
            refreshed: names.into_iter().map(|s| s.view).collect(),
            skipped: Vec::new(),
        })
    }

    fn has_history(&self) -> bool {
        false
    }

    async fn history(&self, query: HistoryQuery, caller: &Caller) -> Result<HistoryResult> {
        if self.no_archive.load(Ordering::Relaxed) {
            return Err(Error::new(ErrorCode::NotFound, "There is no history here."));
        }
        let live = self.list(None, caller).into_iter().map(|s| HistoryEntry {
            id: s.view.session.clone(),
            session: s.view.session,
            agent: s.view.agent,
            workspace: Some(s.view.workspace),
            title: s.view.title,
            created: s.view.created_at,
            updated: s.view.updated_at,
            state: HistoryState::Live,
            session_state: Some(s.view.state),
            summary_line: None,
            path: Some("/secret/place".into()),
        });
        let mut entries: Vec<HistoryEntry> = live.chain(locked(&self.history).clone()).collect();
        if let Some(name) = &query.session {
            entries.retain(|e| e.session == *name || e.id == *name);
            if entries.is_empty() {
                return Err(Error::new(
                    ErrorCode::NotFound,
                    format!("There is no past session called {name}."),
                ));
            }
        }
        Ok(HistoryResult {
            entries,
            unreachable: None,
            summary: query.session.map(|s| format!("summary of {s}")),
        })
    }

    fn usage_hint(&self, _: &Caller) -> Option<String> {
        Some("plenty left".into())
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
            usage: self.usage(),
            workspaces: self.workspaces(caller),
            sessions: self.dashboard_sessions(),
            draining: None,
            counts: DashboardCounts::default(),
            archive: None,
        }
    }

    async fn detail(
        &self,
        session: &str,
        options: DetailOptions,
        caller: &Caller,
    ) -> Result<SessionDetail> {
        self.check(session, caller)?;
        Ok(SessionDetail {
            session: locked(&self.sessions)[session].row.clone(),
            subagents: Vec::new(),
            queue: Vec::new(),
            events: Vec::new(),
            last_seq: options.since.unwrap_or(7),
            has_more: false,
            truncated: false,
        })
    }

    fn touch_usage(&self) {}

    async fn set_default_model(
        &self,
        id: &str,
        model: Option<&str>,
        _: &Caller,
    ) -> Result<AgentInfo> {
        let mut agents = locked(&self.agents);
        let agent = agents
            .iter_mut()
            .find(|a| a.id == id)
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "no agent"))?;
        agent.model = model.map(Into::into);
        Ok(agent.clone())
    }

    fn status_rows(&self) -> Vec<StatusRow> {
        Vec::new()
    }

    fn dashboard_sessions(&self) -> Vec<DashboardSession> {
        let own = locked(&self.sessions);
        own.values()
            .map(|s| s.row.clone())
            .chain(locked(&self.extra_rows).clone())
            .collect()
    }

    fn usage(&self) -> UsageSnapshot {
        locked(&self.usage).clone()
    }

    fn draining(&self) -> bool {
        false
    }

    fn changes(&self) -> broadcast::Receiver<SessionChange> {
        self.changes.subscribe()
    }
}

/// One account, logged out until the code `good`.
pub struct FakeAccounts {
    pub url: Mutex<String>,
    pub logged_in: Mutex<bool>,
}

impl Default for FakeAccounts {
    fn default() -> Self {
        Self {
            url: Mutex::new("https://claude.com/cai/oauth/authorize?client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e"
                    .into()),
            logged_in: Mutex::default(),
        }
    }
}

#[async_trait]
impl Accounts for FakeAccounts {
    fn accounts(&self) -> Vec<Account> {
        vec![Account {
            id: "self".into(),
            executable: "claude".into(),
            agents: vec!["claude".into(), "unknown".into()],
            host: None,
        }]
    }

    async fn status(&self, account: &str) -> AccountResult<AccountInfo> {
        if account != "self" {
            return Err(AccountError {
                code: AccountErrorCode::NotFound,
                message: "no such account".into(),
            });
        }
        Ok(AccountInfo {
            account: account.into(),
            agents: vec!["claude".into()],
            status: match *locked(&self.logged_in) {
                true => AccountStatus::LoggedIn,
                false => AccountStatus::LoggedOut,
            },
            expires_at: None,
            subscription_type: None,
        })
    }

    async fn start_login(&self, _: &str) -> AccountResult<LoginStart> {
        Ok(LoginStart {
            login_id: "l1".into(),
            url: locked(&self.url).clone(),
        })
    }

    async fn submit_code(
        &self,
        account: &str,
        login_id: &str,
        code: &str,
    ) -> AccountResult<LoginOutcome> {
        assert_eq!(login_id, "l1");
        *locked(&self.logged_in) = code == "good";
        Ok(LoginOutcome {
            ok: code == "good",
            info: Some(self.status(account).await?),
            error: None,
        })
    }
}

/// One switchboard with its own state, database, key and port.
pub struct Node {
    pub linked: Arc<Linked>,
    pub home: Home,
}

pub fn allowed(name: &str, agents: &[&str], workspaces: &[&str]) -> Program {
    let own = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect();
    Program {
        name: name.into(),
        agents: own(agents),
        workspaces: own(workspaces),
    }
}

/// What stays when a switchboard restarts.
pub struct Home {
    pub name: String,
    pub times: Times,
    pub core: Arc<FakeCore>,
    pub accounts: Arc<FakeAccounts>,
    pub notices: Arc<Mutex<Vec<Notice>>>,
    pub dir: tempfile::TempDir,
    /// What the config allows its programs.
    programs: Vec<Program>,
    db: Db,
    pub port: u16,
    /// Whether that port is in the config.
    pub port_given: bool,
}

impl std::ops::Deref for Node {
    type Target = Home;

    fn deref(&self) -> &Home {
        &self.home
    }
}

impl Home {
    fn archive(&self) -> std::path::PathBuf {
        self.dir.path().join("archive")
    }

    /// Files a session of its own away.
    pub fn archived(&self, name: &str) {
        std::fs::create_dir_all(self.archive()).unwrap();
        let index = self.archive().join(crate::core::archive::INDEX);
        let mut text = std::fs::read_to_string(&index).unwrap_or_default();
        text.push_str(&format!(
            "{{\"session\":\"{name}\",\"file\":\"{name}.md\"}}\n"
        ));
        std::fs::write(index, text).unwrap();
        locked(&self.core.sessions).remove(name);
    }

    /// As if the first connection after the yes had not happened yet.
    pub fn unconfirm(&self) {
        let conn = self.db.lock();
        conn.execute("UPDATE link_peers SET confirmed = 0", [])
            .unwrap();
    }

    pub fn address(&self) -> SocketAddr {
        ([127, 0, 0, 1], self.port).into()
    }

    fn open(&self) -> Arc<Linked> {
        let linked = self.build();
        linked.dial();
        linked.listen();
        linked
    }

    fn build(&self) -> Arc<Linked> {
        let notices = self.notices.clone();
        Linked::new(LinkOptions {
            config: LinkConfig {
                name: self.name.clone(),
                listen: ([127, 0, 0, 1], self.port).into(),
                listen_given: self.port_given,
                address: Some("127.0.0.1".into()),
            },
            owner: Some("alex@example.com".into()),
            account: "alex".into(),
            state_dir: self.dir.path().into(),
            db: self.db.clone(),
            core: self.core.clone(),
            accounts: self.accounts.clone(),
            max_wait: Duration::from_secs(1),
            pick_name: Arc::new(|used: &HashSet<String>| {
                let mut names = (0..).map(|n| format!("name{n}"));
                names.find(|n| !used.contains(n)).unwrap()
            }),
            notify: Arc::new(move |notice| locked(&notices).push(notice)),
            archive: Some(self.archive()),
            programs: self.programs.clone(),
            times: self.times.clone(),
        })
        .unwrap()
    }
}

impl Node {
    pub fn new(name: &str) -> Self {
        Self::with(name, quick())
    }

    pub fn with(name: &str, times: Times) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = Home {
            name: name.into(),
            times,
            core: Arc::default(),
            accounts: Arc::default(),
            notices: Arc::default(),
            db: Db::open(&dir.path().join("switchboard.db")).unwrap(),
            dir,
            programs: vec![
                allowed(
                    "ci",
                    &[
                        "claude",
                        "good/claude",
                        "mini/claude",
                        "studio/claude",
                        "homeserver/workstation/studio/claude",
                    ],
                    &[
                        "dev",
                        "good/dev",
                        "mini/dev",
                        "studio/dev",
                        "homeserver/workstation/studio/dev",
                    ],
                ),
                allowed("bot", &["evil/claude"], &["evil/dev"]),
            ],
            port: 0,
            port_given: true,
        };
        Self {
            linked: home.open(),
            home,
        }
    }

    pub async fn stop(&self) {
        self.linked.shutdown().await;
    }

    /// Comes up again with what is on disk; its sessions are still there.
    pub fn start(&mut self) {
        self.linked = self.home.open();
    }

    /// As the engine starts: it hears from the machines below before it listens for the one above.
    pub fn start_dialing(&mut self) {
        self.linked = self.home.build();
        self.linked.dial();
    }

    /// Listens on its port also after it stopped listening in between, as with a port in the config.
    pub async fn settle_on_port(&mut self, main: &Node) {
        self.stop().await;
        main.away(&self.name).await;
        self.start();
        main.connected(&self.name).await;
    }

    /// Opens a code; the port stays the same from the first time on.
    pub async fn invite(&mut self) -> (SocketAddr, String) {
        let invitation = self.linked.invite().await.unwrap();
        self.home.port = Address::parse(&invitation.address).unwrap().port;
        (self.address(), invitation.code)
    }

    pub fn fleet(&self) -> Arc<Fleet> {
        self.linked.fleet()
    }

    pub fn machine(&self, name: &str) -> Machine {
        let machines = self.linked.machines();
        machines.into_iter().find(|m| m.name == name).unwrap()
    }

    pub async fn connected(&self, name: &str) {
        let end = tokio::time::Instant::now() + Duration::from_secs(20);
        while !self
            .linked
            .machines()
            .iter()
            .any(|m| m.name == name && m.reachable)
        {
            let machine = self.linked.machines();
            assert!(tokio::time::Instant::now() < end, "still away: {machine:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub async fn away(&self, name: &str) {
        eventually(&format!("{name} away"), || !self.machine(name).reachable).await;
    }

    pub fn notes(&self) -> Vec<(String, String)> {
        locked(&self.notices)
            .iter()
            .map(|n| (n.session.clone(), n.attention.text.clone()))
            .collect()
    }

    pub fn key(&self) -> Identity {
        Identity::load_or_create(&self.dir.path().join("link")).unwrap()
    }
}

/// What a person types on the main one.
pub fn typed(address: &str, code: &str) -> Add {
    Add {
        address: address.into(),
        code: Some(code.into()),
        replace: false,
    }
}

pub fn waiting(added: Added) -> String {
    match added {
        Added::WaitingForApproval { id, .. } => id,
        other => panic!("not waiting: {other:?}"),
    }
}

/// Pairs over `through`, or directly.
pub async fn pair(main: &Node, machine: &mut Node, through: Option<&Proxy>) {
    let (address, code) = machine.invite().await;
    let address = match through {
        Some(proxy) => {
            proxy.to(address);
            proxy.address
        }
        None => address,
    };
    let added = main
        .linked
        .add(typed(&address.to_string(), &code))
        .await
        .unwrap();
    let id = waiting(added);
    let request = machine.linked.upstream().request.unwrap();
    machine.linked.answer(&request.id, true).await.unwrap();
    loop {
        match main.linked.added(&id).await.unwrap() {
            Added::WaitingForApproval { .. } => {}
            Added::Connected { .. } => break,
            other => panic!("{other:?}"),
        }
    }
    main.connected(&machine.name).await;
}

pub async fn two() -> (Node, Node) {
    let main = Node::new("home");
    let mut mini = Node::new("mini");
    pair(&main, &mut mini, None).await;
    (main, mini)
}

/// A client with any key, to try what the real one never would.
pub fn client(identity: &Identity, address: SocketAddr, expect: Option<KeyHash>) -> Client {
    Client::new(
        Address::parse(&address.to_string()).unwrap(),
        Arc::new(Keys::with(identity)),
        expect.map_or(Expect::Anyone, Expect::Only),
        quick().client,
    )
}

#[derive(Clone, Copy, PartialEq)]
pub enum Wire {
    Open,
    /// Connections break and new ones are closed at once.
    Cut,
    /// Everything stays connected and nothing arrives.
    Silent,
    /// New connections take a third of a second longer.
    Late,
    /// What is connected stays so; new connections are closed at once.
    Closed,
}

/// Carries bytes between a main one and a machine without looking at them.
pub struct Proxy {
    pub address: SocketAddr,
    target: watch::Sender<Option<SocketAddr>>,
    later: Arc<Mutex<Option<SocketAddr>>>,
    wire: watch::Sender<Wire>,
    /// Bytes carried so far.
    pub carried: Arc<AtomicU64>,
    _stop: tokio_util::sync::DropGuard,
}

impl Proxy {
    pub async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let target = watch::Sender::new(None);
        let wire = watch::Sender::new(Wire::Open);
        let stop = CancellationToken::new();
        let (targets, wires, stopped) = (target.subscribe(), wire.subscribe(), stop.clone());
        let carried = Arc::new(AtomicU64::new(0));
        let count = carried.clone();
        let later = Arc::new(Mutex::new(None));
        let (next, turn) = (later.clone(), target.clone());
        tokio::spawn(async move {
            loop {
                let (socket, _) = tokio::select! {
                    () = stopped.cancelled() => return,
                    accepted = listener.accept() => accepted.unwrap(),
                };
                let mut wires = wires.clone();
                let target = *targets.borrow();
                if matches!(*wires.borrow(), Wire::Cut | Wire::Closed) {
                    continue;
                }
                if let Some(next) = next.lock().unwrap().take() {
                    turn.send_replace(Some(next));
                }
                let (stopped, count) = (stopped.clone(), count.clone());
                let late = *wires.borrow() == Wire::Late;
                tokio::spawn(async move {
                    if late {
                        tokio::time::sleep(Duration::from_millis(330)).await;
                    }
                    let Ok(other) = TcpStream::connect(target.unwrap()).await else {
                        return;
                    };
                    let (ar, aw) = socket.into_split();
                    let (br, bw) = other.into_split();
                    let one = carry(ar, bw, wires.clone(), &count);
                    let two = carry(br, aw, wires.clone(), &count);
                    tokio::select! {
                        () = stopped.cancelled() => {}
                        () = one => {}
                        () = two => {}
                        _ = wires.wait_for(|w| *w == Wire::Cut) => {}
                    }
                });
            }
        });
        Self {
            address,
            target,
            later,
            wire,
            carried,
            _stop: stop.drop_guard(),
        }
    }

    pub fn to(&self, address: SocketAddr) {
        self.target.send_replace(Some(address));
    }

    /// From the second connection on.
    pub fn then(&self, address: SocketAddr) {
        *self.later.lock().unwrap() = Some(address);
    }

    pub fn set(&self, wire: Wire) {
        self.wire.send_replace(wire);
    }
}

async fn carry(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    mut wire: watch::Receiver<Wire>,
    count: &AtomicU64,
) {
    let mut buffer = vec![0; 16 * 1024];
    loop {
        let read = from.read(&mut buffer).await;
        let _ = wire.wait_for(|w| *w != Wire::Silent).await;
        count.fetch_add(*read.as_ref().unwrap_or(&0) as u64, Ordering::Relaxed);
        match read {
            Ok(n) if n > 0 && to.write_all(&buffer[..n]).await.is_ok() => {}
            _ => return,
        }
    }
}

/// A request to a `puppet`, such as `GET hello`.
pub struct Asked {
    pub what: String,
    pub body: Vec<u8>,
    pub from: KeyHash,
}

pub enum Reply {
    Json(u16, Vec<u8>),
    /// An event stream that says this over and over, as fast as it is read.
    Flood(Vec<u8>),
    /// The same with a body that takes a while to come.
    Late(Duration, Box<Reply>),
}

pub fn ok(value: &impl serde::Serialize) -> Reply {
    Reply::Json(200, serde_json::to_vec(value).unwrap())
}

/// What a machine without anything answers.
pub fn nothing(what: &str) -> Reply {
    match what {
        "GET hello" => ok(&Hello {
            protocol: PROTOCOL,
            version: "1".into(),
            boot: "b".into(),
            name: "evil".into(),
        }),
        "GET usage" => ok(&UsageAnswer::default()),
        "GET events" => Reply::Flood(Vec::new()),
        _ => ok(&serde_json::json!([])),
    }
}

/// Something that speaks the link's TLS with that key, and beyond that says what a test wants.
pub async fn puppet(
    identity: &Identity,
    at: SocketAddr,
    answer: impl Fn(Asked) -> Reply + Send + Sync + 'static,
) -> SocketAddr {
    let acceptor = tokio_rustls::TlsAcceptor::from(tls::server(identity).unwrap());
    let listener = TcpListener::bind(at).await.unwrap();
    let address = listener.local_addr().unwrap();
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let (acceptor, answer) = (acceptor.clone(), answer.clone());
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(socket).await else {
                    return;
                };
                let from = tls::peer_key(stream.get_ref().1).unwrap();
                let Some((what, body)) = read_request(&mut stream).await else {
                    return;
                };
                let (after, reply) = match answer(Asked { what, body, from }) {
                    Reply::Late(after, reply) => (after, *reply),
                    reply => (Duration::ZERO, reply),
                };
                match reply {
                    Reply::Late(..) => unreachable!("late once"),
                    Reply::Json(status, body) => {
                        tokio::time::sleep(after).await;
                        let head = format!(
                            "HTTP/1.1 {status} X\r\ncontent-length: {}\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(&[head.into_bytes(), body].concat()).await;
                        let _ = stream.shutdown().await;
                    }
                    Reply::Flood(events) => {
                        let _ = stream.write_all(b"HTTP/1.1 200 X\r\n\r\n").await;
                        tokio::time::sleep(after).await;
                        let quiet = events.is_empty();
                        while stream.write_all(&events).await.is_ok() {
                            if quiet {
                                std::future::pending::<()>().await;
                            }
                        }
                    }
                }
            });
        }
    });
    address
}

async fn read_request(stream: &mut (impl AsyncRead + Unpin)) -> Option<(String, Vec<u8>)> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.ok()?);
    }
    let head = String::from_utf8(head).unwrap();
    let length = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length: "))
        .map_or(0, |n| n.parse().unwrap());
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await.ok()?;
    let what = head.split(" HTTP/").next()?.replace("/link/v1/", "");
    Some((what, body))
}

/// A main one with the machine `evil`, which is a `puppet` from then on.
pub async fn with_puppet(
    times: Times,
    answer: impl Fn(Asked) -> Reply + Send + Sync + 'static,
) -> (Node, Node) {
    let main = Node::with("home", times);
    let mut evil = Node::new("evil");
    pair(&main, &mut evil, None).await;
    evil.stop().await;
    main.away("evil").await;
    puppet(&evil.key(), evil.address(), answer).await;
    (main, evil)
}
