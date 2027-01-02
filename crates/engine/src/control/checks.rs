//! What is wrong with this computer's setup: for `check`, `GET /v1/checks` and `init`.

use std::path::{Path, PathBuf, absolute};
use std::process::Stdio;
use std::time::Duration;

use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::config::{Agent, AgentKind, Auth, Config};
use crate::files::{Kind, read_guarded};
use crate::net::find_on_path;
use crate::types::DriverKind;

const SIGN_IN_LIMIT: Duration = Duration::from_secs(8);
const OUTPUT_CAP: u64 = 32_768;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceState {
    Ok,
    Missing,
    Unreadable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiskAccess {
    Granted,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckedConfig {
    pub path: PathBuf,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckedAgent {
    pub id: String,
    pub driver: DriverKind,
    pub executable: Option<PathBuf>,
    pub signed_in: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckedWorkspace {
    pub id: String,
    pub path: PathBuf,
    pub state: WorkspaceState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Checks {
    pub config: CheckedConfig,
    pub agents: Vec<CheckedAgent>,
    pub workspaces: Vec<CheckedWorkspace>,
    pub full_disk_access: Option<DiskAccess>,
}

/// The command an agent is started with, as configured; `None` for one that runs none.
pub fn agent_command(agent: &Agent) -> Option<&str> {
    match &agent.kind {
        AgentKind::Claude { executable, .. } => Some(executable.as_deref().unwrap_or("claude")),
        AgentKind::Acp { command, .. } => command.first().map(String::as_str),
        AgentKind::Fake => None,
    }
}

/// Where this machine would find that command.
pub fn executable(agent: &Agent) -> Option<PathBuf> {
    let command = agent_command(agent)?;
    if command.contains('/') {
        return Path::new(command)
            .exists()
            .then(|| absolute(command).ok())
            .flatten();
    }
    find_on_path(command, &std::env::var_os("PATH").unwrap_or_default())
}

pub fn workspace_state(path: &Path) -> WorkspaceState {
    match std::fs::metadata(path) {
        Ok(found) if found.is_dir() => WorkspaceState::Ok,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => WorkspaceState::Unreadable,
        _ => WorkspaceState::Missing,
    }
}

/// Opens macOS's privacy database, which only Full Disk Access allows, and reads nothing from it.
fn full_disk_access() -> Option<DiskAccess> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let database =
        crate::config::parse::home_dir().join("Library/Application Support/com.apple.TCC/TCC.db");
    match std::fs::File::open(database) {
        Ok(_) => Some(DiskAccess::Granted),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Some(DiskAccess::Missing),
        Err(_) => None,
    }
}

/// What `claude auth status` says. Nothing but the two flags is read from it.
pub(crate) async fn signed_in(executable: &Path) -> Option<bool> {
    let ask = async {
        let mut child = Command::new(executable)
            .args(["auth", "status", "--json"])
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let mut out = Vec::new();
        child
            .stdout
            .take()?
            .take(OUTPUT_CAP)
            .read_to_end(&mut out)
            .await
            .ok()?;
        serde_json::from_slice::<serde_json::Value>(&out).ok()
    };
    let status = tokio::time::timeout(SIGN_IN_LIMIT, ask).await.ok()??;
    if status.get("loggedIn")?.as_bool() == Some(true) {
        return Some(true);
    }
    // Claude Code usually renews an expired login by itself, so that one is not a "no".
    let stored = status.get("storedClaudeAiLogin").and_then(|v| v.as_bool());
    (stored != Some(true)).then_some(false)
}

pub(crate) fn open_web_port(config: &Config) -> Option<String> {
    let open = config.http_enabled && !matches!(config.auth, Auth::CloudflareAccess { .. });
    open.then(|| {
        format!(
            "the web port {} is open without sign-in, so every account on this computer can use it; set up [auth], or enabled = false in [http]",
            config.listen
        )
    })
}

pub fn warnings(config: &Config) -> Vec<String> {
    let agents = config
        .agents
        .iter()
        .filter(|a| matches!(a.kind, AgentKind::Claude { .. }) && executable(a).is_none())
        .map(|a| {
            format!(
                "agent {}: Claude Code was not found ({}); install it or set `executable`",
                a.id,
                agent_command(a).unwrap_or("claude")
            )
        });
    open_web_port(config).into_iter().chain(agents).collect()
}

/// The files whose permissions would get them refused.
fn open_to_others(config: &Config, config_path: &Path) -> Vec<String> {
    let guarded = config
        .machine_clients
        .values()
        .map(|client| (client.token_file.as_path(), Kind::Token))
        .chain([(config_path, Kind::Config)]);
    guarded
        // A file that is not there yet gives nobody anything.
        .filter(|(path, _)| path.exists())
        .filter_map(|(path, kind)| read_guarded(path, kind, 0).err())
        .map(|e| format!("{e:#}"))
        .collect()
}

pub async fn run(config: &Config, config_path: &Path) -> Checks {
    let agents = config.agents.iter().map(|agent| async {
        let executable = executable(agent);
        let signed_in = match (&executable, agent.driver()) {
            (Some(path), DriverKind::Claude) => signed_in(path).await,
            _ => None,
        };
        CheckedAgent {
            id: agent.id.clone(),
            driver: agent.driver(),
            executable,
            signed_in,
        }
    });
    Checks {
        config: CheckedConfig {
            path: config_path.to_owned(),
            warnings: [warnings(config), open_to_others(config, config_path)].concat(),
        },
        agents: join_all(agents).await,
        workspaces: config
            .workspaces
            .iter()
            .map(|w| CheckedWorkspace {
                id: w.id.clone(),
                path: w.path.clone(),
                state: workspace_state(&w.path),
            })
            .collect(),
        full_disk_access: full_disk_access(),
    }
}
