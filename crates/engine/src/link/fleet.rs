//! This machine and the ones below it as one [`Core`]. A call goes to the machine its agent or session is on:
//! the first part of the name says which, and the rest is passed on. Without machines everything goes straight to
//! the local one.
//!
//! There are two views of it. This switchboard's own front ends see a session of a machine under its plain name
//! where that is free. The switchboard above sees [`Fleet::offered`], where what is further down always has its
//! full name, which leads to the same session for good.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::join_all;
use jiff::Timestamp;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::client::{Call, CallError};
use super::keys::{KeyHash, Keys};
use super::names::{Names, OwnNames};
use super::remote::{Chain, LOOPED, Outlet, PlainNames, Remote, unreachable};
use super::roster::Roster;
use super::wire::{
    Below, CodeBody, Entry, Hint, ModelBody, RespondBody, SendBody, StopBody, Who, fits, good_path,
    quoted, segment, shorten,
};
use super::within;
use super::{Machine, Notify, PickName};
use crate::api::{
    Account, AccountError, AccountErrorCode, AccountInfo, AccountResult, AccountStatus, Accounts,
    Caller, Core, DetailOptions, Error, ErrorCode, LoginOutcome, LoginStart, Program, Result,
    SendOptions, SessionChange, StartInput, StopMode, WaitOptions,
};
use crate::types::{
    AgentInfo, DashboardAgent, DashboardSession, DashboardSnapshot, HistoryEntry, HistoryQuery,
    HistoryResult, HistoryState, RefreshReport, SendResult, SessionDetail, SessionState,
    SessionSummary, SessionView, Skipped, StatusRow, UsageSnapshot, WaitResult, WorkspaceInfo,
};

const START_ATTEMPTS: usize = 6;
const HISTORY_TIME: Duration = Duration::from_secs(2);
const WAIT_SLACK: Duration = Duration::from_secs(5);
/// How far down the tree of machines is shown.
const SHOWN_DEPTH: usize = 32;
/// Machines named as not answering in one history.
const MOST_DOWN: usize = 64;
/// Where Claude Code sends a person to sign in, and the id it does that with.
const SIGN_IN_PAGES: [&str; 2] = [
    "https://claude.com/cai/oauth/authorize",
    "https://platform.claude.com/oauth/authorize",
];
const CLAUDE_CODE: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";

pub struct FleetOptions {
    pub local: Arc<dyn Core>,
    pub accounts: Arc<dyn Accounts>,
    /// How long `wait` waits when it is not told.
    pub max_wait: Duration,
    pub pick_name: PickName,
    pub notify: Notify,
    /// This machine's archive, if it has one.
    pub archive: Option<PathBuf>,
    pub programs: Vec<Program>,
    /// This switchboard, as it is told to the machines below.
    pub me: Who,
    pub keys: Arc<Keys>,
}

#[derive(Default)]
struct Tasks {
    open: bool,
    running: Vec<(KeyHash, JoinHandle<()>)>,
}

impl Tasks {
    fn run(&mut self, remote: &Arc<Remote>) {
        if self.open && !self.running.iter().any(|(key, _)| *key == remote.key) {
            let task = tokio::spawn(remote.clone().run());
            self.running.push((remote.key, task));
        }
    }
}

pub struct Fleet {
    shared: Arc<Shared>,
    /// The view of the switchboard above.
    offered: bool,
}

impl std::ops::Deref for Fleet {
    type Target = Shared;

    fn deref(&self) -> &Shared {
        &self.shared
    }
}

pub struct Shared {
    local: Arc<dyn Core>,
    accounts: Arc<dyn Accounts>,
    max_wait: Duration,
    pick_name: PickName,
    outlet: Arc<Outlet>,
    /// Replaced as a whole, so that a call works with one list from beginning to end.
    remotes: RwLock<Arc<Vec<Arc<Remote>>>>,
    tasks: Mutex<Tasks>,
    cancel: CancellationToken,
}

struct Target {
    remote: Arc<Remote>,
    /// The session's name there.
    name: String,
    /// Its agent and workspace there, when the session is listed.
    place: Option<(String, String)>,
}

impl Target {
    /// The agent and workspace of this session there. Who may see it depends on them, so what an answer says
    /// about them counts only when they are not known yet.
    fn place(&self, agent: String, workspace: String) -> (String, String) {
        self.place.clone().unwrap_or((agent, workspace))
    }
}

/// What the machine is told about who is asking.
fn asking(caller: &Caller) -> Option<String> {
    match &caller.program {
        Some(_) => caller.owner_tag(),
        None => caller.email.clone(),
    }
}

fn owner_of(remote: &Remote, row: &DashboardSession) -> Option<String> {
    let owner = row.owner.as_deref()?;
    Some(remote.owner(owner, &row.agent, &row.workspace))
}

/// A program sees a session of a machine only when it was allowed that very agent and workspace, whatever the
/// machine says.
fn sees(caller: &Caller, remote: &Remote, row: &DashboardSession) -> bool {
    caller.may_use(
        owner_of(remote, row).as_deref(),
        &remote.inside(&row.agent),
        &remote.inside(&row.workspace),
    )
}

/// Past sessions come without their owner: that the machine found them for this caller is all there is.
fn sees_past(caller: &Caller, remote: &Remote, e: &HistoryEntry) -> bool {
    caller.program.as_ref().is_none_or(|p| {
        let workspace = e.workspace.as_deref();
        workspace.is_some_and(|w| p.may_use(&remote.inside(&e.agent), &remote.inside(w)))
    })
}

fn list_ids<'a>(ids: impl Iterator<Item = &'a str>) -> String {
    ids.collect::<Vec<_>>().join(", ")
}

fn not_found(message: String) -> Error {
    Error::new(ErrorCode::NotFound, message)
}

/// Everything before the last `/`: the machine something is on, when it is not this one.
fn host_of(id: &str) -> Option<String> {
    id.rsplit_once('/').map(|(host, _)| host.to_owned())
}

/// Whether the machine or something on the way to it is not answering.
fn away(up: bool, theirs: Option<bool>) -> Option<bool> {
    (!up || theirs == Some(true)).then_some(true)
}

fn no_past(session: &str) -> Error {
    not_found(format!("There is no past session called {session}."))
}

/// A machine's view of one session, renamed. What it says about any other session does not count.
fn renamed(remote: &Remote, view: SessionView, session: String) -> SessionView {
    SessionView {
        session,
        agent: remote.inside(&view.agent),
        workspace: remote.inside(&view.workspace),
        unreachable: view.unreachable.filter(|away| *away),
        ..view
    }
}

