//! The seams between the engine's parts. MCP, the dashboard, the control socket and the link to an upstream
//! switchboard all talk to a [`Core`]; the session manager is one, and the fleet (this machine plus the ones
//! below it) is another that wraps it.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::types::{
    AgentInfo, AttachmentInput, DashboardSession, DashboardSnapshot, HistoryQuery, HistoryResult,
    RefreshReport, SendResult, SessionDetail, SessionState, SessionSummary, SessionView, StatusRow,
    UsageSnapshot, WaitResult, WorkspaceInfo,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotFound,
    Busy,
    NoPendingRequest,
    BadAnswer,
    BadInput,
    Capacity,
    Forbidden,
    Closed,
    NameTaken,
    Unreachable,
    /// Something here broke, such as a full disk; nothing the caller did.
    Internal,
}

/// `message` is a sentence a person can be told.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
    /// The machine below that `message` is about, as it is called here; the message begins with it. One level up
    /// it is called something longer.
    pub at: Option<String>,
}

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            at: None,
        }
    }

    /// About a machine below; `rest` is what follows its name.
    pub fn about(code: ErrorCode, machine: &str, rest: impl std::fmt::Display) -> Self {
        Self {
            code,
            message: format!("{machine}{rest}"),
            at: Some(machine.to_owned()),
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Who is asking. The engine belongs to one person, so without `program` the caller is that person and may
/// use everything. `email` is only for showing and for the `owner` of sessions.
#[derive(Debug, Clone, Default)]
pub struct Caller {
    pub email: Option<String>,
    pub program: Option<Arc<Program>>,
}

/// A `[machine_clients]` entry: it sees the sessions it started itself, and only these agents and workspaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub name: String,
    pub agents: Vec<String>,
    pub workspaces: Vec<String>,
}

impl Program {
    /// Whether it is allowed sessions with this agent in this workspace.
    pub fn may_use(&self, agent: &str, workspace: &str) -> bool {
        self.agents.iter().any(|a| a == agent) && self.workspaces.iter().any(|w| w == workspace)
    }
}

impl Caller {
    pub fn owner() -> Self {
        Self::default()
    }

    pub fn restricted(&self) -> bool {
        self.program.is_some()
    }

    /// What goes in a new session's `owner`.
    pub fn owner_tag(&self) -> Option<String> {
        match &self.program {
            Some(p) => Some(format!("program:{}", p.name)),
            None => self.email.clone(),
        }
    }

    pub fn can_see(&self, owner: Option<&str>) -> bool {
        self.program.is_none() || owner == self.owner_tag().as_deref()
    }

    /// Whether a session is this caller's to use: its own, and for a program still on an agent and in a
    /// workspace it is allowed.
    pub fn may_use(&self, owner: Option<&str>, agent: &str, workspace: &str) -> bool {
        self.can_see(owner)
            && self
                .program
                .as_ref()
                .is_none_or(|p| p.may_use(agent, workspace))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartInput {
    pub prompt: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentInput>,
    pub agent: Option<String>,
    pub workspace: Option<String>,
    pub model: Option<String>,
    pub title: Option<String>,
    /// Fixed by an upstream switchboard; refused with `name_taken` when in use.
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SendOptions {
    /// Interrupt the current turn and deliver everything queued plus this message at once.
    pub now: bool,
    pub attachments: Vec<AttachmentInput>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct WaitOptions {
    /// Default: the start of the current turn.
    pub cursor: Option<u64>,
    pub max_wait_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopMode {
    Interrupt,
    Close,
    ClearQueue,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DetailOptions {
    pub since: Option<u64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttentionKind {
    Done,
    Waiting,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attention {
    pub kind: AttentionKind,
    pub text: String,
}

/// A session's row changed. `attention` marks done, waiting and failed.
#[serde_with::skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionChange {
    pub name: String,
    pub state: SessionState,
    pub updated_at: String,
    pub owner: Option<String>,
    pub attention: Option<Attention>,
}

/// Everything a front end can do.
#[async_trait]
pub trait Core: Send + Sync {
    fn agents(&self, caller: &Caller) -> Vec<AgentInfo>;
    fn workspaces(&self, caller: &Caller) -> Vec<WorkspaceInfo>;
    async fn start(&self, input: StartInput, caller: &Caller) -> Result<SessionView>;
    async fn send(
        &self,
        session: &str,
        message: &str,
        options: SendOptions,
        caller: &Caller,
    ) -> Result<SendResult>;
    async fn respond(
        &self,
        session: &str,
        request_id: &str,
        answer: &str,
        caller: &Caller,
    ) -> Result<SessionView>;
    async fn wait(
        &self,
        session: &str,
        options: WaitOptions,
        caller: &Caller,
    ) -> Result<WaitResult>;
    fn list(&self, state: Option<SessionState>, caller: &Caller) -> Vec<SessionSummary>;
    async fn stop(&self, session: &str, mode: StopMode, caller: &Caller) -> Result<SessionView>;
    async fn refresh(&self, session: &str, caller: &Caller) -> Result<SessionView>;
    async fn refresh_all(&self, caller: &Caller) -> Result<RefreshReport>;

    /// Whether `history` works here (`[archive]` is configured); the MCP tool is listed only then.
    fn has_history(&self) -> bool;
    async fn history(&self, query: HistoryQuery, caller: &Caller) -> Result<HistoryResult>;
    fn usage_hint(&self, caller: &Caller) -> Option<String>;

    fn snapshot(&self, caller: &Caller) -> DashboardSnapshot;
    async fn detail(
        &self,
        session: &str,
        options: DetailOptions,
        caller: &Caller,
    ) -> Result<SessionDetail>;
    /// Asks for fresh plan usage in the background.
    fn touch_usage(&self);
    async fn set_default_model(
        &self,
        agent: &str,
        model: Option<&str>,
        caller: &Caller,
    ) -> Result<AgentInfo>;

    /// Every open session, for the control socket's status.
    fn status_rows(&self) -> Vec<StatusRow>;
    /// Every session as the dashboard lists it, for an upstream switchboard.
    fn dashboard_sessions(&self) -> Vec<DashboardSession>;
    fn usage(&self) -> UsageSnapshot;
    fn draining(&self) -> bool;
    /// A receiver that lags has missed changes and should read everything again.
    fn changes(&self) -> broadcast::Receiver<SessionChange>;
}

/// Claude logins, for the dashboard's Log in button; the fleet implements it for the machines below too.
#[async_trait]
pub trait Accounts: Send + Sync {
    fn accounts(&self) -> Vec<Account>;
    async fn status(&self, account: &str) -> AccountResult<AccountInfo>;
    async fn start_login(&self, account: &str) -> AccountResult<LoginStart>;
    async fn submit_code(
        &self,
        account: &str,
        login_id: &str,
        code: &str,
    ) -> AccountResult<LoginOutcome>;
}

#[serde_with::skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    /// `<machine>/<id there>` for one on a machine below this one.
    pub id: String,
    pub executable: String,
    pub agents: Vec<String>,
    pub host: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    LoggedIn,
    Expiring,
    ExpiredRefreshable,
    LoggedOut,
    Unknown,
}

#[serde_with::skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountInfo {
    pub account: String,
    pub agents: Vec<String>,
    pub status: AccountStatus,
    pub expires_at: Option<String>,
    pub subscription_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginStart {
    pub login_id: String,
    pub url: String,
}

/// `{"ok": true, "info": …}` or `{"ok": false, "error": …}`.
#[serde_with::skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginOutcome {
    pub ok: bool,
    pub info: Option<AccountInfo>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountErrorCode {
    NotFound,
    BadInput,
    NoUrl,
    Expired,
    Unreachable,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct AccountError {
    pub code: AccountErrorCode,
    pub message: String,
}

pub type AccountResult<T> = std::result::Result<T, AccountError>;
