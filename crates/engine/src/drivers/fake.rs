//! An agent for tests that does what its prompt says, with no process and no model.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio::time::sleep;
use uuid::Uuid;

use super::{AgentSession, Driver, DriverEvent, DriverResult, DriverStart, ToolStatus};
use crate::types::{
    Answer, ApprovalKind, ApprovalOption, Choice, DriverKind, PendingRequest, Question,
    QuestionOption, StopReason, SubagentStatus,
};

/// Turns per conversation, so `count` shows whether a resumed agent still knows its past.
type Turns = Arc<Mutex<HashMap<String, u32>>>;

#[derive(Default)]
pub struct FakeDriver(Turns);

#[async_trait]
impl Driver for FakeDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Fake
    }

    async fn start(&self, options: DriverStart) -> DriverResult<Arc<dyn AgentSession>> {
        let id = options.resume.unwrap_or_else(|| Uuid::new_v4().to_string());
        let session = FakeSession {
            id: id.clone(),
            turns: self.0.clone(),
            shared: Arc::new(Shared {
                events: options.events,
                state: Mutex::default(),
            }),
        };
        session.shared.emit(DriverEvent::Session {
            agent_session_id: id,
        });
        Ok(Arc::new(session))
    }
}

struct FakeSession {
    id: String,
    turns: Turns,
    shared: Arc<Shared>,
}

struct Shared {
    events: mpsc::UnboundedSender<DriverEvent>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    closed: bool,
    pending: Option<PendingRequest>,
    /// The turn's own work, which an interrupt ends.
    work: Option<AbortHandle>,
    background: Vec<AbortHandle>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn emit(&self, event: DriverEvent) {
        if !locked(&self.state).closed {
            let _ = self.events.send(event);
        }
    }

    fn finish(&self, result: &str) {
        self.emit(DriverEvent::Text {
            text: result.to_owned(),
        });
        self.emit(turn_end(StopReason::EndTurn, Some(result.to_owned())));
    }

    fn tool(&self, id: &str, title: &str, status: ToolStatus) {
        self.emit(DriverEvent::Tool {
            id: id.to_owned(),
            title: title.to_owned(),
            status,
        });
    }

    fn ask(&self, request: PendingRequest) {
        locked(&self.state).pending = Some(request.clone());
        self.emit(DriverEvent::Request { request });
    }

    fn shut(&self) {
        let mut state = locked(&self.state);
        state.closed = true;
        state.pending = None;
        let State {
            work, background, ..
        } = &mut *state;
        for task in work.take().into_iter().chain(background.drain(..)) {
            task.abort();
        }
    }
}

fn turn_end(stop_reason: StopReason, result: Option<String>) -> DriverEvent {
    DriverEvent::TurnEnd {
        stop_reason,
        result,
        cost_usd: None,
        tokens: None,
    }
}

fn subagent(id: &str, status: SubagentStatus) -> DriverEvent {
    let running = status == SubagentStatus::Running;
    let detail = |text: &str| running.then(|| text.to_owned());
    DriverEvent::Subagent {
        id: id.to_owned(),
        status,
        description: detail("survey the repo"),
        agent_type: detail("Explore"),
        model: detail("fake-small"),
    }
}

fn question(arg: &str) -> PendingRequest {
    let mut parts = arg.split('|').map(str::trim);
    PendingRequest::Question {
        id: Uuid::new_v4().to_string(),
        questions: vec![Question {
            question: parts.next().unwrap_or_default().to_owned(),
            header: None,
            options: parts
                .filter(|label| !label.is_empty())
                .map(|label| QuestionOption {
                    label: label.to_owned(),
                    description: None,
                })
                .collect(),
            multi_select: false,
        }],
    }
}

fn approval(tool: &str) -> PendingRequest {
    let option = |id: &str, label: &str, kind| ApprovalOption {
        id: id.to_owned(),
        label: label.to_owned(),
        kind,
    };
    PendingRequest::Approval {
        id: Uuid::new_v4().to_string(),
        tool: tool.to_owned(),
        summary: format!("run {tool}"),
        input: None,
        options: vec![
            option("allow", "Allow", ApprovalKind::AllowOnce),
            option("always", "Always allow", ApprovalKind::AllowAlways),
            option("deny", "Deny", ApprovalKind::RejectOnce),
        ],
    }
}

