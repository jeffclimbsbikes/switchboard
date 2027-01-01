//! Stands in for an agent that speaks the Agent Client Protocol, and for OpenCode's database of
//! subagents. The prompt says what a turn does.

#[path = "support/check.rs"]
mod check;
mod support;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;

use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};
use support::*;

type Answered = Box<dyn FnOnce(&mut Agent, Value)>;

/// A prompt that is being worked on.
#[derive(Clone)]
struct Turn {
    rpc: Value,
    session: String,
}

#[derive(Default)]
struct Agent {
    state_dir: Option<PathBuf>,
    resume_mode: String,
    opencode_db: Option<String>,
    old_schema: bool,
    memory: HashMap<String, Value>,
    /// The sleep that cancelling each session ends.
    cancels: HashMap<String, u64>,
    elicitation: bool,
    /// Our requests that the client has not answered yet.
    waiting: HashMap<u64, Asked>,
    /// The id of the last prompt, where a broken notification or response is reported.
    last_prompt: Option<Value>,
    requests: u64,
    timers: Timers<Agent>,
}

struct Asked {
    method: &'static str,
    turn: Turn,
    then: Answered,
}

const INVALID_PARAMS: i64 = -32602;
const NO_METHOD: i64 = -32601;
const NO_RESOURCE: i64 = -32002;

fn models(current: &str) -> Value {
    json!([{
        "type": "select",
        "id": "model",
        "name": "Model",
        "category": "model",
        "currentValue": current,
        "options": [
            {"value": "fake-small", "name": "Fake Small"},
            {"value": "fake-large", "name": "Fake Large"},
            {"value": "fake-cloud/kimi-k3.1-pro", "name": "fake-cloud/Kimi K3.1 Pro"},
        ],
    }])
}

fn reply(id: &Value, result: Value) {
    send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
}

fn fail(id: &Value, code: i64, message: &str) {
    let error = json!({"code": code, "message": message});
    send(&json!({"jsonrpc": "2.0", "id": id, "error": error}));
}

fn update(session: &str, update: Value) {
    let params = json!({"sessionId": session, "update": update});
    send(&json!({"jsonrpc": "2.0", "method": "session/update", "params": params}));
}

fn chunk(session: &str, kind: &str, text: &str) {
    let content = json!({"type": "text", "text": text});
    update(session, json!({"sessionUpdate": kind, "content": content}));
}

fn say(session: &str, text: &str) {
    chunk(session, "agent_message_chunk", text);
}

fn tool_call(session: &str, id: &str, title: &str, kind: &str, status: &str, input: Value) {
    let mut call = json!({
        "sessionUpdate": "tool_call",
        "toolCallId": id,
        "title": title,
        "kind": kind,
        "status": status,
    });
    if !input.is_null() {
        call["rawInput"] = input;
    }
    update(session, call);
}

fn tool_status(session: &str, id: &str, status: &str) {
    let change = json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": status});
    update(session, change);
}

fn end(turn: &Turn, stop_reason: &str) {
    reply(&turn.rpc, json!({"stopReason": stop_reason}));
}

