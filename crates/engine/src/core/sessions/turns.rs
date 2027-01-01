//! Messages to agents: sending, queueing, interrupting and answering.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::timeout;

use super::launch::{Launching, Opening};
use super::state::{Inner, Proc, Shared, Tx, closed, not_found, retire};
use crate::api::{AttentionKind, Error, ErrorCode, Result, SendOptions};
use crate::core::answers::resolve_answer;
use crate::core::store::{EventData, Patch, QueuedRow, SessionRow};
use crate::drivers::DriverEvent;
use crate::types::{
    AttachmentInput, Delivery, PendingRequest, SendResult, SessionState, SessionView,
};

const INTERRUPT_GRACE: Duration = Duration::from_secs(10);
const CARRY_ON_NOTE: &str = "Switchboard restarted while you were working, so your last turn was cut off. Any question or approval request you had pending was cancelled and background tasks may have stopped. Carry on where you left off; check what was already done before repeating steps.";
const REPEAT_NOTE: &str = "Switchboard restarted before you acted on the message below, so it is sent again. As far as switchboard knows, nothing has been done for it yet; a reply such as \"No response requested.\" above was added automatically. Do what it asks now, and check first if doing something twice would cause harm.";

/// A message that is not in the queue table, because nobody was told yet that it was accepted.
pub(super) struct Extra {
    pub text: String,
    /// The last message queued before it.
    pub after: i64,
}

/// A turn that was written down and is about to be told to the agent.
#[derive(Default)]
pub(super) struct Begun {
    pub told: String,
    pub taken: Vec<QueuedRow>,
    pub carries_on: bool,
}

enum Sending {
    Queued {
        position: u32,
    },
    Now {
        id: u64,
        turn: u64,
        row: i64,
        position: u32,
    },
    Turn {
        id: u64,
        turn: u64,
    },
    Launch(Launching, Opening),
}

/// What an agent whose work a restart cut short is told first.
pub(super) fn carry_on_lead(unanswered: Option<String>, has_conversation: bool) -> String {
    match unanswered {
        None => CARRY_ON_NOTE.to_owned(),
        Some(text)
            if !has_conversation
                || text.starts_with(CARRY_ON_NOTE)
                || text.starts_with(REPEAT_NOTE) =>
        {
            text
        }
        Some(text) => format!("{REPEAT_NOTE}\n\n{text}"),
    }
}

fn compose(lead: Option<&str>, messages: &[&str]) -> String {
    let body = messages.join("\n\n");
    match (lead, messages.len()) {
        (Some(lead), 0) => lead.to_owned(),
        (Some(lead), _) => {
            format!("{lead}\n\nMessages that arrived in the meantime, in order:\n\n{body}")
        }
        (None, 0 | 1) => body,
        (None, n) => format!("{n} messages arrived while you were busy, in order:\n\n{body}"),
    }
}

/// The session is working from here on, and the log says on what.
pub(super) fn log_prompt(tx: &mut Tx<'_>, name: &str, text: &str) -> rusqlite::Result<()> {
    tx.append(name, EventData::Prompt { text: text.into() })?;
    tx.enter(name, SessionState::Working)?;
    tx.set_carry_on(name, false)
}

/// Makes one turn of everything queued plus `extra`, in order; `None` when there is nothing to say. The
/// messages leave the queue in the transaction that logs the prompt, so a crash neither loses nor repeats them.
pub(super) fn take_turn(
    tx: &mut Tx<'_>,
    name: &str,
    lead: Option<&str>,
    extra: Option<&Extra>,
) -> rusqlite::Result<Option<Begun>> {
    let taken = tx.rows.take_queue(name)?;
    let mut messages: Vec<&str> = taken.iter().map(|row| row.text.as_str()).collect();
    if let Some(extra) = extra {
        let place = taken.partition_point(|row| row.id <= extra.after);
        messages.insert(place, &extra.text);
    }
    if lead.is_none() && messages.is_empty() {
        return Ok(None);
    }
    let told = compose(lead, &messages);
    log_prompt(tx, name, &told)?;
    Ok(Some(Begun {
        told,
        taken,
        carries_on: lead.is_some(),
    }))
}

fn last_queued(tx: &Tx<'_>, name: &str) -> rusqlite::Result<i64> {
    Ok(tx.rows.queue(name)?.last().map_or(0, |row| row.id))
}

