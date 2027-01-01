//! Stands in for Claude Code's `stream-json` protocol. The prompt says what a turn does.

mod support;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use support::*;
use tokio::signal::unix::{SignalKind, signal};

type Answered = Box<dyn FnOnce(&mut Claude, Value)>;

struct Claude {
    state: PathBuf,
    session_id: String,
    permission_mode: String,
    model: String,
    inited: bool,
    waiting: HashMap<String, Answered>,
    queue: VecDeque<String>,
    busy: bool,
    /// The timer an interrupt cancels.
    abort: Option<u64>,
    linger_ms: f64,
    timers: Timers<Claude>,
    events: Sender<Input>,
}

fn flag(args: &[String], name: &str) -> Option<String> {
    let long = format!("--{name}");
    let joined = format!("--{name}=");
    if let Some(value) = args.iter().find_map(|a| a.strip_prefix(&joined)) {
        return Some(value.to_owned());
    }
    let at = args.iter().position(|a| *a == long)?;
    args.get(at + 1).cloned()
}

fn tool_use(id: &str, name: &str, input: &Value) -> Value {
    json!([{"type": "tool_use", "id": id, "name": name, "input": input}])
}

/// Returns once SIGTERM is caught rather than fatal.
fn catch_sigterm(events: Sender<Input>) {
    let (ready, caught) = mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let mut terminate = signal(SignalKind::terminate()).expect("signal");
            let _ = ready.send(());
            while terminate.recv().await.is_some() {
                let _ = events.send(Input::Terminate);
            }
        });
    });
    caught.recv().expect("signal handler");
}

impl Claude {
    fn send(&self, message: Value) {
        let mut full = json!({"session_id": self.session_id, "uuid": uuid()});
        if let (Value::Object(full), Value::Object(message)) = (&mut full, message) {
            full.extend(message);
        }
        support::send(&full);
    }

    fn record(&self, kind: &str, data: Value) {
        let mut line = json!({"kind": kind, "sessionId": self.session_id});
        if let (Value::Object(line), Value::Object(data)) = (&mut line, data) {
            line.extend(data);
        }
        append(self.state.join("log.jsonl"), &line);
    }

    /// Adds to a number kept for this conversation, across processes.
    fn add(&self, what: &str, more: f64) -> f64 {
        let file = self.state.join(format!("{}.{what}", self.session_id));
        let had = std::fs::read_to_string(&file).ok();
        let total = had.and_then(|n| n.trim().parse().ok()).unwrap_or(0.0) + more;
        std::fs::write(file, total.to_string()).expect("state");
        total
    }

    fn init_once(&mut self) {
        if self.inited {
            return;
        }
        self.inited = true;
        self.record("init", json!({"model": self.model}));
        let cwd = std::env::current_dir().expect("cwd");
        self.send(json!({
            "type": "system",
            "subtype": "init",
            "cwd": cwd.to_string_lossy(),
            "tools": [],
            "model": self.model,
            "permissionMode": self.permission_mode,
            "mcp_servers": [],
        }));
    }

    fn assistant(&self, content: Value, parent: Option<&str>) {
        self.send(json!({
            "type": "assistant",
            "message": {
                "id": format!("msg_{}", uuid()),
                "type": "message",
                "role": "assistant",
                "model": self.model,
                "content": content,
            },
            "parent_tool_use_id": parent,
        }));
    }