impl Fleet {
    pub(super) fn new(o: FleetOptions) -> Arc<Self> {
        let (changes, _) = broadcast::channel(1_024);
        let (offered, _) = broadcast::channel(1_024);
        let shared = Shared {
            outlet: Arc::new(Outlet {
                plain: PlainNames::default(),
                changes,
                offered,
                shape: watch::Sender::new(0),
                above: watch::Sender::new(Chain::default()),
                me: o.me,
                keys: o.keys,
                notify: o.notify,
                own: OwnNames::new(o.local.clone(), o.archive),
                programs: o.programs,
                roster: Roster::default(),
            }),
            local: o.local,
            accounts: o.accounts,
            max_wait: o.max_wait,
            pick_name: o.pick_name,
            remotes: RwLock::default(),
            tasks: Mutex::default(),
            cancel: CancellationToken::new(),
        };
        Arc::new(Self {
            shared: Arc::new(shared),
            offered: false,
        })
    }

    /// The same machines as the switchboard above is to see them.
    pub(super) fn offered(&self) -> Arc<Self> {
        Arc::new(Self {
            shared: self.shared.clone(),
            offered: true,
        })
    }

    pub(super) fn open(&self) {
        tokio::spawn(follow(
            self.local.clone(),
            self.local.changes(),
            [self.outlet.changes.clone(), self.outlet.offered.clone()],
            self.cancel.clone(),
        ));
        let mut tasks = self.tasks();
        tasks.open = true;
        self.remotes().iter().for_each(|remote| tasks.run(remote));
    }

    pub(super) async fn settled(&self, most: Duration) {
        let remotes = self.remotes();
        futures_util::future::join_all(remotes.iter().map(|remote| remote.settled(most))).await;
    }

    pub(super) fn outlet(&self) -> Arc<Outlet> {
        self.outlet.clone()
    }

    fn replace(&self, change: impl FnOnce(&mut Vec<Arc<Remote>>)) {
        let mut remotes = self.remotes.write().unwrap_or_else(PoisonError::into_inner);
        let mut list = remotes.as_ref().clone();
        change(&mut list);
        *remotes = Arc::new(list);
    }

    pub(super) fn add(&self, remote: Remote) -> Arc<Remote> {
        let remote = Arc::new(remote);
        self.outlet.roster.join(remote.key, remote.name.clone());
        self.replace(|list| list.push(remote.clone()));
        self.tasks().run(&remote);
        self.reshaped();
        remote
    }

    /// Ends the connection and every call on it, and forgets what the machine said.
    pub(super) async fn remove(&self, remote: &Arc<Remote>) {
        self.replace(|list| list.retain(|r| r.key != remote.key));
        self.outlet.roster.leave(remote.key);
        remote.cancel.cancel();
        let task = {
            let running = &mut self.tasks().running;
            let at = running.iter().position(|(key, _)| *key == remote.key);
            at.map(|at| running.swap_remove(at).1)
        };
        if let Some(task) = task {
            let _ = task.await;
        }
        remote.forget();
        self.reshaped();
    }

    fn reshaped(&self) {
        self.outlet.shape.send_modify(|n| *n += 1);
    }

    pub(super) async fn shutdown(&self) {
        self.cancel.cancel();
        let running = std::mem::take(&mut self.tasks().running);
        for remote in self.remotes().iter() {
            remote.cancel.cancel();
        }
        for (_, task) in running {
            let _ = task.await;
        }
    }

    fn tasks(&self) -> std::sync::MutexGuard<'_, Tasks> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn remotes(&self) -> Arc<Vec<Arc<Remote>>> {
        self.remotes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The machines whose agents and sessions are part of this view. One that closes a ring has no part in
    /// either, and one that ended this switchboard's control is nothing to the one above.
    fn listed(&self) -> Vec<Arc<Remote>> {
        let remotes = self.remotes();
        let listed = |r: &&Arc<Remote>| !r.ringed() && !(self.offered && r.view().gone);
        remotes.iter().filter(listed).cloned().collect()
    }

    /// The machine a call for `name` goes to. One that cannot be used is found here too, to say why.
    fn routed(&self, name: &str) -> Option<Arc<Remote>> {
        let remote = self.remote(name)?;
        (!self.offered || (!remote.ringed() && !remote.view().gone)).then_some(remote)
    }

    /// A session's name here.
    fn named(&self, remote: &Remote, session: &str, own: &Names) -> String {
        remote.shown(session, (!self.offered).then_some(own))
    }

    /// The machines below as a tree. Whatever is beyond a link that does not work is not reachable, and says
    /// which link that is.
    pub fn machines(&self) -> Vec<Machine> {
        let remotes = self.remotes();
        remotes.iter().map(|r| self.machine(r)).collect()
    }

    pub(super) fn machine(&self, remote: &Remote) -> Machine {
        let ringed = remote.ringed();
        let view = remote.view();
        let mut nodes: Vec<(String, Machine)> = view
            .below
            .iter()
            .filter(|b| !ringed && b.machine.split('/').count() < SHOWN_DEPTH)
            .map(|b| {
                let node = Machine {
                    name: remote.inside(&b.machine),
                    address: None,
                    reachable: b.reachable,
                    reason: b.reason.as_deref().filter(|_| !b.reachable).map(quoted),
                    version: b.version.clone(),
                    agents: b.agents.iter().map(|a| remote.inside(a)).collect(),
                    below: Vec::new(),
                };
                (node.name.clone(), node)
            })
            .collect();
        let own = view.agents.iter().filter(|a| !a.id.contains('/'));
        let mut root = Machine {
            name: remote.name.clone(),
            address: Some(remote.client.address().to_string()),
            reachable: view.up && !ringed,
            reason: match ringed {
                true => Some(LOOPED.into()),
                false => view.reason.clone().filter(|_| !view.up),
            },
            version: view.version.clone(),
            agents: own.map(|a| remote.inside(&a.id)).collect(),
            below: Vec::new(),
        };
        // Deepest first, so that each has its own before it moves under its parent.
        nodes.sort_by_key(|(name, _)| name.split('/').count());
        while let Some((name, node)) = nodes.pop() {
            match host_of(&name) {
                Some(parent) if parent == root.name => root.below.insert(0, node),
                Some(parent) => {
                    let parent = nodes.iter_mut().find(|(n, _)| *n == parent);
                    // One without a parent in the list is left out.
                    if let Some((_, parent)) = parent {
                        parent.below.insert(0, node);
                    }
                }
                None => {}
            }
        }
        beyond(&mut root, None);
        root
    }

    /// The machines below, as the one above is told them: a list, by names from here down.
    pub(super) fn below(&self) -> Vec<Below> {
        let mut all = Vec::new();
        for remote in self.listed() {
            let view = remote.view();
            let own = view.agents.iter().filter(|a| !a.id.contains('/'));
            all.push(Below {
                machine: remote.name.clone(),
                reachable: view.up,
                reason: view.reason.clone().filter(|_| !view.up),
                version: view.version.clone(),
                agents: own.map(|a| remote.inside(&a.id)).collect(),
            });
            let further = view.below.iter();
            let further = further.filter(|b| fits(&remote.name, &b.machine));
            all.extend(further.map(|b| Below {
                machine: remote.inside(&b.machine),
                agents: b.agents.iter().map(|a| remote.inside(a)).collect(),
                ..b.clone()
            }));
        }
        all.truncate(Below::MOST);
        all
    }