impl Inner {
    /// Gives the live process the turn that was just written down, and returns the turn's number.
    pub fn begin(&mut self, name: &str, begun: Begun) -> u64 {
        let turn = self.turn(begun);
        let number = turn.number;
        if let Some(proc) = self.live.get_mut(name) {
            proc.park = None;
            proc.last_text = None;
            proc.answering = None;
            proc.turn = Some(turn);
        }
        number
    }

    fn holds_turn(&mut self, name: &str, id: u64, turn: u64) -> Option<&mut Proc> {
        self.proc(name, id)
            .filter(|proc| proc.turn_number() == Some(turn))
    }
}

impl Shared {
    pub async fn save_files(&self, workspace: &Path, files: &[AttachmentInput]) -> Result<String> {
        if files.is_empty() {
            return Ok(String::new());
        }
        self.deps.files.save(workspace, files).await
    }

    fn row(&self, name: &str) -> Result<SessionRow> {
        self.store
            .read(|rows| rows.get(name))?
            .ok_or_else(|| not_found(name, &[]))
    }

    pub async fn send(
        self: &Arc<Self>,
        row: &SessionRow,
        message: &str,
        options: SendOptions,
    ) -> Result<SendResult> {
        let typed = message.trim();
        if typed.is_empty() {
            return Err(Error::new(
                ErrorCode::BadInput,
                "There is no message to send.",
            ));
        }
        if row.state == SessionState::Closed {
            return Err(closed(&row.name));
        }
        let note = self
            .save_files(Path::new(&row.cwd), &options.attachments)
            .await?;
        let shared = self.clone();
        let (name, text) = (row.name.clone(), format!("{typed}{note}"));
        detached(async move { shared.deliver(&name, text, options.now).await }).await
    }

    async fn deliver(self: &Arc<Self>, name: &str, text: String, now: bool) -> Result<SendResult> {
        let result = |delivery, position| {
            Ok(SendResult {
                view: self.view(name)?,
                delivery: Some(delivery),
                position,
            })
        };
        let sending = self.decide(name, text, now)?;
        match sending {
            Sending::Queued { position } => result(Delivery::Queued, Some(position)),
            Sending::Turn { id, turn } => {
                self.prompt(name, id, turn, false).await?;
                result(Delivery::Sent, None)
            }
            Sending::Launch(launching, opening) => {
                self.open(launching, opening).await?;
                result(Delivery::Sent, None)
            }
            Sending::Now {
                id,
                turn,
                row,
                position,
            } => {
                self.end_turn(name, id, turn).await;
                if self.is_closed(name) {
                    return Err(closed(name));
                }
                match self.store.read(|rows| rows.is_queued(row))? {
                    true => result(Delivery::Queued, Some(position)),
                    false => result(Delivery::Sent, None),
                }
            }
        }
    }

    /// Queue it, start a turn with it or start an agent for it: decided and done in one step, so two
    /// messages at once can neither start two agents nor overtake each other.
    fn decide(self: &Arc<Self>, name: &str, text: String, now: bool) -> Result<Sending> {
        let mut inner = self.lock();
        let row = self.row(name)?;
        if row.state == SessionState::Closed {
            return Err(closed(name));
        }
        let in_turn = matches!(row.state, SessionState::Working | SessionState::Waiting);
        let held = inner.draining || inner.recovering.contains(name);
        let running = inner.is_running(name);
        let starting = inner.live.contains_key(name) && !running;
        let subagents = self.store.read(|rows| rows.running_subagents(name))?;
        if held
            || in_turn
            || starting
            || row.state == SessionState::Starting
            || (!now && subagents > 0)
        {
            let (id, position) = self.transact(&inner, |tx| {
                let id = tx.rows.enqueue(name, &text, &tx.at)?;
                tx.touch(name);
                Ok::<_, Error>((id, tx.rows.queue_count(name)?))
            })?;
            if let Some(proc) = inner.live.get_mut(name)
                && now
                && !held
                && in_turn
                && running
                && let Some(turn) = &mut proc.turn
            {
                turn.deliver_next = true;
                return Ok(Sending::Now {
                    id: proc.id,
                    turn: turn.number,
                    row: id,
                    position,
                });
            }
            return Ok(Sending::Queued { position });
        }
        if row.state == SessionState::Idle && running {
            let begun = self.transact(&inner, |tx| {
                let extra = Extra {
                    after: last_queued(tx, name)?,
                    text,
                };
                let lead = match row.carry_on {
                    true => {
                        let unanswered = tx.rows.unanswered_prompt(name)?;
                        Some(carry_on_lead(unanswered, true))
                    }
                    false => None,
                };
                take_turn(tx, name, lead.as_deref(), Some(&extra))
            })?;
            let turn = inner.begin(name, begun.unwrap_or_default());
            let id = inner.live.get(name).map_or(0, |proc| proc.id);
            return Ok(Sending::Turn { id, turn });
        }
        let (launching, opening) = self.resume(&mut inner, &row, |tx, lead| {
            let after = last_queued(tx, name)?;
            Ok(Opening::Deliver {
                lead,
                extra: Some(Extra { text, after }),
            })
        })?;
        Ok(Sending::Launch(launching, opening))
    }

