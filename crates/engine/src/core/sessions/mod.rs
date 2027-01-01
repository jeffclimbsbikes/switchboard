//! This machine's sessions: starting agents, talking to them and never losing what was asked of them.
//! `state` says how that is kept consistent.

mod events;
mod launch;
mod recovery;
mod state;
mod turns;
mod views;

#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{broadcast, watch};
use tokio::time::timeout;

use self::launch::{Opening, Spec};
use self::state::{Inner, Shared, not_found};
use self::turns::detached;
use super::names::pick_name;
use super::store::NewSession;
use super::{Deps, UsageScope};
use crate::api::{
    Caller, Core, DetailOptions, Error, ErrorCode, Result, SendOptions, SessionChange, StartInput,
    StopMode, WaitOptions,
};
use crate::config::{Agent, AgentKind};
use crate::types::{
    AgentInfo, DashboardSession, DashboardSnapshot, HistoryQuery, HistoryResult, RefreshReport,
    SendResult, SessionDetail, SessionState, SessionSummary, SessionView, Skipped, StatusRow,
    UsageSnapshot, WaitResult, WorkspaceInfo,
};

/// How long a restart lets running turns finish before it interrupts them to go on afterwards.
pub const DRAIN_LIMIT: Duration = Duration::from_secs(10 * 60);
const TITLE_WORDS: usize = 6;

/// Cheap to clone; all clones are the same manager.
#[derive(Clone)]
pub struct SessionManager(Arc<Shared>);

/// A checked request for a new session.
struct NewWork {
    agent: Agent,
    workspace: WorkspaceInfo,
    prompt: String,
    note: String,
    title: String,
    model: Option<String>,
    name: Option<String>,
    owner: Option<String>,
}

fn restarting() -> Error {
    Error::new(
        ErrorCode::Busy,
        "switchboard is restarting and not starting new sessions. Try again in a minute; messages to existing sessions are queued.",
    )
}

/// One to forty of `a-z`, `0-9` and `-`, not starting with `-`.
fn is_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn name_taken(name: &str) -> Error {
    Error::new(
        ErrorCode::NameTaken,
        format!("A session called {name} already exists."),
    )
}

async fn until_true(flag: &watch::Sender<bool>) {
    // The sender is in `Shared`, so it outlives this.
    let _ = flag.subscribe().wait_for(|done| *done).await;
}

impl SessionManager {
    /// Opens the sessions in the database and starts picking up the work the last run left. Fails when the
    /// database cannot be read or written.
    pub async fn open(deps: Deps) -> anyhow::Result<Self> {
        let shared = Arc::new(Shared::new(deps)?);
        let (targets, launched) = shared.take_stock().await?;
        tokio::spawn(shared.clone().recover(targets, launched));
        Ok(Self(shared))
    }

    /// Returns once sessions cut off by the last stop go on again, or could not.
    pub async fn when_recovered(&self) {
        until_true(&self.0.recovered).await;
    }