    /// What the machines below say about their plan usage, each with its name from here.
    pub(super) fn hints(&self) -> Vec<Hint> {
        let mut all = Vec::new();
        for remote in self.listed() {
            let view = remote.view();
            if !view.up {
                continue;
            }
            if let Some(hint) = &view.usage.hint {
                all.push(Hint {
                    machine: remote.name.clone(),
                    hint: shorten(hint, 300).into_owned(),
                });
            }
            let further = view.usage.below.0.iter();
            all.extend(further.map(|h| Hint {
                machine: remote.inside(&h.machine),
                hint: h.hint.clone(),
            }));
        }
        all.truncate(Hint::MOST);
        all
    }

    pub(super) fn remote(&self, name: &str) -> Option<Arc<Remote>> {
        let remotes = self.remotes();
        remotes
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(name))
            .cloned()
    }

    // ---- views ---------------------------------------------------------------------------------------------

    fn agents_of(&self, remote: &Remote, caller: &Caller) -> Vec<AgentInfo> {
        let workspaces = self.workspaces_of(remote, caller);
        let view = remote.view();
        let mut agents = Vec::new();
        for a in &view.agents {
            let id = remote.inside(&a.id);
            let program = caller.program.as_ref();
            if program.is_some_and(|p| !p.agents.contains(&id)) {
                continue;
            }
            let workspace = a.workspace.as_ref().map(|w| remote.inside(w));
            agents.push(AgentInfo {
                host: host_of(&id),
                id,
                workspace: workspace.filter(|w| workspaces.iter().any(|x| x.id == *w)),
                unreachable: away(view.up, a.unreachable),
                default: false,
                ..a.clone()
            });
        }
        agents
    }

    /// Of each machine in there, one is the default.
    fn workspaces_of(&self, remote: &Remote, caller: &Caller) -> Vec<WorkspaceInfo> {
        let view = remote.view();
        let mut workspaces: Vec<WorkspaceInfo> = Vec::new();
        let mut defaults = HashSet::new();
        for w in &view.workspaces {
            let id = remote.inside(&w.id);
            let program = caller.program.as_ref();
            if program.is_some_and(|p| !p.workspaces.contains(&id)) {
                continue;
            }
            let host = host_of(&id);
            let default = w.default && defaults.insert(host.clone());
            workspaces.push(WorkspaceInfo {
                id,
                host,
                unreachable: away(view.up, w.unreachable),
                default,
                ..w.clone()
            });
        }
        for w in &mut workspaces {
            if defaults.insert(w.host.clone()) {
                w.default = true;
            }
        }
        workspaces
    }

    /// The sessions of a machine that `caller` may see, as they are called here.
    fn sessions_of(
        &self,
        remote: &Remote,
        caller: &Caller,
        own: &Names,
    ) -> Vec<(String, DashboardSession)> {
        let view = remote.view();
        view.sessions
            .iter()
            .map(|r| &r.it)
            .filter(|row| sees(caller, remote, row))
            .map(|row| {
                let shown = DashboardSession {
                    name: self.named(remote, &row.name, own),
                    agent: remote.inside(&row.agent),
                    workspace: remote.inside(&row.workspace),
                    owner: (!caller.restricted())
                        .then(|| owner_of(remote, row))
                        .flatten(),
                    unreachable: away(view.up, row.unreachable),
                    ..row.clone()
                };
                (row.name.clone(), shown)
            })
            .collect()
    }

    /// The usage a machine reports for its own agents and for the sessions in `names`.
    fn add_usage(
        &self,
        usage: &mut UsageSnapshot,
        remote: &Remote,
        agents: &HashSet<String>,
        names: &HashMap<String, String>,
    ) {
        let theirs = remote.view().usage.usage.clone();
        for mut a in theirs.agents {
            a.agent = remote.inside(&a.agent);
            if agents.contains(&a.agent) {
                usage.agents.push(a);
            }
        }
        for mut s in theirs.sessions {
            if let Some(name) = names.get(&s.name) {
                s.name = name.clone();
                s.agent = remote.inside(&s.agent);
                usage.sessions.push(s);
            }
        }
        if !agents.is_empty() {
            usage.claude = usage.claude.take().or(theirs.claude);
            usage.ollama = usage.ollama.take().or(theirs.ollama);
        }
    }

    // ---- routing -------------------------------------------------------------------------------------------

    /// The machine a session is on; `None` for one of this machine, and for one the caller may not see, so that
    /// the answer is the same as for one that does not exist.
    fn find(&self, session: &str, caller: &Caller) -> Option<Target> {
        let remotes = self.remotes();
        if remotes.is_empty() {
            return None;
        }
        let target = match session.split_once('/') {
            Some((machine, name)) => Target {
                remote: self.routed(machine)?,
                name: name.to_owned(),
                place: None,
            },
            None => {
                // The one above calls everything further down by its full name.
                if self.offered {
                    return None;
                }
                let holder = self.outlet.plain.holder(session)?;
                if self.outlet.own.read().contains(session) {
                    return None;
                }
                Target {
                    remote: remotes.iter().find(|r| r.key == holder)?.clone(),
                    name: session.to_owned(),
                    place: None,
                }
            }
        };
        let (visible, place) = match target.remote.view().row(&target.name) {
            Some(row) => (
                sees(caller, &target.remote, row),
                Some((row.agent.clone(), row.workspace.clone())),
            ),
            None => (!caller.restricted() && good_path(&target.name), None),
        };
        visible.then_some(Target { place, ..target })
    }

    /// A past session a program asks for by its full name: nothing here says whose it is, so the machine that
    /// has it does, and what it says is checked like any past session.
    fn find_past(&self, session: &str, caller: &Caller) -> Option<Target> {
        let (machine, name) = session.split_once('/')?;
        let remote = self.routed(machine)?;
        let past = caller.restricted() && remote.view().row(name).is_none() && good_path(name);
        past.then(|| Target {
            remote,
            name: name.to_owned(),
            place: None,
        })
    }

    /// Calls that may take the agent there a while to accept.
    fn patient(&self, remote: &Remote, attachments: bool) -> Duration {
        remote.client.times.call * if attachments { 9 } else { 3 }
    }

    async fn change(
        &self,
        target: &Target,
        caller: &Caller,
        action: &str,
        body: &impl serde::Serialize,
    ) -> Result<SessionView> {
        let path = format!("sessions/{}/{action}", segment(&target.name));
        let who = asking(caller);
        let call = Call::post(&path, body)
            .map_err(refused)?
            .on_behalf_of(who.as_deref())
            .within(self.patient(&target.remote, false));
        let view: SessionView = target.remote.call(call).await?;
        target.remote.learned(&target.name, &view);
        Ok(self.renamed(target, view))
    }

    fn shown(&self, target: &Target) -> String {
        self.named(&target.remote, &target.name, &self.outlet.own.read())
    }

    /// A machine's view of the session it was asked about.
    fn renamed(&self, target: &Target, view: SessionView) -> SessionView {
        let (agent, workspace) = target.place(view.agent, view.workspace);
        let view = SessionView {
            agent,
            workspace,
            ..view
        };
        renamed(&target.remote, view, self.shown(target))
    }

    /// The names of all sessions on the machines below, each without the machines in front.
    fn names_there(&self) -> HashSet<String> {
        let mut names = HashSet::new();
        for remote in self.remotes().iter() {
            let view = remote.view();
            let last = view.sessions.iter().map(|r| r.it.name.rsplit('/').next());
            names.extend(last.flatten().map(str::to_owned));
        }
        names
    }

    async fn start_here(&self, input: StartInput, caller: &Caller) -> Result<SessionView> {
        if input.name.is_none() && !self.remotes().is_empty() {
            let mut used = self.names_there();
            used.extend(self.outlet.own.live());
            for _ in 0..START_ATTEMPTS {
                let name = (self.pick_name)(&used);
                let named = StartInput {
                    name: Some(name.clone()),
                    ..input.clone()
                };
                match self.local.start(named, caller).await {
                    Err(e) if e.code == ErrorCode::NameTaken => used.insert(name),
                    other => return other,
                };
            }
        }
        self.local.start(input, caller).await
    }

    async fn start_there(
        &self,
        remote: &Remote,
        agent: &AgentInfo,
        input: StartInput,
        caller: &Caller,
    ) -> Result<SessionView> {
        let mut usable = self.workspaces_of(remote, caller);
        let all = || self.workspaces(caller);
        let id = &agent.id;
        let host = agent.host.as_ref().unwrap_or(&remote.name);
        usable.retain(|w| w.host.as_ref() == Some(host));
        let named = match &input.workspace {
            None => None,
            Some(wanted) => {
                let found = all().into_iter().find(|w| w.id == *wanted);
                let found = found.ok_or_else(|| {
                    not_found(format!(
                        "There is no workspace called {wanted}. Available: {}.",
                        list_ids(all().iter().map(|w| w.id.as_str()))
                    ))
                })?;
                if found.host.as_ref() != Some(host) {
                    let place = found
                        .host
                        .map_or("on this machine".into(), |h| format!("on {h}"));
                    let options = match usable.is_empty() {
                        true => "none".into(),
                        false => list_ids(usable.iter().map(|w| w.id.as_str())),
                    };
                    return Err(Error::new(
                        ErrorCode::BadInput,
                        format!(
                            "The {id} agent runs on {host}, but workspace {wanted} is {place}. Workspaces for {id}: {options}."
                        ),
                    ));
                }
                Some(found)
            }
        };
        let workspace = named
            .as_ref()
            .or_else(|| usable.iter().find(|w| Some(&w.id) == agent.workspace.as_ref()))
            .or_else(|| usable.iter().find(|w| w.default))
            .ok_or_else(|| {
                not_found(format!(
                    "The {id} agent runs on {host}, and there is no workspace on {host}. Available: {}.",
                    list_ids(all().iter().map(|w| w.id.as_str()))
                ))
            })?;

        let there = |id: &str| id.split_once('/').map(|(_, id)| id.to_owned());
        let who = asking(caller);
        let time = self.patient(remote, !input.attachments.is_empty());
        let mut used = self.names_there();
        used.extend(self.outlet.own.read().all().cloned());
        let mut body = StartInput {
            agent: there(id),
            workspace: there(&workspace.id),
            ..input.clone()
        };
        for _ in 0..START_ATTEMPTS {
            let name = match &input.name {
                Some(name) => name.clone(),
                None => (self.pick_name)(&used),
            };
            body.name = Some(name.clone());
            let call = Call::post("start", &body)
                .map_err(refused)?
                .on_behalf_of(who.as_deref())
                .within(time);
            match remote.call::<SessionView>(call).await {
                Ok(mut view) => {
                    // What is started further down is called by its full name; anything else it says is not
                    // about this session.
                    let further = view.session.ends_with(&format!("/{name}"))
                        && good_path(&view.session)
                        && fits(&remote.name, &view.session);
                    if !further {
                        view.session = name;
                    }
                    view.agent = there(id).unwrap_or_default();
                    view.workspace = there(&workspace.id).unwrap_or_default();
                    let owner = match &caller.program {
                        Some(p) => Some(format!("program:main/{}", p.name)),
                        None => caller.email.clone(),
                    };
                    remote.started(&view, workspace.path.clone(), owner);
                    let shown = self.named(remote, &view.session, &self.outlet.own.read());
                    return Ok(renamed(remote, view, shown));
                }
                Err(e) if e.code == ErrorCode::NameTaken && input.name.is_none() => {
                    used.insert(name);
                    remote.read_soon(Duration::ZERO);
                }
                Err(e) => return Err(e),
            }
        }
        Err(Error::new(
            ErrorCode::Busy,
            format!("Could not find a free session name on {host}; try again."),
        ))
    }

    async fn refresh_there(&self, remote: &Remote, caller: &Caller, own: &Names) -> RefreshReport {
        let mut report = RefreshReport::default();
        let visible = self.sessions_of(remote, caller, own);
        if visible.is_empty() {
            return report;
        }
        if !remote.view().up {
            for (_, s) in visible {
                if s.state != SessionState::Closed {
                    report.skipped.push(Skipped {
                        session: s.name,
                        state: s.state,
                        reason: format!("{} is not answering", remote.name),
                    });
                }
            }
            return report;
        }
        let who = asking(caller);
        let asked = async {
            let call = Call::post("refresh", &serde_json::json!({}))
                .map_err(refused)?
                .on_behalf_of(who.as_deref())
                .within(self.patient(remote, true));
            remote.call::<RefreshReport>(call).await
        };
        match asked.await {
            Ok(theirs) => {
                // Its word counts only for sessions this caller sees.
                let known: HashMap<&str, &DashboardSession> =
                    visible.iter().map(|(name, s)| (name.as_str(), s)).collect();
                for view in theirs.refreshed {
                    if let Some(s) = known.get(view.session.as_str()) {
                        report.refreshed.push(SessionView {
                            agent: s.agent.clone(),
                            workspace: s.workspace.clone(),
                            ..renamed(remote, view, s.name.clone())
                        });
                    }
                }
                for skipped in theirs.skipped {
                    // A machine further down that could not be asked is named instead of its sessions.
                    let further = remote
                        .view()
                        .below
                        .iter()
                        .any(|b| b.machine == skipped.session);
                    let session = match known.get(skipped.session.as_str()) {
                        Some(s) => s.name.clone(),
                        None if further && !caller.restricted() => remote.inside(&skipped.session),
                        None => continue,
                    };
                    report.skipped.push(Skipped {
                        session,
                        reason: shorten(&skipped.reason, 500).into_owned(),
                        ..skipped
                    });
                }
            }
            Err(e) => report.skipped.push(Skipped {
                session: remote.name.clone(),
                state: SessionState::Idle,
                reason: e.message,
            }),
        }
        report
    }

    async fn history_there(
        &self,
        remote: &Remote,
        query: &HistoryQuery,
        caller: &Caller,
        own: &Names,
    ) -> Result<HistoryResult> {
        if caller.restricted() && self.agents_of(remote, caller).is_empty() {
            return Ok(HistoryResult::default());
        }
        if !remote.view().up {
            return Err(remote.away());
        }
        let who = asking(caller);
        let call = Call::post("history", query)
            .map_err(refused)?
            .on_behalf_of(who.as_deref())
            .within(HISTORY_TIME);
        let mut found: HistoryResult = remote.call(call).await?;
        let now = crate::time::now();
        let good = |id: &String| good_path(id) && fits(&remote.name, id);
        found.unreachable = found.unreachable.map(|down| {
            let down = down.iter().filter(|m| good(m)).take(MOST_DOWN);
            down.map(|m| remote.inside(m)).collect()
        });
        found.entries.retain(|e| {
            let ids = [&e.id, &e.session, &e.agent];
            let good = ids.into_iter().chain(&e.workspace).all(good);
            good && e.updated.parse::<Timestamp>().is_ok() && sees_past(caller, remote, e)
        });
        if found.entries.is_empty() {
            found.summary = None;
        }
        found.entries.truncate(query.limit.unwrap_or(50) as usize);
        for e in &mut found.entries {
            self.rename_entry(remote, e, own);
            // Dated in the future it would push everyone else's out of the list.
            if e.updated > now {
                e.updated = now.clone();
            }
        }
        Ok(found)
    }

    fn rename_entry(&self, remote: &Remote, e: &mut HistoryEntry, own: &Names) {
        e.path = None;
        // Asked for by it, the question has to find its way back.
        e.id = remote.inside(&e.id);
        e.agent = remote.inside(&e.agent);
        e.workspace = e.workspace.as_deref().map(|w| remote.inside(w));
        let qualify = self.offered || e.session.contains('/') || own.contains(&e.session);
        e.session = match e.state {
            HistoryState::Live => self.named(remote, &e.session, own),
            HistoryState::Archived if qualify => remote.inside(&e.session),
            HistoryState::Archived => std::mem::take(&mut e.session),
        };
    }

    // ---- accounts ------------------------------------------------------------------------------------------

    fn account(&self, id: &str) -> Option<(Arc<Remote>, String)> {
        let remotes = self.remotes();
        if remotes.is_empty() || self.accounts.accounts().iter().any(|a| a.id == id) {
            return None;
        }
        let (machine, account) = id.split_once('/')?;
        Some((self.routed(machine)?, account.to_owned()))
    }

    fn accounts_of(&self, remote: &Remote) -> Vec<Account> {
        let view = remote.view();
        let known: HashSet<&str> = view.agents.iter().map(|a| a.id.as_str()).collect();
        view.accounts
            .iter()
            .map(|a| {
                let id = remote.inside(&a.id);
                Account {
                    host: host_of(&id),
                    id,
                    executable: a.executable.clone(),
                    agents: a
                        .agents
                        .iter()
                        .filter(|a| known.contains(a.as_str()))
                        .map(|a| remote.inside(a))
                        .collect(),
                }
            })
            .collect()
    }

    fn info_here(&self, remote: &Remote, id: &str, info: Option<AccountInfo>) -> AccountInfo {
        let account = remote.inside(id);
        let agents = self
            .accounts_of(remote)
            .into_iter()
            .find(|a| a.id == account)
            .map(|a| a.agents)
            .unwrap_or_default();
        match info {
            Some(info) => AccountInfo {
                account,
                agents,
                ..info
            },
            None => AccountInfo {
                account,
                agents,
                status: AccountStatus::Unknown,
                expires_at: None,
                subscription_type: None,
            },
        }
    }
}

