//! Any agent that speaks the Agent Client Protocol: newline-delimited JSON-RPC on its stdin and stdout.
//! The message types are the official schema's; the connection is ours, so that a line has a bound, messages
//! are handled strictly in the order they came and a slow reader holds nothing in memory.

use std::collections::{BTreeMap, HashMap};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use agent_client_protocol_schema::v1::{
    ContentBlock, InitializeResponse, LoadSessionResponse, NewSessionResponse,
    PermissionOptionKind, PromptResponse, RequestPermissionRequest, ResumeSessionResponse,
    SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigSelectOptions, SessionNotification, SessionUpdate, StopReason as AcpStopReason,
    ToolCallStatus,
};
use async_trait::async_trait;
use claude_driver::process::{Line, MAX_LINE, give_way, read_line, write_lines};
use rustix::process::{Pid, Signal, kill_process};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::opencode::{self, Action, WatchOptions, Watcher};
use super::{AgentSession, Driver, DriverEvent, DriverResult, DriverStart, PlanEntry, ToolStatus};
use crate::types::{
    Answer, ApprovalKind, ApprovalOption, Choice, DriverKind, PendingRequest, Question,
    QuestionOption, StopReason, SubagentStatus,
};

const HANDSHAKE: Duration = Duration::from_secs(120);
const KILL_AFTER: Duration = Duration::from_secs(2);
const DRAIN: Duration = Duration::from_millis(500);
/// The most text kept for one turn's result.
const MAX_TURN_TEXT: usize = 8 * 1024 * 1024;
const CUT: &str = "[The rest is left out here because the answer was very long.]";

pub struct AcpDriver {
    command: Vec<String>,
    env: BTreeMap<String, String>,
    model: Option<String>,
    /// The agent and everything it starts give way to other work on the computer.
    pub background: bool,
    /// How OpenCode's subagents are followed.
    pub opencode: WatchOptions,
    /// How long an agent may take to open a conversation.
    pub handshake_timeout: Duration,
}

impl AcpDriver {
    pub fn new(command: Vec<String>, env: BTreeMap<String, String>, model: Option<String>) -> Self {
        Self {
            command,
            env,
            model,
            background: false,
            opencode: WatchOptions::default(),
            handshake_timeout: HANDSHAKE,
        }
    }
}

#[async_trait]
impl Driver for AcpDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Acp
    }

    async fn start(&self, options: DriverStart) -> DriverResult<Arc<dyn AgentSession>> {
        let Some((program, args)) = self.command.split_first() else {
            return Err("cannot start an agent without a command".to_owned());
        };
        let mut env = self.env.clone();
        env.extend(options.env.clone());
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&options.cwd)
            .envs(&env)
            .env_remove("SWITCHBOARD_SERVICE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if self.background {
            give_way(&mut command);
        }
        let mut child = command
            .spawn()
            .map_err(|err| format!("cannot start {program}: {err}"))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("agent process has no stdio".to_owned());
        };

        let (out, messages) = mpsc::unbounded_channel();
        let writer = tokio::spawn(write_lines(stdin, messages));
        let (terminate, terminated) = watch::channel(false);
        let (gone, exited) = watch::channel(false);
        let pid = child.id();
        if let Some(pid) = pid {
            let _ = options.events.send(DriverEvent::Process { pid });
        }
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                out: Some(out),
                cost: options.resume.is_none().then_some(0.0),
                ..State::new(options.events)
            }),
            terminate,
            exited,
            watch: Notify::new(),
        });
        let reader = tokio::spawn(read(Arc::clone(&shared), stdout));
        tokio::spawn(wait(
            Arc::clone(&shared),
            child,
            terminated,
            reader,
            writer,
            gone,
        ));

        let session = AcpSession { shared };
        let handshake = Handshake {
            driver: self,
            env,
            cwd: options.cwd.to_string_lossy().into_owned(),
            resume: options.resume,
            model: options.model.or_else(|| self.model.clone()),
        };
        let opened = tokio::time::timeout(self.handshake_timeout, handshake.run(&session.shared))
            .await
            .unwrap_or_else(|_| Err("the agent did not answer in time".to_owned()));
        if let Err(error) = opened {
            // An agent that died says more than the closed connection does.
            let _ =
                tokio::time::timeout(DRAIN, session.shared.exited.clone().wait_for(|e| *e)).await;
            let failure = session.shared.lock().failure.clone();
            session.close().await;
            return Err(failure.unwrap_or(error));
        }
        Ok(Arc::new(session))
    }
}

struct Handshake<'a> {
    driver: &'a AcpDriver,
    env: BTreeMap<String, String>,
    cwd: String,
    resume: Option<String>,
    model: Option<String>,
}

