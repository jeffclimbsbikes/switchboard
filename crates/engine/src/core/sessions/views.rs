//! What callers get to see.

use std::collections::BTreeMap;

use super::LAST_SEQ;
use super::recovery::is_executing;
use super::state::{Shared, not_found, view_of};
use crate::api::{Caller, DetailOptions, Error, ErrorCode, Result};
use crate::config::Agent;
use crate::core::UsageScope;
use crate::core::activity::{condense, truncate};
use crate::core::store::{EventData, Rows, SessionRow};
use crate::drivers::DriverEvent;
use crate::types::{
    AgentInfo, DashboardAgent, DashboardBenchmarks, DashboardCounts, DashboardEvent,
    DashboardSession, DashboardSnapshot, DriverKind, QueuedMessage, SessionDetail, SessionState,
    SessionSummary, StatusRow, SubagentCounts, Viewer, WaitResult, WorkspaceInfo,
};

const CLOSED_SHOWN: usize = 100;
const ACTIVITY_EVENTS: u32 = 60;
const EVENT_CAP: u32 = 500;
const FINISHED_SUBAGENTS: u32 = 20;
const TREE_SUBAGENTS: usize = 8;
const QUEUE_CHARS: usize = 300;

/// For answers that have no room for an error: it goes to the log.
fn or_empty<T: Default>(read: rusqlite::Result<T>) -> T {
    read.unwrap_or_else(|err| {
        tracing::error!("could not read the database: {err}");
        T::default()
    })
}

struct Dashboard<'a> {
    rows: &'a Rows<'a>,
    subagents: BTreeMap<String, SubagentCounts>,
    queues: BTreeMap<String, u32>,
    live: Vec<String>,
    owners: bool,
}

impl<'a> Dashboard<'a> {
    fn new(rows: &'a Rows<'a>, live: Vec<String>, caller: &Caller) -> rusqlite::Result<Self> {
        Ok(Self {
            subagents: rows.subagent_counts()?,
            queues: rows.queue_counts()?,
            rows,
            live,
            owners: !caller.restricted(),
        })
    }

    fn session(&self, row: &SessionRow, with_activity: bool) -> rusqlite::Result<DashboardSession> {
        let name = &row.name;
        let activity = match with_activity {
            true => {
                let events = self.rows.last_events(name, ACTIVITY_EVENTS)?;
                let events: Vec<EventData> = events.iter().map(|e| e.data()).collect();
                condense(&events)
            }
            false => Vec::new(),
        };
        let subagents = self.subagents.get(name).copied().unwrap_or_default();
        let running_subagents = match subagents.running {
            0 => None,
            _ => {
                let mut running = self.rows.subagents(name, 0)?;
                running.truncate(TREE_SUBAGENTS);
                Some(running)
            }
        };
        Ok(DashboardSession {
            name: name.clone(),
            agent: row.agent.clone(),
            workspace: row.workspace.clone(),
            title: row.title.clone(),
            state: row.state,
            created_at: row.created_at.clone(),
            updated_at: row.updated_at.clone(),
            queued: self.queues.get(name).copied(),
            unreachable: None,
            cwd: row.cwd.clone(),
            model: row.model.clone(),
            owner: row.owner.clone().filter(|_| self.owners),
            live: self.live.contains(name),
            state_since: row.state_since.clone(),
            last_activity: row.last_activity.clone(),
            activity,
            pending: row.pending.clone(),
            subagents,
            running_subagents,
        })
    }

    /// Open sessions, then the newest closed ones.
    fn sessions(&self, rows: &[SessionRow]) -> rusqlite::Result<Vec<DashboardSession>> {
        let (closed, open): (Vec<_>, Vec<_>) = rows
            .iter()
            .partition(|row| row.state == SessionState::Closed);
        let skipped = closed.len().saturating_sub(CLOSED_SHOWN);
        let open = open.into_iter().map(|row| self.session(row, true));
        let closed = closed.into_iter().skip(skipped);
        open.chain(closed.map(|row| self.session(row, false)))
            .collect()
    }
}

impl Shared {
    fn live_names(&self) -> Vec<String> {
        let inner = self.lock();
        let names = inner.live.keys().filter(|name| inner.is_running(name));
        names.cloned().collect()
    }

