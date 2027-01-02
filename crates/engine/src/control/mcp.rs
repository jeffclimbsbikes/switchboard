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

/// How long a message waits for a service that is starting. Claude Code gives a server 30 s to start, and has to
/// hear why within that.
const COMING_UP: Duration = Duration::from_secs(25);
const GONE: &str = "switchboard is not running. Try again once it is.";
const SERVICE_GONE: &str = "switchboard's background service is not answering. See `systemctl --user status switchboard` and `journalctl --user -u switchboard`.";

/// The engine listening on the control socket. Every message connects anew, so a restart between two
/// messages goes unnoticed.
pub struct Running {
    socket: PathBuf,
    limit: Duration,
    /// How long to wait for one that is not there, and what to say after that.
    patience: Duration,
    gone: &'static str,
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
            patience: Duration::ZERO,
            gone: GONE,
        })
    }

    /// The engine a service keeps running, there or not: each message waits for it through a restart.
    pub fn service(config: &Config) -> Self {
        Self {
            socket: config.control_socket(),
            limit: config.max_wait + PATIENCE,
            patience: COMING_UP,
            gone: SERVICE_GONE,
        }
    }

    async fn ask(&self, message: Value) -> Result<Handled, String> {
        let end = tokio::time::Instant::now() + self.patience;
        let reply = loop {
            let body = Some(message.clone());
            let reply = client::request(&self.socket, "POST", "/v1/mcp", body, self.limit)
                .await
                .map_err(|error| {
                    format!(
                        "The connection to switchboard was lost ({error:#}); whether the call took effect is not known."
                    )
                })?;
            // Nothing was sent when nothing listens, so asking again repeats nothing.
            match reply {
                Some(reply) => break reply,
                None if tokio::time::Instant::now() >= end => return Err(self.gone.into()),
                None => tokio::time::sleep(Duration::from_millis(200)).await,
            }
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn gives_up_on_a_silent_service_before_claude_code_gives_up_on_stdio() {
        let dir = tempfile::tempdir().unwrap();
        let running = Running {
            socket: dir.path().join("control.sock"),
            limit: PATIENCE,
            patience: COMING_UP,
            gone: SERVICE_GONE,
        };
        let began = tokio::time::Instant::now();
        let why = running.ask(Value::Null).await.err().unwrap();
        assert!(why.contains("systemctl --user status"), "{why}");
        let waited = began.elapsed();
        assert!(waited < Duration::from_secs(30), "{waited:?}");
    }
}