fn refused(e: CallError) -> Error {
    match e {
        CallError::Refused { error, .. } => error,
        CallError::Account(e) => Error::new(ErrorCode::BadInput, e.message),
        CallError::Trouble(t) => Error::new(ErrorCode::Unreachable, t.to_string()),
    }
}

/// `account` is its id here, which says which machine is meant whatever the one further up calls it.
fn account_error(account: &str, e: CallError) -> AccountError {
    match e {
        CallError::Account(e) if e.code == AccountErrorCode::Unreachable => AccountError {
            message: unreachable(&host_of(account).unwrap_or_default()).message,
            ..e
        },
        CallError::Account(e) => e,
        other => AccountError {
            code: AccountErrorCode::Unreachable,
            message: refused(other).message,
        },
    }
}

/// Passes this machine's own changes on to those who listen to the fleet.
async fn follow(
    local: Arc<dyn Core>,
    mut own: broadcast::Receiver<SessionChange>,
    changes: [broadcast::Sender<SessionChange>; 2],
    cancel: CancellationToken,
) {
    let send = |change: SessionChange| {
        for to in &changes {
            let _ = to.send(change.clone());
        }
    };
    loop {
        let change = tokio::select! {
            () = cancel.cancelled() => return,
            change = own.recv() => change,
        };
        match change {
            Ok(change) => send(change),
            Err(RecvError::Closed) => return,
            // Something was missed: say of every session where it is now.
            Err(RecvError::Lagged(_)) => {
                for s in local.dashboard_sessions() {
                    send(SessionChange {
                        name: s.name,
                        state: s.state,
                        updated_at: s.updated_at,
                        owner: s.owner,
                        attention: None,
                    });
                }
            }
        }
    }
}

