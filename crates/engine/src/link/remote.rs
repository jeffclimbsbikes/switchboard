//! One machine as the main switchboard knows it: what it last said, whether it answers, and the task that keeps
//! both up to date. Everything a machine says is checked here and only ever counts for that machine.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use ring::rand::{SecureRandom, SystemRandom};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Notify, broadcast, watch};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_util::sync::CancellationToken;

use super::client::{Call, CallError, Client, EventStream, Trouble};
use super::events::parse_id;
use super::keys::{KeyHash, write_private};
use super::wire::{Hello, PROTOCOL, UsageAnswer, good_id, plain_text, shorten};
use super::{Machine, Notice, Notify as NotifyFn};
use crate::api::{Account, Error, ErrorCode, SessionChange};
use crate::types::{AgentInfo, DashboardSession, SessionState, SessionView, WorkspaceInfo};

const MOST_AGENTS: usize = 200;
const MOST_SESSIONS: usize = 5_000;
const MOST_HELD: usize = 100;
const CACHE_LIMIT: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct RemoteTimes {
    /// Everything is read again this often, events or not.
    pub refresh: Duration,
    /// Sessions are read again this long after one changed.
    pub settle: Duration,
    pub pause_min: Duration,
    pub pause_max: Duration,
    /// How long a call to a machine that is away waits for one more attempt.
    pub probe: Duration,
}

impl Default for RemoteTimes {
    fn default() -> Self {
        Self {
            refresh: Duration::from_secs(30),
            settle: Duration::from_secs(1),
            pause_min: Duration::from_secs(1),
            pause_max: Duration::from_secs(60),
            probe: Duration::from_secs(2),
        }
    }
}

#[derive(Clone)]
pub struct Row {
    pub it: DashboardSession,
    /// `View::clock` when something newer than a list told us about it.
    touched: u64,
}

#[derive(Default)]
pub struct View {
    pub up: bool,
    pub reason: Option<String>,
    trouble: Option<Trouble>,
    pub version: Option<String>,
    pub agents: Vec<AgentInfo>,
    pub workspaces: Vec<WorkspaceInfo>,
    pub sessions: Vec<Row>,
    pub accounts: Vec<Account>,
    pub usage: UsageAnswer,
    last_event: Option<String>,
    clock: u64,
    /// When to read the sessions again.
    due: Option<Instant>,
    /// Changes of sessions not listed yet, passed on once the list says more.
    held: Vec<SessionChange>,
    saved: u64,
}

impl View {
    pub fn row(&self, name: &str) -> Option<&DashboardSession> {
        self.sessions
            .iter()
            .find(|r| r.it.name == name)
            .map(|r| &r.it)
    }

    fn touch(&mut self, name: &str) -> Option<&mut DashboardSession> {
        self.clock += 1;
        let clock = self.clock;
        let row = self.sessions.iter_mut().find(|r| r.it.name == name)?;
        row.touched = clock;
        Some(&mut row.it)
    }
}

/// What a machine said last, for the time it is away.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    agents: Vec<Value>,
    workspaces: Vec<Value>,
    sessions: Vec<Value>,
    accounts: Vec<Value>,
    #[serde(default)]
    last_event: Option<String>,
    #[serde(default)]
    plain: Vec<String>,
}

/// Which machine a session name without a machine in front belongs to. The first to use a name keeps it as long
/// as it has the session, so no machine can take over what a person already calls by that name.
#[derive(Default)]
pub struct PlainNames(Mutex<HashMap<String, KeyHash>>);

impl PlainNames {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, KeyHash>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn claim(&self, key: KeyHash, new: impl IntoIterator<Item = String>) {
        let mut names = self.lock();
        for name in new {
            names.entry(name).or_insert(key);
        }
    }

    fn keep(&self, key: KeyHash, still: &HashSet<&str>) {
        self.lock()
            .retain(|name, holder| *holder != key || still.contains(name.as_str()));
    }

    pub fn holder(&self, name: &str) -> Option<KeyHash> {
        self.lock().get(name).copied()
    }

    fn of(&self, key: KeyHash) -> Vec<String> {
        let mut names: Vec<String> = self
            .lock()
            .iter()
            .filter(|(_, holder)| **holder == key)
            .map(|(name, _)| name.clone())
            .collect();
        names.sort();
        names
    }
}

