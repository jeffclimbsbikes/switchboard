//! MCP over stdin and stdout, one JSON message a line, for `switchboard stdio`.

use std::collections::HashSet;
use std::io;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::{Handled, Mcp, error_message};
use crate::api::Caller;

const MAX_LINE: usize = 12 * 1024 * 1024;
const MAX_IN_FLIGHT: usize = 64;

/// Whoever answers the messages: this process, or the engine that is already running.
#[async_trait]
pub trait Answer: Send + Sync {
    async fn answer(&self, message: Value) -> Handled;
}

/// This process's own engine, acting for `caller`.
pub struct Local {
    pub mcp: Mcp,
    pub caller: Caller,
}

#[async_trait]
impl Answer for Local {
    async fn answer(&self, message: Value) -> Handled {
        self.mcp.handle(message, &self.caller).await
    }
}

enum Line {
    Message(Vec<u8>),
    TooLong,
}

/// Cancel safe: a partial line stays in `held`.
async fn next_line(
    input: &mut (impl AsyncBufRead + Unpin),
    held: &mut Vec<u8>,
    overflow: &mut bool,
) -> io::Result<Option<Line>> {
    loop {
        let chunk = input.fill_buf().await?;
        if chunk.is_empty() {
            return Ok(None);
        }
        let end = chunk.iter().position(|b| *b == b'\n');
        let take = end.unwrap_or(chunk.len());
        if held.len() + take > MAX_LINE {
            *overflow = true;
            held.clear();
        }
        if !*overflow {
            held.extend_from_slice(&chunk[..take]);
        }
        input.consume(take + usize::from(end.is_some()));
        if end.is_some() {
            return Ok(Some(if std::mem::take(overflow) {
                Line::TooLong
            } else {
                Line::Message(std::mem::take(held))
            }));
        }
    }
}

async fn write(output: &mut (impl AsyncWrite + Unpin), message: &Value) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    output.write_all(&line).await?;
    output.flush().await
}

/// Serves until `input` ends, then finishes the calls still running.
pub async fn stdio(
    server: Arc<dyn Answer>,
    mut input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let (replies, mut outbox) = mpsc::channel::<(Option<String>, Value)>(MAX_IN_FLIGHT);
    let mut running = JoinSet::new();
    // A cancelled call still runs to its end; only its answer is dropped.
    let mut waiting: HashSet<String> = HashSet::new();
    let mut held = Vec::new();
    let mut overflow = false;
    let mut open = true;
    while open || !running.is_empty() || !outbox.is_empty() {
        tokio::select! {
            line = next_line(&mut input, &mut held, &mut overflow), if open && running.len() < MAX_IN_FLIGHT => {
                let line = match line? {
                    Some(Line::Message(line)) => line,
                    Some(Line::TooLong) => {
                        write(&mut output, &error_message(Value::Null, -32700, "Parse error: message too large")).await?;
                        continue;
                    }
                    None => {
                        open = false;
                        continue;
                    }
                };
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                let Ok(message) = serde_json::from_slice::<Value>(&line) else {
                    write(&mut output, &error_message(Value::Null, -32700, "Parse error: Invalid JSON")).await?;
                    continue;
                };
                if message["method"] == "notifications/cancelled" {
                    waiting.remove(&message["params"]["requestId"].to_string());
                    continue;
                }
                let id = message.get("id").map(Value::to_string);
                waiting.extend(id.clone());
                let (server, replies) = (server.clone(), replies.clone());
                running.spawn(async move {
                    match server.answer(message).await {
                        Handled::Reply(reply) | Handled::Invalid(reply) => {
                            let _ = replies.send((id, reply)).await;
                        }
                        Handled::Nothing => {}
                    }
                });
            }
            Some((id, reply)) = outbox.recv() => {
                if id.is_none_or(|id| waiting.remove(&id)) {
                    write(&mut output, &reply).await?;
                }
            }
            Some(_) = running.join_next(), if !running.is_empty() => {}
        }
    }
    Ok(())
}