/// Marks everything beyond a link that does not work, naming the link nearest to here.
fn beyond(machine: &mut Machine, broken: Option<&str>) {
    let broken = match broken {
        Some(link) => {
            machine.reachable = false;
            machine.reason = Some(format!("{link} is not answering"));
            Some(link.to_owned())
        }
        None => (!machine.reachable).then(|| machine.name.clone()),
    };
    for below in &mut machine.below {
        beyond(below, broken.as_deref());
    }
}

#[async_trait]
impl Core for Fleet {
    fn agents(&self, caller: &Caller) -> Vec<AgentInfo> {
        let mut agents = self.local.agents(caller);
        for remote in &self.listed() {
            agents.extend(self.agents_of(remote, caller));
        }
        if !agents.iter().any(|a| a.default)
            && let Some(first) = agents.first_mut()
        {
            first.default = true;
        }
        agents
    }

    fn workspaces(&self, caller: &Caller) -> Vec<WorkspaceInfo> {
        let mut workspaces = self.local.workspaces(caller);
        for remote in &self.listed() {
            workspaces.extend(self.workspaces_of(remote, caller));
        }
        workspaces
    }

    async fn start(&self, input: StartInput, caller: &Caller) -> Result<SessionView> {
        let remotes = self.listed();
        if self.remotes().is_empty() {
            return self.local.start(input, caller).await;
        }
        let agents = self.agents(caller);
        let wanted = match &input.agent {
            Some(id) => agents.iter().find(|a| a.id == *id),
            None => agents.iter().find(|a| a.default),
        };
        let on = |name: &str| {
            remotes.iter().find(|r| {
                name.strip_prefix(&r.name)
                    .is_some_and(|rest| rest.starts_with('/'))
            })
        };
        if let Some(agent) = wanted
            && let Some(remote) = on(&agent.id)
        {
            return self.start_there(remote, agent, input, caller).await;
        }
        if let Some(id) = &input.agent
            && wanted.is_none()
        {
            return Err(not_found(format!(
                "There is no agent called {id}. Available: {}.",
                list_ids(agents.iter().map(|a| a.id.as_str()))
            )));
        }
        if let Some(w) = &input.workspace
            && let Some(remote) = on(w)
        {
            let named = self.workspaces_of(remote, caller);
            if named.iter().any(|x| x.id == *w) {
                let agent = wanted.map_or("default", |a| a.id.as_str());
                return Err(Error::new(
                    ErrorCode::BadInput,
                    format!(
                        "The {agent} agent runs on this machine, but workspace {w} is on {}.",
                        remote.name
                    ),
                ));
            }
        }
        self.start_here(input, caller).await
    }