impl Handshake<'_> {
    async fn run(self, shared: &Arc<Shared>) -> DriverResult<()> {
        let init: InitializeResponse = shared
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {"elicitation": {"form": {}}},
                    "clientInfo": {"name": "switchboard", "version": crate::VERSION},
                }),
                Expect::Reply,
            )
            .await?;
        let name = init.agent_info.as_ref().map(|i| i.name.as_str());
        if opencode::is_opencode(name, &self.driver.command) {
            self.watch(shared);
        }

        let capabilities = &init.agent_capabilities;
        let cwd = self.cwd;
        let config = match self.resume {
            None => {
                let res: NewSessionResponse = shared
                    .request(
                        "session/new",
                        json!({"cwd": cwd, "mcpServers": []}),
                        Expect::NewSession,
                    )
                    .await?;
                res.config_options
            }
            Some(resume) => {
                let params = json!({"sessionId": resume, "cwd": cwd, "mcpServers": []});
                if capabilities.session_capabilities.resume.is_some() {
                    shared.lock().session_id = Some(resume);
                    let res: ResumeSessionResponse = shared
                        .request("session/resume", params, Expect::Reply)
                        .await?;
                    res.config_options
                } else if capabilities.load_session {
                    {
                        let mut state = shared.lock();
                        state.session_id = Some(resume);
                        state.replaying = true;
                    }
                    let res: Option<LoadSessionResponse> =
                        shared.request("session/load", params, Expect::Load).await?;
                    res.and_then(|r| r.config_options)
                } else {
                    return Err("agent supports neither session/resume nor session/load; cannot resume a conversation".to_owned());
                }
            }
        };
        let session_id = {
            let state = shared.lock();
            let id = state.session_id.clone().unwrap_or_default();
            state.emit(DriverEvent::Session {
                agent_session_id: id.clone(),
            });
            id
        };
        if let Some(wanted) = self.model.filter(|m| !m.is_empty()) {
            apply_model(shared, &session_id, &wanted, config.unwrap_or_default()).await;
        }
        Ok(())
    }

    fn watch(&self, shared: &Arc<Shared>) {
        let options = &self.driver.opencode;
        let path = options.db_path.clone().unwrap_or_else(|| {
            opencode::default_db_path(|key| {
                self.env
                    .get(key)
                    .cloned()
                    .or_else(|| std::env::var(key).ok())
            })
        });
        shared.lock().watcher = Some(Watcher::new(path, options.grace));
        tokio::spawn(poll(Arc::clone(shared), options.poll));
    }
}

async fn apply_model(
    shared: &Arc<Shared>,
    session_id: &str,
    wanted: &str,
    config: Vec<SessionConfigOption>,
) {
    let not_applied = |why: &str| {
        shared.lock().emit(DriverEvent::Error {
            message: format!("model {wanted} was not applied: {why}"),
            fatal: false,
        });
    };
    let option = config.iter().find_map(|o| match &o.kind {
        SessionConfigKind::Select(select)
            if o.category == Some(SessionConfigOptionCategory::Model) || &*o.id.0 == "model" =>
        {
            Some((o, select))
        }
        _ => None,
    });
    let Some((option, select)) = option else {
        return not_applied("the agent has no model option");
    };
    let choices: Vec<_> = match &select.options {
        SessionConfigSelectOptions::Ungrouped(options) => options.iter().collect(),
        SessionConfigSelectOptions::Grouped(groups) => {
            groups.iter().flat_map(|g| &g.options).collect()
        }
        _ => Vec::new(),
    };
    let found = choices
        .iter()
        .find(|c| &*c.value.0 == wanted)
        .or_else(|| choices.iter().find(|c| c.name == wanted));
    let Some(found) = found else {
        return not_applied("the agent does not offer it");
    };
    if found.value == select.current_value {
        return;
    }
    let set: DriverResult<Value> = shared
        .request(
            "session/set_config_option",
            json!({"sessionId": session_id, "configId": option.id, "value": found.value}),
            Expect::Reply,
        )
        .await;
    if let Err(err) = set {
        not_applied(&err);
    }
}

/// What has to happen, in the reader and before the next line is read, when a response arrives.
enum Expect {
    Reply,
    NewSession,
    Load,
}

enum Waiting {
    Call(Expect, oneshot::Sender<DriverResult<Value>>),
    Prompt,
}

enum Ask {
    Approval(Vec<ApprovalOption>),
    Question(Vec<Field>),
}

struct Pending {
    id: String,
    rpc_id: Value,
    ask: Ask,
}

enum Launch {
    /// Waiting to see whether a child session shows up.
    Held(Vec<DriverEvent>),
    Linked,
    Legacy,
}