#[async_trait]
impl AgentSession for FakeSession {
    async fn prompt(&self, text: &str) -> DriverResult<()> {
        if locked(&self.shared.state).closed {
            return Err("fake agent is closed".into());
        }
        let turn = {
            let mut turns = locked(&self.turns);
            let turn = turns.entry(self.id.clone()).or_default();
            *turn += 1;
            *turn
        };
        let text = text.trim();
        let (command, arg) = text
            .split_once(char::is_whitespace)
            .map_or((text, ""), |(command, arg)| (command, arg.trim()));
        let words: Vec<&str> = arg.split_whitespace().collect();
        let word = |n: usize| words.get(n).copied().unwrap_or_default();
        let ms = |n: usize| Duration::from_millis(word(n).parse().unwrap_or(0));
        let shared = self.shared.clone();
        match command {
            "count" => shared.finish(&format!("turn {turn}")),
            "reply" => shared.finish(arg),
            "ask" => shared.ask(question(arg)),
            "approve" => shared.ask(approval(words.first().copied().unwrap_or("tool"))),
            "slow" => {
                let (id, delay) = (format!("slow-{turn}"), ms(0));
                shared.tool(&id, "sleeping", ToolStatus::Running);
                let task = tokio::spawn(async move {
                    sleep(delay).await;
                    shared.tool(&id, "sleeping", ToolStatus::Done);
                    shared.finish("slept");
                });
                locked(&self.shared.state).work = Some(task.abort_handle());
            }
            "subagent" => {
                let (id, delay) = (format!("sub-{turn}"), ms(0));
                shared.emit(subagent(&id, SubagentStatus::Running));
                let task = tokio::spawn(async move {
                    sleep(delay).await;
                    shared.emit(subagent(&id, SubagentStatus::Completed));
                    shared.finish("subagent done");
                });
                locked(&self.shared.state).work = Some(task.abort_handle());
            }
            "bgsubagent" => {
                let (id, delay) = (format!("bg-{turn}"), ms(0));
                let ending = match word(1) {
                    "failed" => SubagentStatus::Failed,
                    _ => SubagentStatus::Completed,
                };
                shared.emit(subagent(&id, SubagentStatus::Running));
                shared.finish("launched");
                let task = tokio::spawn(async move {
                    sleep(delay).await;
                    shared.emit(subagent(&id, ending));
                });
                locked(&self.shared.state)
                    .background
                    .push(task.abort_handle());
            }
            "selfwake" => {
                let (id, delay, work) = (format!("wake-{turn}"), ms(0), ms(1));
                shared.finish("waiting for a notification");
                let task = tokio::spawn(async move {
                    sleep(delay).await;
                    shared.emit(DriverEvent::Text {
                        text: "woke up on my own".into(),
                    });
                    shared.tool(&id, "working", ToolStatus::Running);
                    let agent = shared.clone();
                    let turn = tokio::spawn(async move {
                        sleep(work).await;
                        shared.tool(&id, "working", ToolStatus::Done);
                        shared.finish("self-started turn done");
                    });
                    locked(&agent.state).work = Some(turn.abort_handle());
                });
                locked(&self.shared.state)
                    .background
                    .push(task.abort_handle());
            }
            "crash" => {
                shared.emit(DriverEvent::Error {
                    message: "fake agent crashed".into(),
                    fatal: true,
                });
                shared.shut();
            }
            _ => shared.finish(text),
        }
        Ok(())
    }

    async fn respond(&self, request_id: &str, answer: Answer) -> DriverResult<()> {
        let pending = {
            let mut state = locked(&self.shared.state);
            if state.pending.as_ref().map(PendingRequest::id) != Some(request_id) {
                return Err(format!("no pending request {request_id}"));
            }
            state.pending.take()
        };
        match (pending, answer) {
            (
                Some(PendingRequest::Question { questions, .. }),
                Answer::Question { answers, .. },
            ) => {
                let said = match questions.first().and_then(|q| answers.get(&q.question)) {
                    Some(Choice::One(label)) => label.clone(),
                    Some(Choice::Many(labels)) => labels.join(", "),
                    None => String::new(),
                };
                self.shared.finish(&format!("answered: {said}"));
                Ok(())
            }
            (
                Some(PendingRequest::Approval { tool, options, .. }),
                Answer::Approval { option_id, .. },
            ) => {
                let allowed = options.iter().any(|o| {
                    o.id == option_id
                        && matches!(o.kind, ApprovalKind::AllowOnce | ApprovalKind::AllowAlways)
                });
                let verdict = if allowed { "approved" } else { "denied" };
                self.shared.finish(&format!("{verdict} {tool}"));
                Ok(())
            }
            _ => Err("answer kind does not match the pending request".into()),
        }
    }

    async fn interrupt(&self) -> DriverResult<()> {
        let stopped = {
            let mut state = locked(&self.shared.state);
            let work = state.work.take().filter(|work| !work.is_finished());
            if let Some(work) = &work {
                work.abort();
            }
            work.is_some() || state.pending.take().is_some()
        };
        if stopped {
            self.shared.emit(turn_end(StopReason::Cancelled, None));
        }
        Ok(())
    }

    async fn close(&self) {
        self.shared.shut();
    }
}
