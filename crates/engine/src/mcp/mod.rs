//! The MCP server: the tools, their schemas and their results. `crates/blackbox/contract.json` pins what a client sees.
//!
//! The JSON-RPC methods are written out here rather than taken from `rmcp`: its `Tool` has no `execution`
//! field, so it cannot list today's tools, and a stateless server needs only these four methods.

mod reply;
mod stdio;
mod tools;

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::join_all;
use serde_json::{Value, json};

use crate::api::{Caller, Core};

pub use stdio::{Answer, Local, stdio};

pub const INSTRUCTIONS: &str = include_str!("instructions.txt");

/// Newest first; a client asking for one of these gets it, any other gets the first.
pub const PROTOCOL_VERSIONS: [&str; 5] = [
    "2025-11-25",
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
    "2024-10-07",
];

const MAX_BATCH: usize = 32;

#[derive(Clone)]
pub struct Mcp {
    core: Arc<dyn Core>,
    max_wait: Duration,
}

/// What a message calls for.
pub enum Handled {
    /// Only notifications or responses: nothing to say.
    Nothing,
    Reply(Value),
    /// Not a JSON-RPC message; the value is the error to send.
    Invalid(Value),
}

impl Mcp {
    pub fn new(core: Arc<dyn Core>, max_wait: Duration) -> Self {
        Self { core, max_wait }
    }

    /// One JSON-RPC message or a batch of them.
    pub async fn handle(&self, message: Value, caller: &Caller) -> Handled {
        match message {
            Value::Array(batch) => {
                if batch.is_empty() || batch.len() > MAX_BATCH || !batch.iter().all(is_message) {
                    return Handled::Invalid(invalid_message());
                }
                let replies: Vec<Value> = join_all(batch.into_iter().map(|m| self.one(m, caller)))
                    .await
                    .into_iter()
                    .flatten()
                    .collect();
                if replies.is_empty() {
                    Handled::Nothing
                } else {
                    Handled::Reply(Value::Array(replies))
                }
            }
            message if is_message(&message) => match self.one(message, caller).await {
                Some(reply) => Handled::Reply(reply),
                None => Handled::Nothing,
            },
            _ => Handled::Invalid(invalid_message()),
        }
    }

    async fn one(&self, message: Value, caller: &Caller) -> Option<Value> {
        let method = message.get("method")?.as_str()?;
        let id = message.get("id")?.clone();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => Ok(initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": self.tools() })),
            "tools/call" => match params.get("name").and_then(Value::as_str) {
                Some(name) => {
                    let args = params.get("arguments").cloned().unwrap_or(json!({}));
                    Ok(self.call(name, &args, caller).await)
                }
                None => Err((-32602, "Invalid params")),
            },
            _ => Err((-32601, "Method not found")),
        };
        Some(match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, message)) => error_message(id, code, message),
        })
    }

    /// The tools as `tools/list` gives them.
    pub fn tools(&self) -> Vec<Value> {
        tools::list(self.max_wait, self.core.has_history())
    }

    /// The instructions and tools as the dashboard shows them.
    pub fn contract(&self) -> Value {
        let mut tools = self.tools();
        for tool in &mut tools {
            if let Some(tool) = tool.as_object_mut() {
                tool.remove("execution");
            }
        }
        json!({ "instructions": INSTRUCTIONS, "tools": tools })
    }
}

fn initialize(params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    let version = asked
        .filter(|v| PROTOCOL_VERSIONS.contains(v))
        .unwrap_or(PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": true } },
        "serverInfo": { "name": "switchboard", "version": crate::VERSION },
        "instructions": INSTRUCTIONS,
    })
}

fn is_message(message: &Value) -> bool {
    let Some(object) = message.as_object() else {
        return false;
    };
    let id_ok = object
        .get("id")
        .is_none_or(|id| id.is_string() || id.is_number());
    let shape_ok = match object.get("method") {
        Some(method) => method.is_string(),
        None => object.contains_key("result") || object.contains_key("error"),
    };
    object.get("jsonrpc").and_then(Value::as_str) == Some("2.0") && id_ok && shape_ok
}

pub(crate) fn error_message(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "error": { "code": code, "message": message }, "id": id })
}

fn invalid_message() -> Value {
    error_message(Value::Null, -32700, "Parse error: Invalid JSON-RPC message")
}