    fn tool_result(&self, id: &str, content: &str, is_error: bool) {
        self.send(json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": id, "content": content, "is_error": is_error},
            ]},
            "parent_tool_use_id": null,
        }));
    }

    fn result(&self, text: &str) {
        self.send(json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "allowed_warning",
                "rateLimitType": "five_hour",
                "utilization": 0.42,
                "resetsAt": Timestamp::now().as_second() + 3600,
            },
        }));
        let total = self.add("cost", 0.25);
        self.send(json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": text,
            "stop_reason": "end_turn",
            "duration_ms": 1,
            "duration_api_ms": 1,
            "num_turns": 1,
            "total_cost_usd": total,
            "usage": {
                "input_tokens": 100,
                "output_tokens": 20,
                "cache_read_input_tokens": 50,
                "cache_creation_input_tokens": 10,
            },
            "modelUsage": {},
            "permission_denials": [],
        }));
    }

    fn abort_result(&self) {
        self.send(json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "terminal_reason": "aborted_streaming",
            "stop_reason": null,
            "duration_ms": 1,
            "duration_api_ms": 1,
            "num_turns": 1,
            "total_cost_usd": 0,
            "usage": {},
            "modelUsage": {},
            "permission_denials": [],
            "errors": [],
        }));
    }

    fn say_and_end(&mut self, text: &str) {
        self.assistant(json!([{"type": "text", "text": text}]), None);
        self.result(text);
        self.done();
    }

    fn done(&mut self) {
        self.busy = false;
        self.pump();
    }

    fn pump(&mut self) {
        if !self.busy
            && let Some(text) = self.queue.pop_front()
        {
            self.busy = true;
            self.turn(&text);
        }
    }

    fn control_request(&mut self, request: Value, then: impl FnOnce(&mut Claude, Value) + 'static) {
        let id = uuid();
        self.waiting.insert(id.clone(), Box::new(then));
        self.send(json!({"type": "control_request", "request_id": id, "request": request}));
    }

    fn ask_permission(
        &mut self,
        (tool, input, id): (&str, &Value, &str),
        extra: Value,
        then: impl FnOnce(&mut Claude, Value) + 'static,
    ) {
        let mut request = json!({
            "subtype": "can_use_tool",
            "tool_name": tool,
            "display_name": tool,
            "input": input,
            "tool_use_id": id,
        });
        if let (Value::Object(request), Value::Object(extra)) = (&mut request, extra) {
            request.extend(extra);
        }
        self.control_request(request, then);
    }

    /// Runs `then` after `ms`, unless an interrupt comes first. Armed before anything that could
    /// prompt one is sent.
    fn abortable(&mut self, ms: f64, then: impl FnOnce(&mut Claude) + 'static) {
        self.abort = Some(self.timers.after(ms, move |claude: &mut Claude, finished| {
            claude.abort = None;
            if finished {
                then(claude);
            } else {
                claude.abort_result();
                claude.done();
            }
        }));
    }

    fn turn(&mut self, text: &str) {
        self.init_once();
        let (cmd, words, rest) = command(text);
        match cmd {
            "reply" => self.say_and_end(rest),
            "big" => {
                let filler = "y".repeat(number(words.first(), 0.0) as usize);
                self.say_and_end(&format!("{}:{filler}", rest.encode_utf16().count()));
            }
            // Stays after stdin closes; `stubborn` also ignores SIGTERM.
            "linger" => {
                self.linger_ms = number(words.first(), 0.0);
                if words.get(1) == Some(&"stubborn") {
                    catch_sigterm(self.events.clone());
                }
                self.say_and_end("lingering");
            }
            "unknown" => {
                let request = json!({"subtype": "something_new", "detail": 1});
                self.control_request(request, |claude, _| claude.say_and_end("answered"));
            }
            "cancel" => {
                let id = uuid();
                let request = json!({"subtype": "can_use_tool", "tool_name": "Bash", "input": {}, "tool_use_id": "toolu_c"});
                self.send(json!({"type": "control_request", "request_id": id, "request": request}));
                self.send(json!({"type": "control_cancel_request", "request_id": id}));
                self.say_and_end("withdrawn");
            }
            // A shell command of the agent's, as its Bash tool would run it.
            "run" => self.say_and_end(&shell(rest)),
            "count" => {
                let turn = self.add("count", 1.0);
                self.say_and_end(&format!("turn {turn}"));
            }
            "crash" => {
                self.assistant(json!([{"type": "text", "text": "about to crash"}]), None);
                std::process::exit(3);
            }
            "ask" => self.ask(rest),
            "approve" => self.approve(words.first().copied().unwrap_or("Bash")),
            "slow" => {
                let ms = number(words.first(), 1000.0);
                let id = format!("toolu_{}", uuid());
                let input = json!({"command": format!("sleep {}", ms / 1000.0)});
                let call = tool_use(&id, "Bash", &input);
                self.abortable(ms, move |claude| {
                    claude.tool_result(&id, "slept", false);
                    claude.say_and_end("slept");
                });
                self.assistant(call, None);
            }
            "subagent" | "subagent-old" => {
                let tracked = cmd == "subagent";
                let ms = number(words.first(), 100.0);
                let tool = if words.get(1) == Some(&"task") {
                    "Task"
                } else {
                    "Agent"
                };
                let id = format!("toolu_{}", uuid());
                let input = json!({
                    "description": "survey the repo",
                    "subagent_type": "Explore",
                    "model": "haiku",
                    "prompt": "look",
                });
                let task = id.clone();
                self.abortable(ms, move |claude| {
                    if tracked {
                        claude.task_notification(&task, "completed");
                    }
                    claude.tool_result(&task, "survey done", false);
                    claude.say_and_end("subagent done");
                });
                self.assistant(tool_use(&id, tool, &input), None);
                if tracked {
                    self.task_started(&id, false, &input);
                }
                let chatter = json!([{"type": "text", "text": "subagent chatter"}]);
                self.assistant(chatter, Some(&id));
            }
            "bgsubagent" => {
                let ms = number(words.first(), 100.0);
                let status = words.get(1).copied().unwrap_or("completed").to_owned();
                let id = format!("toolu_{}", uuid());
                let input = json!({
                    "description": "watch the build",
                    "subagent_type": "general-purpose",
                    "run_in_background": true,
                });
                self.assistant(tool_use(&id, "Agent", &input), None);
                self.task_started(&id, true, &input);
                self.tool_result(&id, "Async agent launched successfully.", false);
                self.timers.after(ms, move |claude: &mut Claude, _| {
                    claude.task_notification(&id, &status);
                });
                self.say_and_end("launched");
            }
            _ => self.say_and_end(&format!("unknown command: {text}")),
        }
    }

    fn task_started(&self, id: &str, background: bool, input: &Value) {
        self.send(json!({
            "type": "system",
            "subtype": "task_started",
            "task_id": format!("task_{id}"),
            "tool_use_id": id,
            "description": input["description"],
            "subagent_type": input["subagent_type"],
            "task_type": "local_agent",
            "is_backgrounded": background,
        }));
    }

    fn task_notification(&self, id: &str, status: &str) {
        self.send(json!({
            "type": "system",
            "subtype": "task_notification",
            "task_id": format!("task_{id}"),
            "tool_use_id": id,
            "status": status,
            "output_file": "/dev/null",
            "summary": format!("subagent {status}"),
        }));
    }

    fn ask(&mut self, rest: &str) {
        let mut parts = rest.split('|').map(str::trim);
        let question = parts.next().unwrap_or("").to_owned();
        let options: Vec<Value> = parts
            .map(|label| json!({"label": label, "description": label}))
            .collect();
        let id = format!("toolu_{}", uuid());
        let input = json!({"questions": [
            {"question": question, "header": "Q", "multiSelect": false, "options": options},
        ]});
        self.assistant(tool_use(&id, "AskUserQuestion", &input), None);
        let extra = json!({"requires_user_interaction": true});
        let call = ("AskUserQuestion", &input, id.as_str());
        let id = id.clone();
        self.ask_permission(call, extra, move |claude, response| {
            claude.record("ask_response", json!({"response": response}));
            if response["behavior"] != "allow" {
                claude.tool_result(&id, "The user declined to answer.", true);
                return claude.say_and_end("declined");
            }
            let answer = &response["updatedInput"]["answers"][&question];
            let answer = match answer {
                Value::Null => "undefined".to_owned(),
                Value::String(answer) => answer.clone(),
                other => other.to_string(),
            };
            let told = format!("Your questions have been answered: \"{question}\"=\"{answer}\".");
            claude.tool_result(&id, &told, false);
            claude.say_and_end(&format!("answered: {answer}"));
        });
    }

    fn approve(&mut self, tool: &str) {
        let id = format!("toolu_{}", uuid());
        let input = json!({"command": format!("{tool} --now")});
        self.assistant(tool_use(&id, tool, &input), None);
        let tool = tool.to_owned();
        if self.permission_mode == "bypassPermissions" {
            self.tool_result(&id, "ok", false);
            return self.say_and_end(&format!("approved {tool}"));
        }
        let extra = json!({
            "description": format!("Run {tool}"),
            "permission_suggestions": [{
                "type": "addRules",
                "rules": [{"toolName": tool}],
                "behavior": "allow",
                "destination": "localSettings",
            }],
        });
        let call = (tool.as_str(), &input, id.as_str());
        let (name, id) = (tool.clone(), id.clone());
        self.ask_permission(call, extra, move |claude, response| {
            claude.record("approve_response", json!({"response": response}));
            if response["behavior"] != "allow" {
                let why = response["message"].as_str().unwrap_or("denied");
                claude.tool_result(&id, why, true);
                return claude.say_and_end(&format!("denied {name}"));
            }
            claude.tool_result(&id, "ok", false);
            claude.say_and_end(&format!("approved {name}"));
        });
    }

    fn control(&self, id: &Value, response: Value) {
        self.send(json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": id, "response": response},
        }));
    }
}