    async fn send(
        &self,
        session: &str,
        message: &str,
        options: SendOptions,
        caller: &Caller,
    ) -> Result<SendResult> {
        let Some(target) = self.find(session, caller) else {
            return self.local.send(session, message, options, caller).await;
        };
        let time = self.patient(&target.remote, !options.attachments.is_empty());
        let body = SendBody {
            message: message.to_owned(),
            now: options.now,
            attachments: options.attachments,
        };
        let path = format!("sessions/{}/send", segment(&target.name));
        let who = asking(caller);
        let call = Call::post(&path, &body)
            .map_err(refused)?
            .on_behalf_of(who.as_deref())
            .within(time);
        let sent: SendResult = target.remote.call(call).await?;
        target.remote.learned(&target.name, &sent.view);
        Ok(SendResult {
            view: self.renamed(&target, sent.view),
            ..sent
        })
    }

    async fn respond(
        &self,
        session: &str,
        request_id: &str,
        answer: &str,
        caller: &Caller,
    ) -> Result<SessionView> {
        let Some(target) = self.find(session, caller) else {
            return self
                .local
                .respond(session, request_id, answer, caller)
                .await;
        };
        let body = RespondBody {
            request_id: request_id.to_owned(),
            answer: answer.to_owned(),
        };
        self.change(&target, caller, "respond", &body).await
    }

    async fn wait(
        &self,
        session: &str,
        options: WaitOptions,
        caller: &Caller,
    ) -> Result<WaitResult> {
        let mut most = options
            .max_wait_ms
            .map_or(self.max_wait, Duration::from_millis);
        // Whoever asks from above waits only so long, and is to hear how it stands before that.
        let limited = within::left().map(|left| most.min(left.saturating_sub(WAIT_SLACK)));
        most = limited.unwrap_or(most);
        let Some(target) = self.find(session, caller) else {
            let max_wait_ms = match limited {
                Some(most) => Some(u64::try_from(most.as_millis()).unwrap_or(u64::MAX)),
                None => options.max_wait_ms,
            };
            let options = WaitOptions {
                max_wait_ms,
                ..options
            };
            return self.local.wait(session, options, caller).await;
        };
        let mut path = format!(
            "sessions/{}/wait?max_wait_ms={}",
            segment(&target.name),
            most.as_millis()
        );
        if let Some(cursor) = options.cursor {
            path.push_str(&format!("&cursor={cursor}"));
        }
        let who = asking(caller);
        let call = Call::get(&path)
            .on_behalf_of(who.as_deref())
            .within(most.saturating_add(WAIT_SLACK));
        let result: WaitResult = target.remote.call(call).await?;
        target.remote.learned_state(&target.name, result.state);
        Ok(WaitResult {
            session: self.shown(&target),
            ..result
        })
    }

    fn list(&self, state: Option<SessionState>, caller: &Caller) -> Vec<SessionSummary> {
        let mut list = self.local.list(state, caller);
        let remotes = self.remotes();
        if remotes.is_empty() {
            return list;
        }
        let own = self.outlet.own.read();
        for remote in &self.listed() {
            for (_, s) in self.sessions_of(remote, caller, &own) {
                if state.is_some_and(|wanted| wanted != s.state) {
                    continue;
                }
                list.push(SessionSummary {
                    view: SessionView {
                        session: s.name,
                        agent: s.agent,
                        workspace: s.workspace,
                        title: s.title,
                        state: s.state,
                        created_at: s.created_at,
                        updated_at: s.updated_at,
                        queued: s.queued,
                        unreachable: s.unreachable,
                    },
                    last_activity: s.last_activity,
                    pending: s.pending,
                    subagents: Some(s.subagents),
                });
            }
        }
        list.sort_by(|a, b| a.view.created_at.cmp(&b.view.created_at));
        list
    }

    async fn stop(&self, session: &str, mode: StopMode, caller: &Caller) -> Result<SessionView> {
        let Some(target) = self.find(session, caller) else {
            return self.local.stop(session, mode, caller).await;
        };
        self.change(&target, caller, "stop", &StopBody { mode })
            .await
    }

    async fn refresh(&self, session: &str, caller: &Caller) -> Result<SessionView> {
        let Some(target) = self.find(session, caller) else {
            return self.local.refresh(session, caller).await;
        };
        self.change(&target, caller, "refresh", &serde_json::json!({}))
            .await
    }

    async fn refresh_all(&self, caller: &Caller) -> Result<RefreshReport> {
        let remotes = self.remotes();
        if remotes.is_empty() {
            return self.local.refresh_all(caller).await;
        }
        let own = self.outlet.own.read();
        let listed = self.listed();
        let there = join_all(
            listed
                .iter()
                .map(|remote| self.refresh_there(remote, caller, &own)),
        );
        let (own, there) = tokio::join!(self.local.refresh_all(caller), there);
        let mut report = own?;
        for theirs in there {
            report.refreshed.extend(theirs.refreshed);
            report.skipped.extend(theirs.skipped);
        }
        Ok(report)
    }

    fn has_history(&self) -> bool {
        self.local.has_history() || !self.remotes().is_empty()
    }