    /// No new turns start from here on: messages are queued and `start` is refused. Running turns get up
    /// to `limit` to finish; the rest is interrupted, goes on after the restart, and is returned. Call
    /// `shutdown` afterwards.
    pub fn drain(&self, limit: Duration) -> impl Future<Output = Vec<String>> + Send + '_ {
        // Whoever asks right after this call sees it already, not only once the future runs.
        self.0.lock().draining = true;
        self.0.drain(limit)
    }

    /// Nothing runs or waits for a person, and no session would be started by a restart.
    pub fn quiet(&self) -> bool {
        self.0.quiet()
    }

    /// Ends every agent and returns once they are gone. Every `wait` returns.
    pub async fn shutdown(&self) {
        self.0.shutdown().await;
    }

    /// Whether the session has an agent process, or is getting one.
    pub fn is_live(&self, session: &str) -> bool {
        self.0.lock().live.contains_key(session)
    }

    /// Deletes a session, for the archive, unless something happened to it since `updated_at`. Says
    /// whether it did.
    pub fn forget(&self, session: &str, updated_at: &str) -> Result<bool> {
        let inner = self.0.lock();
        if inner.live.contains_key(session) || inner.recovering.contains(session) {
            return Ok(false);
        }
        self.0.store.write(|rows| {
            let unchanged = rows
                .get(session)?
                .is_some_and(|row| row.updated_at == updated_at);
            if !unchanged || rows.queue_count(session)? > 0 {
                return Ok(false);
            }
            rows.remove(session)?;
            Ok(true)
        })
    }

    fn check(&self, input: &StartInput, caller: &Caller) -> Result<NewWork> {
        let shared = &self.0;
        let prompt = input.prompt.trim();
        if prompt.is_empty() {
            return Err(Error::new(
                ErrorCode::BadInput,
                "What should the agent do? The prompt is empty.",
            ));
        }
        let allowed = shared.allowed_agents(caller);
        let id = input
            .agent
            .as_deref()
            .or(shared.default_agent(caller))
            .unwrap_or_default();
        let agent = allowed.iter().find(|a| a.id == id).ok_or_else(|| {
            let ids: Vec<&str> = allowed.iter().map(|a| a.id.as_str()).collect();
            Error::new(
                ErrorCode::NotFound,
                format!(
                    "There is no agent called {id}. Available: {}.",
                    ids.join(", ")
                ),
            )
        })?;
        let workspace = self.workspace_for(agent, input.workspace.as_deref(), caller)?;
        if shared.agent_and_driver(id).is_none() {
            return Err(Error::new(
                ErrorCode::BadInput,
                format!("The {id} agent is not available."),
            ));
        }
        if let Some(model) = &input.model {
            views::check_model(agent, model)?;
        }
        if let Some(name) = &input.name {
            if !is_name(name) {
                return Err(Error::new(
                    ErrorCode::BadInput,
                    format!("{name} is not a valid session name."),
                ));
            }
            if shared.store.read(|rows| rows.get(name))?.is_some() {
                return Err(name_taken(name));
            }
        }
        let model = match &input.model {
            Some(model) => Some(model.clone()),
            None => {
                let chosen = shared.store.read(|rows| rows.agent_defaults())?;
                let chosen = chosen.get(id).map(String::as_str);
                shared.deps.catalog.default_model(agent, chosen)
            }
        };
        let title = input.title.as_deref().map(str::trim).unwrap_or_default();
        let title = match title.is_empty() {
            true => {
                let words: Vec<&str> = prompt.split_whitespace().take(TITLE_WORDS).collect();
                words.join(" ")
            }
            false => title.to_owned(),
        };
        Ok(NewWork {
            agent: (*agent).clone(),
            workspace,
            prompt: prompt.to_owned(),
            note: String::new(),
            title,
            model,
            name: input.name.clone(),
            owner: caller.owner_tag(),
        })
    }

    /// The named one, else the agent's own, else the default.
    fn workspace_for(
        &self,
        agent: &Agent,
        named: Option<&str>,
        caller: &Caller,
    ) -> Result<WorkspaceInfo> {
        let all = self.0.workspaces(caller);
        let by_id = |id: &str| all.iter().find(|w| w.id == id);
        let found = match named {
            Some(id) => by_id(id),
            None => agent
                .workspace
                .as_deref()
                .and_then(by_id)
                .or_else(|| all.iter().find(|w| w.default))
                .or(all.first()),
        };
        found.cloned().ok_or_else(|| {
            let ids: Vec<&str> = all.iter().map(|w| w.id.as_str()).collect();
            let ids = ids.join(", ");
            Error::new(
                ErrorCode::NotFound,
                match named {
                    Some(id) => {
                        format!("There is no workspace called {id}. Available: {ids}.")
                    }
                    None => format!("There is no workspace for the {} agent.", agent.id),
                },
            )
        })
    }

    async fn begin(self, work: NewWork) -> Result<SessionView> {
        let shared = &self.0;
        let system_prompt = shared.system_prompt(&work.agent);
        let hint = match work.agent.kind {
            AgentKind::Claude { .. } => None,
            _ => shared.agent_hint(),
        };
        let (launching, name) = {
            let mut guard = shared.lock();
            let inner = &mut *guard;
            if inner.draining {
                return Err(restarting());
            }
            let Some((_, driver)) = shared.agent_and_driver(&work.agent.id) else {
                return Err(not_found(&work.agent.id, &[]));
            };
            let seen: &Inner = inner;
            let (name, evicted) = shared.transact(seen, |tx| {
                let used = tx.rows.names()?;
                let name = match &work.name {
                    Some(name) if used.contains(name) => return Err(name_taken(name)),
                    Some(name) => name.clone(),
                    None => pick_name(&used),
                };
                let evicted = shared.make_room(seen, tx, &name)?;
                let at = tx.at.clone();
                tx.create(&NewSession {
                    name: &name,
                    agent: &work.agent.id,
                    workspace: &work.workspace.id,
                    cwd: &work.workspace.path,
                    model: work.model.as_deref(),
                    title: &work.title,
                    owner: work.owner.as_deref(),
                    at: &at,
                })?;
                Ok((name, evicted))
            })?;
            let spec = Spec {
                driver,
                cwd: work.workspace.path.clone().into(),
                model: work.model,
                resume: None,
                prior_cost_usd: 0.0,
                append_system_prompt: system_prompt,
            };
            (shared.occupy(inner, &name, spec, evicted), name)
        };
        let prompt = format!("{}{}", work.prompt, work.note);
        let told = match hint {
            Some(hint) => format!("{hint}\n\n{prompt}"),
            None => prompt.clone(),
        };
        shared
            .open(launching, Opening::First { prompt, told })
            .await?;
        shared.view(&name)
    }
}