/// What all machines share.
pub struct Outlet {
    pub plain: PlainNames,
    pub changes: broadcast::Sender<SessionChange>,
    pub notify: NotifyFn,
    /// The names of this machine's own sessions.
    pub local: Box<dyn Fn() -> HashSet<String> + Send + Sync>,
}

/// Notices of one machine, so that a broken one cannot flood a phone: twenty at once, then one every ten seconds.
struct Allowance {
    left: f64,
    at: Instant,
}

impl Allowance {
    const MOST: f64 = 20.0;

    fn take(&mut self) -> bool {
        let now = Instant::now();
        let gained = now.duration_since(self.at).as_secs_f64() / 10.0;
        self.left = (self.left + gained).min(Self::MOST);
        self.at = now;
        let ok = self.left >= 1.0;
        if ok {
            self.left -= 1.0;
        }
        ok
    }
}

pub struct Remote {
    pub name: String,
    pub key: KeyHash,
    pub client: Client,
    pub cancel: CancellationToken,
    times: RemoteTimes,
    cache: PathBuf,
    outlet: Arc<Outlet>,
    view: Mutex<View>,
    allowance: Mutex<Allowance>,
    /// Whether it answers, and how many attempts have failed.
    status: watch::Sender<(bool, u64)>,
    dial_now: Notify,
    read_again: Notify,
    broken: Notify,
}

pub fn unreachable(name: &str) -> Error {
    Error::new(
        ErrorCode::Unreachable,
        format!(
            "{name} is not answering; its sessions keep running there and come back when it does."
        ),
    )
}

/// Turns what a machine sent as a list into the entries that make sense.
fn entries<T: DeserializeOwned>(
    list: Vec<Value>,
    most: usize,
    good: impl Fn(&T) -> bool,
) -> Vec<T> {
    list.into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .filter(good)
        .take(most)
        .collect()
}

fn unique<T>(mut list: Vec<T>, id: impl Fn(&T) -> &str) -> Vec<T> {
    let mut seen = HashSet::new();
    list.retain(|item| seen.insert(id(item).to_owned()));
    list
}

fn cut(text: &mut String, max: usize) {
    if text.len() > max {
        *text = shorten(text, max).into_owned();
    }
}

fn good_agents(list: Vec<Value>) -> Vec<AgentInfo> {
    let mut agents = unique(
        entries(list, MOST_AGENTS, |a: &AgentInfo| good_id(&a.id)),
        |a| &a.id,
    );
    for text in agents.iter_mut().filter_map(|a| a.description.as_mut()) {
        cut(text, 2_000);
    }
    agents
}

fn good_workspaces(list: Vec<Value>) -> Vec<WorkspaceInfo> {
    let mut workspaces = unique(
        entries(list, MOST_AGENTS, |w: &WorkspaceInfo| good_id(&w.id)),
        |w| &w.id,
    );
    for w in &mut workspaces {
        cut(&mut w.path, 4_096);
        if let Some(text) = &mut w.description {
            cut(text, 2_000);
        }
    }
    workspaces
}

fn good_sessions(list: Vec<Value>) -> Vec<DashboardSession> {
    let mut sessions = unique(
        entries(list, MOST_SESSIONS, |s: &DashboardSession| {
            good_id(&s.name) && good_id(&s.agent) && good_id(&s.workspace)
        }),
        |s| &s.name,
    );
    for s in &mut sessions {
        cut(&mut s.title, 500);
        cut(&mut s.cwd, 4_096);
        s.activity.truncate(100);
        s.activity.iter_mut().for_each(|line| cut(line, 2_000));
        if let Some(line) = &mut s.last_activity {
            cut(line, 2_000);
        }
    }
    sessions
}

fn good_accounts(list: Vec<Value>) -> Vec<Account> {
    unique(entries(list, 20, |a: &Account| good_id(&a.id)), |a| &a.id)
}

impl Remote {
    pub fn new(
        name: String,
        key: KeyHash,
        client: Client,
        cache: PathBuf,
        times: RemoteTimes,
        outlet: Arc<Outlet>,
    ) -> Self {
        let remote = Self {
            name,
            key,
            client,
            cancel: CancellationToken::new(),
            times,
            cache,
            outlet,
            view: Mutex::new(View {
                reason: Some("not connected yet".into()),
                ..View::default()
            }),
            allowance: Mutex::new(Allowance {
                left: Allowance::MOST,
                at: Instant::now(),
            }),
            status: watch::Sender::new((false, 0)),
            dial_now: Notify::new(),
            read_again: Notify::new(),
            broken: Notify::new(),
        };
        remote.load();
        remote
    }