    async fn history(&self, query: HistoryQuery, caller: &Caller) -> Result<HistoryResult> {
        let remotes = self.remotes();
        if remotes.is_empty() {
            return self.local.history(query, caller).await;
        }
        let limit = query.limit.unwrap_or(10).clamp(1, 50);
        let query = HistoryQuery {
            limit: Some(limit),
            ..query
        };
        let own = self.outlet.own.read();
        if let Some(session) = &query.session {
            let target = self.find(session, caller);
            if let Some(target) = target.or_else(|| self.find_past(session, caller)) {
                let there = HistoryQuery {
                    session: Some(target.name),
                    ..query
                };
                let found = self
                    .history_there(&target.remote, &there, caller, &own)
                    .await?;
                return match found.entries.is_empty() {
                    true => Err(no_past(session)),
                    false => Ok(found),
                };
            }
            // A plain name from above means a session of this machine and no other.
            if own.contains(session) || self.offered {
                return self.local.history(query, caller).await;
            }
        }
        let remotes = self.listed();
        let asked = join_all(
            remotes
                .iter()
                .map(|remote| self.history_there(remote, &query, caller, &own)),
        );
        let (here, answers) = tokio::join!(self.local.history(query.clone(), caller), asked);
        let mut down: Vec<String> = Vec::new();
        let mut found = Vec::new();
        for (remote, answer) in remotes.iter().zip(answers) {
            match answer {
                Ok(mut result) => {
                    down.extend(result.unreachable.take().unwrap_or_default());
                    found.push(result);
                }
                Err(e) if e.code == ErrorCode::Unreachable => {
                    down.push(e.at.unwrap_or_else(|| remote.name.clone()));
                }
                Err(_) => {}
            }
        }
        if let Some(session) = &query.session {
            return match here {
                Err(e) if e.code == ErrorCode::NotFound => found
                    .into_iter()
                    .find(|r| !r.entries.is_empty())
                    .ok_or_else(|| match down.first() {
                        Some(name) => unreachable(name),
                        None => no_past(session),
                    }),
                here => here,
            };
        }
        let mut entries = match here {
            Ok(here) => here.entries,
            // No `[archive]` here says nothing about the machines below.
            Err(e) if e.code == ErrorCode::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        entries.extend(found.into_iter().flat_map(|r| r.entries));
        entries.sort_by(|a, b| b.updated.cmp(&a.updated));
        entries.truncate(limit as usize);
        down.sort();
        down.dedup();
        down.truncate(MOST_DOWN);
        Ok(HistoryResult {
            entries,
            unreachable: (!down.is_empty()).then_some(down),
            summary: None,
        })
    }

    fn usage_hint(&self, caller: &Caller) -> Option<String> {
        let mut hints: Vec<String> = self.local.usage_hint(caller).into_iter().collect();
        if !self.offered {
            let seen: HashSet<String> = self
                .listed()
                .iter()
                .flat_map(|r| self.agents_of(r, caller))
                .filter_map(|a| a.host)
                .collect();
            let there = self.hints().into_iter();
            let there = there.filter(|h| seen.contains(&h.machine));
            hints.extend(there.map(|h| format!("{}: {}", h.machine, h.hint)));
        }
        (!hints.is_empty()).then(|| hints.join(" "))
    }

    fn snapshot(&self, caller: &Caller) -> DashboardSnapshot {
        let mut snap = self.local.snapshot(caller);
        let remotes = self.remotes();
        if remotes.is_empty() {
            return snap;
        }
        let own = self.outlet.own.read();
        for remote in &self.listed() {
            let sessions = self.sessions_of(remote, caller, &own);
            let agents = self.agents_of(remote, caller);
            let ids = agents.iter().map(|a| a.id.clone()).collect();
            let names = sessions
                .iter()
                .map(|(there, s)| (there.clone(), s.name.clone()))
                .collect();
            self.add_usage(&mut snap.usage, remote, &ids, &names);
            for mut info in agents {
                if let Some(models) = info.models.take() {
                    snap.catalog.insert(info.id.clone(), models);
                }
                let live_sessions: Vec<String> = sessions
                    .iter()
                    .filter(|(_, s)| s.live && s.agent == info.id)
                    .map(|(_, s)| s.name.clone())
                    .collect();
                snap.agents.push(DashboardAgent {
                    info,
                    config_default: None,
                    default_overridden: false,
                    live: live_sessions.len() as u32,
                    live_sessions,
                });
            }
            snap.workspaces.extend(self.workspaces_of(remote, caller));
            for (_, s) in sessions {
                let counts = &mut snap.counts;
                counts.total += 1;
                *counts.by_state.entry(s.state).or_default() += 1;
                counts.live += u32::from(s.live);
                let running = s.subagents.running;
                let busy = matches!(s.state, SessionState::Working | SessionState::Starting);
                counts.executing += u32::from(busy || running > 0);
                counts.subagents_running = counts.subagents_running.saturating_add(running);
                snap.sessions.push(s);
            }
        }
        snap
    }

    async fn detail(
        &self,
        session: &str,
        options: DetailOptions,
        caller: &Caller,
    ) -> Result<SessionDetail> {
        let Some(target) = self.find(session, caller) else {
            return self.local.detail(session, options, caller).await;
        };
        let remote = &target.remote;
        let mut path = format!("sessions/{}/detail?", segment(&target.name));
        if let Some(since) = options.since {
            path.push_str(&format!("since={since}&"));
        }
        if let Some(limit) = options.limit {
            path.push_str(&format!("limit={limit}"));
        }
        let who = asking(caller);
        let call = Call::get(&path).on_behalf_of(who.as_deref());
        let mut detail: SessionDetail = remote.call(call).await?;
        let s = &mut detail.session;
        s.name = self.shown(&target);
        (s.agent, s.workspace) = target.place(
            std::mem::take(&mut s.agent),
            std::mem::take(&mut s.workspace),
        );
        s.owner = owner_of(remote, s).filter(|_| !caller.restricted());
        s.agent = remote.inside(&s.agent);
        s.workspace = remote.inside(&s.workspace);
        s.unreachable = None;
        Ok(detail)
    }

    fn touch_usage(&self) {
        self.local.touch_usage();
    }

    async fn set_default_model(
        &self,
        agent: &str,
        model: Option<&str>,
        caller: &Caller,
    ) -> Result<AgentInfo> {
        let remote = agent
            .split_once('/')
            .and_then(|(machine, id)| Some((self.routed(machine)?, id)));
        let Some((remote, id)) = remote else {
            return self.local.set_default_model(agent, model, caller).await;
        };
        if caller.restricted() {
            return Err(Error::new(
                ErrorCode::Forbidden,
                "Only an unrestricted user can change an agent's default model.",
            ));
        }
        let path = format!("agents/{}/model", segment(id));
        let body = ModelBody {
            model: model.map(str::to_owned),
        };
        let changed: AgentInfo = remote
            .call(Call::post(&path, &body).map_err(refused)?)
            .await?;
        if let Some(known) = remote
            .view()
            .change_agents()
            .iter_mut()
            .find(|a| a.id == id)
        {
            known.model = changed.model.clone();
            known.models = changed.models.clone();
        }
        self.agents_of(&remote, caller)
            .into_iter()
            .find(|a| a.id == remote.inside(id))
            .ok_or_else(|| not_found(format!("There is no agent called {agent}.")))
    }

    fn status_rows(&self) -> Vec<StatusRow> {
        let mut rows = self.local.status_rows();
        let remotes = self.remotes();
        if remotes.is_empty() {
            return rows;
        }
        let own = self.outlet.own.read();
        for remote in self.listed().iter().filter(|r| r.view().up) {
            for (_, s) in self.sessions_of(remote, &Caller::owner(), &own) {
                if s.state != SessionState::Closed && s.unreachable.is_none() {
                    rows.push(StatusRow {
                        name: s.name,
                        title: s.title,
                        host: host_of(&s.agent),
                        agent: s.agent,
                        state: s.state,
                        since: s.state_since.unwrap_or(s.updated_at),
                        pending: s.pending,
                    });
                }
            }
        }
        rows
    }

    fn dashboard_sessions(&self) -> Vec<DashboardSession> {
        let mut sessions = self.local.dashboard_sessions();
        let remotes = self.remotes();
        if !remotes.is_empty() {
            let own = self.outlet.own.read();
            for remote in &self.listed() {
                let theirs = self.sessions_of(remote, &Caller::owner(), &own);
                sessions.extend(theirs.into_iter().map(|(_, s)| s));
            }
        }
        sessions
    }

    fn usage(&self) -> UsageSnapshot {
        let mut usage = self.local.usage();
        let remotes = self.remotes();
        if !remotes.is_empty() {
            let owner = Caller::owner();
            let own = self.outlet.own.read();
            for remote in &self.listed() {
                let agents = self.agents_of(remote, &owner).into_iter().map(|a| a.id);
                let sessions = self.sessions_of(remote, &owner, &own);
                let names = sessions.into_iter().map(|(there, s)| (there, s.name));
                self.add_usage(&mut usage, remote, &agents.collect(), &names.collect());
            }
        }
        usage
    }

    fn draining(&self) -> bool {
        self.local.draining()
    }

    fn changes(&self) -> broadcast::Receiver<SessionChange> {
        match self.offered {
            true => self.outlet.offered.subscribe(),
            false => self.outlet.changes.subscribe(),
        }
    }
}

#[async_trait]
impl Accounts for Fleet {
    fn accounts(&self) -> Vec<Account> {
        let mut accounts = self.accounts.accounts();
        for remote in &self.listed() {
            accounts.extend(self.accounts_of(remote));
        }
        accounts
    }

