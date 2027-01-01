//! MCP through the running engine: what `switchboard stdio` uses when there is one.

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

use super::client;
use crate::config::Config;
use crate::mcp::{Answer, Handled, error_message};

/// Past the longest `wait`: a `start` may first download attachments and start an agent.
const PATIENCE: Duration = Duration::from_secs(600);

/// The engine listening on the control socket. Every message connects anew, so a restart between two
/// messages goes unnoticed.
pub struct Running {
    socket: PathBuf,
    limit: Duration,
}

impl Running {
    /// `None` when no engine answers on the socket.
    pub async fn find(config: &Config) -> Option<Self> {
        let socket = config.control_socket();
        let status = client::request(&socket, "GET", "/v1/status", None, Duration::from_secs(10))
            .await
            .ok()??;
        status.check().ok()?;
        Some(Self {
            socket,
            limit: config.max_wait + PATIENCE,
        })
    }

    async fn ask(&self, message: Value) -> Result<Handled, String> {
        let reply = client::request(&self.socket, "POST", "/v1/mcp", Some(message), self.limit)
            .await
            .map_err(|error| {
                format!(
                    "The connection to switchboard was lost ({error:#}); whether the call took effect is not known."
                )
            })?
            .ok_or("switchboard is not running. Try again once it is.")?;
        if reply.status == 202 {
            return Ok(Handled::Nothing);
        }
        match serde_json::from_slice::<Value>(&reply.body) {
            Ok(body) if reply.status == 200 => Ok(Handled::Reply(body)),
            Ok(body) if body.get("jsonrpc").is_some() => Ok(Handled::Invalid(body)),
            _ => Err(format!("switchboard answered {}.", reply.status)),
        }
    }
}

/// The id of every request in a message, which each need an answer.
fn asked(message: &Value) -> Vec<Value> {
    let one = |m: &Value| m.get("method").and(m.get("id")).cloned();
    match message {
        Value::Array(batch) => batch.iter().filter_map(one).collect(),
        single => one(single).into_iter().collect(),
    }
}

#[async_trait]
impl Answer for Running {
    async fn answer(&self, message: Value) -> Handled {
        let batch = message.is_array();
        let ids = asked(&message);
        match self.ask(message).await {
            Ok(handled) => handled,
            Err(why) => {
                let mut errors = ids.into_iter().map(|id| error_message(id, -32603, &why));
                match batch {
                    true => match errors.collect::<Vec<_>>() {
                        none if none.is_empty() => Handled::Nothing,
                        all => Handled::Reply(Value::Array(all)),
                    },
                    false => errors.next().map_or(Handled::Nothing, Handled::Reply),
                }
            }
        }
    }
}