    pub fn view(&self) -> MutexGuard<'_, View> {
        self.view.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn machine(&self) -> Machine {
        let view = self.view();
        Machine {
            name: self.name.clone(),
            address: self.client.address.to_string(),
            reachable: view.up,
            reason: view.reason.clone().filter(|_| !view.up),
            version: view.version.clone(),
            agents: view.agents.iter().map(|a| self.inside(&a.id)).collect(),
        }
    }

    /// `claude` there is `mini/claude` here.
    pub fn inside(&self, id: &str) -> String {
        format!("{}/{id}", self.name)
    }

    /// What a session there is called here, next to this machine's own `local` ones.
    pub fn shown(&self, session: &str, local: &HashSet<String>) -> String {
        if self.outlet.plain.holder(session) == Some(self.key) && !local.contains(session) {
            session.to_owned()
        } else {
            self.inside(session)
        }
    }

    /// A session's owner there, as one of the callers here: sessions of programs started from here come back
    /// under the program's name, and programs of that machine itself are never mistaken for one from here.
    pub fn owner(&self, owner: &str) -> String {
        match owner.strip_prefix("program:") {
            Some(program) => match program.strip_prefix("main/") {
                Some(ours) => format!("program:{ours}"),
                None => format!("program:{}/{program}", self.name),
            },
            None => shorten(owner, 254).into_owned(),
        }
    }

    // ---- the cache -----------------------------------------------------------------------------------------

    fn load(&self) {
        let small = std::fs::metadata(&self.cache).is_ok_and(|m| m.len() <= CACHE_LIMIT);
        let read = || serde_json::from_slice(&std::fs::read(&self.cache).ok()?).ok();
        let Some(saved): Option<Saved> = small.then(read).flatten() else {
            return;
        };
        let mut view = self.view();
        view.agents = good_agents(saved.agents);
        view.workspaces = good_workspaces(saved.workspaces);
        view.accounts = good_accounts(saved.accounts);
        view.last_event = saved.last_event;
        view.sessions = good_sessions(saved.sessions)
            .into_iter()
            .map(|it| Row { it, touched: 0 })
            .collect();
        self.outlet.plain.claim(self.key, saved.plain);
    }

    fn save(&self) {
        let plain = self.outlet.plain.of(self.key);
        let bytes = {
            let mut view = self.view();
            let sessions: Vec<&DashboardSession> = view.sessions.iter().map(|r| &r.it).collect();
            let saved = serde_json::json!({
                "agents": view.agents,
                "workspaces": view.workspaces,
                "sessions": sessions,
                "accounts": view.accounts,
                "last_event": view.last_event,
                "plain": plain,
            });
            let Ok(bytes) = serde_json::to_vec(&saved) else {
                return;
            };
            let print = {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut hasher = DefaultHasher::new();
                bytes.hash(&mut hasher);
                hasher.finish()
            };
            if view.saved == print {
                return;
            }
            view.saved = print;
            bytes
        };
        if let Err(e) = write_private(&self.cache, &bytes) {
            tracing::warn!("{e:#}");
        }
    }

    /// Only after `run` has ended, or it could be written again.
    pub fn forget(&self) {
        let _ = std::fs::remove_file(&self.cache);
        self.outlet.plain.keep(self.key, &HashSet::new());
    }

    // ---- the connection ------------------------------------------------------------------------------------

    /// Keeps the event stream open until `cancel`, dialling again with growing pauses.
    pub async fn run(self: Arc<Self>) {
        let mut pause = self.times.pause_min;
        loop {
            let began = Instant::now();
            let trouble = tokio::select! {
                () = self.cancel.cancelled() => break,
                trouble = self.connected() => trouble,
            };
            if self.view().up && began.elapsed() > self.times.pause_min * 10 {
                pause = self.times.pause_min;
            }
            self.down(trouble);
            tokio::select! {
                () = self.cancel.cancelled() => break,
                () = sleep(jitter(pause)) => pause = (pause * 2).min(self.times.pause_max),
                () = self.dial_now.notified() => {}
            }
        }
        self.save();
    }