impl Fake for Claude {
    fn timers(&mut self) -> &mut Timers<Self> {
        &mut self.timers
    }

    fn line(&mut self, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        let message: Value = serde_json::from_str(line).expect("a JSON line");
        match message["type"].as_str() {
            Some("control_request") => {
                let id = &message["request_id"];
                match message["request"]["subtype"].as_str() {
                    Some("interrupt") => {
                        let aborted = self.abort.take().and_then(|t| self.timers.take(t));
                        self.control(id, json!({}));
                        if let Some(aborted) = aborted {
                            aborted(self, false);
                        }
                    }
                    Some("get_usage") => {
                        let now = Timestamp::now();
                        let in_hours = |h| (now + SignedDuration::from_hours(h)).to_string();
                        self.control(
                            id,
                            json!({
                                "session": {
                                    "total_cost_usd": 0,
                                    "total_api_duration_ms": 0,
                                    "total_duration_ms": 0,
                                    "total_lines_added": 0,
                                    "total_lines_removed": 0,
                                    "model_usage": {},
                                },
                                "subscription_type": "max",
                                "rate_limits_available": true,
                                "rate_limits": {
                                    "five_hour": {"utilization": 34, "resets_at": in_hours(1)},
                                    "seven_day": {"utilization": 61, "resets_at": in_hours(24)},
                                    "seven_day_opus": null,
                                },
                                "behaviors": null,
                            }),
                        );
                    }
                    Some("initialize") => self.control(id, json!({"commands": [], "models": []})),
                    _ => self.control(id, json!({})),
                }
            }
            Some("control_response") => {
                let response = &message["response"];
                let id = response["request_id"].as_str().unwrap_or("");
                let then = self.waiting.remove(id);
                if response["subtype"] == "error" {
                    self.record("control_error", json!({"response": response}));
                }
                if let Some(then) = then {
                    let inner = response.get("response").unwrap_or(response);
                    then(self, inner.clone());
                }
            }
            Some("user") => {
                let content = &message["message"]["content"];
                let text = match content.as_str() {
                    Some(text) => text.to_owned(),
                    None => content
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|block| block["text"].as_str())
                        .collect(),
                };
                self.queue.push_back(text);
                self.pump();
            }
            _ => {}
        }
    }

    fn closed(&mut self) {
        if self.linger_ms > 0.0 {
            self.timers
                .after(self.linger_ms, |_, _| std::process::exit(0));
        } else {
            std::process::exit(0);
        }
    }

    fn terminate(&mut self) {
        self.record("sigterm", json!({}));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let state = std::env::var_os("FAKE_CLAUDE_STATE").map_or_else(
        || std::env::temp_dir().join("fake-claude-state"),
        PathBuf::from,
    );
    std::fs::create_dir_all(&state).expect("state dir");
    log_env();
    let events = mpsc::channel();
    let mut claude = Claude {
        state,
        session_id: flag(&args, "resume")
            .or_else(|| flag(&args, "session-id"))
            .unwrap_or_else(uuid),
        permission_mode: flag(&args, "permission-mode").unwrap_or_else(|| "default".to_owned()),
        model: flag(&args, "model").unwrap_or_else(|| "fake".to_owned()),
        inited: false,
        waiting: HashMap::new(),
        queue: VecDeque::new(),
        busy: false,
        abort: None,
        linger_ms: 0.0,
        timers: Timers::default(),
        events: events.0.clone(),
    };
    run(&mut claude, events);
}
