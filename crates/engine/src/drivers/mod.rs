//! One driver per kind of agent. A driver turns its agent's own protocol into [`DriverEvent`]s.

pub mod acp;
pub mod claude;
pub mod fake;
pub mod opencode;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use tokio::sync::mpsc;

use crate::config::{AgentKind, Config};
use crate::types::{
    Answer, DriverKind, PendingRequest, PlanStatus, StopReason, SubagentStatus, TokenUsage,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolStatus {
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanEntry {
    pub content: String,
    /// `pending`, `in_progress` or `completed`.
    pub status: String,
}

/// Everything a driver reports about one live session, in order. All but `Process` are stored as JSON in
/// the event log in this shape.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum DriverEvent {
    /// An agent process was started.
    Process {
        pid: u32,
    },
    /// The agent's own conversation id, for resuming.
    Session {
        agent_session_id: String,
    },
    /// A complete piece of assistant text.
    Text {
        text: String,
    },
    Tool {
        id: String,
        title: String,
        status: ToolStatus,
    },
    Plan {
        entries: Vec<PlanEntry>,
    },
    /// `running` starts or refreshes one, any other status ends it. Never in the transcript.
    Subagent {
        id: String,
        status: SubagentStatus,
        description: Option<String>,
        agent_type: Option<String>,
        model: Option<String>,
    },
    /// The agent is blocked until `respond`.
    Request {
        request: PendingRequest,
    },
    TurnEnd {
        stop_reason: StopReason,
        result: Option<String>,
        cost_usd: Option<f64>,
        tokens: Option<TokenUsage>,
    },
    RateLimit {
        /// Always `claude`.
        provider: String,
        window: String,
        utilization: Option<f64>,
        resets_at: Option<String>,
        status: PlanStatus,
    },
    /// `fatal`: the process is gone; the conversation goes on only through a new `start` with `resume`.
    Error {
        message: String,
        fatal: bool,
    },
}

pub struct DriverStart {
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// Continue this conversation.
    pub resume: Option<String>,
    /// With `resume`: what that conversation cost so far, so a turn's cost is only its own.
    pub prior_cost_usd: Option<f64>,
    pub append_system_prompt: Option<String>,
    /// Added to the agent's environment.
    pub env: BTreeMap<String, String>,
    pub events: mpsc::UnboundedSender<DriverEvent>,
}

/// Errors are sentences for the log and the session's notes.
pub type DriverResult<T> = std::result::Result<T, String>;

#[async_trait]
pub trait AgentSession: Send + Sync {
    /// Resolves once the agent accepted it; progress arrives as events.
    async fn prompt(&self, text: &str) -> DriverResult<()>;
    async fn respond(&self, request_id: &str, answer: Answer) -> DriverResult<()>;
    /// Stops the turn; a `TurnEnd` with `Cancelled` follows.
    async fn interrupt(&self) -> DriverResult<()>;
    /// Ends the process and returns once it is gone. The conversation stays resumable.
    async fn close(&self);
}

#[async_trait]
pub trait Driver: Send + Sync {
    fn kind(&self) -> DriverKind;
    async fn start(&self, options: DriverStart) -> DriverResult<Arc<dyn AgentSession>>;
}

/// One driver per configured agent, by agent id.
pub type Drivers = BTreeMap<String, Arc<dyn Driver>>;

/// The drivers of the configured agents.
pub fn create_drivers(config: &Config) -> Drivers {
    let mut drivers = Drivers::new();
    for agent in &config.agents {
        let driver: Arc<dyn Driver> = match &agent.kind {
            AgentKind::Claude {
                executable,
                permission_mode,
                append_system_prompt,
            } => Arc::new(claude::ClaudeDriver {
                executable: executable.clone(),
                model: agent.model.clone(),
                permission_mode: permission_mode.clone(),
                append_system_prompt: append_system_prompt.clone(),
                background: agent.background,
            }),
            AgentKind::Acp { command, env } => {
                let mut driver =
                    acp::AcpDriver::new(command.clone(), env.clone(), agent.model.clone());
                driver.background = agent.background;
                Arc::new(driver)
            }
            AgentKind::Fake => Arc::new(fake::FakeDriver::default()),
        };
        drivers.insert(agent.id.clone(), driver);
    }
    drivers
}
