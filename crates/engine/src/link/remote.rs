//! One machine as the main switchboard knows it: what it last said, whether it answers, and the task that keeps
//! both up to date. Everything a machine says is checked here and only ever counts for that machine.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use tokio::sync::{Notify, broadcast, watch};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_util::sync::CancellationToken;

use super::client::{Call, CallError, Client, EventStream, Fresh, Trouble};
use super::events::parse_id;
use super::keys::{KeyHash, Keys, write_private};
use super::names::{Names, OwnNames};
use super::pace::Pace;
use super::roster::Roster;
use super::wire::{
    AboveBody, Address, Below, CALLER_LIMIT, Entry, Hello, Link, List, PAIR_LIMIT, PROTOCOL,
    UsageAnswer, Who, cut_circle, fits, good_path, plain_text, quoted, shorten,
};
use super::within;
use super::{Notice, Notify as NotifyFn};
use crate::api::{Account, Error, ErrorCode, Program, SessionChange};
use crate::types::{AgentInfo, DashboardSession, SessionState, SessionView, WorkspaceInfo};

const MB: usize = 1024 * 1024;
const MOST_HELD: usize = 100;
const CACHE_LIMIT: u64 = 32 * 1024 * 1024;
/// Events taken from a machine: this many at once, then one after each pause. The rest waits in the connection.
const EVENTS_AT_ONCE: u32 = 1_000;
const EVENT_EVERY: Duration = Duration::from_millis(5);
/// Sessions of one machine whose plain changes are passed on together, and the pause after that.
const BATCH: usize = 20;
const BATCH_EVERY: Duration = Duration::from_millis(200);
/// Notices of one machine, so that a broken one cannot flood a phone.
const NOTICES_AT_ONCE: u32 = 20;
const NOTICE_EVERY: Duration = Duration::from_secs(10);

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

/// Why nothing goes over a link that closes a ring.
pub const LOOPED: &str = "a loop: it also controls this switchboard, directly or through others; nothing is passed on until one of them lets go";

/// Who is above this switchboard as far as links that are up say, nearest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chain {
    pub links: Vec<Link>,
    /// There may be more above the last one.
    pub partial: bool,
}

impl Chain {
    pub fn has(&self, key: KeyHash) -> bool {
        let key = key.to_string();
        self.links.iter().any(|l| l.key_hash == key)
    }
}

/// Which answer each list here came from, so that one that has not changed need not be sent again.
#[derive(Default)]
struct Tags {
    agents: Option<String>,
    workspaces: Option<String>,
    accounts: Option<String>,
    usage: Option<String>,
    below: Option<String>,
    /// And `View::clock` then: once a session has moved on, the list here is no longer that answer.
    sessions: Option<(String, u64)>,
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
    /// The machines below this one.
    pub below: Vec<Below>,
    /// It no longer lets this switchboard in, so nothing of it is passed further up.
    pub gone: bool,
    pub usage: UsageAnswer,
    /// Something other than sessions changed there: read everything soon.
    all_due: bool,
    last_event: Option<String>,
    clock: u64,
    /// When to read the sessions again.
    due: Option<Instant>,
    /// Changes of sessions not listed yet, each with `clock` then, passed on once a list says more.
    held: Vec<(u64, SessionChange)>,
    saved: u64,
    tags: Tags,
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

    /// Agents as a change just left them, not as the machine last listed them.
    pub fn change_agents(&mut self) -> &mut Vec<AgentInfo> {
        self.tags.agents = None;
        &mut self.agents
    }
}

/// What a machine said last, for the time it is away.
#[derive(Deserialize)]
struct Saved {
    agents: List<AgentInfo>,
    workspaces: List<WorkspaceInfo>,
    sessions: List<DashboardSession>,
    accounts: List<Account>,
    #[serde(default)]
    last_event: Option<String>,
    #[serde(default)]
    plain: Vec<String>,
    #[serde(default)]
    below: List<Below>,
    #[serde(default)]
    gone: bool,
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
    /// Session changes as this switchboard's own front ends name them.
    pub changes: broadcast::Sender<SessionChange>,
    /// The same as the one above is told them: anything from further down under its full name.
    pub offered: broadcast::Sender<SessionChange>,
    /// Bumped when what is offered changed in more than a session: the one above reads everything again.
    pub shape: watch::Sender<u64>,
    /// Who is above, set by the side that is controlled.
    pub above: watch::Sender<Chain>,
    pub me: Who,
    pub keys: Arc<Keys>,
    pub notify: NotifyFn,
    pub own: OwnNames,
    /// The programs that may use this switchboard.
    pub programs: Vec<Program>,
    pub roster: Roster,
}

