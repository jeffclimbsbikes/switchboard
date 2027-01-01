//! The tool list, and each tool: arguments in, a result out.

use std::sync::LazyLock;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::{Mcp, reply};
use crate::api::{Caller, Error, ErrorCode, SendOptions, StartInput, StopMode, WaitOptions};
use crate::types::{AttachmentInput, Delivery, HistoryQuery, SessionState, SessionView};

/// As `tools/list` gave them in 0.1.0; `crates/blackbox/contract.json` holds them to it.
static TOOLS: LazyLock<Vec<Value>> =
    LazyLock::new(|| serde_json::from_str(include_str!("tools.json")).unwrap_or_default());

const MAX_ATTACHMENTS: usize = 10;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

fn max_seconds(max_wait: Duration) -> u64 {
    max_wait.as_secs().max(1)
}

pub(super) fn list(max_wait: Duration, history: bool) -> Vec<Value> {
    let max = max_seconds(max_wait);
    TOOLS
        .iter()
        .filter(|tool| history || tool["name"] != "history")
        .cloned()
        .map(|mut tool| {
            if tool["name"] == "wait" {
                let seconds = &mut tool["inputSchema"]["properties"]["seconds"];
                seconds["maximum"] = json!(max);
                seconds["description"] = json!(format!(
                    "How long to wait at most (0-{max}). Use 8-10 in voice conversations."
                ));
            }
            tool
        })
        .collect()
}

enum Failure {
    /// The arguments do not fit the tool's schema.
    Arguments(String),
    Core(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Core(error)
    }
}

type Outcome = Result<Value, Failure>;

struct Args<'a>(&'a Map<String, Value>);

impl Args<'_> {
    fn optional(&self, key: &str) -> Result<Option<String>, Failure> {
        match self.0.get(key) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(Failure::Arguments(format!("{key}: expected a string"))),
        }
    }

    fn required(&self, key: &str) -> Result<String, Failure> {
        self.optional(key)?
            .ok_or_else(|| Failure::Arguments(format!("{key}: required")))
    }

    fn filled(&self, key: &str) -> Result<String, Failure> {
        let value = self.required(key)?;
        if value.is_empty() {
            return Err(Failure::Arguments(format!("{key}: must not be empty")));
        }
        Ok(value)
    }

    fn flag(&self, key: &str) -> Result<bool, Failure> {
        match self.0.get(key) {
            None => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(Failure::Arguments(format!("{key}: expected a boolean"))),
        }
    }

    fn integer(&self, key: &str, min: u64, max: u64) -> Result<Option<u64>, Failure> {
        let Some(value) = self.0.get(key) else {
            return Ok(None);
        };
        value
            .as_f64()
            .filter(|n| n.fract() == 0.0 && *n >= min as f64 && *n <= max as f64)
            .map(|n| Some(n as u64))
            .ok_or_else(|| {
                Failure::Arguments(format!(
                    "{key}: expected a whole number from {min} to {max}"
                ))
            })
    }

    fn attachments(&self) -> Result<Vec<AttachmentInput>, Failure> {
        let wrong = |why: &str| Failure::Arguments(format!("attachments: {why}"));
        let Some(value) = self.0.get("attachments") else {
            return Ok(Vec::new());
        };
        let items = value.as_array().ok_or_else(|| wrong("expected a list"))?;
        if items.len() > MAX_ATTACHMENTS {
            return Err(wrong("at most 10 files"));
        }
        items
            .iter()
            .map(|item| {
                let fields = item.as_object().ok_or_else(|| wrong("expected objects"))?;
                let fields = Args(fields);
                Ok(AttachmentInput {
                    url: fields.optional("url")?,
                    data: fields.optional("data")?,
                    name: fields.optional("name")?,
                    media_type: fields.optional("media_type")?,
                })
            })
            .collect()
    }
}

fn error_result(code: &str, message: &str) -> Value {
    json!({
        "isError": true,
        "content": [{ "type": "text", "text": message }],
        "structuredContent": { "error": code, "message": message },
    })
}

fn refused(message: String) -> Value {
    json!({ "isError": true, "content": [{ "type": "text", "text": format!("MCP error -32602: {message}") }] })
}

impl Mcp {
    pub(super) async fn call(&self, name: &str, args: &Value, caller: &Caller) -> Value {
        let empty = Map::new();
        let args = match args {
            Value::Object(map) => map,
            Value::Null => &empty,
            _ => {
                return refused(format!(
                    "Input validation error: Invalid arguments for tool {name}: expected an object"
                ));
            }
        };
        let args = Args(args);
        let outcome = match name {
            "agents" => Ok(self.agents(caller)),
            "start" => self.start(&args, caller).await,
            "send" => self.send(&args, caller).await,
            "wait" => self.wait(&args, caller).await,
            "respond" => self.respond(&args, caller).await,
            "sessions" => self.sessions(&args, caller),
            "history" if self.core.has_history() => self.history(&args, caller).await,
            "stop" => self.stop(&args, caller).await,
            "refresh" => self.refresh(&args, caller).await,
            _ => return refused(format!("Tool {name} not found")),
        };
        match outcome {
            Ok(result) => result,
            Err(Failure::Arguments(why)) => refused(format!(
                "Input validation error: Invalid arguments for tool {name}: {why}"
            )),
            Err(Failure::Core(error)) => {
                let code = serde_json::to_value(error.code).unwrap_or_default();
                error_result(code.as_str().unwrap_or("internal"), &error.message)
            }
        }
    }

