//! The config file after it was read and checked. `parse` turns TOML into this and nothing else does.
//! `switchboard.example.toml` explains the keys; `docs/engine.md` lists the old ones that are refused.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use crate::types::DriverKind;

#[derive(Debug, Clone)]
pub struct Config {
    pub listen: SocketAddr,
    pub public_url: Option<String>,
    /// The email of the person this switchboard belongs to, shown when it controls another machine.
    pub owner: Option<String>,
    pub state_dir: PathBuf,
    pub max_wait: Duration,
    pub idle_park_after: Duration,
    pub max_live_sessions: usize,
    /// In file order: the first is the default when none is flagged.
    pub agents: Vec<Agent>,
    pub workspaces: Vec<Workspace>,
    pub http_enabled: bool,
    pub auth: Auth,
    /// Requests from a front door on this computer.
    pub door: Option<DoorSocket>,
    pub link: LinkConfig,
    pub notify: Notify,
    pub usage: UsageConfig,
    /// The variable holding the Artificial Analysis key; `None` without that section.
    pub artificial_analysis_key_env: Option<String>,
    pub archive: Option<Archive>,
    pub machine_clients: BTreeMap<String, MachineClient>,
}

#[derive(Debug, Clone)]
pub struct Agent {
    /// No `/` in it: that separates a machine from its agent.
    pub id: String,
    pub model: Option<String>,
    pub workspace: Option<String>,
    pub models: Vec<Model>,
    pub description: Option<String>,
    pub default: bool,
    /// It and everything it starts run at a lower priority than the rest of the computer.
    pub background: bool,
    pub kind: AgentKind,
}

#[derive(Debug, Clone)]
pub enum AgentKind {
    Claude {
        executable: Option<String>,
        permission_mode: String,
        append_system_prompt: Option<String>,
    },
    Acp {
        command: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Fake,
}

impl Agent {
    pub fn driver(&self) -> DriverKind {
        match self.kind {
            AgentKind::Claude { .. } => DriverKind::Claude,
            AgentKind::Acp { .. } => DriverKind::Acp,
            AgentKind::Fake => DriverKind::Fake,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Model {
    pub id: String,
    pub label: Option<String>,
    pub description: Option<String>,
    pub input_price: Option<f64>,
    pub output_price: Option<f64>,
    pub price_ref: Option<String>,
    pub arena: Vec<String>,
    pub aa: Option<String>,
    pub tbench: Option<String>,
    pub notes: Option<String>,
    pub default: bool,
}

#[derive(Debug, Clone)]
pub struct Workspace {
    pub id: String,
    pub path: PathBuf,
    pub description: Option<String>,
    /// Exactly one is the default after parsing.
    pub default: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Auth {
    None,
    CloudflareAccess {
        team: String,
        aud: String,
        allow: Vec<String>,
    },
    /// Local development only: refused unless listening on loopback.
    Dev {
        email: String,
    },
}

#[derive(Debug, Clone)]
pub struct DoorSocket {
    pub socket: PathBuf,
    /// The account the front door runs as; nobody else but the engine's own account is let in.
    pub user: String,
}

#[derive(Debug, Clone)]
pub struct LinkConfig {
    /// This machine's name on its main switchboard; default: the host name without its domain.
    pub name: String,
    /// Where it listens for its main switchboard, once someone opened it. Default `0.0.0.0:8788`.
    pub listen: SocketAddr,
    /// Whether the config says so. If not, and another person's switchboard has that port, it takes a free one.
    pub listen_given: bool,
    /// What `control open` shows as its address; default: what leads to this machine on its network.
    pub address: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Notify {
    pub telegram: Option<Telegram>,
    pub ntfy_url: Option<String>,
    pub command: Option<Vec<String>>,
    pub nag_after: Duration,
}

#[derive(Debug, Clone)]
pub struct Telegram {
    pub token_env: String,
    pub chat: String,
}

#[derive(Debug, Clone, Default)]
pub struct UsageConfig {
    pub ollama_key_env: Option<String>,
    pub claude_probe: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct Archive {
    pub after: Duration,
    /// Default `<state_dir>/archive`.
    pub dir: PathBuf,
    pub summarizer_agent: String,
    pub summarizer_model: Option<String>,
    pub max_per_run: usize,
    pub delete_agent_transcripts: bool,
    pub agent_hint: bool,
}

#[derive(Debug, Clone)]
pub struct MachineClient {
    pub token_file: PathBuf,
    pub agents: Vec<String>,
    pub workspaces: Vec<String>,
}

impl Config {
    pub fn agent(&self, id: &str) -> Option<&Agent> {
        self.agents.iter().find(|a| a.id == id)
    }

    pub fn workspace(&self, id: &str) -> Option<&Workspace> {
        self.workspaces.iter().find(|w| w.id == id)
    }

    pub fn database(&self) -> PathBuf {
        self.state_dir.join("switchboard.db")
    }

    pub fn control_socket(&self) -> PathBuf {
        self.state_dir.join("control.sock")
    }
}

pub mod parse;