/// Changes that only say where a session is now: of each session the latest is enough.
#[derive(Default)]
struct Outbox {
    changes: HashMap<String, SessionChange>,
    order: VecDeque<String>,
}

impl Outbox {
    fn put(&mut self, change: SessionChange) {
        let name = change.name.clone();
        if self.changes.insert(name.clone(), change).is_none() {
            self.order.push_back(name);
        }
    }

    /// Something newer about it is told already.
    fn skip(&mut self, name: &str) {
        if self.changes.remove(name).is_some() {
            self.order.retain(|n| n != name);
        }
    }

    fn take(&mut self, most: usize) -> Vec<SessionChange> {
        let names = self.order.drain(..most.min(self.order.len()));
        names.filter_map(|n| self.changes.remove(&n)).collect()
    }
}

pub struct Remote {
    pub name: String,
    pub key: KeyHash,
    pub client: Client,
    pub cancel: CancellationToken,
    times: RemoteTimes,
    /// `None` when there is no safe place for it.
    cache: Option<PathBuf>,
    outlet: Arc<Outlet>,
    view: Mutex<View>,
    notices: Mutex<Pace>,
    outbox: Mutex<Outbox>,
    to_tell: Notify,
    /// Whether it answers, and how many attempts have failed.
    status: watch::Sender<(bool, u64)>,
    dial_now: Notify,
    moved: Notify,
    read_again: Notify,
}

pub fn unreachable(name: &str) -> Error {
    Error::about(
        ErrorCode::Unreachable,
        name,
        " is not answering; its sessions keep running there and come back when it does.",
    )
}

fn cut(text: &mut String, max: usize) {
    if text.len() > max {
        *text = shorten(text, max).into_owned();
    }
}

impl Entry for AgentInfo {
    const MOST: usize = 200;

    fn id(&self) -> &str {
        &self.id
    }

    fn checked(mut self) -> Option<Self> {
        if let Some(text) = &mut self.description {
            cut(text, 2_000);
        }
        if self.workspace.as_deref().is_some_and(|w| !good_path(w)) {
            self.workspace = None;
        }
        good_path(&self.id).then_some(self)
    }
}

impl Entry for WorkspaceInfo {
    const MOST: usize = 200;

    fn id(&self) -> &str {
        &self.id
    }

    fn checked(mut self) -> Option<Self> {
        cut(&mut self.path, 4_096);
        if let Some(text) = &mut self.description {
            cut(text, 2_000);
        }
        good_path(&self.id).then_some(self)
    }
}

impl Entry for DashboardSession {
    const MOST: usize = 5_000;

    fn id(&self) -> &str {
        &self.name
    }

    fn checked(mut self) -> Option<Self> {
        cut(&mut self.title, 500);
        cut(&mut self.cwd, 4_096);
        self.activity.truncate(100);
        self.activity.iter_mut().for_each(|line| cut(line, 2_000));
        if let Some(line) = &mut self.last_activity {
            cut(line, 2_000);
        }
        let good = good_path(&self.name) && good_path(&self.agent) && good_path(&self.workspace);
        good.then_some(self)
    }
}

impl Entry for Account {
    const MOST: usize = 20;

    fn id(&self) -> &str {
        &self.id
    }

    fn checked(mut self) -> Option<Self> {
        self.agents.retain(|a| good_path(a));
        self.agents.truncate(AgentInfo::MOST);
        good_path(&self.id).then_some(self)
    }
}