    /// Tells the agent a turn that was already written down. `queued`: nobody waits for the outcome.
    pub async fn prompt(
        self: &Arc<Self>,
        name: &str,
        id: u64,
        turn: u64,
        queued: bool,
    ) -> Result<()> {
        let asked = {
            let mut inner = self.lock();
            inner.holds_turn(name, id, turn).and_then(|proc| {
                let run = proc.run.as_ref()?;
                let text = proc.turn.as_ref()?.text.clone();
                Some((run.agent.clone(), proc.interrupting.clone(), text))
            })
        };
        let Some((agent, interrupting, text)) = asked else {
            return match self.is_closed(name) {
                true => Err(closed(name)),
                false => Ok(()),
            };
        };
        drop(interrupting.lock().await);
        match agent.prompt(&text).await {
            Ok(()) => {
                let missed = {
                    let mut inner = self.lock();
                    inner
                        .holds_turn(name, id, turn)
                        .and_then(|proc| proc.turn.as_mut())
                        .is_some_and(|turn| {
                            turn.accepted = true;
                            turn.taken = Vec::new();
                            turn.interrupted
                        })
                };
                if missed {
                    let _ = self.interrupt(name, id, turn).await;
                }
                Ok(())
            }
            Err(reason) => self
                .insist(|| self.refused(name, id, turn, &reason, queued))
                .await
                .unwrap_or_else(|| Err(self.why_gone(name))),
        }
    }

    fn refused(
        self: &Arc<Self>,
        name: &str,
        id: u64,
        turn: u64,
        reason: &str,
        queued: bool,
    ) -> rusqlite::Result<Result<()>> {
        let message = format!("The agent did not accept the prompt: {reason}");
        let mut inner = self.lock();
        if inner.holds_turn(name, id, turn).is_some() {
            let note = queued.then(|| format!("queued messages could not be delivered: {message}"));
            self.died(&mut inner, name, reason, note)?;
            return Ok(Err(Error::new(ErrorCode::Busy, message)));
        }
        // Its process died first. Either another one has the turn now, or the session failed with it.
        let state = self.store.read(|rows| rows.get(name))?.map(|row| row.state);
        Ok(match state {
            Some(SessionState::Closed) => Err(closed(name)),
            Some(SessionState::Failed) => Err(Error::new(ErrorCode::Busy, message)),
            _ => Ok(()),
        })
    }

    /// The process is gone or useless: the session failed, and what the agent never accepted is kept.
    pub fn died(
        &self,
        inner: &mut Inner,
        name: &str,
        message: &str,
        note: Option<String>,
    ) -> rusqlite::Result<()> {
        let waited_on = inner.waited_on(name);
        let turn = inner
            .live
            .get(name)
            .and_then(|proc| proc.turn.as_ref())
            .filter(|turn| !turn.accepted);
        self.transact(inner, |tx| {
            match turn {
                Some(turn) if turn.carries_on => tx.set_carry_on(name, true)?,
                Some(turn) => tx.rows.restore_queue(name, &turn.taken)?,
                None => {}
            }
            tx.rows.stop_subagents(name, &tx.at)?;
            let error = EventData::Driver(DriverEvent::Error {
                message: message.to_owned(),
                fatal: true,
            });
            let patch = Patch {
                state: Some(SessionState::Failed),
                pending: Some(None),
                last_activity: crate::core::activity::condense([&error]).pop(),
                ..Patch::default()
            };
            tx.update(name, patch)?;
            tx.append(name, error)?;
            if let Some(note) = note {
                tx.append(name, EventData::note(note))?;
            }
            if !waited_on {
                tx.notify(name, AttentionKind::Failed, message);
            }
            Ok::<_, rusqlite::Error>(())
        })?;
        if let Some(proc) = inner.live.remove(name) {
            retire(proc);
        }
        Ok(())
    }