    async fn connected(&self) -> Trouble {
        let last = self.view().last_event.clone();
        let opened = async {
            let hello: Hello = self.client.call(Call::get("hello")).await?;
            if hello.protocol != PROTOCOL {
                let theirs = hello.protocol;
                return Err(Trouble::Garbled(format!(
                    "it speaks link protocol {theirs}, this side {PROTOCOL}; update both"
                ))
                .into());
            }
            self.view().version = plain_text(&hello.version, 40);
            self.client.events(last.as_deref()).await
        };
        match opened.await {
            Ok(stream) => tokio::select! {
                trouble = self.listen(stream) => trouble,
                trouble = self.keep_fresh() => trouble,
                () = self.broken.notified() => Trouble::Down("the connection broke".into()),
            },
            Err(CallError::Trouble(trouble)) => trouble,
            Err(CallError::Refused { error, .. }) => Trouble::Garbled(error.message),
            Err(CallError::Account(error)) => Trouble::Garbled(error.message),
        }
    }

    async fn listen(&self, mut stream: EventStream) -> Trouble {
        loop {
            match stream.next().await {
                Ok(event) => match event.kind.as_str() {
                    "session" => self.heard(event.id.as_deref(), &event.data),
                    "resync" => self.read_soon(Duration::ZERO),
                    "removed" => return Trouble::NotPaired,
                    _ => {}
                },
                Err(trouble) => return trouble,
            }
        }
    }

    async fn keep_fresh(&self) -> Trouble {
        let mut everything = Instant::now();
        loop {
            let due = self.view().due;
            let next = due.map_or(everything, |d| d.min(everything));
            tokio::select! {
                () = sleep_until(next) => {}
                () = self.read_again.notified() => continue,
            }
            let all = everything <= Instant::now();
            let read = match all {
                true => self.read_everything().await,
                false => self.read_sessions().await,
            };
            if let Err(CallError::Trouble(trouble)) = read {
                return trouble;
            }
            if all {
                everything = Instant::now() + self.times.refresh;
                self.up();
            }
            // A flood of changes must not become a flood of requests.
            sleep(self.times.settle / 5).await;
        }
    }

    pub fn read_soon(&self, after: Duration) {
        let due = Instant::now() + after;
        let mut view = self.view();
        if view.due.is_none_or(|d| due < d) {
            view.due = Some(due);
            drop(view);
            self.read_again.notify_one();
        }
    }

    async fn read_everything(&self) -> Result<(), CallError> {
        let list = |path| self.client.call::<Vec<Value>>(Call::get(path));
        let (agents, workspaces, accounts, usage, sessions) = tokio::join!(
            list("agents"),
            list("workspaces"),
            list("accounts"),
            self.client.call::<UsageAnswer>(Call::get("usage")),
            self.read_sessions(),
        );
        {
            let mut view = self.view();
            view.agents = good_agents(agents?);
            view.workspaces = good_workspaces(workspaces?);
            view.accounts = good_accounts(accounts?);
            // Numbers for show: one that cannot be read is no reason to do without the machine.
            view.usage = match usage {
                Err(CallError::Trouble(t)) if !matches!(t, Trouble::Garbled(_)) => {
                    return Err(t.into());
                }
                usage => usage.unwrap_or_default(),
            };
        }
        sessions?;
        self.save();
        Ok(())
    }

    async fn read_sessions(&self) -> Result<(), CallError> {
        let clock = {
            let mut view = self.view();
            view.due = None;
            view.clock
        };
        let list = self.client.call(Call::get("sessions")).await?;
        let urgent = self.apply(clock, good_sessions(list));
        if urgent {
            self.save();
        }
        Ok(())
    }

    /// Takes over a list that was asked for at `clock`; what became known since then is newer than the list.
    fn apply(&self, clock: u64, list: Vec<DashboardSession>) -> bool {
        let held = {
            let mut view = self.view();
            let mut before: HashMap<String, Row> = view
                .sessions
                .drain(..)
                .map(|r| (r.it.name.clone(), r))
                .collect();
            let mut new = Vec::new();
            let mut rows = Vec::with_capacity(list.len());
            for it in list {
                match before.remove(&it.name) {
                    Some(row) if row.touched > clock => rows.push(row),
                    Some(row) => rows.push(Row { it, ..row }),
                    None => {
                        new.push(it.name.clone());
                        rows.push(Row { it, touched: 0 });
                    }
                }
            }
            rows.extend(before.into_values().filter(|r| r.touched > clock));
            view.sessions = rows;
            let names = view.sessions.iter().map(|r| r.it.name.as_str()).collect();
            self.outlet.plain.keep(self.key, &names);
            self.outlet.plain.claim(self.key, new);
            std::mem::take(&mut view.held)
        };
        let urgent = held.iter().any(|c| c.attention.is_some());
        self.pass_on(held);
        urgent
    }