    /// The session's row, as if it did not exist when the caller may not see it.
    pub fn visible(&self, name: &str, caller: &Caller) -> Result<SessionRow> {
        let found = self
            .store
            .read(|rows| rows.get(name))?
            .filter(|row| caller.can_see(row.owner.as_deref()));
        if let Some(row) = found {
            return Ok(row);
        }
        let rows = self.store.read(|rows| rows.list(None))?;
        let others: Vec<String> = rows
            .into_iter()
            .filter(|row| caller.can_see(row.owner.as_deref()))
            .map(|row| row.name)
            .collect();
        Err(not_found(name, &others))
    }

    /// The agents the caller may use, in config order.
    pub fn allowed_agents(&self, caller: &Caller) -> Vec<&Agent> {
        let allowed = |agent: &&Agent| match &caller.program {
            Some(program) => program.agents.contains(&agent.id),
            None => true,
        };
        self.deps.config.agents.iter().filter(allowed).collect()
    }

    /// The configured default when the caller may use it, else the first it may.
    pub fn default_agent(&self, caller: &Caller) -> Option<&str> {
        let agents = &self.deps.config.agents;
        let configured = agents.iter().find(|a| a.default).or(agents.first());
        let allowed = self.allowed_agents(caller);
        configured
            .filter(|agent| allowed.iter().any(|a| a.id == agent.id))
            .or(match &caller.program {
                Some(program) => program
                    .agents
                    .iter()
                    .find_map(|id| self.deps.config.agent(id)),
                None => None,
            })
            .map(|agent| agent.id.as_str())
    }

    pub fn workspaces(&self, caller: &Caller) -> Vec<WorkspaceInfo> {
        let all = &self.deps.config.workspaces;
        let allowed = |id: &str| match &caller.program {
            Some(program) => program.workspaces.iter().any(|w| w == id),
            None => true,
        };
        let configured = all.iter().find(|w| w.default).or(all.first());
        let default = configured
            .filter(|w| allowed(&w.id))
            .or(match &caller.program {
                Some(program) => program
                    .workspaces
                    .iter()
                    .find_map(|id| self.deps.config.workspace(id)),
                None => None,
            })
            .map(|w| w.id.as_str());
        all.iter()
            .filter(|w| allowed(&w.id))
            .map(|w| WorkspaceInfo {
                id: w.id.clone(),
                path: w.path.display().to_string(),
                host: None,
                description: w.description.clone(),
                unreachable: None,
                default: Some(w.id.as_str()) == default,
            })
            .collect()
    }

    pub fn agents(&self, caller: &Caller) -> Vec<AgentInfo> {
        let chosen = or_empty(self.store.read(|rows| rows.agent_defaults()));
        let workspaces = self.workspaces(caller);
        let default = self.default_agent(caller);
        self.allowed_agents(caller)
            .into_iter()
            .map(|agent| {
                let chosen = chosen.get(&agent.id).map(String::as_str);
                let models = self.deps.catalog.models(agent, chosen);
                AgentInfo {
                    id: agent.id.clone(),
                    driver: agent.driver(),
                    model: self.deps.catalog.default_model(agent, chosen),
                    description: agent.description.clone(),
                    models: (!models.is_empty()).then_some(models),
                    host: None,
                    workspace: agent
                        .workspace
                        .clone()
                        .filter(|id| workspaces.iter().any(|w| &w.id == id)),
                    unreachable: None,
                    default: Some(agent.id.as_str()) == default,
                }
            })
            .collect()
    }

    pub fn set_default_model(
        &self,
        id: &str,
        model: Option<&str>,
        caller: &Caller,
    ) -> Result<AgentInfo> {
        if caller.restricted() {
            return Err(Error::new(
                ErrorCode::Forbidden,
                "Only an unrestricted user can change an agent's default model.",
            ));
        }
        let no_agent = || {
            let ids: Vec<&str> = self
                .deps
                .config
                .agents
                .iter()
                .map(|a| a.id.as_str())
                .collect();
            Error::new(
                ErrorCode::NotFound,
                format!(
                    "There is no agent called {id}. Available: {}.",
                    ids.join(", ")
                ),
            )
        };
        let agent = self.deps.config.agent(id).ok_or_else(no_agent)?;
        if agent.models.is_empty() {
            return Err(Error::new(
                ErrorCode::BadInput,
                format!("The {id} agent has no model catalog to choose from."),
            ));
        }
        let configured = self.deps.catalog.default_model(agent, None);
        match model.filter(|model| Some(*model) != configured.as_deref()) {
            None => self
                .store
                .write(|rows| rows.clear_agent_default(id).map_err(Error::from))?,
            Some(model) => {
                check_model(agent, model)?;
                let at = crate::time::now();
                self.store.write(|rows| {
                    rows.set_agent_default(id, model, &at, caller.email.as_deref())
                        .map_err(Error::from)
                })?;
            }
        }
        self.agents(caller)
            .into_iter()
            .find(|agent| agent.id == id)
            .ok_or_else(no_agent)
    }

