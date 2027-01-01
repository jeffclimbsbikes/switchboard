//! Sessions and everything known about them. [`sessions::SessionManager`] is this machine's
//! [`Core`](crate::api::Core); what it needs from its neighbours is in the traits here.

pub mod accounts;
pub mod activity;
pub mod answers;
pub mod archive;
pub mod attachments;
pub mod catalog;
pub mod history;
pub mod leftovers;
pub mod names;
pub mod notifier;
pub mod pricing;
pub mod rankings;
pub mod sessions;
pub mod store;
pub mod terminal_bench;
pub mod usage;

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;

use crate::api::{Caller, Result};
use crate::config::{Agent, Config};
use crate::db::Db;
use crate::drivers::{DriverEvent, Drivers};
use crate::types::{
    AgentInfo, AttachmentInput, BenchBoard, DashboardArchive, HistoryQuery, HistoryResult,
    ModelInfo, UsageSnapshot,
};
use notifier::Notifier;
use store::SessionRow;

/// What [`sessions::SessionManager`] is made of. Starting and stopping the parts' own background work is up
/// to whoever makes them.
pub struct Deps {
    pub config: Arc<Config>,
    pub db: Db,
    pub drivers: Drivers,
    pub notifier: Arc<dyn Notifier>,
    pub files: Arc<dyn Files>,
    pub usage: Arc<dyn Usage>,
    pub catalog: Arc<dyn Catalog>,
    /// Only with `[archive]` configured.
    pub history: Option<Arc<dyn History>>,
}

/// Files a caller hands over (`attachments`).
#[async_trait]
pub trait Files: Send + Sync {
    /// Saves them under `inbox/` in `workspace` and returns the note for the agent that says where they
    /// are, starting with its own blank line. All of them are saved or none. Never called with none.
    async fn save(&self, workspace: &Path, files: &[AttachmentInput]) -> Result<String>;
}

/// Plan usage and what turns cost (`usage`). `note_rate_limit` and `record_turn` are called with the session
/// lock held: they must not call back into the session manager.
pub trait Usage: Send + Sync {
    /// `event` is a [`DriverEvent::RateLimit`].
    fn note_rate_limit(&self, event: &DriverEvent, at: &str);
    /// `event` is a [`DriverEvent::TurnEnd`].
    fn record_turn(&self, session: &str, agent: &str, at: &str, event: &DriverEvent);
    /// One line about plan usage, about these kinds of agents only.
    fn hint(&self, claude: bool, ollama: bool) -> Option<String>;
    /// Only about these agents and sessions.
    fn snapshot(&self, scope: UsageScope<'_>) -> UsageSnapshot;
    /// Asks for fresh numbers in the background when they are old.
    fn tick(&self);
}

pub struct UsageScope<'a> {
    pub agents: &'a [AgentInfo],
    pub sessions: &'a [SessionRow],
    pub claude: bool,
    pub ollama: bool,
}

/// The models of an agent (`catalog`, with live prices and rankings).
pub trait Catalog: Send + Sync {
    /// `chosen` is what the owner picked in the dashboard; it counts only while the agent still has it.
    fn default_model(&self, agent: &Agent, chosen: Option<&str>) -> Option<String>;
    fn models(&self, agent: &Agent, chosen: Option<&str>) -> Vec<ModelInfo>;
    /// The rankings in use, for the dashboard; empty when there are none.
    fn boards(&self) -> Vec<BenchBoard>;
}

/// Live and archived sessions (`history`).
#[async_trait]
pub trait History: Send + Sync {
    async fn find(&self, query: HistoryQuery, caller: &Caller) -> Result<HistoryResult>;
    fn archive_summary(&self, caller: &Caller) -> Option<DashboardArchive>;
}
