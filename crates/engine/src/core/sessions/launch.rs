//! Starting agents: making room, waiting for a session's old process to be gone, and what a new one does first.

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{mpsc, oneshot};

use super::events::pump;
use super::state::{Inner, Proc, Run, Shared, Tx, closed, not_running, retire};
use super::turns::{Begun, Extra, carry_on_lead, log_prompt, take_turn};
use crate::api::{Error, ErrorCode, Result};
use crate::config::{Agent, AgentKind};
use crate::core::store::{EventData, Rows, SessionRow};
use crate::drivers::{Driver, DriverStart};
use crate::types::SessionState;

const REFRESHED: &str = "agent restarted; instructions, skills and MCP servers reloaded";

/// How to start an agent, kept for starting it once more.
pub(super) struct Spec {
    pub driver: Arc<dyn Driver>,
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub resume: Option<String>,
    pub prior_cost_usd: f64,
    pub append_system_prompt: Option<String>,
}

/// A place in `live` that is taken; the agent is not started yet.
pub(super) struct Launching {
    pub name: String,
    pub id: u64,
    pub spec: Arc<Spec>,
    /// The session parked to make room.
    pub evicted: Option<String>,
}

pub(super) enum LaunchError {
    /// The session was closed or given up meanwhile, and the agent ended.
    Gone,
    /// The agent could not be started. The caller settles the session.
    Refused(String),
}

/// What an agent is started for.
pub(super) enum Opening {
    /// A new session's first turn. The log shows `prompt`, the agent gets `told`.
    First { prompt: String, told: String },
    /// The queue, after `lead`, with `extra` in its place.
    Deliver {
        lead: Option<String>,
        extra: Option<Extra>,
    },
    /// Only to be there again. What was queued up to message `after` was there before and stays.
    Refresh { after: i64 },
}

enum Room {
    Free,
    /// This session's, which is idle.
    Of(String),
    None,
}

enum Opened {
    Turn(u64),
    Nothing,
    Gone,
}

impl Shared {
    pub fn agent_and_driver(&self, id: &str) -> Option<(&Agent, Arc<dyn Driver>)> {
        self.deps
            .config
            .agent(id)
            .zip(self.deps.drivers.get(id).cloned())
    }

    /// Where agents find summaries of past sessions.
    pub fn agent_hint(&self) -> Option<String> {
        let archive = self.deps.config.archive.as_ref().filter(|a| a.agent_hint)?;
        Some(format!(
            "Past sessions are summarized in {} (markdown files plus index.jsonl, newest last). Grep them when earlier work matters.",
            archive.dir.display()
        ))
    }