    pub fn list(&self, state: Option<SessionState>, caller: &Caller) -> Vec<SessionSummary> {
        or_empty(self.store.read(|rows| {
            let subagents = rows.subagent_counts()?;
            let queues = rows.queue_counts()?;
            Ok(rows
                .list(state)?
                .into_iter()
                .filter(|row| caller.can_see(row.owner.as_deref()))
                .map(|row| SessionSummary {
                    view: view_of(&row, queues.get(&row.name).copied().unwrap_or(0)),
                    subagents: Some(subagents.get(&row.name).copied().unwrap_or_default()),
                    last_activity: row.last_activity,
                    pending: row.pending,
                })
                .collect())
        }))
    }

    /// What the plan usage of these agents is about.
    pub fn usage_kinds(agents: &[AgentInfo]) -> (bool, bool) {
        let uses = |kind| agents.iter().any(|a| a.driver == kind);
        (uses(DriverKind::Claude), uses(DriverKind::Acp))
    }

    pub fn snapshot(&self, caller: &Caller) -> DashboardSnapshot {
        let live = self.live_names();
        let draining = self.lock().draining;
        let (rows, sessions) = or_empty(self.store.read(|rows| {
            let mut all = rows.list(None)?;
            all.retain(|row| caller.can_see(row.owner.as_deref()));
            let sessions = Dashboard::new(rows, live, caller)?.sessions(&all)?;
            Ok((all, sessions))
        }));
        let agents = self.agents(caller);
        let (claude, ollama) = Self::usage_kinds(&agents);
        let usage = self.deps.usage.snapshot(UsageScope {
            agents: &agents,
            sessions: &rows,
            claude,
            ollama,
        });
        let mut by_state: BTreeMap<SessionState, u32> =
            SessionState::ALL.into_iter().map(|s| (s, 0)).collect();
        for row in &rows {
            *by_state.entry(row.state).or_default() += 1;
        }
        let count = |yes: &dyn Fn(&DashboardSession) -> bool| {
            sessions.iter().filter(|s| yes(s)).count() as u32
        };
        let counts = DashboardCounts {
            total: rows.len() as u32,
            live: count(&|s| s.live),
            max_live: u32::try_from(self.deps.config.max_live_sessions).unwrap_or(u32::MAX),
            by_state,
            executing: count(&|s| is_executing(s.state, s.subagents)),
            subagents_running: sessions.iter().map(|s| s.subagents.running).sum(),
        };
        let mut catalog = BTreeMap::new();
        let agents = agents
            .into_iter()
            .map(|mut info| {
                if let Some(models) = info.models.take() {
                    catalog.insert(info.id.clone(), models);
                }
                let config_default = self
                    .deps
                    .config
                    .agent(&info.id)
                    .and_then(|agent| self.deps.catalog.default_model(agent, None));
                let live_sessions: Vec<String> = sessions
                    .iter()
                    .filter(|s| s.live && s.agent == info.id)
                    .map(|s| s.name.clone())
                    .collect();
                DashboardAgent {
                    default_overridden: info.model.is_some() && info.model != config_default,
                    config_default,
                    live: live_sessions.len() as u32,
                    live_sessions,
                    info,
                }
            })
            .collect();
        let boards = self.deps.catalog.boards();
        DashboardSnapshot {
            viewer: Viewer {
                email: caller.email.clone(),
                restricted: caller.restricted(),
            },
            agents,
            catalog,
            benchmarks: (!boards.is_empty()).then_some(DashboardBenchmarks { boards }),
            usage,
            workspaces: self.workspaces(caller),
            sessions,
            draining: draining.then_some(true),
            counts,
            archive: self
                .deps
                .history
                .as_ref()
                .and_then(|history| history.archive_summary(caller)),
        }
    }

    pub fn dashboard_sessions(&self) -> Vec<DashboardSession> {
        let live = self.live_names();
        or_empty(self.store.read(|rows| {
            let all = rows.list(None)?;
            Dashboard::new(rows, live, &Caller::owner())?.sessions(&all)
        }))
    }