    fn up(&self) {
        let was = {
            let mut view = self.view();
            view.reason = None;
            view.trouble = None;
            std::mem::replace(&mut view.up, true)
        };
        if !was {
            tracing::info!("{} is connected", self.name);
            self.status.send_modify(|(up, _)| *up = true);
            self.tell_all();
        }
    }

    fn down(&self, trouble: Trouble) {
        let reason = trouble.to_string();
        let (was, new) = {
            let mut view = self.view();
            view.trouble = Some(trouble);
            let new = view.reason.as_ref() != Some(&reason);
            view.reason = Some(reason.clone());
            (std::mem::replace(&mut view.up, false), new)
        };
        if was || new {
            tracing::warn!("{}: {reason}", self.name);
        }
        self.status.send_modify(|(up, failed)| {
            *up = false;
            *failed += 1;
        });
        if was {
            self.tell_all();
        }
    }

    /// Whether it answers has changed, which shows on each of its open sessions.
    fn tell_all(&self) {
        let open: Vec<SessionChange> = self
            .view()
            .sessions
            .iter()
            .filter(|r| r.it.state != SessionState::Closed)
            .map(|r| SessionChange {
                name: r.it.name.clone(),
                state: r.it.state,
                updated_at: r.it.updated_at.clone(),
                owner: r.it.owner.clone(),
                attention: None,
            })
            .collect();
        self.pass_on(open);
    }

    fn heard(&self, id: Option<&str>, data: &str) {
        {
            let mut view = self.view();
            if let Some((boot, n)) = id.and_then(parse_id) {
                let before = view.last_event.as_deref().and_then(parse_id);
                if before.is_some_and(|(b, last)| b == boot && n <= last) {
                    return;
                }
                view.last_event = Some(format!("{boot}:{n}"));
            }
        }
        let Ok(mut change) = serde_json::from_str::<SessionChange>(data) else {
            return;
        };
        if !good_id(&change.name) || change.updated_at.parse::<Timestamp>().is_err() {
            return;
        }
        if let Some(attention) = &mut change.attention {
            cut(&mut attention.text, 4_000);
        }
        let urgent = change.attention.is_some();
        let known = {
            let mut view = self.view();
            match view.touch(&change.name) {
                Some(row) => {
                    if row.state != change.state {
                        row.state_since = Some(change.updated_at.clone());
                    }
                    row.state = change.state;
                    row.updated_at = change.updated_at.clone();
                    if change.owner.is_none() {
                        change.owner = row.owner.clone();
                    }
                    true
                }
                None => {
                    if view.held.len() < MOST_HELD {
                        view.held.push(change.clone());
                    }
                    false
                }
            }
        };
        if known {
            self.pass_on(vec![change]);
        }
        self.read_soon(match urgent || !known {
            true => Duration::ZERO,
            false => self.times.settle,
        });
    }

    fn pass_on(&self, changes: Vec<SessionChange>) {
        if changes.is_empty() {
            return;
        }
        let local = (self.outlet.local)();
        for change in changes {
            let name = self.shown(&change.name, &local);
            if let Some(attention) = &change.attention
                && self.allowed()
            {
                (self.outlet.notify)(Notice {
                    session: name.clone(),
                    attention: attention.clone(),
                });
            }
            let _ = self.outlet.changes.send(SessionChange {
                owner: change.owner.as_deref().map(|o| self.owner(o)),
                name,
                ..change
            });
        }
    }

    fn allowed(&self) -> bool {
        let mut allowance = self
            .allowance
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        allowance.take()
    }

    // ---- calls ---------------------------------------------------------------------------------------------

    fn removed(&self) -> Error {
        Error::new(
            ErrorCode::Unreachable,
            format!("{} is no longer controlled from here.", self.name),
        )
    }