struct State {
    events: mpsc::UnboundedSender<DriverEvent>,
    out: Option<mpsc::UnboundedSender<Value>>,
    session_id: Option<String>,
    replaying: bool,
    closing: bool,
    dead: bool,
    disconnected: bool,
    /// Why we ended the agent ourselves.
    failure: Option<String>,
    turn_active: bool,
    requests: u64,
    calls: u64,
    waiting: HashMap<u64, Waiting>,
    pending: Vec<Pending>,
    chunks: String,
    turn_text: Vec<String>,
    cost: Option<f64>,
    turn_start_cost: Option<f64>,
    tools: HashMap<String, (String, ToolStatus)>,
    /// Whether each subagent seen so far has ended.
    subagents: HashMap<String, bool>,
    launches: HashMap<String, Launch>,
    watcher: Option<Watcher>,
    /// A launch is waiting to be watched.
    wake: bool,
}

struct Shared {
    state: Mutex<State>,
    terminate: watch::Sender<bool>,
    exited: watch::Receiver<bool>,
    watch: Notify,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What OpenCode's record should be read for, if anything.
    fn wanted(&self) -> Option<(std::path::PathBuf, i64, String)> {
        let state = self.lock();
        let (path, since) = state.watcher.as_ref()?.wanted()?;
        Some((path, since, state.session_id.clone()?))
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
        expect: Expect,
    ) -> DriverResult<T> {
        const CLOSED: &str = "the agent closed the connection";
        let (reply, response) = oneshot::channel();
        {
            let mut state = self.lock();
            if state.disconnected {
                return Err(CLOSED.to_owned());
            }
            state.call(method, params, Waiting::Call(expect, reply));
        }
        let value = response.await.map_err(|_| CLOSED.to_owned())??;
        serde_json::from_value(value).map_err(|err| format!("bad answer to {method}: {err}"))
    }
}

impl State {
    fn new(events: mpsc::UnboundedSender<DriverEvent>) -> Self {
        Self {
            events,
            out: None,
            session_id: None,
            replaying: false,
            closing: false,
            dead: false,
            disconnected: false,
            failure: None,
            turn_active: false,
            requests: 0,
            calls: 0,
            waiting: HashMap::new(),
            pending: Vec::new(),
            chunks: String::new(),
            turn_text: Vec::new(),
            cost: None,
            turn_start_cost: None,
            tools: HashMap::new(),
            subagents: HashMap::new(),
            launches: HashMap::new(),
            watcher: None,
            wake: false,
        }
    }

    fn emit(&self, event: DriverEvent) {
        if !self.closing {
            let _ = self.events.send(event);
        }
    }

    fn send(&self, mut message: Value) {
        message["jsonrpc"] = "2.0".into();
        if let Some(out) = &self.out {
            let _ = out.send(message);
        }
    }

    fn call(&mut self, method: &str, params: Value, waiting: Waiting) {
        self.calls += 1;
        self.waiting.insert(self.calls, waiting);
        self.send(json!({"id": self.calls, "method": method, "params": params}));
    }

    fn reply(&self, rpc_id: Value, result: Value) {
        self.send(json!({"id": rpc_id, "result": result}));
    }

    fn refuse(&self, rpc_id: Value, code: i64, message: &str) {
        self.send(json!({"id": rpc_id, "error": {"code": code, "message": message}}));
    }

    fn receive(&mut self, line: &[u8]) {
        let Ok(Value::Object(mut message)) = serde_json::from_slice(line) else {
            tracing::warn!("skipped a line from an agent that is not a JSON-RPC message");
            return;
        };
        let id = message.remove("id").filter(|id| !id.is_null());
        let params = message.remove("params").unwrap_or(Value::Null);
        match (message.get("method").and_then(Value::as_str), id) {
            (Some("session/update"), None) => {
                if let Ok(notification) = serde_json::from_value(params) {
                    self.update(notification);
                }
            }
            (Some("session/request_permission"), Some(id)) => self.permission(id, params),
            (Some("elicitation/create"), Some(id)) => self.elicitation(id, params),
            (Some(_), Some(id)) => self.refuse(id, -32601, "Method not found"),
            (Some(_), None) => {}
            (None, Some(id)) => self.response(&id, message),
            (None, None) => {}
        }
    }