#[async_trait]
impl Core for SessionManager {
    fn agents(&self, caller: &Caller) -> Vec<AgentInfo> {
        self.0.agents(caller)
    }

    fn workspaces(&self, caller: &Caller) -> Vec<WorkspaceInfo> {
        self.0.workspaces(caller)
    }

    async fn start(&self, input: StartInput, caller: &Caller) -> Result<SessionView> {
        let shared = &self.0;
        if shared.lock().draining {
            return Err(restarting());
        }
        let mut work = self.check(&input, caller)?;
        // Refused before any file is saved; decided for good when the session is made.
        shared.check_room()?;
        work.note = shared
            .save_files(Path::new(&work.workspace.path), &input.attachments)
            .await?;
        detached(self.clone().begin(work)).await
    }

    async fn send(
        &self,
        session: &str,
        message: &str,
        options: SendOptions,
        caller: &Caller,
    ) -> Result<SendResult> {
        until_true(&self.0.leftovers_ended).await;
        let row = self.0.visible(session, caller)?;
        self.0.send(&row, message, options).await
    }

    async fn respond(
        &self,
        session: &str,
        request_id: &str,
        answer: &str,
        caller: &Caller,
    ) -> Result<SessionView> {
        self.0.visible(session, caller)?;
        let shared = self.0.clone();
        let (name, id) = (session.to_owned(), request_id.to_owned());
        let answer = answer.to_owned();
        detached(async move { shared.respond(&name, &id, &answer).await }).await
    }

    async fn wait(
        &self,
        session: &str,
        options: WaitOptions,
        caller: &Caller,
    ) -> Result<WaitResult> {
        let shared = &self.0;
        shared.visible(session, caller)?;
        let cursor = match options.cursor {
            Some(cursor) => cursor,
            None => shared
                .store
                .read(|rows| rows.last_prompt_seq(session))?
                .map_or(0, |seq| seq.saturating_sub(1)),
        };
        let limit = options
            .max_wait_ms
            .map_or(shared.deps.config.max_wait, Duration::from_millis);
        if !limit.is_zero() && !shared.ready(session, cursor)? {
            let mut woken = shared.lock().subscribe(session);
            let news = async {
                while !shared.ready(session, cursor)? && !shared.lock().stopped {
                    if woken.changed().await.is_err() {
                        break;
                    }
                }
                Ok::<_, Error>(())
            };
            if let Ok(done) = timeout(limit, news).await {
                done?;
            }
        }
        shared.wait_result(session, cursor)
    }