fn say_and_end(turn: &Turn, text: &str) {
    say(&turn.session, text);
    end(turn, "end_turn");
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

impl Agent {
    fn file(&self, session: &str) -> Option<PathBuf> {
        Some(self.state_dir.as_ref()?.join(format!("{session}.json")))
    }

    fn load(&self, session: &str) -> Option<Value> {
        let saved = self
            .file(session)
            .and_then(|f| std::fs::read_to_string(f).ok());
        match saved {
            Some(saved) => serde_json::from_str(&saved).ok(),
            None => self.memory.get(session).cloned(),
        }
    }

    fn save(&mut self, session: &str, state: Value) {
        if let Some(file) = self.file(session) {
            std::fs::write(file, state.to_string()).expect("state");
        }
        self.memory.insert(session.to_owned(), state);
    }

    fn db(&self) -> Connection {
        let path = self.opencode_db.as_deref().expect("FAKE_OPENCODE_DB");
        let db = Connection::open(path).expect("open the database");
        db.busy_timeout(std::time::Duration::from_secs(1))
            .expect("busy timeout");
        db
    }

    fn init_db(&self) {
        let columns = if self.old_schema {
            "id TEXT PRIMARY KEY, parent_id TEXT, title TEXT"
        } else {
            "id TEXT PRIMARY KEY, parent_id TEXT, title TEXT, agent TEXT, model TEXT,
             time_created INTEGER NOT NULL, time_busy INTEGER, time_idle INTEGER,
             idle_outcome TEXT, time_archived INTEGER"
        };
        let create = format!("CREATE TABLE IF NOT EXISTS session_v2 ({columns})");
        self.db().execute(&create, []).expect("create");
    }

    fn insert_child(&self, id: &str, parent: &str, title: &str, agent: &str) {
        let done = if self.old_schema {
            self.db().execute(
                "INSERT INTO session_v2 (id, parent_id, title) VALUES (?, ?, ?)",
                params![id, parent, title],
            )
        } else {
            let model = json!({"id": "fake-bg-model", "providerID": "fake"}).to_string();
            let now = now_ms();
            self.db().execute(
                "INSERT INTO session_v2 (id, parent_id, title, agent, model, time_created, time_busy) VALUES (?, ?, ?, ?, ?, ?, ?)",
                params![id, parent, title, agent, model, now, now + 1],
            )
        };
        done.expect("insert");
    }

    fn finish_child(&self, id: &str, outcome: &str) {
        if self.old_schema {
            return;
        }
        self.db()
            .execute(
                "UPDATE session_v2 SET time_idle = ?, idle_outcome = ? WHERE id = ?",
                params![now_ms() + 5, outcome, id],
            )
            .expect("update");
    }

    /// Sends a request to the client. An error in reply to it fails the prompt.
    fn request(
        &mut self,
        turn: &Turn,
        method: &'static str,
        params: Value,
        then: impl FnOnce(&mut Agent, Value) + 'static,
    ) {
        self.requests += 1;
        let id = self.requests;
        let asked = Asked {
            method,
            turn: turn.clone(),
            then: Box::new(then),
        };
        self.waiting.insert(id, asked);
        send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
    }

    fn elicit(
        &mut self,
        turn: &Turn,
        message: &str,
        properties: Value,
        then: impl FnOnce(&mut Agent, Value) + 'static,
    ) {
        let params = json!({
            "mode": "form",
            "sessionId": turn.session,
            "message": message,
            "requestedSchema": {"type": "object", "properties": properties},
        });
        self.request(turn, check::ELICITATION, params, then);
    }

    /// Runs `then` after `ms`, or ends the turn as cancelled. Armed before anything that could prompt
    /// a cancel is sent.
    fn sleep(&mut self, turn: &Turn, ms: f64, then: impl FnOnce(&mut Agent, &Turn) + 'static) {
        let slept = turn.clone();
        let timer = self.timers.after(ms, move |agent: &mut Agent, finished| {
            if finished {
                then(agent, &slept);
            } else {
                end(&slept, "cancelled");
            }
        });
        self.cancels.insert(turn.session.clone(), timer);
    }

    fn prompt(&mut self, turn: Turn, line: &str) {
        if line.starts_with("ask") && !self.elicitation {
            return say_and_end(&turn, "client lacks elicitation");
        }
        let (cmd, words, arg) = command(line);
        let session = turn.session.clone();
        match cmd {
            "reply" => {
                let half = arg.chars().count().div_ceil(2);
                let mid = arg.char_indices().nth(half).map_or(arg.len(), |c| c.0);
                say(&session, &arg[..mid]);
                say_and_end(&turn, &arg[mid..]);
            }
            // A shell command of the agent's, as its Bash tool would run it.
            "run" => say_and_end(&turn, &shell(arg)),
            "count" => {
                let mut state = self.load(&session).expect("a session");
                let turns = state["turns"].as_u64().unwrap_or(0) + 1;
                state["turns"] = turns.into();
                self.save(&session, state);
                say_and_end(&turn, &format!("turn {turns}"));
            }
            "ask" => {
                let mut parts = arg.split('|').map(str::trim);
                let question = parts.next().unwrap_or("");
                let labels: Vec<Value> = parts
                    .map(|l| json!({"const": format!("v-{l}"), "title": l}))
                    .collect();
                let choice = json!({"type": "string", "title": "Choice", "oneOf": labels});
                let answered = turn.clone();
                self.elicit(&turn, question, json!({"choice": choice}), move |_, res| {
                    let action = res["action"].as_str().unwrap_or("");
                    if action != "accept" {
                        return say_and_end(&answered, &format!("no answer: {action}"));
                    }
                    let choice = res["content"]["choice"].as_str().unwrap_or("undefined");
                    let choice = choice.strip_prefix("v-").unwrap_or(choice);
                    say_and_end(&answered, &format!("answered: {choice}"));
                });
            }
            "askform" => {
                let properties = json!({
                    "proceed": {"type": "boolean", "title": "Proceed?"},
                    "name": {"type": "string", "title": "Name"},
                    "count": {"type": "integer", "title": "Count"},
                });
                let answered = turn.clone();
                self.elicit(&turn, "details please", properties, move |_, res| {
                    let given = if res["action"] == "accept" {
                        &res["content"]
                    } else {
                        &res["action"]
                    };
                    say_and_end(&answered, &format!("form: {given}"));
                });
            }
            "approve" => self.approve(&turn, words.first().copied().unwrap_or("undefined")),
            "tools" => {
                say(&session, "before");
                tool_call(&session, "t1", "read file", "read", "pending", Value::Null);
                tool_status(&session, "t1", "in_progress");
                tool_status(&session, "t1", "completed");
                say_and_end(&turn, "after");
            }
            "slow" => {
                self.sleep(&turn, number(words.first(), 1000.0), |_, turn| {
                    say_and_end(turn, "slept");
                });
                tool_call(
                    &session,
                    "slow",
                    "sleeping",
                    "other",
                    "in_progress",
                    Value::Null,
                );
            }
            "subagent" => {
                let ms = number(words.first(), 100.0);
                let outcome = if words.get(1) == Some(&"failed") {
                    "failed"
                } else {
                    "completed"
                };
                let id = format!("task-{}", uuid());
                let task = id.clone();
                self.sleep(&turn, ms, move |_, turn| {
                    tool_status(&turn.session, &task, outcome);
                    say_and_end(turn, "subagent done");
                });
                let input = json!({"description": "survey the repo", "subagent_type": "explore"});
                tool_call(&session, &id, "task", "other", "pending", input);
                tool_status(&session, &id, "in_progress");
            }
            "bg-subagent" => self.background_subagent(&turn, &words),
            "failed-then-bg-subagent" => {
                let input = json!({"description": "bad launch", "subagent_type": "general"});
                let id = format!("task-{}", uuid());
                tool_call(&session, &id, "subagent", "other", "failed", input);
                self.background_subagent(&turn, &words);
            }
            "instant-subagent" => {
                let input = json!({"description": "check the docs", "subagentType": "general"});
                let id = format!("task-{}", uuid());
                tool_call(&session, &id, "subagent", "other", "completed", input);
                say_and_end(&turn, "subagent done");
            }
            "spend" => {
                let mut state = self.load(&session).expect("a session");
                let spent = state["spent"].as_f64().unwrap_or(0.0) + number(words.first(), 0.0);
                state["spent"] = spent.into();
                self.save(&session, state);
                let usage = json!({
                    "sessionUpdate": "usage_update",
                    "used": 10,
                    "size": 1000,
                    "cost": {"amount": spent, "currency": "USD"},
                });
                update(&session, usage);
                let word = words.first().copied().unwrap_or("undefined");
                say_and_end(&turn, &format!("spent {word}"));
            }
            "crash" => std::process::exit(1),
            _ => say_and_end(&turn, &format!("unknown command: {cmd}")),
        }
    }

    fn approve(&mut self, turn: &Turn, what: &str) {
        let option = |id: &str, name: &str| json!({"optionId": id, "name": name, "kind": id});
        let params = json!({
            "sessionId": turn.session,
            "toolCall": {
                "toolCallId": format!("perm-{}", uuid()),
                "title": format!("run {what}"),
                "kind": "execute",
                "status": "pending",
            },
            "options": [
                option("allow_once", "Allow once"),
                option("allow_always", "Always allow"),
                option("reject_once", "Reject"),
                option("reject_always", "Always reject"),
            ],
        });
        let (turn_after, what) = (turn.clone(), what.to_owned());
        self.request(turn, check::PERMISSION, params, move |_, res| {
            let outcome = &res["outcome"];
            if outcome["outcome"] == "cancelled" {
                return end(&turn_after, "cancelled");
            }
            let chosen = outcome["optionId"].as_str().unwrap_or("");
            let allowed = outcome["outcome"] == "selected" && chosen.starts_with("allow");
            let verb = if allowed { "approved" } else { "denied" };
            say_and_end(&turn_after, &format!("{verb} {what}"));
        });
    }

    /// OpenCode style: the task tool call completes at once; the child session lives on in the database.
    fn background_subagent(&mut self, turn: &Turn, words: &[&str]) {
        let ms = number(words.first(), 300.0);
        let outcome = if words.get(1) == Some(&"failed") {
            "failed"
        } else {
            "succeeded"
        };
        let nested = words.contains(&"nested");
        let child = format!("ses_{}", uuid());
        let grandchild = format!("ses_{}", uuid());
        self.init_db();
        let input = json!({"description": "background job", "subagent_type": "general"});
        let id = format!("task-{}", uuid());
        tool_call(&turn.session, &id, "subagent", "other", "completed", input);
        let (id, parent) = (child.clone(), turn.session.clone());
        self.timers.after(20.0, move |agent: &mut Agent, _| {
            agent.insert_child(&id, &parent, "Background job", "general");
        });
        if nested {
            let (id, parent) = (grandchild.clone(), child.clone());
            self.timers
                .after(20.0 + ms / 3.0, move |agent: &mut Agent, _| {
                    agent.insert_child(&id, &parent, "Nested job", "explore");
                });
            self.timers.after(20.0 + ms, move |agent: &mut Agent, _| {
                agent.finish_child(&grandchild, "succeeded");
            });
        }
        let after = 20.0 + ms + if nested { ms / 3.0 } else { 0.0 };
        self.timers.after(after, move |agent: &mut Agent, _| {
            agent.finish_child(&child, outcome);
        });
        say_and_end(turn, "launched");
    }

    fn handle(&mut self, method: &str, id: &Value, params: &Value) {
        let session = params["sessionId"].as_str().unwrap_or("");
        match method {
            "initialize" => {
                self.elicitation = !params["clientCapabilities"]["elicitation"]["form"].is_null();
                let name = std::env::var("FAKE_ACP_AGENT_NAME")
                    .unwrap_or_else(|_| "fake-acp-agent".to_owned());
                let mut capabilities = Map::new();
                if self.resume_mode == "resume" {
                    capabilities.insert("resume".to_owned(), json!({}));
                }
                reply(
                    id,
                    json!({
                        "protocolVersion": 1,
                        "agentInfo": {"name": name, "version": "0.0.0"},
                        "agentCapabilities": {
                            "loadSession": self.resume_mode == "load",
                            "sessionCapabilities": capabilities,
                        },
                    }),
                );
            }
            "session/new" => {
                let cwd = params["cwd"].as_str().unwrap_or("undefined");
                if !cwd.starts_with('/') {
                    let why = format!("Invalid params: cwd must be an absolute path: {cwd}");
                    return fail(id, INVALID_PARAMS, &why);
                }
                let session = format!("fake-{}", uuid());
                self.save(&session, json!({"turns": 0}));
                reply(
                    id,
                    json!({"sessionId": session, "configOptions": models("fake-small")}),
                );
            }
            "session/resume" | "session/load" => {
                let load = method == "session/load";
                if self.resume_mode != if load { "load" } else { "resume" } {
                    return fail(id, NO_METHOD, "Method not found");
                }
                if self.load(session).is_none() {
                    return fail(id, NO_RESOURCE, "Resource not found");
                }
                if load {
                    chunk(session, "user_message_chunk", "replayed question");
                    say(session, "REPLAYED ANSWER");
                }
                reply(id, json!({"configOptions": models("fake-small")}));
            }
            "session/set_config_option" => {
                if let Some(log) = std::env::var_os("FAKE_ACP_MODEL_LOG") {
                    let applied = json!({"configId": params["configId"], "value": params["value"]});
                    append(log, &applied);
                }
                let current = params["value"].as_str().unwrap_or("");
                reply(id, json!({"configOptions": models(current)}));
            }
            "session/prompt" => {
                let line: String = params["prompt"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|block| block["type"] == "text")
                    .filter_map(|block| block["text"].as_str())
                    .collect();
                let turn = Turn {
                    rpc: id.clone(),
                    session: session.to_owned(),
                };
                self.last_prompt = Some(id.clone());
                self.prompt(turn, &line);
            }
            "session/cancel" => {
                let timer = self.cancels.remove(session);
                if let Some(cancelled) = timer.and_then(|t| self.timers.take(t)) {
                    cancelled(self, false);
                }
            }
            _ if !id.is_null() => fail(id, NO_METHOD, "Method not found"),
            _ => {}
        }
    }
}

impl Fake for Agent {
    fn timers(&mut self) -> &mut Timers<Self> {
        &mut self.timers
    }

    fn line(&mut self, line: &str) {
        let Ok(Value::Object(message)) = serde_json::from_str::<Value>(line) else {
            return self.broken("a line", "not a JSON object", None);
        };
        let id = message.get("id").unwrap_or(&Value::Null);
        if let Some(method) = message.get("method").and_then(Value::as_str) {
            if let Err(why) = check::call(&message, method) {
                let request = (!id.is_null()).then_some(id);
                return self.broken(method, &why, request);
            }
            return self.handle(method, id, &message["params"]);
        }
        let Some(asked) = id.as_u64().and_then(|id| self.waiting.remove(&id)) else {
            return self.broken("a response", "to nothing that was asked", None);
        };
        if let Err(why) = check::response(&message, asked.method) {
            let what = format!("the response to {}", asked.method);
            return self.broken(&what, &why, None);
        }
        match message.get("error") {
            Some(error) => send(&json!({"jsonrpc": "2.0", "id": asked.turn.rpc, "error": error})),
            None => (asked.then)(self, message["result"].clone()),
        }
    }
}

impl Agent {
    /// Says what the client got wrong where its tests see it. A request is refused. Nothing can answer a
    /// notification or a response, so those fail the prompt and end the agent.
    fn broken(&self, what: &str, why: &str, request: Option<&Value>) {
        let message = format!("the client broke the protocol in {what}: {why}");
        match request {
            Some(id) => fail(id, INVALID_PARAMS, &message),
            None => {
                if let Some(prompt) = &self.last_prompt {
                    fail(prompt, INVALID_PARAMS, &message);
                }
                std::process::exit(70);
            }
        }
    }
}

fn main() {
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let mut agent = Agent {
        state_dir: var("FAKE_ACP_STATE_DIR").map(PathBuf::from),
        resume_mode: std::env::var("FAKE_ACP_RESUME_MODE").unwrap_or_else(|_| "resume".to_owned()),
        opencode_db: var("FAKE_OPENCODE_DB"),
        old_schema: var("FAKE_OPENCODE_SCHEMA").as_deref() == Some("old"),
        ..Agent::default()
    };
    if let Some(dir) = &agent.state_dir {
        std::fs::create_dir_all(dir).expect("state dir");
    }
    log_env();
    if agent.opencode_db.is_some() {
        agent.init_db();
    }
    run(&mut agent, mpsc::channel());
}