    fn response(&mut self, id: &Value, mut message: Map<String, Value>) {
        let Some(waiting) = id.as_u64().and_then(|id| self.waiting.remove(&id)) else {
            return;
        };
        let outcome = match message.remove("error") {
            Some(error) => Err(error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("the agent reported an error")
                .to_owned()),
            None => Ok(message.remove("result").unwrap_or(Value::Null)),
        };
        match waiting {
            Waiting::Prompt => self.turn_ended(outcome),
            Waiting::Call(expect, reply) => {
                match expect {
                    Expect::NewSession => {
                        if let Ok(result) = &outcome {
                            self.session_id = result
                                .get("sessionId")
                                .and_then(Value::as_str)
                                .map(str::to_owned);
                        }
                    }
                    Expect::Load => self.replaying = false,
                    Expect::Reply => {}
                }
                let _ = reply.send(outcome);
            }
        }
    }

    fn turn_ended(&mut self, outcome: DriverResult<Value>) {
        self.turn_active = false;
        if self.dead || self.closing {
            return;
        }
        self.flush_text();
        match outcome {
            Ok(response) => {
                let stop =
                    serde_json::from_value::<PromptResponse>(response).map(|r| r.stop_reason);
                let result = std::mem::take(&mut self.turn_text).join("\n\n");
                let spent = match (self.cost, self.turn_start_cost) {
                    (Some(now), Some(before)) => ((now - before) * 1e6).round() / 1e6,
                    _ => 0.0,
                };
                self.emit(DriverEvent::TurnEnd {
                    stop_reason: match stop {
                        Ok(AcpStopReason::Cancelled) => StopReason::Cancelled,
                        Ok(AcpStopReason::MaxTokens | AcpStopReason::MaxTurnRequests) => {
                            StopReason::MaxTokens
                        }
                        Ok(AcpStopReason::Refusal) => StopReason::Refusal,
                        _ => StopReason::EndTurn,
                    },
                    result: (!result.is_empty()).then_some(result),
                    cost_usd: (spent > 0.0).then_some(spent),
                    tokens: None,
                });
            }
            Err(message) => {
                self.emit(DriverEvent::Error {
                    message,
                    fatal: false,
                });
                self.emit(DriverEvent::TurnEnd {
                    stop_reason: StopReason::Error,
                    result: None,
                    cost_usd: None,
                    tokens: None,
                });
            }
        }
    }

    fn flush_text(&mut self) {
        let text = std::mem::take(&mut self.chunks);
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        keep(&mut self.turn_text, text);
        self.emit(DriverEvent::Text {
            text: text.to_owned(),
        });
    }

