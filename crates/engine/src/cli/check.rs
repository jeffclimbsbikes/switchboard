use std::fmt::Write;

use crate::config::{Auth, Config};
use crate::control::checks::{
    WorkspaceState, agent_command, executable, warnings, workspace_state,
};
use crate::control::status::printable;

/// The lines `check` prints, and whether everything the config names is there.
pub fn report(config: &Config) -> (String, bool) {
    let mut ok = true;
    let mut lines: Vec<String> = warnings(config)
        .into_iter()
        .map(|w| format!("warning: {w}"))
        .collect();
    for agent in &config.agents {
        let driver = serde_json::to_value(agent.driver()).unwrap_or_default();
        let driver = driver.as_str().unwrap_or_default();
        let Some(command) = agent_command(agent) else {
            lines.push(format!("agent {}: {driver}", agent.id));
            continue;
        };
        let found = executable(agent).is_some();
        ok &= found;
        let mark = if found { "✓" } else { "✗ not found" };
        lines.push(format!("agent {}: {driver} → {command} {mark}", agent.id));
    }
    for w in &config.workspaces {
        let state = workspace_state(&w.path);
        ok &= state != WorkspaceState::Missing;
        let mark = match state {
            WorkspaceState::Ok => "✓",
            WorkspaceState::Missing => "✗ missing",
            WorkspaceState::Unreadable => "? not readable by this user",
        };
        lines.push(format!("workspace {}: {} {mark}", w.id, w.path.display()));
    }
    if let Some(archive) = &config.archive {
        lines.push(format!(
            "archive: after {}d → {} (summarizer {})",
            (archive.after.as_secs() + 43_200) / 86_400,
            archive.dir.display(),
            archive.summarizer_agent
        ));
    }
    let login = match config.auth {
        Auth::None => "none",
        Auth::CloudflareAccess { .. } => "cloudflare-access",
        Auth::Dev { .. } => "dev",
    };
    let mut auth = format!("auth: {login} · listen {}", config.listen);
    if let Some(url) = &config.public_url {
        let _ = write!(auth, " · {url}");
    }
    lines.push(auth);
    let text: Vec<String> = lines.iter().map(|l| printable(l)).collect();
    (text.join("\n"), ok)
}

pub fn run(config: &Config) -> anyhow::Result<u8> {
    let (text, ok) = report(config);
    println!("{text}");
    Ok(u8::from(!ok))
}