    pub fn status_rows(&self) -> Vec<StatusRow> {
        let rows = or_empty(self.store.read(|rows| rows.list(None)));
        rows.into_iter()
            .filter(|row| row.state != SessionState::Closed)
            .map(|row| StatusRow {
                name: row.name,
                title: row.title,
                agent: row.agent,
                state: row.state,
                since: row.state_since.unwrap_or(row.updated_at),
                host: None,
                pending: row.pending,
            })
            .collect()
    }

    pub fn detail(
        &self,
        name: &str,
        options: DetailOptions,
        caller: &Caller,
    ) -> Result<SessionDetail> {
        let row = self.visible(name, caller)?;
        let live = self.live_names();
        let limit = options.limit.unwrap_or(EVENT_CAP).clamp(1, EVENT_CAP);
        Ok(self.store.read(|rows| {
            let last_seq = rows.last_seq(name)?;
            let page = match options.since {
                Some(since) => rows.events_page(name, since.min(LAST_SEQ), limit)?,
                None => rows.last_events(name, limit)?,
            };
            Ok(SessionDetail {
                session: Dashboard::new(rows, live, caller)?.session(&row, true)?,
                subagents: rows.subagents(name, FINISHED_SUBAGENTS)?,
                queue: rows
                    .queue(name)?
                    .into_iter()
                    .map(|queued| QueuedMessage {
                        id: queued.id,
                        text: truncate(&queued.text, QUEUE_CHARS),
                        at: queued.at,
                    })
                    .collect(),
                last_seq,
                has_more: page.last().is_some_and(|e| e.seq < last_seq),
                truncated: options.since.is_none() && page.first().is_some_and(|e| e.seq > 1),
                events: page
                    .into_iter()
                    .map(|e| DashboardEvent {
                        seq: e.seq,
                        at: e.at,
                        event: e.event,
                    })
                    .collect(),
            })
        })?)
    }

    /// Whether a waiter should hear something now.
    pub fn ready(&self, name: &str, cursor: u64) -> rusqlite::Result<bool> {
        self.store.read(|rows| {
            let Some(row) = rows.get(name)? else {
                return Ok(true);
            };
            if row.state == SessionState::Waiting {
                return Ok(true);
            }
            let news = rows.news_after(name, cursor)?;
            let busy = matches!(row.state, SessionState::Working | SessionState::Starting);
            Ok(news.turn_over || (news.any && !busy))
        })
    }

    pub fn wait_result(&self, name: &str, cursor: u64) -> Result<WaitResult> {
        let (row, events, last_seq) = self.store.read(|rows| {
            Ok((
                rows.get(name)?,
                rows.events_after(name, cursor)?,
                rows.last_seq(name)?,
            ))
        })?;
        let row = row.ok_or_else(|| not_found(name, &[]))?;
        let events: Vec<EventData> = events.iter().map(|e| e.data()).collect();
        let turn_end = events
            .iter()
            .rposition(|e| matches!(e, EventData::Driver(DriverEvent::TurnEnd { .. })));
        let last_text = |before: usize| {
            events[..before].iter().rev().find_map(|e| match e {
                EventData::Driver(DriverEvent::Text { text }) => Some(text.clone()),
                _ => None,
            })
        };
        let reply = turn_end.and_then(|at| match &events[at] {
            EventData::Driver(DriverEvent::TurnEnd {
                result: Some(result),
                ..
            }) => Some(result.clone()),
            _ => last_text(at),
        });
        let error = events.iter().rev().find_map(|e| match e {
            EventData::Driver(DriverEvent::Error {
                message,
                fatal: true,
            }) => Some(message.clone()),
            _ => None,
        });
        Ok(WaitResult {
            session: row.name,
            state: row.state,
            cursor: last_seq,
            activity: condense(&events),
            pending: row.pending.filter(|_| row.state == SessionState::Waiting),
            reply: reply.filter(|text| !text.is_empty()),
            error: error.filter(|text| row.state == SessionState::Failed && !text.is_empty()),
        })
    }
}

/// An agent without a catalog takes any model.
pub(super) fn check_model(agent: &Agent, model: &str) -> Result<()> {
    if agent.models.is_empty() || agent.models.iter().any(|m| m.id == model) {
        return Ok(());
    }
    let ids: Vec<&str> = agent.models.iter().map(|m| m.id.as_str()).collect();
    Err(Error::new(
        ErrorCode::BadInput,
        format!(
            "The {} agent has no model called {model}. Choose one of: {}.",
            agent.id,
            ids.join(", ")
        ),
    ))
}
