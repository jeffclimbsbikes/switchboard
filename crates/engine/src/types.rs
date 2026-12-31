//! What crosses the engine's borders, as JSON. The names and shapes are the ones in `src/types.ts`; the
//! black-box suite, the web dashboard and the Mac app read them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionState {
    Starting,
    Working,
    Waiting,
    Idle,
    Parked,
    Failed,
    Closed,
}

impl SessionState {
    pub const ALL: [Self; 7] = [
        Self::Starting,
        Self::Working,
        Self::Waiting,
        Self::Idle,
        Self::Parked,
        Self::Failed,
        Self::Closed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Working => "working",
            Self::Waiting => "waiting",
            Self::Idle => "idle",
            Self::Parked => "parked",
            Self::Failed => "failed",
            Self::Closed => "closed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == text)
    }
}

impl std::fmt::Display for SessionState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: Option<String>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub question: String,
    pub header: Option<String>,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApprovalOption {
    pub id: String,
    pub label: String,
    pub kind: ApprovalKind,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum PendingRequest {
    Question {
        id: String,
        questions: Vec<Question>,
    },
    Approval {
        id: String,
        tool: String,
        summary: String,
        input: Option<Value>,
        options: Vec<ApprovalOption>,
    },
}

impl PendingRequest {
    pub fn id(&self) -> &str {
        match self {
            Self::Question { id, .. } | Self::Approval { id, .. } => id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Choice {
    One(String),
    Many(Vec<String>),
}

/// Answers are keyed by question text; multi-select questions take several labels.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum Answer {
    Question {
        answers: BTreeMap<String, Choice>,
        note: Option<String>,
    },
    Approval {
        option_id: String,
        message: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    Cancelled,
    MaxTokens,
    Refusal,
    Error,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionView {
    pub session: String,
    pub agent: String,
    pub workspace: String,
    pub title: String,
    pub state: SessionState,
    pub created_at: String,
    pub updated_at: String,
    /// Messages waiting for the session's next turn; present only when not zero.
    pub queued: Option<u32>,
    /// `Some(true)` when the machine the session runs on is not answering; the rest is the last state seen.
    pub unreachable: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Delivery {
    Sent,
    Queued,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SendResult {
    #[serde(flatten)]
    pub view: SessionView,
    pub delivery: Option<Delivery>,
    /// 1-based place in the session's queue, when queued.
    pub position: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Skipped {
    pub session: String,
    pub state: SessionState,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RefreshReport {
    pub refreshed: Vec<SessionView>,
    pub skipped: Vec<Skipped>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitResult {
    pub session: String,
    pub state: SessionState,
    pub cursor: u64,
    /// Condensed, speakable lines about what happened since the cursor, oldest first.
    pub activity: Vec<String>,
    pub pending: Option<PendingRequest>,
    /// Final assistant text of a turn that ended since the cursor.
    pub reply: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubagentStatus {
    Running,
    Completed,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentCounts {
    pub running: u32,
    pub total: u32,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentInfo {
    pub id: String,
    pub description: String,
    pub agent_type: Option<String>,
    pub model: Option<String>,
    pub status: SubagentStatus,
    pub started_at: String,
    pub ended_at: Option<String>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    #[serde(flatten)]
    pub view: SessionView,
    pub last_activity: Option<String>,
    pub pending: Option<PendingRequest>,
    pub subagents: Option<SubagentCounts>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchEntry {
    pub rating: f64,
    pub arena_rank: u32,
    pub arena_name: String,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalBench {
    pub accuracy: f64,
    pub board_rank: u32,
    pub name: String,
    pub agent: String,
    pub effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntelligenceBench {
    pub score: f64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedBench {
    pub tokens_per_second: f64,
    pub name: String,
}

#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelBench {
    pub coding: Option<BenchEntry>,
    pub reasoning: Option<BenchEntry>,
    pub terminal: Option<TerminalBench>,
    pub intelligence: Option<IntelligenceBench>,
    pub speed: Option<SpeedBench>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelRanks {
    pub coding: Option<u32>,
    pub terminal: Option<u32>,
    pub reasoning: Option<u32>,
    pub intelligence: Option<u32>,
    pub speed: Option<u32>,
    pub value: Option<u32>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    pub label: Option<String>,
    pub description: Option<String>,
    /// USD per million tokens, list price.
    pub input_price: Option<f64>,
    pub output_price: Option<f64>,
    pub price_source: Option<String>,
    pub priced_at: Option<String>,
    pub notes: Option<String>,
    pub bench: Option<ModelBench>,
    pub ranks: Option<ModelRanks>,
    pub value_score: Option<f64>,
    pub default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DriverKind {
    Claude,
    Acp,
    Fake,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentInfo {
    /// `claude`, or `mini/claude` for an agent on a machine below this one.
    pub id: String,
    pub driver: DriverKind,
    pub model: Option<String>,
    pub description: Option<String>,
    pub models: Option<Vec<ModelInfo>>,
    /// The machine it runs on; absent for this one.
    pub host: Option<String>,
    /// The workspace it starts in when none is named.
    pub workspace: Option<String>,
    pub unreachable: Option<bool>,
    pub default: bool,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub id: String,
    pub path: String,
    pub host: Option<String>,
    pub description: Option<String>,
    pub unreachable: Option<bool>,
    pub default: bool,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardAgent {
    /// `models` stays empty here; the catalog is beside it in the snapshot.
    #[serde(flatten)]
    pub info: AgentInfo,
    pub config_default: Option<String>,
    pub default_overridden: bool,
    pub live: u32,
    pub live_sessions: Vec<String>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusRow {
    pub name: String,
    pub title: String,
    pub agent: String,
    pub state: SessionState,
    pub since: String,
    pub host: Option<String>,
    pub pending: Option<PendingRequest>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardSession {
    pub name: String,
    pub agent: String,
    pub workspace: String,
    pub title: String,
    pub state: SessionState,
    pub created_at: String,
    pub updated_at: String,
    pub queued: Option<u32>,
    pub unreachable: Option<bool>,
    pub cwd: String,
    pub model: Option<String>,
    pub owner: Option<String>,
    pub live: bool,
    pub state_since: Option<String>,
    pub last_activity: Option<String>,
    pub activity: Vec<String>,
    pub pending: Option<PendingRequest>,
    pub subagents: SubagentCounts,
    pub running_subagents: Option<Vec<SubagentInfo>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlanStatus {
    Allowed,
    Warning,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlanSource {
    Session,
    Probe,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanWindow {
    pub window: String,
    pub label: String,
    pub utilization: Option<f64>,
    pub resets_at: Option<String>,
    pub status: PlanStatus,
    pub seen_at: String,
    pub source: PlanSource,
}

#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudePlan {
    pub subscription_type: Option<String>,
    pub windows: Vec<PlanWindow>,
    pub last_seen_at: Option<String>,
    pub source: Option<PlanSource>,
    pub probe: bool,
    pub unavailable: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageTotals {
    #[serde(flatten)]
    pub tokens: TokenUsage,
    pub cost_usd: f64,
    pub turns: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentUsage {
    pub agent: String,
    pub driver: DriverKind,
    pub today: UsageTotals,
    pub week: UsageTotals,
    pub total: UsageTotals,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionUsage {
    pub name: String,
    pub agent: String,
    pub title: String,
    pub today: UsageTotals,
    pub week: UsageTotals,
    pub total: UsageTotals,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OllamaDay {
    pub date: String,
    pub requests: u64,
}

#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OllamaUsage {
    pub plan: Option<String>,
    pub days: Vec<OllamaDay>,
    pub total_requests: Option<u64>,
    pub fetched_at: Option<String>,
    pub error: Option<String>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub claude: Option<ClaudePlan>,
    pub ollama: Option<OllamaUsage>,
    pub agents: Vec<AgentUsage>,
    pub sessions: Vec<SessionUsage>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BenchBoard {
    pub axis: Option<String>,
    pub axes: Vec<String>,
    pub label: String,
    pub url: String,
    pub published: Option<String>,
    pub fetched_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DashboardBenchmarks {
    pub boards: Vec<BenchBoard>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Viewer {
    pub email: Option<String>,
    pub restricted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardCounts {
    pub total: u32,
    pub live: u32,
    pub max_live: u32,
    /// Every state is present, also at zero.
    pub by_state: BTreeMap<SessionState, u32>,
    pub executing: u32,
    pub subagents_running: u32,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DashboardSnapshot {
    pub viewer: Viewer,
    pub agents: Vec<DashboardAgent>,
    pub catalog: BTreeMap<String, Vec<ModelInfo>>,
    pub benchmarks: Option<DashboardBenchmarks>,
    pub usage: UsageSnapshot,
    pub workspaces: Vec<WorkspaceInfo>,
    pub sessions: Vec<DashboardSession>,
    pub draining: Option<bool>,
    pub counts: DashboardCounts,
    pub archive: Option<DashboardArchive>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DashboardEvent {
    pub seq: u64,
    pub at: String,
    pub event: Value,
}

/// A queued message, truncated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueuedMessage {
    pub id: i64,
    pub at: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetail {
    pub session: DashboardSession,
    pub subagents: Vec<SubagentInfo>,
    pub queue: Vec<QueuedMessage>,
    pub events: Vec<DashboardEvent>,
    pub last_seq: u64,
    pub has_more: bool,
    pub truncated: bool,
}

#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryQuery {
    pub query: Option<String>,
    pub session: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryState {
    Live,
    Archived,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub id: String,
    pub session: String,
    pub agent: String,
    /// Not known of some old archived sessions; a program does not see those.
    pub workspace: Option<String>,
    pub title: String,
    pub created: String,
    pub updated: String,
    pub state: HistoryState,
    pub session_state: Option<SessionState>,
    #[serde(rename = "abstract")]
    pub summary_line: Option<String>,
    pub path: Option<String>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryResult {
    pub entries: Vec<HistoryEntry>,
    pub unreachable: Option<Vec<String>>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DashboardArchive {
    pub count: u32,
    pub recent: Vec<HistoryEntry>,
}

/// One file a caller hands over: `url` (downloaded here) or `data` (base64) with a `name`.
#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AttachmentInput {
    pub url: Option<String>,
    pub data: Option<String>,
    pub name: Option<String>,
    pub media_type: Option<String>,
}