    async fn status(&self, account: &str) -> AccountResult<AccountInfo> {
        let Some((remote, id)) = self.account(account) else {
            return self.accounts.status(account).await;
        };
        let path = format!("accounts/{}", segment(&id));
        match remote.ask(Call::get(&path)).await {
            Err(CallError::Account(e)) => Err(e),
            info => Ok(self.info_here(&remote, &id, info.ok())),
        }
    }

    async fn start_login(&self, account: &str) -> AccountResult<LoginStart> {
        let Some((remote, id)) = self.account(account) else {
            return self.accounts.start_login(account).await;
        };
        let path = format!("accounts/{}/login", segment(&id));
        let call =
            Call::post(&path, &serde_json::json!({})).map_err(|e| account_error(account, e))?;
        let time = self.patient(&remote, false);
        let failed = |e| account_error(account, e);
        let login: LoginStart = remote.ask(call.within(time)).await.map_err(failed)?;
        if !is_sign_in_link(&login.url) {
            return Err(AccountError {
                code: AccountErrorCode::NoUrl,
                message: format!(
                    "{} sent a link that is not a Claude sign-in page.",
                    host_of(account).unwrap_or_default()
                ),
            });
        }
        Ok(login)
    }

    async fn submit_code(
        &self,
        account: &str,
        login_id: &str,
        code: &str,
    ) -> AccountResult<LoginOutcome> {
        let Some((remote, id)) = self.account(account) else {
            return self.accounts.submit_code(account, login_id, code).await;
        };
        let path = format!("accounts/{}/code", segment(&id));
        let body = CodeBody {
            login_id: login_id.to_owned(),
            code: code.to_owned(),
        };
        let time = self.patient(&remote, true);
        let failed = |e| account_error(account, e);
        let call = Call::post(&path, &body).map_err(failed)?.within(time);
        let outcome: LoginOutcome = remote.ask(call).await.map_err(failed)?;
        Ok(LoginOutcome {
            info: outcome
                .info
                .map(|info| self.info_here(&remote, &id, Some(info))),
            ..outcome
        })
    }
}

/// A person signs in where this leads, so a machine must not be able to send them anywhere else: not to another
/// page of the same site, and not to give another program access to their account.
fn is_sign_in_link(text: &str) -> bool {
    let Ok(url) = url::Url::parse(text) else {
        return false;
    };
    let mut page = url.clone();
    page.set_query(None);
    page.set_fragment(None);
    let clients: Vec<_> = url
        .query_pairs()
        .filter(|(name, _)| name == "client_id")
        .map(|(_, id)| id)
        .collect();
    SIGN_IN_PAGES.contains(&page.as_str()) && clients == [CLAUDE_CODE]
}

#[cfg(test)]
mod tests {
    use super::{CLAUDE_CODE, SIGN_IN_PAGES, is_sign_in_link};

    #[test]
    fn only_claude_codes_own_sign_in_is_a_sign_in_link() {
        for page in SIGN_IN_PAGES {
            let good = format!("{page}?code=true&client_id={CLAUDE_CODE}&state=x");
            assert!(is_sign_in_link(&good), "{good}");
        }
        let id = format!("client_id={CLAUDE_CODE}");
        for bad in [
            format!("https://claude.ai/public/artifacts/1?{id}"),
            format!("https://claude.com/cai/oauth/authorize/../../public/x?{id}"),
            format!("https://claude.com/cai/oauth/authorize/x?{id}"),
            "https://claude.com/cai/oauth/authorize?client_id=another".into(),
            format!("https://claude.com/cai/oauth/authorize?client_id=another&{id}"),
            format!("https://claude.com/cai/oauth/authorize?{id}&client%5Fid=another"),
            "https://claude.com/cai/oauth/authorize".into(),
            format!("http://claude.com/cai/oauth/authorize?{id}"),
            format!("https://claude.com:444/cai/oauth/authorize?{id}"),
            format!("https://claude.com@example.com/cai/oauth/authorize?{id}"),
            format!("https://alex@claude.com/cai/oauth/authorize?{id}"),
            format!("https://claude.com.example.com/cai/oauth/authorize?{id}"),
            "javascript:alert(1)".into(),
        ] {
            assert!(!is_sign_in_link(&bad), "{bad}");
        }
    }
}
