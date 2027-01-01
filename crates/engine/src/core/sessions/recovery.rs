//! Stopping without losing work, and picking it up again.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, timeout, timeout_at};

use super::launch::Opening;
use super::state::{Shared, retire};
use crate::api::{Error, ErrorCode};
use crate::core::leftovers::{AgentProcess, attended, end_leftovers};
use crate::core::store::{EventData, Rows, SessionRow};
use crate::types::{SessionState, SubagentCounts};

/// An agent that does not react to its interrupt must not hold up a restart.
const INTERRUPT_LIMIT: Duration = Duration::from_secs(5);
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(20);

pub(super) fn is_executing(state: SessionState, subagents: SubagentCounts) -> bool {
    matches!(state, SessionState::Working | SessionState::Starting) || subagents.running > 0
}

fn executing(rows: &Rows<'_>) -> rusqlite::Result<Vec<SessionRow>> {
    let counts = rows.subagent_counts()?;
    let mut found = rows.list(None)?;
    found.retain(|row| {
        let subagents = counts.get(&row.name).copied().unwrap_or_default();
        row.state != SessionState::Closed && is_executing(row.state, subagents)
    });
    Ok(found)
}

impl Shared {
    pub fn quiet(&self) -> bool {
        // Before that, sessions that will go on may still look parked.
        if !*self.recovered.borrow() {
            return false;
        }
        let still = self.store.read(|rows| {
            let queues = rows.queue_counts()?;
            // A queue kept by an interrupt goes out after a restart, and nobody asked for that.
            let queued = rows.list(None)?.iter().any(|row| {
                row.state == SessionState::Waiting
                    || (!matches!(row.state, SessionState::Closed | SessionState::Failed)
                        && queues.contains_key(&row.name))
            });
            Ok(!queued && executing(rows)?.is_empty())
        });
        still.unwrap_or_else(|err| {
            tracing::error!("could not read the sessions: {err}");
            false
        })
    }

    /// No new turns start from here on. Running ones get up to `limit` to finish; whatever is still
    /// executing then is marked to go on after the restart, interrupted, and returned.
    pub async fn drain(&self, limit: Duration) -> Vec<String> {
        let mut changes = self.changes.subscribe();
        self.lock().draining = true;
        let deadline = Instant::now() + limit;
        loop {
            match self.store.read(executing) {
                Ok(rows) if rows.is_empty() => return Vec::new(),
                Ok(_) => {}
                Err(err) => tracing::error!("could not read the sessions: {err}"),
            }
            match timeout_at(deadline, changes.recv()).await {
                Ok(Ok(_) | Err(RecvError::Lagged(_))) => {}
                Ok(Err(RecvError::Closed)) | Err(_) => break,
            }
        }
        let (left, turns) = {
            let inner = self.lock();
            let left = self.transact(&inner, |tx| {
                let left = executing(tx.rows)?;
                for row in &left {
                    tx.set_carry_on(&row.name, true)?;
                    tx.append(
                        &row.name,
                        EventData::note(
                            "switchboard is restarting; this turn was interrupted and continues after the restart",
                        ),
                    )?;
                }
                Ok::<_, rusqlite::Error>(left)
            });
            let left = left.unwrap_or_else(|err| {
                // Their state says the same: they are found to have been cut off by the next start.
                tracing::error!("could not mark sessions to go on after the restart: {err}");
                self.store.read(executing).unwrap_or_default()
            });
            let left: Vec<String> = left.into_iter().map(|row| row.name).collect();
            let turns: Vec<(String, u64, u64)> = left
                .iter()
                .filter_map(|name| {
                    let proc = inner.live.get(name)?;
                    Some((name.clone(), proc.id, proc.turn_number()?))
                })
                .collect();
            (left, turns)
        };
        join_all(turns.iter().map(async |(name, id, turn)| {
            let _ = timeout(INTERRUPT_LIMIT, self.interrupt(name, *id, *turn)).await;
        }))
        .await;
        left
    }

    /// Ends every agent process and lets everyone waiting go. What the sessions were doing stays in the
    /// database for the next start.
    pub async fn shutdown(&self) {
        {
            let mut inner = self.lock();
            inner.draining = true;
            inner.stopped = true;
            let stopped = self.transact(&inner, |tx| {
                for name in inner.live.keys() {
                    tx.rows.stop_subagents(name, &tx.at)?;
                }
                Ok::<_, rusqlite::Error>(())
            });
            if let Err(err) = stopped {
                tracing::error!("could not write the database while stopping: {err}");
            }
            for (_, proc) in std::mem::take(&mut inner.live) {
                retire(proc);
            }
            inner.wake_all();
        }
        let all_gone = join_all(self.slots().into_iter().map(|slot| slot.lock_owned()));
        if timeout(SHUTDOWN_LIMIT, all_gone).await.is_err() {
            tracing::warn!("some agents did not end in time");
        }
    }