    /// What to say to someone who wants something from this machine while it cannot be used.
    pub fn away(&self) -> Error {
        match &self.view().trouble {
            Some(t @ (Trouble::WrongKey | Trouble::NotPaired | Trouble::Garbled(_))) => Error::new(
                ErrorCode::Unreachable,
                format!("{} cannot be used: {t}.", self.name),
            ),
            _ => unreachable(&self.name),
        }
    }

    /// Returns once the first attempt has worked or failed.
    pub async fn settled(&self, most: Duration) {
        let mut status = self.status.subscribe();
        let settled = status.wait_for(|(up, failed)| *up || *failed > 0);
        let _ = timeout(most, settled).await;
    }

    /// Fails at once while it is away, unless one more attempt just now brings it back.
    async fn ready(&self) -> Result<(), Error> {
        let mut status = self.status.subscribe();
        let (up, failed) = *status.borrow_and_update();
        if up {
            return Ok(());
        }
        self.dial_now.notify_waiters();
        let settled = status.wait_for(|(up, now)| *up || *now != failed);
        match timeout(self.times.probe, settled).await {
            Ok(Ok(status)) if status.0 => Ok(()),
            _ => Err(self.away()),
        }
    }

    pub async fn ask<T: DeserializeOwned>(&self, call: Call<'_>) -> Result<T, CallError> {
        let failed = |error: Error| CallError::Refused {
            code: String::new(),
            error,
        };
        let work = async {
            self.ready().await.map_err(failed)?;
            self.client.call(call).await
        };
        let answer = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(failed(self.removed())),
            answer = work => answer,
        };
        match answer {
            Err(CallError::Trouble(Trouble::Slow)) => Err(failed(Error::new(
                ErrorCode::Unreachable,
                format!(
                    "{} did not answer in time; what you asked for may still happen there.",
                    self.name
                ),
            ))),
            Err(CallError::Trouble(Trouble::Garbled(what))) => Err(failed(Error::new(
                ErrorCode::Unreachable,
                format!("{} sent something unexpected ({what}).", self.name),
            ))),
            Err(CallError::Trouble(_)) => {
                self.broken.notify_waiters();
                Err(failed(self.away()))
            }
            other => other,
        }
    }

    pub async fn call<T: DeserializeOwned>(&self, call: Call<'_>) -> Result<T, Error> {
        self.ask(call).await.map_err(|e| match e {
            CallError::Refused { error, .. } => error,
            CallError::Account(e) => Error::new(ErrorCode::BadInput, e.message),
            CallError::Trouble(_) => self.away(),
        })
    }

    // ---- what calls teach about sessions -------------------------------------------------------------------

    pub fn started(&self, view: &SessionView, cwd: String, owner: Option<String>) {
        let row = DashboardSession {
            name: view.session.clone(),
            agent: view.agent.clone(),
            workspace: view.workspace.clone(),
            title: view.title.clone(),
            state: view.state,
            created_at: view.created_at.clone(),
            updated_at: view.updated_at.clone(),
            queued: None,
            unreachable: None,
            cwd,
            model: None,
            owner,
            live: true,
            state_since: None,
            last_activity: None,
            activity: Vec::new(),
            pending: None,
            subagents: Default::default(),
            running_subagents: None,
        };
        let mut view = self.view();
        view.clock += 1;
        let touched = view.clock;
        self.outlet.plain.claim(self.key, [row.name.clone()]);
        view.sessions.retain(|r| r.it.name != row.name);
        view.sessions.push(Row { it: row, touched });
        drop(view);
        self.read_soon(self.times.settle);
    }

    pub fn learned(&self, name: &str, view: &SessionView) {
        if let Some(row) = self.view().touch(name) {
            if row.state != view.state {
                row.state_since = Some(view.updated_at.clone());
            }
            row.state = view.state;
            row.updated_at = view.updated_at.clone();
            row.title = view.title.clone();
            row.queued = view.queued;
        }
        self.read_soon(self.times.settle);
    }

    pub fn learned_state(&self, name: &str, state: SessionState) {
        let mut view = self.view();
        if view.row(name).is_some_and(|row| row.state != state)
            && let Some(row) = view.touch(name)
        {
            row.state = state;
            row.state_since = Some(crate::time::now());
        }
    }
}

/// Between half of `pause` and all of it, so that many main ones do not dial in step.
fn jitter(pause: Duration) -> Duration {
    let mut byte = [0];
    let _ = SystemRandom::new().fill(&mut byte);
    pause.mul_f64(0.5 + f64::from(byte[0]) / 512.0)
}