    /// Waits a moment for a session that was just given something to do. It has that already, so whatever goes
    /// wrong here must not read like a refusal: whoever asked would ask again and have it done twice.
    async fn settle(&self, view: SessionView, caller: &Caller) -> Outcome {
        let quick = self.max_wait.min(Duration::from_secs(10));
        let options = WaitOptions {
            cursor: None,
            max_wait_ms: Some(quick.as_millis() as u64),
        };
        Ok(match self.core.wait(&view.session, options, caller).await {
            Ok(waited) => reply::report(&view, &waited),
            Err(lost) => reply::accepted(&view, &lost.message),
        })
    }

    fn agents(&self, caller: &Caller) -> Value {
        reply::agents(
            &self.core.agents(caller),
            &self.core.workspaces(caller),
            self.core.usage_hint(caller).filter(|u| !u.is_empty()),
        )
    }

    async fn start(&self, args: &Args<'_>, caller: &Caller) -> Outcome {
        let input = StartInput {
            prompt: args.filled("prompt")?,
            agent: args.optional("agent")?,
            workspace: args.optional("workspace")?,
            model: args.optional("model")?,
            title: args.optional("title")?,
            attachments: args.attachments()?,
            name: None,
        };
        let view = self.core.start(input, caller).await?;
        self.settle(view, caller).await
    }

    async fn send(&self, args: &Args<'_>, caller: &Caller) -> Outcome {
        let session = args.required("session")?;
        let message = args.filled("message")?;
        let options = SendOptions {
            now: args.flag("now")?,
            attachments: args.attachments()?,
        };
        let sent = self.core.send(&session, &message, options, caller).await?;
        if sent.delivery == Some(Delivery::Queued) {
            Ok(reply::queued(&sent))
        } else {
            self.settle(sent.view, caller).await
        }
    }

    async fn wait(&self, args: &Args<'_>, caller: &Caller) -> Outcome {
        let session = args.required("session")?;
        let cursor = args.integer("cursor", 0, MAX_SAFE_INTEGER)?;
        let seconds = args.integer("seconds", 0, max_seconds(self.max_wait))?;
        let options = WaitOptions {
            cursor,
            max_wait_ms: Some(
                seconds.map_or(self.max_wait.as_millis() as u64, |s| s.saturating_mul(1000)),
            ),
        };
        let waited = self.core.wait(&session, options, caller).await?;
        let mut sessions = self.core.list(None, caller);
        let at = sessions
            .iter()
            .position(|s| s.view.session == waited.session)
            .or_else(|| sessions.iter().position(|s| s.view.session == session));
        let Some(at) = at else {
            return Err(Error::new(
                ErrorCode::NotFound,
                format!("No session named “{session}”."),
            )
            .into());
        };
        Ok(reply::report(&sessions.swap_remove(at).view, &waited))
    }

    async fn respond(&self, args: &Args<'_>, caller: &Caller) -> Outcome {
        let session = args.required("session")?;
        let request = args.required("request")?;
        let answer = args.filled("answer")?;
        let view = self
            .core
            .respond(&session, &request, &answer, caller)
            .await?;
        self.settle(view, caller).await
    }

    fn sessions(&self, args: &Args<'_>, caller: &Caller) -> Outcome {
        let state = match args.optional("state")? {
            None => None,
            Some(s) => Some(
                SessionState::parse(&s)
                    .ok_or_else(|| Failure::Arguments("state: not a session state".into()))?,
            ),
        };
        Ok(reply::sessions(&self.core.list(state, caller)))
    }

    async fn history(&self, args: &Args<'_>, caller: &Caller) -> Outcome {
        let query = HistoryQuery {
            query: args.optional("query")?,
            session: args.optional("session")?,
            limit: args.integer("limit", 1, 50)?.map(|n| n as u32),
        };
        Ok(reply::history(&self.core.history(query, caller).await?))
    }

    async fn stop(&self, args: &Args<'_>, caller: &Caller) -> Outcome {
        let session = args.required("session")?;
        let mode = match args.optional("mode")?.as_deref() {
            None | Some("interrupt") => StopMode::Interrupt,
            Some("close") => StopMode::Close,
            Some("clear_queue") => StopMode::ClearQueue,
            Some(_) => {
                return Err(Failure::Arguments(
                    "mode: expected interrupt, close or clear_queue".into(),
                ));
            }
        };
        let view = self.core.stop(&session, mode, caller).await?;
        Ok(reply::stopped(&view, mode))
    }

    async fn refresh(&self, args: &Args<'_>, caller: &Caller) -> Outcome {
        match args.optional("session")?.filter(|s| !s.is_empty()) {
            Some(session) => Ok(reply::refreshed(
                &self.core.refresh(&session, caller).await?,
            )),
            None => Ok(reply::refreshed_all(&self.core.refresh_all(caller).await?)),
        }
    }
}