    /// Interrupts that turn and no later one.
    pub async fn interrupt(&self, name: &str, id: u64, turn: u64) -> Result<(), String> {
        let interrupting = {
            let mut inner = self.lock();
            let Some(proc) = inner.holds_turn(name, id, turn) else {
                return Ok(());
            };
            proc.interrupting.clone()
        };
        let _on_its_way = interrupting.lock().await;
        let agent = {
            let mut inner = self.lock();
            inner.holds_turn(name, id, turn).and_then(|proc| {
                if let Some(turn) = proc.turn.as_mut().filter(|turn| !turn.accepted) {
                    turn.interrupted = true;
                }
                Some(proc.run.as_ref()?.agent.clone())
            })
        };
        match agent {
            Some(agent) => agent.interrupt().await,
            None => Ok(()),
        }
    }

    /// Interrupts a turn and waits, not for ever, until it is over. Its end delivers the queue.
    async fn end_turn(self: &Arc<Self>, name: &str, id: u64, turn: u64) {
        let over = {
            let mut inner = self.lock();
            inner
                .holds_turn(name, id, turn)
                .and_then(|proc| Some(proc.turn.as_ref()?.over.clone()))
        };
        let Some(over) = over else { return };
        let mut ended = std::pin::pin!(over.notified());
        ended.as_mut().enable();
        if self.lock().holds_turn(name, id, turn).is_none() {
            return;
        }
        if let Err(reason) = self.interrupt(name, id, turn).await {
            self.insist(|| {
                self.transact(&self.lock(), |tx| {
                    tx.append(
                        name,
                        EventData::note(format!("could not interrupt: {reason}")),
                    )
                })
            })
            .await;
            return;
        }
        let _ = timeout(INTERRUPT_GRACE, ended).await;
    }

    pub async fn respond(
        self: &Arc<Self>,
        name: &str,
        request_id: &str,
        answer: &str,
    ) -> Result<SessionView> {
        let (agent, id, resolved, pending) = {
            let mut inner = self.lock();
            let row = self.row(name)?;
            let current = row.pending.as_ref().map(PendingRequest::id);
            let pending = match row.pending.clone() {
                Some(pending)
                    if row.state == SessionState::Waiting && pending.id() == request_id =>
                {
                    pending
                }
                _ => {
                    let other = current
                        .map(|id| format!("; the current one is {id}"))
                        .unwrap_or_default();
                    return Err(Error::new(
                        ErrorCode::NoPendingRequest,
                        format!("{name} has no pending request with that id{other}."),
                    ));
                }
            };
            let resolved = resolve_answer(&pending, answer)?;
            let running = inner
                .live
                .get(name)
                .and_then(|proc| Some((proc.run.as_ref()?.agent.clone(), proc.id)));
            let Some((agent, id)) = running else {
                return Err(Error::new(
                    ErrorCode::Busy,
                    format!("{name} is not running; the request is gone."),
                ));
            };
            self.transact(&inner, |tx| {
                tx.enter(name, SessionState::Working)?;
                let answer = EventData::Answer {
                    request_id: request_id.to_owned(),
                    text: answer.to_owned(),
                };
                tx.append(name, answer)
            })?;
            if let Some(proc) = inner.proc(name, id) {
                proc.nag = None;
                proc.answering = Some(request_id.to_owned());
            }
            (agent, id, resolved, pending)
        };
        let answered = agent.respond(request_id, resolved).await;
        if let Err(reason) = answered {
            self.insist(|| self.unanswered(name, id, &pending)).await;
            return Err(Error::new(
                ErrorCode::Busy,
                format!("Could not deliver the answer: {reason}"),
            ));
        }
        if let Some(proc) = self.lock().proc(name, id)
            && proc.answering.as_deref() == Some(request_id)
        {
            proc.answering = None;
        }
        self.view(name)
    }