    fn list(&self, state: Option<SessionState>, caller: &Caller) -> Vec<SessionSummary> {
        self.0.list(state, caller)
    }

    async fn stop(&self, session: &str, mode: StopMode, caller: &Caller) -> Result<SessionView> {
        self.0.visible(session, caller)?;
        let shared = self.0.clone();
        let name = session.to_owned();
        detached(async move {
            match mode {
                StopMode::Interrupt => shared.stop_turn(&name).await,
                StopMode::Close => shared.close(&name).await,
                StopMode::ClearQueue => shared.clear_queue(&name),
            }
        })
        .await
    }

    async fn refresh(&self, session: &str, caller: &Caller) -> Result<SessionView> {
        until_true(&self.0.leftovers_ended).await;
        self.0.visible(session, caller)?;
        let shared = self.0.clone();
        let name = session.to_owned();
        detached(async move { shared.refresh(&name).await }).await
    }

    async fn refresh_all(&self, caller: &Caller) -> Result<RefreshReport> {
        let mut report = RefreshReport::default();
        let rows = self.0.store.read(|rows| rows.list(None))?;
        for row in rows {
            if row.state == SessionState::Closed || !row.open_to(caller) {
                continue;
            }
            let not_running = "no process running; it starts fresh on the next send";
            let reason = match row.state {
                SessionState::Parked => not_running.to_owned(),
                SessionState::Failed => "failed; send resumes it".to_owned(),
                SessionState::Idle if !self.0.lock().is_running(&row.name) => {
                    not_running.to_owned()
                }
                SessionState::Idle => match self.refresh(&row.name, caller).await {
                    Ok(view) => {
                        report.refreshed.push(view);
                        continue;
                    }
                    Err(err) => err.message,
                },
                _ => "busy".to_owned(),
            };
            report.skipped.push(Skipped {
                session: row.name,
                state: row.state,
                reason,
            });
        }
        Ok(report)
    }

    fn has_history(&self) -> bool {
        self.0.deps.history.is_some()
    }

    async fn history(&self, query: HistoryQuery, caller: &Caller) -> Result<HistoryResult> {
        match &self.0.deps.history {
            Some(history) => history.find(query, caller).await,
            None => Err(Error::new(
                ErrorCode::NotFound,
                "There is no history here: [archive] is not configured.",
            )),
        }
    }

    fn usage_hint(&self, caller: &Caller) -> Option<String> {
        let (claude, ollama) = Shared::usage_kinds(&self.agents(caller));
        self.0.deps.usage.hint(claude, ollama)
    }

    fn snapshot(&self, caller: &Caller) -> DashboardSnapshot {
        self.0.snapshot(caller)
    }

    async fn detail(
        &self,
        session: &str,
        options: DetailOptions,
        caller: &Caller,
    ) -> Result<SessionDetail> {
        self.0.detail(session, options, caller)
    }

    fn touch_usage(&self) {
        self.0.deps.usage.tick();
    }

    async fn set_default_model(
        &self,
        agent: &str,
        model: Option<&str>,
        caller: &Caller,
    ) -> Result<AgentInfo> {
        self.0.set_default_model(agent, model, caller)
    }

    fn status_rows(&self) -> Vec<StatusRow> {
        self.0.status_rows()
    }

    fn dashboard_sessions(&self) -> Vec<DashboardSession> {
        self.0.dashboard_sessions()
    }

    fn usage(&self) -> UsageSnapshot {
        let agents = self.agents(&Caller::owner());
        let (claude, ollama) = Shared::usage_kinds(&agents);
        let sessions = self.0.store.read(|rows| rows.list(None));
        self.0.deps.usage.snapshot(UsageScope {
            agents: &agents,
            sessions: &sessions.unwrap_or_default(),
            claude,
            ollama,
        })
    }

    fn draining(&self) -> bool {
        self.0.lock().draining
    }

    fn changes(&self) -> broadcast::Receiver<SessionChange> {
        self.0.changes.subscribe()
    }
}