    pub fn system_prompt(&self, agent: &Agent) -> Option<String> {
        let AgentKind::Claude {
            append_system_prompt,
            ..
        } = &agent.kind
        else {
            return None;
        };
        let parts: Vec<String> = [append_system_prompt.clone(), self.agent_hint()]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    /// Whether one more session fits. The longest idle one can give up its place, but not while subagents
    /// of it are still at work.
    fn room(
        &self,
        inner: &Inner,
        rows: &Rows<'_>,
        for_session: Option<&str>,
    ) -> rusqlite::Result<Room> {
        let others: Vec<&String> = inner
            .live
            .keys()
            .filter(|name| Some(name.as_str()) != for_session)
            .collect();
        if others.len() < self.deps.config.max_live_sessions {
            return Ok(Room::Free);
        }
        let mut oldest: Option<SessionRow> = None;
        for name in others.into_iter().filter(|name| inner.is_running(name)) {
            let Some(row) = rows.get(name)? else {
                continue;
            };
            if row.state == SessionState::Idle
                && rows.running_subagents(name)? == 0
                && oldest
                    .as_ref()
                    .is_none_or(|o| row.updated_at < o.updated_at)
            {
                oldest = Some(row);
            }
        }
        Ok(oldest.map_or(Room::None, |row| Room::Of(row.name)))
    }

    fn no_room(&self) -> Error {
        Error::new(
            ErrorCode::Capacity,
            format!(
                "All {} live session slots are busy. Wait for one to finish or close one first.",
                self.deps.config.max_live_sessions
            ),
        )
    }

    pub fn check_room(&self) -> Result<()> {
        let inner = self.lock();
        match self.store.read(|rows| self.room(&inner, rows, None))? {
            Room::None => Err(self.no_room()),
            Room::Free | Room::Of(_) => Ok(()),
        }
    }

    /// Parks a session when that is what it takes to fit one more, and names it for `occupy`.
    pub fn make_room(
        &self,
        inner: &Inner,
        tx: &mut Tx<'_>,
        for_session: &str,
    ) -> Result<Option<String>> {
        match self.room(inner, tx.rows, Some(for_session))? {
            Room::Free => Ok(None),
            Room::None => Err(self.no_room()),
            Room::Of(name) => {
                tx.enter(&name, SessionState::Parked)?;
                Ok(Some(name))
            }
        }
    }

    /// Takes the place in `live` once the transaction that decided it committed.
    pub fn occupy(
        &self,
        inner: &mut Inner,
        name: &str,
        spec: Spec,
        evicted: Option<String>,
    ) -> Launching {
        if let Some(proc) = evicted.as_ref().and_then(|name| inner.live.remove(name)) {
            retire(proc);
        }
        let id = inner.next_id();
        let spec = Arc::new(spec);
        if let Some(old) = inner
            .live
            .insert(name.to_owned(), Proc::new(id, spec.clone()))
        {
            retire(old);
        }
        Launching {
            name: name.to_owned(),
            id,
            spec,
            evicted,
        }
    }

    /// Decides to continue a session's conversation in a new process, replacing one it still has.
    /// `Opening` is what `opening` makes of the lead for work that a restart cut short.
    pub fn resume(
        &self,
        inner: &mut Inner,
        row: &SessionRow,
        opening: impl FnOnce(&Tx<'_>, Option<String>) -> rusqlite::Result<Opening>,
    ) -> Result<(Launching, Opening)> {
        let name = &row.name;
        if row.state == SessionState::Closed {
            return Err(closed(name));
        }
        let unanswered = match row.carry_on {
            true => self.store.read(|rows| rows.unanswered_prompt(name))?,
            false => None,
        };
        // Without a conversation only a prompt it never acted on can be started over.
        if row.agent_session_id.is_none() && unanswered.is_none() {
            return Err(Error::new(
                ErrorCode::BadInput,
                format!(
                    "{name} cannot be resumed: the agent never reported a conversation id. Start a new session instead."
                ),
            ));
        }
        let Some((agent, driver)) = self.agent_and_driver(&row.agent) else {
            return Err(Error::new(
                ErrorCode::NotFound,
                format!(
                    "The agent {} for {name} is no longer configured.",
                    row.agent
                ),
            ));
        };
        let lead = row
            .carry_on
            .then(|| carry_on_lead(unanswered, row.agent_session_id.is_some()));
        let seen: &Inner = inner;
        let (evicted, opening) = self.transact(seen, |tx| {
            let evicted = self.make_room(seen, tx, name)?;
            let opening = opening(tx, lead)?;
            tx.enter(name, SessionState::Starting)?;
            Ok::<_, Error>((evicted, opening))
        })?;
        let spec = Spec {
            driver,
            cwd: row.cwd.clone().into(),
            model: row.model.clone(),
            resume: row.agent_session_id.clone(),
            prior_cost_usd: row.usage.cost_usd,
            append_system_prompt: self.system_prompt(agent),
        };
        Ok((self.occupy(inner, name, spec, evicted), opening))
    }

    pub async fn launch(self: &Arc<Self>, launching: &Launching) -> Result<(), LaunchError> {
        let Launching {
            name,
            id,
            spec,
            evicted,
        } = launching;
        if let Some(evicted) = evicted {
            self.gone(evicted).await;
        }
        let slot = self.slot(name).lock_owned().await;
        if self.lock().proc(name, *id).is_none() {
            return Err(LaunchError::Gone);
        }
        let (events, received) = mpsc::unbounded_channel();
        let (up, is_up) = oneshot::channel();
        tokio::spawn(pump(
            Arc::downgrade(self),
            name.clone(),
            *id,
            received,
            is_up,
        ));
        let agent = spec
            .driver
            .start(DriverStart {
                cwd: spec.cwd.clone(),
                model: spec.model.clone(),
                resume: spec.resume.clone(),
                prior_cost_usd: spec.resume.as_ref().map(|_| spec.prior_cost_usd),
                append_system_prompt: spec.append_system_prompt.clone(),
                env: [("SWITCHBOARD_SESSION".to_owned(), name.clone())].into(),
                events,
            })
            .await
            .map_err(LaunchError::Refused)?;
        let run = Run { agent, slot };
        let unwanted = match self.lock().proc(name, *id) {
            Some(proc) => {
                proc.run = Some(run);
                None
            }
            None => Some(run),
        };
        if let Some(run) = unwanted {
            run.agent.close().await;
            return Err(LaunchError::Gone);
        }
        let _ = up.send(());
        Ok(())
    }

    /// Starts the agent and does what it was started for.
    pub async fn open(self: &Arc<Self>, launching: Launching, opening: Opening) -> Result<()> {
        let Launching { name, id, .. } = &launching;
        match self.launch(&launching).await {
            Ok(()) => {}
            Err(LaunchError::Gone) => return Err(self.why_gone(name)),
            Err(LaunchError::Refused(message)) => {
                self.insist(|| self.launch_failed(name, *id)).await;
                if self.is_closed(name) {
                    return Err(closed(name));
                }
                return Err(Error::new(
                    ErrorCode::BadInput,
                    format!("Could not start the agent: {message}"),
                ));
            }
        }
        let opened = self.insist(|| self.opened(name, *id, &opening)).await;
        if self.insist(|| self.was_stillborn(name, *id)).await == Some(true) {
            return Ok(());
        }
        match opened {
            Some(Opened::Turn(turn)) => self.prompt(name, *id, turn, false).await,
            Some(Opened::Nothing) => Ok(()),
            Some(Opened::Gone) | None => Err(self.why_gone(name)),
        }
    }

    fn launch_failed(&self, name: &str, id: u64) -> rusqlite::Result<()> {
        let mut inner = self.lock();
        if inner.proc(name, id).is_none() {
            return Ok(());
        }
        self.transact(&inner, |tx| {
            let resumable = tx.row(name)?.agent_session_id.is_some();
            tx.rows.stop_subagents(name, &tx.at)?;
            tx.enter(
                name,
                match resumable {
                    true => SessionState::Parked,
                    false => SessionState::Failed,
                },
            )
        })?;
        inner.live.remove(name);
        Ok(())
    }

    fn opened(
        self: &Arc<Self>,
        name: &str,
        id: u64,
        opening: &Opening,
    ) -> rusqlite::Result<Opened> {
        let mut inner = self.lock();
        if inner.proc(name, id).is_none() {
            return Ok(Opened::Gone);
        }
        let begun = self.transact(&inner, |tx| match opening {
            Opening::First { prompt, told } => {
                log_prompt(tx, name, prompt)?;
                Ok(Some(Begun {
                    told: told.clone(),
                    ..Begun::default()
                }))
            }
            Opening::Deliver { lead, extra } => {
                let begun = take_turn(tx, name, lead.as_deref(), extra.as_ref())?;
                if begun.is_none() {
                    tx.enter(name, SessionState::Idle)?;
                }
                Ok(begun)
            }
            Opening::Refresh { after } => {
                tx.enter(name, SessionState::Idle)?;
                tx.append(name, EventData::note(REFRESHED))?;
                let arrived = tx.rows.queue(name)?.iter().any(|row| row.id > *after);
                match arrived && !inner.draining {
                    true => take_turn(tx, name, None, None),
                    false => Ok(None),
                }
            }
        })?;
        inner.recovering.remove(name);
        Ok(match begun {
            Some(begun) => Opened::Turn(inner.begin(name, begun)),
            None => {
                self.arm_park(&mut inner, name);
                Opened::Nothing
            }
        })
    }

    /// Settles an agent that died before it had a turn, now that it would have one.
    fn was_stillborn(self: &Arc<Self>, name: &str, id: u64) -> rusqlite::Result<bool> {
        let mut inner = self.lock();
        let Some(proc) = inner.proc(name, id) else {
            return Ok(false);
        };
        let Some(message) = proc.stillborn.clone() else {
            return Ok(false);
        };
        match proc.turn.is_some() {
            true => self.launch_again(&mut inner, name)?,
            false => self.died(&mut inner, name, &message, None)?,
        }
        Ok(true)
    }

    pub fn is_closed(&self, name: &str) -> bool {
        let row = self.store.read(|rows| rows.get(name));
        matches!(row, Ok(Some(row)) if row.state == SessionState::Closed)
    }

    pub fn why_gone(&self, name: &str) -> Error {
        match self.is_closed(name) {
            true => closed(name),
            false => not_running(name),
        }
    }
}
