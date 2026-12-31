use std::io::Write;

use serde::Serialize;
use serde_json::Value;

/// The `DriverEvent` union of `src/drivers/driver.ts`, plus the ones only this driver's pipe carries.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Event {
    Process {
        pid: u32,
    },
    Session {
        agent_session_id: String,
    },
    Text {
        text: String,
    },
    Tool {
        id: String,
        title: String,
        status: ToolStatus,
    },
    Subagent {
        id: String,
        status: SubagentStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        agent_type: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    Request {
        request: Box<PendingRequest>,
    },
    TurnEnd {
        stop_reason: StopReason,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tokens: Option<TokenUsage>,
    },
    RateLimit {
        provider: Provider,
        window: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        utilization: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        resets_at: Option<String>,
        status: PlanStatus,
    },
    Accepted {
        request_id: String,
    },
    Refused {
        command: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        message: String,
    },
    Error {
        message: String,
        fatal: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Claude,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    Running,
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    Cancelled,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Allowed,
    Warning,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PendingRequest {
    Approval {
        id: String,
        tool: String,
        summary: String,
        input: Value,
        options: &'static [ApprovalOption],
    },
    Question {
        id: String,
        questions: Vec<Question>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ApprovalOption {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: &'static str,
}

pub const APPROVAL_OPTIONS: [ApprovalOption; 3] = [
    ApprovalOption {
        id: "allow",
        label: "Allow once",
        kind: "allow_once",
    },
    ApprovalOption {
        id: "always",
        label: "Always allow",
        kind: "allow_always",
    },
    ApprovalOption {
        id: "reject",
        label: "Reject",
        kind: "reject_once",
    },
];

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub question: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

pub fn write_line(out: &mut impl Write, value: &impl Serialize) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    out.write_all(&line)?;
    out.flush()
}

/// `eprintln!` panics when stderr is gone, which is exactly when the engine has died.
pub fn log(message: &str) {
    let _ = writeln!(std::io::stderr(), "switchboard-claude: {message}");
}
