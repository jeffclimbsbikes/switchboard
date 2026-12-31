//! What agents report, in order, one step per event.

use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::time::sleep;

use super::launch::{LaunchError, Launching};
use super::state::{Inner, Proc, Shared, Timer, Tx, retire};
use super::turns::{Begun, take_turn};
use crate::api::AttentionKind;
use crate::core::activity::{condense, describe_request};
use crate::core::leftovers::AgentProcess;
use crate::core::store::{EventData, Patch, SubagentStart};
use crate::drivers::DriverEvent;
use crate::types::{DriverKind, PendingRequest, SessionState, StopReason, SubagentStatus};

const NOTE_CHARS: usize = 300;

/// Hands a process's events on, one after the other, until it is given up.
pub(super) async fn pump(
    shared: Weak<Shared>,
    name: String,
    id: u64,
    mut events: mpsc::UnboundedReceiver<DriverEvent>,
    is_up: oneshot::Receiver<()>,
) {
    while let Some(event) = events.recv().await {
        let Some(shared) = shared.upgrade() else {
            return;
        };
        if shared.insist(|| shared.on_event(&name, id, &event)).await != Some(true) {
            return;
        }
    }
    // The driver let go of a session that nobody ended.
    if is_up.await.is_ok()
        && let Some(shared) = shared.upgrade()
    {
        let event = DriverEvent::Error {
            message: "the agent ended without saying why".into(),
            fatal: true,
        };
        shared.insist(|| shared.on_event(&name, id, &event)).await;
    }
}

