//! Claude Code, driven in this process by the `claude-driver` crate. `docs/claude-driver.md`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use claude_driver::driver::{self, Handle};
use claude_driver::protocol::{Answer as ClaudeAnswer, Choice as ClaudeChoice, Start};
use claude_driver::usage::Usage;

use super::{AgentSession, Driver, DriverEvent, DriverResult, DriverStart};
use crate::types::{Answer, Choice, DriverKind};

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

pub struct ClaudeDriver {
    /// A name is looked up on `PATH`; default `claude`.
    pub executable: Option<String>,
    pub model: Option<String>,
    pub permission_mode: String,
    pub append_system_prompt: Option<String>,
    pub background: bool,
}

/// What an agent process gets: our environment and what configuration and the session add, without the mark
/// that says a service manager runs this engine.
fn environment(added: &BTreeMap<String, String>) -> BTreeMap<OsString, OsString> {
    let mut env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    env.extend(added.iter().map(|(k, v)| (k.into(), v.into())));
    env.remove(&OsString::from("SWITCHBOARD_SERVICE"));
    env
}

/// The plan windows of the account `executable` is signed in to. No prompt is sent.
pub async fn probe_usage(executable: Option<&str>) -> DriverResult<Usage> {
    let start = Start {
        executable: executable.unwrap_or("claude").to_owned(),
        cwd: std::env::temp_dir(),
        env: environment(&BTreeMap::new()),
        permission_mode: "default".to_owned(),
        ..Start::default()
    };
    claude_driver::usage::probe(&start, PROBE_TIMEOUT).await
}

#[async_trait]
impl Driver for ClaudeDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Claude
    }

    async fn start(&self, options: DriverStart) -> DriverResult<Arc<dyn AgentSession>> {
        let append: Vec<&str> = [&self.append_system_prompt, &options.append_system_prompt]
            .into_iter()
            .filter_map(|text| text.as_deref())
            .filter(|text| !text.is_empty())
            .collect();
        let start = Start {
            executable: self
                .executable
                .clone()
                .unwrap_or_else(|| "claude".to_owned()),
            cwd: PathBuf::from(&options.cwd),
            env: environment(&options.env),
            permission_mode: self.permission_mode.clone(),
            model: options.model.or_else(|| self.model.clone()),
            resume: options.resume,
            prior_cost_usd: options.prior_cost_usd,
            append_system_prompt: (!append.is_empty()).then(|| append.join("\n\n")),
            background: self.background,
        };
        let events = options.events;
        let handle = driver::start(start, move |event| {
            // The crate's events have the JSON shape of `DriverEvent`.
            match serde_json::to_value(event).and_then(serde_json::from_value::<DriverEvent>) {
                Ok(event) => {
                    let _ = events.send(event);
                }
                Err(err) => tracing::error!("unreadable event from the claude driver: {err}"),
            }
        });
        Ok(Arc::new(ClaudeSession {
            handle,
            closed: AtomicBool::new(false),
        }))
    }
}

struct ClaudeSession {
    handle: Handle,
    closed: AtomicBool,
}

fn answer_for_claude(answer: Answer) -> ClaudeAnswer {
    match answer {
        Answer::Approval { option_id, message } => ClaudeAnswer::Approval { option_id, message },
        Answer::Question { answers, .. } => ClaudeAnswer::Question {
            answers: answers
                .into_iter()
                .map(|(question, choice)| {
                    let choice = match choice {
                        Choice::One(label) => ClaudeChoice::One(label),
                        Choice::Many(labels) => ClaudeChoice::Many(labels),
                    };
                    (question, choice)
                })
                .collect(),
        },
    }
}

#[async_trait]
impl AgentSession for ClaudeSession {
    async fn prompt(&self, text: &str) -> DriverResult<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("session is closed".to_owned());
        }
        self.handle.prompt(text);
        Ok(())
    }

    async fn respond(&self, request_id: &str, answer: Answer) -> DriverResult<()> {
        self.handle
            .respond(request_id, answer_for_claude(answer))
            .await
    }

    async fn interrupt(&self) -> DriverResult<()> {
        self.handle.interrupt();
        Ok(())
    }

    async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.handle.close().await;
    }
}