    fn update(&mut self, notification: SessionNotification) {
        if self.replaying || self.session_id.as_deref() != Some(&*notification.session_id.0) {
            return;
        }
        match notification.update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                if let ContentBlock::Text(text) = chunk.content {
                    self.chunks.push_str(&text.text);
                    if self.chunks.len() > MAX_TURN_TEXT {
                        self.flush_text();
                    }
                }
            }
            SessionUpdate::ToolCall(call) => {
                self.flush_text();
                let id = call.tool_call_id.0.to_string();
                self.tool(&id, &call.title, Some(call.status));
                self.subagent(
                    &id,
                    Some(&call.title),
                    call.raw_input.as_ref(),
                    Some(call.status),
                );
            }
            SessionUpdate::ToolCallUpdate(update) => {
                let id = update.tool_call_id.0.to_string();
                let fields = update.fields;
                let known = self.tools.get(&id).map(|(title, _)| title.clone());
                let Some(title) = fields.title.or(known) else {
                    return;
                };
                self.tool(&id, &title, fields.status);
                self.subagent(&id, Some(&title), fields.raw_input.as_ref(), fields.status);
            }
            SessionUpdate::UsageUpdate(usage) => {
                if let Some(cost) = usage.cost
                    && cost.currency == "USD"
                    && cost.amount.is_finite()
                {
                    self.cost = Some(cost.amount);
                }
            }
            SessionUpdate::Plan(plan) => {
                let entries = plan
                    .entries
                    .into_iter()
                    .map(|e| PlanEntry {
                        content: e.content,
                        status: name_of(&e.status),
                    })
                    .collect();
                self.emit(DriverEvent::Plan { entries });
            }
            _ => {}
        }
    }

    fn tool(&mut self, id: &str, title: &str, status: Option<ToolCallStatus>) {
        let known = self.tools.get(id);
        let next = match status {
            Some(ToolCallStatus::Pending) => ToolStatus::Pending,
            Some(ToolCallStatus::InProgress) => ToolStatus::Running,
            Some(ToolCallStatus::Completed) => ToolStatus::Done,
            Some(ToolCallStatus::Failed) => ToolStatus::Failed,
            _ => known.map_or(ToolStatus::Pending, |(_, status)| *status),
        };
        if known.is_some_and(|(t, s)| t == title && *s == next) {
            return;
        }
        self.tools.insert(id.to_owned(), (title.to_owned(), next));
        self.emit(DriverEvent::Tool {
            id: id.to_owned(),
            title: title.to_owned(),
            status: next,
        });
    }

    /// OpenCode runs a subagent as its `task` tool: a tool call titled `task` or `subagent` whose raw input
    /// carries the description and `subagent_type`. Its lifecycle is the tool call's; one first seen
    /// already finished is recorded as started, then ended. OpenCode runs them in the background though (the
    /// call completes at launch), so while its record can be read that is the source and the tool call only
    /// stands in when no child shows up.
    fn subagent(
        &mut self,
        id: &str,
        title: Option<&str>,
        input: Option<&Value>,
        status: Option<ToolCallStatus>,
    ) {
        let field = |key: &str| {
            input
                .and_then(|i| i.get(key))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let agent_type = field("subagent_type").or_else(|| field("subagentType"));
        let known = self.subagents.get(id).copied();
        let generic = title.is_some_and(is_generic);
        if (known.is_none() && agent_type.is_none() && !generic) || known == Some(true) {
            return;
        }
        let named = title.filter(|_| !generic).map(str::to_owned);
        let description = field("description").or(named).filter(|v| !v.is_empty());
        let model = field("model").filter(|v| !v.is_empty());
        let agent_type = agent_type.filter(|v| !v.is_empty());
        let empty = description.is_none() && agent_type.is_none() && model.is_none();
        let running = DriverEvent::Subagent {
            id: id.to_owned(),
            status: SubagentStatus::Running,
            description,
            agent_type,
            model,
        };
        let ended = match status {
            Some(ToolCallStatus::Completed) => Some(SubagentStatus::Completed),
            Some(ToolCallStatus::Failed) => Some(SubagentStatus::Failed),
            _ => None,
        };
        if let Some(status) = ended {
            if known.is_none() {
                self.launch_event(id, running);
            }
            self.subagents.insert(id.to_owned(), true);
            self.launch_event(
                id,
                DriverEvent::Subagent {
                    id: id.to_owned(),
                    status,
                    description: None,
                    agent_type: None,
                    model: None,
                },
            );
            return;
        }
        if known.is_none() {
            self.subagents.insert(id.to_owned(), false);
        } else if empty {
            return;
        }
        self.launch_event(id, running);
    }

    fn launch_event(&mut self, id: &str, event: DriverEvent) {
        if !self.launches.contains_key(id) {
            let Some(watcher) = &mut self.watcher else {
                return self.emit(event);
            };
            if !watcher.available() {
                return self.emit(event);
            }
            watcher.expect(id.to_owned());
            self.launches
                .insert(id.to_owned(), Launch::Held(Vec::new()));
            self.wake = true;
        }
        let failed = matches!(
            event,
            DriverEvent::Subagent {
                status: SubagentStatus::Failed,
                ..
            }
        );
        if failed && matches!(self.launches.get(id), Some(Launch::Held(_))) {
            if let Some(watcher) = &mut self.watcher {
                watcher.withdraw(id);
            }
            self.fall_back(id);
        }
        match self.launches.get_mut(id) {
            Some(Launch::Held(events)) => events.push(event),
            Some(Launch::Legacy) => self.emit(event),
            Some(Launch::Linked) | None => {}
        }
    }

    fn fall_back(&mut self, id: &str) {
        if let Some(Launch::Held(events)) = self.launches.insert(id.to_owned(), Launch::Legacy) {
            for event in events {
                self.emit(event);
            }
        }
    }

    fn act(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Emit(event) => self.emit(event),
                Action::Link(id) => {
                    self.launches.insert(id, Launch::Linked);
                }
                Action::Fallback(id) => self.fall_back(&id),
            }
        }
    }

    fn park(&mut self, rpc_id: Value, ask: Ask, request: impl FnOnce(String) -> PendingRequest) {
        self.requests += 1;
        let id = format!("req-{}", self.requests);
        self.pending.push(Pending {
            id: id.clone(),
            rpc_id,
            ask,
        });
        self.flush_text();
        self.emit(DriverEvent::Request {
            request: request(id),
        });
    }

    fn permission(&mut self, rpc_id: Value, params: Value) {
        let titled = params
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let Ok(asked) = serde_json::from_value::<RequestPermissionRequest>(params) else {
            return self.refuse(rpc_id, -32602, "Invalid params");
        };
        let fields = asked.tool_call.fields;
        let name = fields
            .title
            .or(titled)
            .or_else(|| fields.kind.as_ref().map(name_of));
        let options: Vec<ApprovalOption> = asked
            .options
            .into_iter()
            .filter_map(|o| {
                let kind = match o.kind {
                    PermissionOptionKind::AllowOnce => ApprovalKind::AllowOnce,
                    PermissionOptionKind::AllowAlways => ApprovalKind::AllowAlways,
                    PermissionOptionKind::RejectOnce => ApprovalKind::RejectOnce,
                    PermissionOptionKind::RejectAlways => ApprovalKind::RejectAlways,
                    _ => return None,
                };
                Some(ApprovalOption {
                    id: o.option_id.0.to_string(),
                    label: o.name,
                    kind,
                })
            })
            .collect();
        self.park(rpc_id, Ask::Approval(options.clone()), |id| {
            PendingRequest::Approval {
                id,
                tool: name.clone().unwrap_or_else(|| "tool".to_owned()),
                summary: name.unwrap_or_else(|| "permission requested".to_owned()),
                input: fields.raw_input,
                options,
            }
        });
    }

    fn elicitation(&mut self, rpc_id: Value, params: Value) {
        let fields = form_fields(&params);
        if fields.is_empty() {
            return self.reply(rpc_id, json!({"action": "decline"}));
        }
        let questions = fields
            .iter()
            .map(|f| Question {
                question: f.question.clone(),
                header: None,
                options: f
                    .options
                    .iter()
                    .map(|(label, _)| QuestionOption {
                        label: label.clone(),
                        description: None,
                    })
                    .collect(),
                multi_select: f.kind == FieldKind::Array,
            })
            .collect();
        self.park(rpc_id, Ask::Question(fields), |id| {
            PendingRequest::Question { id, questions }
        });
    }

    fn cancel_pending(&mut self) {
        for pending in std::mem::take(&mut self.pending) {
            let result = match pending.ask {
                Ask::Approval(_) => json!({"outcome": {"outcome": "cancelled"}}),
                Ask::Question(_) => json!({"action": "cancel"}),
            };
            self.reply(pending.rpc_id, result);
        }
    }

    fn answer(&mut self, request_id: &str, answer: Answer) -> DriverResult<()> {
        let at = self
            .pending
            .iter()
            .position(|p| p.id == request_id)
            .ok_or_else(|| format!("no pending request {request_id}"))?;
        let result = match (&self.pending[at].ask, answer) {
            (Ask::Approval(options), Answer::Approval { option_id, .. }) => {
                if !options.iter().any(|o| o.id == option_id) {
                    return Err(format!("unknown option {option_id}"));
                }
                json!({"outcome": {"outcome": "selected", "optionId": option_id}})
            }
            (Ask::Approval(_), _) => return Err("expected an approval answer".to_owned()),
            (Ask::Question(fields), Answer::Question { answers, .. }) => {
                json!({"action": "accept", "content": form_content(fields, &answers)})
            }
            (Ask::Question(_), _) => return Err("expected a question answer".to_owned()),
        };
        let pending = self.pending.remove(at);
        self.reply(pending.rpc_id, result);
        Ok(())
    }
}