impl Shared {
    /// `false` when the process is no longer this session's, so nothing it says counts.
    fn on_event(
        self: &Arc<Self>,
        name: &str,
        id: u64,
        event: &DriverEvent,
    ) -> rusqlite::Result<bool> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        let waited_on = inner.waited_on(name);
        let Some(proc) = inner.proc(name, id) else {
            return Ok(false);
        };
        let up = proc.run.is_some();
        match event {
            DriverEvent::Process { pid } => {
                self.store.write(|rows| {
                    rows.note_process(&AgentProcess {
                        session: name.to_owned(),
                        pid: *pid,
                        server: std::process::id(),
                        started_at: crate::time::now(),
                    })
                })?;
                return Ok(true);
            }
            DriverEvent::RateLimit { .. } => {
                self.deps.usage.note_rate_limit(event, &crate::time::now());
                return Ok(true);
            }
            DriverEvent::Subagent { .. } => {
                self.on_subagent(inner, name, event)?;
                return Ok(true);
            }
            DriverEvent::Error {
                message,
                fatal: true,
            } => {
                if !proc.failed_to_launch() {
                    self.died(inner, name, message, None)?;
                } else if proc.turn.is_some() {
                    self.launch_again(inner, name)?;
                } else {
                    proc.stillborn = Some(message.clone());
                }
                return Ok(false);
            }
            DriverEvent::TurnEnd { .. } => {
                self.on_turn_end(inner, name, event, up, waited_on)?;
                if let Some(proc) = inner.proc(name, id) {
                    proc.alive = true;
                }
                return Ok(true);
            }
            _ => {}
        }
        let data = EventData::Driver(event.clone());
        let started = self.transact(inner, |tx| {
            let row = tx.row(name)?;
            let mut patch = Patch {
                last_activity: condense([&data]).pop(),
                ..Patch::default()
            };
            // Claude Code starts turns by itself, when a background task finished. Other agents only
            // answer prompts, and what they still send afterwards must not make the session busy.
            let started = row.state == SessionState::Idle
                && matches!(
                    event,
                    DriverEvent::Text { .. } | DriverEvent::Tool { .. } | DriverEvent::Plan { .. }
                )
                && self
                    .deps
                    .drivers
                    .get(&row.agent)
                    .is_some_and(|d| d.kind() != DriverKind::Acp);
            if started {
                patch.state = Some(SessionState::Working);
            }
            match event {
                DriverEvent::Session { agent_session_id } => {
                    patch.agent_session_id = Some(agent_session_id.clone());
                }
                DriverEvent::Request { request } => {
                    patch.state = Some(SessionState::Waiting);
                    patch.pending = Some(Some(request.clone()));
                    if !waited_on {
                        tx.notify(name, AttentionKind::Waiting, describe_request(request));
                    }
                }
                _ => {}
            }
            tx.update(name, patch)?;
            tx.append(name, data.clone())?;
            Ok::<_, rusqlite::Error>(started)
        })?;
        let begun = started || matches!(event, DriverEvent::Request { .. });
        let own_turn = begun.then(|| {
            let mut turn = inner.turn(Begun::default());
            turn.accepted = true;
            turn
        });
        if let Some(proc) = inner.proc(name, id) {
            if !matches!(event, DriverEvent::Error { .. }) {
                proc.alive = true;
            }
            if let DriverEvent::Text { text } = event {
                proc.last_text = Some(text.clone());
            }
            // Work on a turn shows that the agent took it, even if its answer to the prompt is still out.
            let works = !matches!(
                event,
                DriverEvent::Session { .. } | DriverEvent::Error { .. }
            );
            if let Some(turn) = proc.turn.as_mut().filter(|_| works) {
                turn.accepted = true;
            }
            if let Some(turn) = own_turn {
                proc.park = None;
                proc.turn.get_or_insert(turn);
            }
        }
        if let DriverEvent::Request { request } = event {
            if let Some(proc) = inner.proc(name, id) {
                proc.answering = None;
            }
            self.arm_nag(inner, name, request.id());
        }
        Ok(true)
    }

    fn on_turn_end(
        self: &Arc<Self>,
        inner: &mut Inner,
        name: &str,
        event: &DriverEvent,
        up: bool,
        waited_on: bool,
    ) -> rusqlite::Result<()> {
        let DriverEvent::TurnEnd {
            stop_reason,
            result,
            cost_usd,
            tokens,
        } = event
        else {
            return Ok(());
        };
        let cancelled = *stop_reason == StopReason::Cancelled;
        let proc = inner.live.get(name);
        let turn = proc.and_then(|proc| proc.turn.as_ref());
        let delivers =
            up && !inner.draining && (!cancelled || turn.is_some_and(|turn| turn.deliver_next));
        let last_text = proc.and_then(|proc| proc.last_text.clone());
        let mut agent = String::new();
        let next = self.transact(inner, |tx| {
            agent = tx.row(name)?.agent;
            if up {
                tx.enter(name, SessionState::Idle)?;
            }
            tx.rows.add_turn(name, *cost_usd, *tokens)?;
            if cancelled {
                tx.rows.stop_subagents(name, &tx.at)?;
            }
            tx.append(name, EventData::Driver(event.clone()))?;
            let next = match delivers {
                true => next_turn(tx, name)?,
                false => None,
            };
            if next.is_none() && !waited_on && !cancelled {
                let reply = result.clone().or(last_text).unwrap_or_default();
                let reply: String = reply.chars().take(NOTE_CHARS).collect();
                tx.notify(
                    name,
                    AttentionKind::Done,
                    match reply.is_empty() {
                        true => "finished".to_owned(),
                        false => reply,
                    },
                );
            }
            Ok::<_, rusqlite::Error>(next)
        })?;
        self.deps
            .usage
            .record_turn(name, &agent, &crate::time::now(), event);
        if let Some(proc) = inner.live.get_mut(name) {
            proc.nag = None;
            proc.answering = None;
            if up {
                proc.turn = None;
            }
        }
        match next {
            Some(begun) => self.tell(inner, name, begun),
            None if up => self.arm_park(inner, name),
            None => {}
        }
        Ok(())
    }

    fn on_subagent(
        self: &Arc<Self>,
        inner: &mut Inner,
        name: &str,
        event: &DriverEvent,
    ) -> rusqlite::Result<()> {
        let DriverEvent::Subagent {
            id,
            status,
            description,
            agent_type,
            model,
        } = event
        else {
            return Ok(());
        };
        let id = format!("{name}:{id}");
        let running = *status == SubagentStatus::Running;
        let delivers = !running && !inner.draining && inner.is_running(name);
        let next = self.transact(inner, |tx| {
            if running {
                tx.rows.start_subagent(&SubagentStart {
                    id: &id,
                    session: name,
                    description: description.as_deref(),
                    agent_type: agent_type.as_deref(),
                    model: model.as_deref(),
                    at: &tx.at,
                })?;
            } else {
                tx.rows.end_subagent(&id, *status, &tx.at)?;
            }
            tx.update(name, Patch::default())?;
            match delivers && tx.row(name)?.state == SessionState::Idle {
                true => next_turn(tx, name),
                false => Ok(None),
            }
        })?;
        if let Some(begun) = next {
            self.tell(inner, name, begun);
        }
        Ok(())
    }

    /// Prompts with a turn made of queued messages, while events go on being handled.
    fn tell(self: &Arc<Self>, inner: &mut Inner, name: &str, begun: Begun) {
        let turn = inner.begin(name, begun);
        let Some(id) = inner.live.get(name).map(|proc| proc.id) else {
            return;
        };
        let (shared, name) = (self.clone(), name.to_owned());
        tokio::spawn(async move { shared.prompt(&name, id, turn, true).await });
    }

    /// An agent that died right after its launch without a sign of life gets a second chance with the
    /// same turn.
    pub fn launch_again(self: &Arc<Self>, inner: &mut Inner, name: &str) -> rusqlite::Result<()> {
        self.transact(inner, |tx| {
            tx.rows.stop_subagents(name, &tx.at)?;
            tx.append(name, EventData::note("agent exited at launch; retried"))
        })?;
        let id = inner.next_id();
        let Some(mut old) = inner.live.remove(name) else {
            return Ok(());
        };
        let mut proc = Proc::new(id, old.spec.clone());
        proc.retried = true;
        proc.turn = old.turn.take().map(|mut turn| {
            turn.accepted = false;
            // Its sender may have been told that it arrived: if this fails too, the next message brings it.
            turn.carries_on = true;
            turn
        });
        let launching = Launching {
            name: name.to_owned(),
            id,
            spec: old.spec.clone(),
            evicted: None,
        };
        let turn = proc.turn_number().unwrap_or_default();
        inner.live.insert(name.to_owned(), proc);
        retire(old);
        let shared = self.clone();
        tokio::spawn(async move {
            let Launching { name, id, .. } = &launching;
            match shared.launch(&launching).await {
                Ok(()) => {
                    let _ = shared.prompt(name, *id, turn, false).await;
                }
                Err(LaunchError::Gone) => {}
                Err(LaunchError::Refused(reason)) => {
                    let message = format!("Could not start the agent: {reason}");
                    shared
                        .insist(|| {
                            let mut inner = shared.lock();
                            match inner.proc(name, *id).is_some() {
                                true => shared.died(&mut inner, name, &message, None),
                                false => Ok(()),
                            }
                        })
                        .await;
                }
            }
        });
        Ok(())
    }

    /// Parks the session once it has been idle for long enough.
    pub fn arm_park(self: &Arc<Self>, inner: &mut Inner, name: &str) {
        let after = self.deps.config.idle_park_after;
        self.arm(inner, name, after, Shared::park, |proc| &mut proc.park);
    }

    /// Reminds once of a request nobody answered.
    pub fn arm_nag(self: &Arc<Self>, inner: &mut Inner, name: &str, request_id: &str) {
        let request_id = request_id.to_owned();
        let after = self.deps.config.notify.nag_after;
        let nag = move |shared: &Arc<Self>, name: &str, id| shared.nag(name, id, &request_id);
        self.arm(inner, name, after, nag, |proc| &mut proc.nag);
    }

    fn arm(
        self: &Arc<Self>,
        inner: &mut Inner,
        name: &str,
        after: Duration,
        step: impl Fn(&Arc<Self>, &str, u64) -> rusqlite::Result<()> + Send + Sync + 'static,
        place: impl FnOnce(&mut Proc) -> &mut Option<Timer>,
    ) {
        let Some(proc) = inner.live.get_mut(name) else {
            return;
        };
        let (shared, name, id) = (Arc::downgrade(self), name.to_owned(), proc.id);
        let task = tokio::spawn(async move {
            sleep(after).await;
            if let Some(shared) = shared.upgrade()
                && let Err(err) = step(&shared, &name, id)
            {
                tracing::error!("{name}: {err}");
            }
        });
        *place(proc) = Some(Timer(task.abort_handle()));
    }

    fn park(self: &Arc<Self>, name: &str, id: u64) -> rusqlite::Result<()> {
        let mut inner = self.lock();
        if inner.proc(name, id).is_none_or(|proc| proc.run.is_none()) {
            return Ok(());
        }
        let (state, subagents) = self.store.read(|rows| {
            Ok((
                rows.get(name)?.map(|r| r.state),
                rows.running_subagents(name)?,
            ))
        })?;
        if state != Some(SessionState::Idle) {
            return Ok(());
        }
        if subagents > 0 {
            self.arm_park(&mut inner, name);
            return Ok(());
        }
        if let Err(err) = self.transact(&inner, |tx| tx.enter(name, SessionState::Parked)) {
            self.arm_park(&mut inner, name);
            return Err(err);
        }
        if let Some(proc) = inner.live.remove(name) {
            retire(proc);
        }
        Ok(())
    }

    fn nag(&self, name: &str, id: u64, request_id: &str) -> rusqlite::Result<()> {
        let mut inner = self.lock();
        if inner.proc(name, id).is_none() || inner.waited_on(name) {
            return Ok(());
        }
        self.transact(&inner, |tx| {
            let row = tx.row(name)?;
            if let Some(pending) = row
                .pending
                .filter(|p: &PendingRequest| p.id() == request_id)
                && row.state == SessionState::Waiting
            {
                let text = format!("still waiting: {}", describe_request(&pending));
                tx.notify(name, AttentionKind::Waiting, text);
            }
            Ok(())
        })
    }
}

/// The queue as the next turn, unless subagents are still at work.
fn next_turn(tx: &mut Tx<'_>, name: &str) -> rusqlite::Result<Option<Begun>> {
    match tx.rows.running_subagents(name)? {
        0 => take_turn(tx, name, None, None),
        _ => Ok(None),
    }
}