impl Remote {
    pub fn new(
        name: String,
        key: KeyHash,
        client: Client,
        cache: Option<PathBuf>,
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
            notices: Mutex::new(Pace::new(NOTICES_AT_ONCE, NOTICE_EVERY)),
            outbox: Mutex::default(),
            to_tell: Notify::new(),
            status: watch::Sender::new((false, 0)),
            dial_now: Notify::new(),
            moved: Notify::new(),
            read_again: Notify::new(),
        };
        remote.load();
        remote
    }

    pub fn view(&self) -> MutexGuard<'_, View> {
        locked(&self.view)
    }

    /// Whether it is also above this switchboard, so that using it would go in a circle.
    pub fn ringed(&self) -> bool {
        self.outlet.above.borrow().has(self.key)
    }

    /// Whether something it calls `id` can be called by a name here.
    fn fits(&self, id: &str) -> bool {
        fits(&self.name, id)
    }

    /// `claude` there is `mini/claude` here.
    pub fn inside(&self, id: &str) -> String {
        format!("{}/{id}", self.name)
    }

    /// What a session there is called here, next to this machine's `own` ones. Without those it is what the one
    /// above is told, which never changes: the full name.
    pub fn shown(&self, session: &str, own: Option<&Names>) -> String {
        let plain = own.is_some_and(|own| {
            self.outlet.plain.holder(session) == Some(self.key) && !own.contains(session)
        });
        match plain {
            true => session.to_owned(),
            false => self.inside(session),
        }
    }

    /// The owner of a session with that agent and workspace there, as one of the callers here. A program from here
    /// gets back what it started, but only with an agent and in a workspace it may use. Programs of that machine
    /// itself are never mistaken for one from here. `main/…` of `main/…` is a program from above that was passed
    /// down: whether it may use this is for the switchboard that has it in its config.
    pub fn owner(&self, owner: &str, agent: &str, workspace: &str) -> String {
        let Some(program) = owner.strip_prefix("program:") else {
            return shorten(owner, 254).into_owned();
        };
        let ours = program.strip_prefix("main/").filter(|ours| {
            let known = self.outlet.programs.iter().find(|p| p.name == *ours);
            ours.starts_with("main/")
                || known.is_some_and(|p| p.may_use(&self.inside(agent), &self.inside(workspace)))
        });
        match ours {
            Some(ours) => format!("program:{}", shorten(ours, CALLER_LIMIT)),
            None => format!("program:{}/{}", self.name, shorten(program, CALLER_LIMIT)),
        }
    }

    // ---- the cache -----------------------------------------------------------------------------------------

    fn load(&self) {
        let Some(cache) = &self.cache else {
            return;
        };
        let small = std::fs::metadata(cache).is_ok_and(|m| m.len() <= CACHE_LIMIT);
        let read = || serde_json::from_slice(&std::fs::read(cache).ok()?).ok();
        let Some(saved): Option<Saved> = small.then(read).flatten() else {
            return;
        };
        let mut view = self.view();
        view.agents = self.fitting(saved.agents.0);
        view.workspaces = self.fitting(saved.workspaces.0);
        view.accounts = self.fitting(saved.accounts.0);
        view.below = self.fitting(saved.below.0);
        view.gone = saved.gone;
        view.last_event = saved.last_event;
        view.sessions = self
            .fitting(saved.sessions.0)
            .into_iter()
            .map(|it| Row { it, touched: 0 })
            .collect();
        self.outlet.plain.claim(self.key, saved.plain);
    }

    fn save(&self) {
        let Some(cache) = &self.cache else {
            return;
        };
        let plain = self.outlet.plain.of(self.key);
        let bytes = {
            let mut view = self.view();
            let sessions: Vec<&DashboardSession> = view.sessions.iter().map(|r| &r.it).collect();
            let saved = serde_json::json!({
                "agents": view.agents,
                "workspaces": view.workspaces,
                "sessions": sessions,
                "accounts": view.accounts,
                "below": view.below,
                "gone": view.gone,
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
        if let Err(e) = write_private(cache, &bytes) {
            tracing::warn!("{e:#}");
        }
    }

    /// Leaves out what cannot be called by a name here.
    fn fitting<T: Entry>(&self, mut list: Vec<T>) -> Vec<T> {
        list.retain(|entry| self.fits(entry.id()));
        list
    }

    /// Only after `run` has ended, or it could be written again.
    pub fn forget(&self) {
        if let Some(cache) = &self.cache {
            let _ = std::fs::remove_file(cache);
        }
        self.outlet.plain.keep(self.key, &HashSet::new());
    }

    // ---- the connection ------------------------------------------------------------------------------------

    /// Keeps the event stream open until `cancel`, dialling again with growing pauses.
    pub async fn run(self: Arc<Self>) {
        tokio::select! {
            () = self.stay() => {}
            () = self.tell_in_batches() => {}
        }
        self.save();
    }

    async fn stay(&self) {
        let mut pause = self.times.pause_min;
        loop {
            let began = Instant::now();
            let trouble = tokio::select! {
                () = self.cancel.cancelled() => break,
                trouble = self.connected() => trouble,
                () = self.moved.notified() => {
                    self.down(Trouble::Down("its address has changed".into()));
                    pause = self.times.pause_min;
                    continue;
                }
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
    }

    async fn connected(&self) -> Trouble {
        let last = {
            let mut view = self.view();
            view.tags = Tags::default();
            view.last_event.clone()
        };
        let opened = async {
            let hello: Hello = self.client.call(Call::get("hello").up_to(MB)).await?;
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
            Ok(stream) => {
                let mut listening = std::pin::pin!(self.listen(stream));
                let trouble = tokio::select! {
                    trouble = &mut listening => return trouble,
                    trouble = self.keep_fresh() => trouble,
                    never = self.tell_above() => match never {},
                };
                // Nobody answers there either after the machine let go of this switchboard, and only the
                // stream says so, once.
                match timeout(self.times.settle, listening).await {
                    Ok(Trouble::NotPaired) => Trouble::NotPaired,
                    _ => trouble,
                }
            }
            Err(CallError::Trouble(trouble)) => trouble,
            Err(CallError::Refused { error, .. }) => Trouble::Garbled(quoted(&error.message)),
            Err(CallError::Account(error)) => Trouble::Garbled(quoted(&error.message)),
        }
    }

    async fn listen(&self, mut stream: EventStream) -> Trouble {
        let mut pace = Pace::new(EVENTS_AT_ONCE, EVENT_EVERY);
        loop {
            while !pace.take() {
                sleep(EVENT_EVERY).await;
            }
            match stream.next().await {
                Ok(event) => match event.kind.as_str() {
                    "session" => self.heard(event.id.as_deref(), &event.data),
                    "start" if self.view().last_event.is_none() => {
                        let id = event.id.filter(|id| parse_id(id).is_some());
                        self.view().last_event = id;
                        self.save();
                    }
                    "resync" => self.read_soon(Duration::ZERO),
                    "changed" => self.read_all_soon(),
                    "removed" => return Trouble::NotPaired,
                    _ => {}
                },
                Err(trouble) => return trouble,
            }
        }
    }

    async fn keep_fresh(&self) -> Trouble {
        let mut everything = Instant::now();
        let mut last_all = Instant::now();
        loop {
            if std::mem::take(&mut self.view().all_due) {
                // However often it says so, once in a while is enough.
                everything = everything.min(last_all + self.times.settle);
            }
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
                last_all = Instant::now();
                everything = last_all + self.times.refresh;
                self.up();
            }
            // A flood of changes must not become a flood of requests.
            sleep(self.times.settle / 5).await;
        }
    }

    /// Tells the machine which others there are and who is above it, and again after every change.
    async fn tell_above(&self) -> Infallible {
        let mut others = self.outlet.roster.follow(self.key);
        let mut above = self.outlet.above.subscribe();
        let mut told = None;
        loop {
            let chain = above.borrow_and_update().clone();
            let now = (others.now(), self.chain_below(&chain), chain.partial);
            if told.as_ref() != Some(&now) {
                let (list, above_it, partial) = now.clone();
                let body = AboveBody {
                    others: List(list),
                    above: above_it,
                    partial,
                };
                let said = match Call::post("above", &body) {
                    Ok(call) => self.client.call::<IgnoredAny>(call.up_to(PAIR_LIMIT)).await,
                    Err(e) => Err(e),
                };
                match said {
                    Ok(_) => told = Some(now),
                    Err(e) if e.passing().is_some() => {
                        sleep(self.times.settle).await;
                        continue;
                    }
                    // It refused, and saying it again would not help. That is no reason to do without the machine.
                    Err(_) => std::future::pending().await,
                }
                // A machine that comes and goes all the time must not keep the others busy.
                sleep(self.times.settle).await;
            }
            tokio::select! {
                () = others.changed() => {}
                Ok(()) = above.changed() => {}
            }
        }
    }

    /// This switchboard and everyone above it.
    fn chain_below(&self, above: &Chain) -> Vec<Link> {
        let Ok(mine) = self.outlet.keys.get() else {
            return Vec::new();
        };
        let me = Link::new(&self.outlet.me, mine.hash());
        cut_circle([me].into_iter().chain(above.links.iter().cloned()))
    }

    fn read_all_soon(&self) {
        self.view().all_due = true;
        self.read_again.notify_one();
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
        let client = &self.client;
        let known = {
            let tags = &self.view().tags;
            let lists = [&tags.agents, &tags.workspaces, &tags.accounts, &tags.usage];
            (lists.map(Clone::clone), tags.below.clone())
        };
        let ([agents, workspaces, accounts, usage], below) = &known;
        // With hundreds of models each, agents take the most room.
        fn get<'a>(path: &'a str, known: &'a Option<String>, most: usize) -> Call<'a> {
            Call::get(path).up_to(most).known(known.as_deref())
        }
        let (agents, workspaces, accounts, usage, below, sessions) = tokio::join!(
            client.fresh::<List<AgentInfo>>(get("agents", agents, 4 * MB)),
            client.fresh::<List<WorkspaceInfo>>(get("workspaces", workspaces, MB)),
            client.fresh::<List<Account>>(get("accounts", accounts, MB)),
            client.fresh::<UsageAnswer>(get("usage", usage, 4 * MB)),
            client.fresh::<List<Below>>(get("machines", below, MB)),
            self.read_sessions(),
        );
        {
            let (agents, workspaces) = (agents?, workspaces?);
            let (accounts, below) = (accounts?, below?);
            // Numbers for show: one that cannot be read is no reason to do without the machine.
            let usage = match usage {
                Err(CallError::Trouble(t)) if !matches!(t, Trouble::Garbled(_)) => {
                    return Err(t.into());
                }
                usage => usage.unwrap_or_else(|_| Fresh::New(UsageAnswer::default(), None)),
            };
            let mut view = self.view();
            let view = &mut *view;
            let tags = &mut view.tags;
            let changed = [
                self.take(agents, &mut view.agents, &mut tags.agents),
                self.take(workspaces, &mut view.workspaces, &mut tags.workspaces),
                self.take(accounts, &mut view.accounts, &mut tags.accounts),
                self.take(below, &mut view.below, &mut tags.below),
            ];
            if let Fresh::New(new, tag) = usage {
                view.usage = new;
                view.usage.below.0.retain(|h| self.fits(&h.machine));
                tags.usage = tag;
            }
            if changed.contains(&true) {
                self.reshaped();
            }
        }
        sessions?;
        self.save();
        Ok(())
    }

    /// Takes over a list that came; true when it differs from the one here.
    fn take<T: Entry + PartialEq>(
        &self,
        read: Fresh<List<T>>,
        here: &mut Vec<T>,
        tag: &mut Option<String>,
    ) -> bool {
        let Fresh::New(list, new) = read else {
            return false;
        };
        let list = self.fitting(list.0);
        let changed = *here != list;
        *here = list;
        *tag = new;
        changed
    }

    async fn read_sessions(&self) -> Result<(), CallError> {
        let (clock, known) = {
            let mut view = self.view();
            view.due = None;
            let (clock, tag) = (view.clock, view.tags.sessions.as_ref());
            let tag = tag.filter(|(_, at)| *at == clock).map(|(t, _)| t.clone());
            (clock, tag)
        };
        let call = Call::get("sessions").known(known.as_deref());
        let (list, tag) = match self.client.fresh(call).await? {
            Fresh::Same => return Ok(()),
            Fresh::New(list, tag) => (list, tag),
        };
        let list: List<DashboardSession> = list;
        let urgent = self.apply(clock, self.fitting(list.0));
        self.view().tags.sessions = tag.map(|tag| (tag, clock));
        if urgent {
            self.save();
        }
        Ok(())
    }

    /// Takes over a list that was asked for at `clock`; what became known since then is newer than the list.
    fn apply(&self, clock: u64, list: Vec<DashboardSession>) -> bool {
        let (held, same) = {
            let mut view = self.view();
            let had: BTreeSet<String> = view.sessions.iter().map(|r| r.it.name.clone()).collect();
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
            // Only a machine's own sessions can go by their plain names.
            new.retain(|name| !name.contains('/'));
            self.outlet.plain.claim(self.key, new);
            let same = had.len() == view.sessions.len()
                && view.sessions.iter().all(|r| had.contains(&r.it.name));
            // One that came after this list was asked for waits for the next: this one may be from before the
            // session, and nobody would know yet whose it is.
            let (ready, later): (Vec<_>, Vec<_>) = std::mem::take(&mut view.held)
                .into_iter()
                .partition(|(at, c)| *at <= clock || view.row(&c.name).is_some());
            view.held = later;
            let held: Vec<SessionChange> = ready
                .into_iter()
                .map(|(_, change)| SessionChange {
                    owner: change
                        .owner
                        .or_else(|| view.row(&change.name)?.owner.clone()),
                    ..change
                })
                .collect();
            (held, same)
        };
        if !same {
            self.reshaped();
        }
        let urgent = held.iter().any(|c| c.attention.is_some());
        self.pass_on(held);
        urgent
    }

    fn up(&self) {
        let was = {
            let mut view = self.view();
            view.reason = None;
            view.trouble = None;
            view.gone = false;
            std::mem::replace(&mut view.up, true)
        };
        if !was {
            tracing::info!("{} is connected", self.name);
            self.status.send_modify(|(up, _)| *up = true);
            self.outlet.roster.online(self.key, true);
            self.tell_all();
            self.reshaped();
        }
    }

    fn down(&self, trouble: Trouble) {
        let reason = trouble.to_string();
        if matches!(trouble, Trouble::NotPaired | Trouble::WrongKey) {
            self.cut_off();
        }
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
            self.outlet.roster.online(self.key, false);
            self.tell_all();
            self.reshaped();
        }
    }

    /// It ended this switchboard's control: everything beyond it is forgotten, and it offers nothing further up.
    fn cut_off(&self) {
        {
            let mut view = self.view();
            if std::mem::replace(&mut view.gone, true) {
                return;
            }
            view.below.clear();
            view.usage.below.0.clear();
            view.agents.retain(|a| !a.id.contains('/'));
            view.workspaces.retain(|w| !w.id.contains('/'));
            view.accounts.retain(|a| !a.id.contains('/'));
            view.sessions.retain(|r| !r.it.name.contains('/'));
            let names = view.sessions.iter().map(|r| r.it.name.as_str()).collect();
            self.outlet.plain.keep(self.key, &names);
        }
        self.reshaped();
        self.save();
    }

    fn reshaped(&self) {
        self.outlet.shape.send_modify(|n| *n += 1);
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
        if !good_path(&change.name)
            || !self.fits(&change.name)
            || change.updated_at.parse::<Timestamp>().is_err()
        {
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
                        let at = view.clock;
                        view.held.push((at, change.clone()));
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

    /// What needs a person goes out at once, as often as `notices` allows; everything else waits for the next
    /// batch, where only the latest change of a session is left.
    fn pass_on(&self, changes: Vec<SessionChange>) {
        for mut change in changes {
            if change.attention.is_some() && locked(&self.notices).take() {
                locked(&self.outbox).skip(&change.name);
                self.tell(vec![change]);
                // `last_event` with it, or a restart would tell it again.
                self.save();
            } else {
                change.attention = None;
                locked(&self.outbox).put(change);
                self.to_tell.notify_one();
            }
        }
    }

    async fn tell_in_batches(&self) {
        loop {
            self.to_tell.notified().await;
            loop {
                let batch = locked(&self.outbox).take(BATCH);
                if batch.is_empty() {
                    break;
                }
                self.tell(batch);
                sleep(BATCH_EVERY).await;
            }
        }
    }

    fn tell(&self, changes: Vec<SessionChange>) {
        let own = self.outlet.own.read();
        for change in changes {
            let owner = change.owner.as_deref().and_then(|owner| {
                let view = self.view();
                let row = view.row(&change.name)?;
                Some(self.owner(owner, &row.agent, &row.workspace))
            });
            let name = self.shown(&change.name, Some(&own));
            let _ = self.outlet.offered.send(SessionChange {
                owner: owner.clone(),
                name: self.inside(&change.name),
                ..change.clone()
            });
            if let Some(attention) = &change.attention {
                (self.outlet.notify)(Notice {
                    session: name.clone(),
                    attention: attention.clone(),
                });
            }
            let _ = self.outlet.changes.send(SessionChange {
                owner,
                name,
                ..change
            });
        }
    }

    // ---- calls ---------------------------------------------------------------------------------------------

    fn about(&self, rest: impl std::fmt::Display) -> Error {
        Error::about(ErrorCode::Unreachable, &self.name, rest)
    }

    fn removed(&self) -> Error {
        self.about(" is no longer controlled from here.")
    }

    fn late(&self) -> Error {
        self.about(" was not asked: there was no time left.")
    }

    /// Connects anew, at the new address. Returns once that has worked, or after `most`.
    pub async fn move_to(&self, address: Address, most: Duration) {
        self.client.move_to(address);
        let mut status = self.status.subscribe();
        self.moved.notify_one();
        self.dial_now.notify_one();
        let again = async {
            let _ = status.wait_for(|(up, _)| !up).await;
            let _ = status.wait_for(|(up, _)| *up).await;
        };
        let _ = timeout(most, again).await;
    }

    /// Whether it answers, after one more attempt if it did not.
    pub async fn answers(&self) -> bool {
        self.ready().await.is_ok()
    }

    /// Waits until it has answered, which is true, or said that it does not know this switchboard.
    pub async fn first_word(&self) -> bool {
        let mut status = self.status.subscribe();
        let said = |up: bool| {
            let no = matches!(
                self.view().trouble,
                Some(Trouble::NotPaired | Trouble::WrongKey)
            );
            up || no
        };
        let heard = status.wait_for(|(up, _)| said(*up)).await;
        heard.is_ok_and(|status| status.0)
    }

    /// What to say to someone who wants something from this machine while it cannot be used.
    pub fn away(&self) -> Error {
        if self.ringed() {
            return self.about(format_args!(" cannot be used: {LOOPED}."));
        }
        match &self.view().trouble {
            Some(t @ (Trouble::WrongKey | Trouble::NotPaired | Trouble::Garbled(_))) => {
                self.about(format_args!(" cannot be used: {t}."))
            }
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
        let probe = within::left().map_or(self.times.probe, |left| left.min(self.times.probe));
        match timeout(probe, settled).await {
            Ok(Ok(status)) if status.0 => Ok(()),
            _ => Err(self.away()),
        }
    }

    /// Asks the machine once. A request that went out is never sent again, whatever becomes of the answer.
    pub async fn ask<T: DeserializeOwned>(&self, call: Call<'_>) -> Result<T, CallError> {
        let failed = |error: Error| CallError::Refused {
            code: String::new(),
            error,
        };
        if self.ringed() {
            return Err(failed(self.away()));
        }
        let changes = call.changes();
        let work = async {
            self.ready().await.map_err(failed)?;
            let own = call.time().unwrap_or(self.client.times.call);
            let time = within::cap(own).ok_or_else(|| failed(self.late()))?;
            let answer = self.client.call(call.within(time)).await;
            answer.map_err(|e| self.further_up(e))
        };
        let answer = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(failed(self.removed())),
            answer = work => answer,
        };
        let maybe = "; what you asked for may still happen there.";
        match answer {
            Err(CallError::Trouble(Trouble::Slow)) => Err(failed(
                self.about(format_args!(" did not answer in time{maybe}")),
            )),
            Err(CallError::Trouble(Trouble::Garbled(what))) => Err(failed(
                self.about(format_args!(" sent something unexpected ({what}).")),
            )),
            Err(CallError::Trouble(trouble)) => {
                // One call that failed is no reason to hang up; the next one will tell.
                self.read_soon(self.times.settle);
                Err(failed(match trouble {
                    Trouble::Lost if changes => {
                        self.about(format_args!(" broke off before answering{maybe}"))
                    }
                    _ => self.away(),
                }))
            }
            other => other,
        }
    }

    /// An error about something beyond the machine names it from here.
    fn further_up(&self, error: CallError) -> CallError {
        match error {
            CallError::Refused { mut error, code } => {
                if let Some(at) = error.at.take() {
                    let rest = &error.message[at.len()..];
                    let full = match at.is_empty() {
                        true => self.name.clone(),
                        false => self.inside(&at),
                    };
                    error = Error::about(error.code, &full, rest);
                }
                CallError::Refused { error, code }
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
        if !row.name.contains('/') {
            self.outlet.plain.claim(self.key, [row.name.clone()]);
        }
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

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Between half of `pause` and all of it, so that many main ones do not dial in step.
fn jitter(pause: Duration) -> Duration {
    let mut byte = [0];
    let _ = SystemRandom::new().fill(&mut byte);
    pause.mul_f64(0.5 + f64::from(byte[0]) / 512.0)
}