/// `task` or `subagent` as the first word.
fn is_generic(title: &str) -> bool {
    let word = title
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()
        .unwrap_or("");
    word.eq_ignore_ascii_case("task") || word.eq_ignore_ascii_case("subagent")
}

/// The wire name of one of the schema's plain enums.
fn name_of<T: serde::Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(name)) => name,
        _ => String::new(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum FieldKind {
    String,
    Number,
    Boolean,
    Array,
}

struct Field {
    key: String,
    question: String,
    kind: FieldKind,
    /// Label and value.
    options: Vec<(String, Value)>,
}

/// The questions of a form, in the order the agent listed them (which the schema's types would lose).
fn form_fields(params: &Value) -> Vec<Field> {
    if params.get("mode").and_then(Value::as_str) != Some("form") {
        return Vec::new();
    }
    let message = params.get("message").and_then(Value::as_str).unwrap_or("");
    let Some(properties) = params
        .pointer("/requestedSchema/properties")
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    let titled = |list: &[Value]| -> Vec<(String, Value)> {
        list.iter()
            .filter_map(|o| Some((text(o, "title")?, o.get("const")?.clone())))
            .collect()
    };
    let plain = |list: &[Value]| -> Vec<(String, Value)> {
        list.iter()
            .filter_map(|v| Some((v.as_str()?.to_owned(), v.clone())))
            .collect()
    };
    let choices = |of: &Value, titled_key: &str| match (
        of.get(titled_key).and_then(Value::as_array),
        of.get("enum").and_then(Value::as_array),
    ) {
        (Some(list), _) => titled(list),
        (None, Some(list)) => plain(list),
        (None, None) => Vec::new(),
    };
    properties
        .iter()
        .filter_map(|(key, p)| {
            let question = if properties.len() == 1 {
                message.to_owned()
            } else {
                text(p, "title")
                    .or_else(|| text(p, "description"))
                    .unwrap_or_else(|| key.clone())
            };
            let (kind, options) = match p.get("type").and_then(Value::as_str)? {
                "string" => (FieldKind::String, choices(p, "oneOf")),
                "number" | "integer" => (FieldKind::Number, Vec::new()),
                "boolean" => (
                    FieldKind::Boolean,
                    vec![
                        ("yes".to_owned(), true.into()),
                        ("no".to_owned(), false.into()),
                    ],
                ),
                "array" => (
                    FieldKind::Array,
                    p.get("items")
                        .map_or_else(Vec::new, |i| choices(i, "anyOf")),
                ),
                _ => return None,
            };
            Some(Field {
                key: key.clone(),
                question,
                kind,
                options,
            })
        })
        .collect()
}

fn form_content(fields: &[Field], answers: &BTreeMap<String, Choice>) -> Value {
    let mut content = Map::new();
    for field in fields {
        let Some(answer) = answers.get(&field.question) else {
            continue;
        };
        let value_of = |label: &str| {
            field
                .options
                .iter()
                .find(|(l, _)| l == label)
                .map_or_else(|| Value::from(label), |(_, v)| v.clone())
        };
        let as_text = |v: Value| match v {
            Value::String(s) => Value::String(s),
            other => Value::String(other.to_string()),
        };
        let labels: Vec<&str> = match answer {
            Choice::One(label) => vec![label],
            Choice::Many(labels) => labels.iter().map(String::as_str).collect(),
        };
        let label = labels.first().copied().unwrap_or("");
        let value = match field.kind {
            FieldKind::Array => labels.iter().map(|l| as_text(value_of(l))).collect(),
            FieldKind::Boolean => match value_of(label) {
                Value::Bool(b) => Value::Bool(b),
                _ => Value::Bool(
                    ["y", "yes", "true"]
                        .iter()
                        .any(|s| label.trim().eq_ignore_ascii_case(s)),
                ),
            },
            FieldKind::Number => number(label.trim()),
            FieldKind::String => as_text(value_of(label)),
        };
        content.insert(field.key.clone(), value);
    }
    Value::Object(content)
}

fn number(text: &str) -> Value {
    text.parse::<i64>()
        .map(Value::from)
        .or_else(|_| text.parse::<f64>().map(Value::from))
        .unwrap_or(Value::Null)
}

async fn read(shared: Arc<Shared>, stdout: ChildStdout) {
    let mut reader = BufReader::new(stdout);
    loop {
        match read_line(&mut reader, MAX_LINE).await {
            Ok(Some(Line::Data(line))) => {
                let wake = {
                    let mut state = shared.lock();
                    state.receive(&line);
                    std::mem::take(&mut state.wake)
                };
                if wake {
                    shared.watch.notify_one();
                }
            }
            Ok(Some(Line::TooLong)) => {
                shared.lock().failure = Some(format!(
                    "agent wrote a line longer than {} MB",
                    MAX_LINE / 1024 / 1024
                ));
                break;
            }
            Ok(None) | Err(_) => break,
        }
    }
    {
        let mut state = shared.lock();
        state.disconnected = true;
        state.waiting.clear();
    }
    // With its output gone there is nothing left to drive.
    shared.terminate.send_replace(true);
}

fn exit_reason(status: Option<ExitStatus>) -> String {
    use std::os::unix::process::ExitStatusExt;
    let how = match status {
        Some(status) => match (status.code(), status.signal()) {
            (Some(code), _) => format!("code {code}"),
            (None, Some(1)) => "SIGHUP".to_owned(),
            (None, Some(2)) => "SIGINT".to_owned(),
            (None, Some(6)) => "SIGABRT".to_owned(),
            (None, Some(9)) => "SIGKILL".to_owned(),
            (None, Some(11)) => "SIGSEGV".to_owned(),
            (None, Some(15)) => "SIGTERM".to_owned(),
            (None, signal) => format!("signal {}", signal.unwrap_or(0)),
        },
        None => "unknown".to_owned(),
    };
    format!("agent process exited ({how})")
}

/// Owns the process: ends it when asked, and reports an exit nobody asked for.
async fn wait(
    shared: Arc<Shared>,
    mut child: Child,
    mut terminated: watch::Receiver<bool>,
    mut reader: JoinHandle<()>,
    writer: JoinHandle<()>,
    gone: watch::Sender<bool>,
) {
    let exited = tokio::select! {
        status = child.wait() => Some(status),
        _ = terminated.wait_for(|t| *t) => None,
    };
    let status = match exited {
        Some(status) => status,
        None => {
            let pid = child.id().and_then(|id| i32::try_from(id).ok());
            if let Some(pid) = pid.and_then(Pid::from_raw) {
                let _ = kill_process(pid, Signal::TERM);
            }
            match tokio::time::timeout(KILL_AFTER, child.wait()).await {
                Ok(status) => status,
                Err(_) => {
                    let _ = child.start_kill();
                    child.wait().await
                }
            }
        }
    };
    // What it said last comes before the news that it is gone.
    if tokio::time::timeout(DRAIN, &mut reader).await.is_err() {
        reader.abort();
    }
    writer.abort();
    {
        let mut state = shared.lock();
        let message = state
            .failure
            .get_or_insert_with(|| exit_reason(status.ok()))
            .clone();
        if !state.closing {
            state.dead = true;
            state.emit(DriverEvent::Error {
                message,
                fatal: true,
            });
        }
        state.disconnected = true;
        state.waiting.clear();
        state.pending.clear();
        state.watcher = None;
    }
    gone.send_replace(true);
    shared.watch.notify_one();
}

/// Reads OpenCode's record while something is expected or running.
async fn poll(shared: Arc<Shared>, every: Duration) {
    let first = every.min(Duration::from_millis(250));
    loop {
        shared.watch.notified().await;
        if *shared.exited.borrow() || shared.lock().closing {
            return;
        }
        let mut pause = first;
        loop {
            if shared.wanted().is_none() {
                break;
            }
            tokio::time::sleep(pause).await;
            pause = every;
            // Asked again: a turn may have been interrupted or the session closed meanwhile.
            let Some((path, since, root)) = shared.wanted() else {
                break;
            };
            let parent = root.clone();
            let read =
                tokio::task::spawn_blocking(move || opencode::read_children(&path, &parent, since))
                    .await;
            let Ok(read) = read else { break };
            let mut state = shared.lock();
            if state.dead || state.closing {
                return;
            }
            let Some(watcher) = &mut state.watcher else {
                return;
            };
            let actions = watcher.apply(read, &root);
            state.act(actions);
        }
    }
}

/// Adds `text` to what the turn's result will say. Once something did not fit, nothing more is added, so that the
/// result has no gap in the middle, and it says that it was cut.
fn keep(kept: &mut Vec<String>, text: &str) {
    let size: usize = kept.iter().map(String::len).sum();
    if kept.last().is_some_and(|last| last == CUT) {
        return;
    }
    let fits = size + text.len() <= MAX_TURN_TEXT;
    kept.push(if fits { text } else { CUT }.to_owned());
}

struct AcpSession {
    shared: Arc<Shared>,
}

impl AcpSession {
    fn shut_down(&self) {
        let mut state = self.shared.lock();
        state.closing = true;
        state.pending.clear();
        state.watcher = None;
        state.out = None;
        drop(state);
        self.shared.terminate.send_replace(true);
        self.shared.watch.notify_one();
    }
}

impl Drop for AcpSession {
    fn drop(&mut self) {
        self.shut_down();
    }
}

#[async_trait]
impl AgentSession for AcpSession {
    async fn prompt(&self, text: &str) -> DriverResult<()> {
        let mut state = self.shared.lock();
        if state.dead || state.closing || state.disconnected {
            return Err("agent session is closed".to_owned());
        }
        if state.turn_active {
            return Err("a turn is already running".to_owned());
        }
        state.turn_active = true;
        state.turn_text.clear();
        state.turn_start_cost = state.cost;
        let params = json!({
            "sessionId": state.session_id,
            "prompt": [{"type": "text", "text": text}],
        });
        state.call("session/prompt", params, Waiting::Prompt);
        Ok(())
    }

    async fn respond(&self, request_id: &str, answer: Answer) -> DriverResult<()> {
        self.shared.lock().answer(request_id, answer)
    }

    async fn interrupt(&self) -> DriverResult<()> {
        let mut state = self.shared.lock();
        if state.dead || !state.turn_active || state.session_id.is_none() {
            return Ok(());
        }
        if let Some(watcher) = &mut state.watcher {
            let actions = watcher.abandon();
            state.act(actions);
        }
        let params = json!({"sessionId": state.session_id});
        state.send(json!({"method": "session/cancel", "params": params}));
        state.cancel_pending();
        Ok(())
    }

    async fn close(&self) {
        self.shut_down();
        let _ = self.shared.exited.clone().wait_for(|exited| *exited).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_that_got_too_long_says_so_once_and_has_no_gap() {
        let mut kept = Vec::new();
        keep(&mut kept, "first");
        keep(&mut kept, &"x".repeat(MAX_TURN_TEXT));
        keep(&mut kept, "last");
        assert_eq!(kept, ["first", CUT]);
    }
}