    /// The request is open again, unless the turn ended or asked something else in the meantime.
    fn unanswered(
        self: &Arc<Self>,
        name: &str,
        id: u64,
        pending: &PendingRequest,
    ) -> rusqlite::Result<()> {
        let mut inner = self.lock();
        let still_open = inner
            .proc(name, id)
            .is_some_and(|proc| proc.answering.as_deref() == Some(pending.id()));
        if !still_open {
            return Ok(());
        }
        self.transact(&inner, |tx| {
            tx.append(name, EventData::note("the answer could not be delivered"))?;
            let patch = Patch {
                state: Some(SessionState::Waiting),
                pending: Some(Some(pending.clone())),
                ..Patch::default()
            };
            tx.update(name, patch)
        })?;
        if let Some(proc) = inner.proc(name, id) {
            proc.answering = None;
        }
        self.arm_nag(&mut inner, name, pending.id());
        Ok(())
    }

    pub async fn stop_turn(self: &Arc<Self>, name: &str) -> Result<SessionView> {
        let current = {
            let inner = self.lock();
            inner
                .live
                .get(name)
                .and_then(|proc| Some((proc.id, proc.turn_number()?)))
        };
        if let Some((id, turn)) = current {
            self.interrupt(name, id, turn).await.map_err(|reason| {
                Error::new(
                    ErrorCode::Busy,
                    format!("Could not interrupt {name}: {reason}"),
                )
            })?;
        }
        self.view(name)
    }

    pub async fn close(self: &Arc<Self>, name: &str) -> Result<SessionView> {
        {
            let mut inner = self.lock();
            if self.row(name)?.state == SessionState::Closed {
                return self.view(name);
            }
            self.transact(&inner, |tx| {
                tx.rows.clear_queue(name)?;
                tx.rows.stop_subagents(name, &tx.at)?;
                tx.enter(name, SessionState::Closed)?;
                tx.set_carry_on(name, false)?;
                tx.append(name, EventData::note("session closed"))
            })?;
            inner.recovering.remove(name);
            let Some(proc) = inner.live.remove(name) else {
                return self.view(name);
            };
            // One still being started is ended by whoever starts it.
            if proc.run.is_none() {
                return self.view(name);
            }
            retire(proc);
        }
        self.gone(name).await;
        self.view(name)
    }

    pub fn clear_queue(&self, name: &str) -> Result<SessionView> {
        {
            let inner = self.lock();
            self.transact(&inner, |tx| {
                tx.rows.clear_queue(name)?;
                tx.touch(name);
                Ok::<_, Error>(())
            })?;
        }
        self.view(name)
    }

    pub async fn refresh(self: &Arc<Self>, name: &str) -> Result<SessionView> {
        let busy = |message: String| Err(Error::new(ErrorCode::Busy, message));
        let (launching, opening) = {
            let mut inner = self.lock();
            let row = self.row(name)?;
            if inner.recovering.contains(name) {
                return busy(format!(
                    "{name} is being picked up after a restart. Refresh it after that."
                ));
            }
            match row.state {
                SessionState::Closed => return Err(closed(name)),
                SessionState::Failed => {
                    return Err(Error::new(
                        ErrorCode::BadInput,
                        format!(
                            "{name} failed. Send it a message to resume it; there is nothing to refresh."
                        ),
                    ));
                }
                SessionState::Working | SessionState::Starting => {
                    return busy(format!(
                        "{name} is still working. Wait for it to finish, or interrupt it, then refresh."
                    ));
                }
                SessionState::Waiting => {
                    return busy(format!(
                        "{name} is waiting for an answer. Respond to its request first, then refresh."
                    ));
                }
                SessionState::Idle | SessionState::Parked => {}
            }
            if self.store.read(|rows| rows.running_subagents(name))? > 0 {
                return busy(format!(
                    "{name} still has subagents running. Wait for them to finish, or interrupt it, then refresh."
                ));
            }
            if row.agent_session_id.is_none() {
                return Err(Error::new(
                    ErrorCode::BadInput,
                    format!(
                        "{name} cannot be refreshed: the agent never reported a conversation id. Start a new session instead."
                    ),
                ));
            }
            if inner.stopped {
                return Err(super::restarting());
            }
            self.resume(&mut inner, &row, |tx, _| {
                Ok(Opening::Refresh {
                    after: last_queued(tx, name)?,
                })
            })?
        };
        self.open(launching, opening).await?;
        self.view(name)
    }
}

/// Runs a step that must be finished once begun, even when whoever asked for it stops listening.
pub(super) async fn detached<T: Send + 'static>(
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    tokio::spawn(work).await.unwrap_or_else(|_| {
        Err(Error::new(
            ErrorCode::Internal,
            "switchboard could not finish that; its log says why.",
        ))
    })
}