    /// Parks everything left over from the last run and decides what goes on. Sessions cut off in the
    /// middle of something, by a crash or a drain, will be told to carry on; ones with queued messages get
    /// them. Returns those, and the agents the last run left behind.
    pub async fn take_stock(&self) -> anyhow::Result<(Vec<String>, Vec<AgentProcess>)> {
        let mut launched = self.store.read(|rows| rows.processes())?;
        // Another process on the same state may be in the middle of a turn: hands off.
        let theirs: BTreeSet<String> = attended(&launched)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|agent| agent.session)
            .collect();
        launched.retain(|agent| !theirs.contains(&agent.session));
        let mut inner = self.lock();
        let targets = self.transact(&inner, |tx| {
            let subagents = tx.rows.subagent_counts()?;
            let queues = tx.rows.queue_counts()?;
            let mut targets = Vec::new();
            for row in tx.rows.list(None)? {
                let name = &row.name;
                if theirs.contains(name) {
                    continue;
                }
                let had_subagents = subagents.get(name).is_some_and(|s| s.running > 0);
                if had_subagents {
                    tx.rows.stop_subagents(name, &tx.at)?;
                }
                if row.state == SessionState::Closed {
                    continue;
                }
                let mid_turn = matches!(
                    row.state,
                    SessionState::Starting | SessionState::Working | SessionState::Waiting
                );
                let live = mid_turn || row.state == SessionState::Idle;
                let cut = mid_turn || row.carry_on || (live && had_subagents);
                if live {
                    tx.enter(name, SessionState::Parked)?;
                }
                if cut {
                    // Kept until the agent was told to go on, so that being stopped again before that
                    // does not lose its work.
                    tx.set_carry_on(name, true)?;
                    tx.append(
                        name,
                        EventData::note("switchboard restarted; the last turn was interrupted"),
                    )?;
                }
                if cut || (row.state != SessionState::Failed && queues.contains_key(name)) {
                    targets.push(row.name);
                }
            }
            Ok::<_, rusqlite::Error>(targets)
        })?;
        inner.recovering.extend(targets.iter().cloned());
        Ok((targets, launched))
    }

    pub async fn recover(self: Arc<Self>, targets: Vec<String>, launched: Vec<AgentProcess>) {
        match end_leftovers(&launched).await {
            Ok(left) => {
                self.insist(|| self.settle_leftovers(&launched, &left))
                    .await;
            }
            Err(err) => tracing::error!("could not check for agents left running: {err}"),
        }
        self.leftovers_ended.send_replace(true);
        for name in targets {
            if let Err(err) = self.carry_on(&name).await {
                self.insist(|| self.gave_up(&name, &err)).await;
            }
        }
        self.recovered.send_replace(true);
    }

    fn settle_leftovers(
        &self,
        launched: &[AgentProcess],
        left: &[AgentProcess],
    ) -> rusqlite::Result<()> {
        self.transact(&self.lock(), |tx| {
            for agent in launched {
                if !left.contains(agent) {
                    tx.rows.forget_process(agent)?;
                } else if tx.rows.get(&agent.session)?.is_some() {
                    tx.append(
                        &agent.session,
                        EventData::note(
                            "the agent from before the restart is still running and could not be stopped",
                        ),
                    )?;
                }
            }
            Ok(())
        })
    }

    async fn carry_on(self: &Arc<Self>, name: &str) -> Result<(), Error> {
        let (launching, opening) = {
            let mut inner = self.lock();
            if inner.draining || !inner.recovering.contains(name) {
                return Ok(());
            }
            let Some(row) = self.store.read(|rows| rows.get(name))? else {
                return Ok(());
            };
            self.resume(&mut inner, &row, |_, lead| {
                Ok(Opening::Deliver { lead, extra: None })
            })?
        };
        self.open(launching, opening).await
    }

    fn gave_up(&self, name: &str, err: &Error) -> rusqlite::Result<()> {
        let mut inner = self.lock();
        self.transact(&inner, |tx| {
            let Some(row) = tx.rows.get(name)? else {
                return Ok(());
            };
            if row.state == SessionState::Closed {
                return Ok(());
            }
            // Without the agent or its conversation there is nothing to try again with.
            let hopeless = err.code == ErrorCode::NotFound
                || (row.agent_session_id.is_none() && tx.rows.unanswered_prompt(name)?.is_none());
            if hopeless {
                tx.set_carry_on(name, false)?;
            }
            tx.append(
                name,
                EventData::note(format!("could not continue after the restart: {err}")),
            )
        })?;
        inner.recovering.remove(name);
        Ok(())
    }
}
