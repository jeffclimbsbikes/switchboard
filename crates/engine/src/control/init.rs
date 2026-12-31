//! Writes the first config; the only thing that ever writes one.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf, absolute};

use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use super::checks::{WorkspaceState, workspace_state};
use crate::net::find_on_path;
use crate::types::DriverKind;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FoundAgent {
    pub id: String,
    pub driver: DriverKind,
    pub executable: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddedWorkspace {
    pub id: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Initialized {
    pub config: PathBuf,
    pub agents: Vec<FoundAgent>,
    pub workspaces: Vec<AddedWorkspace>,
    #[serde(skip)]
    pub content: String,
}

const AGENTS: [(&str, DriverKind); 2] = [
    ("claude", DriverKind::Claude),
    ("opencode", DriverKind::Acp),
];

pub(crate) fn workspace_ids(dirs: &[PathBuf]) -> Vec<AddedWorkspace> {
    let mut taken = BTreeSet::new();
    dirs.iter()
        .map(|path| {
            let base: String = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("-");
            let base = match base.trim_matches('-') {
                "" => "workspace",
                name => name,
            };
            let mut id = base.to_owned();
            let mut n = 2;
            while !taken.insert(id.clone()) {
                id = format!("{base}-{n}");
                n += 1;
            }
            AddedWorkspace {
                id,
                path: path.clone(),
            }
        })
        .collect()
}

/// `..` and `.` taken out by name, as a person reads the path.
fn normalized(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in absolute(path)
        .unwrap_or_else(|_| path.to_owned())
        .components()
    {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            part => out.push(part),
        }
    }
    out
}

fn text(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("Nothing was written: {} is not UTF-8.", path.display()))
}

/// `search` is the `PATH` to look for agents on. The error is one sentence for a person.
pub fn write(
    config: &Path,
    dirs: &[PathBuf],
    owner: Option<&str>,
    search: &OsStr,
) -> Result<Initialized, String> {
    let config = normalized(config);
    if dirs.is_empty() {
        return Err("Name at least one folder with --workspace <dir>.".into());
    }
    if let Some(owner) = owner
        && !crate::config::parse::is_email(owner)
    {
        return Err(format!(
            "Nothing was written: {owner:?} is not an email address."
        ));
    }
    let mut folders: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        let dir = normalized(dir);
        if !folders.contains(&dir) {
            folders.push(dir);
        }
    }
    let workspaces = workspace_ids(&folders);
    if let Some(w) = workspaces
        .iter()
        .find(|w| workspace_state(&w.path) == WorkspaceState::Missing)
    {
        return Err(format!(
            "Nothing was written: {} is not a folder.",
            w.path.display()
        ));
    }
    let agents: Vec<FoundAgent> = AGENTS
        .iter()
        .filter_map(|&(name, driver)| {
            Some(FoundAgent {
                id: name.into(),
                driver,
                executable: find_on_path(name, search)?,
            })
        })
        .collect();
    if agents.is_empty() {
        let places = search.to_string_lossy().replace(':', ", ");
        return Err(format!(
            "Nothing was written: found neither Claude Code (claude) nor OpenCode (opencode) in {places}."
        ));
    }

    let mut settings = Table::new();
    settings.insert("listen".into(), "127.0.0.1:8787".into());
    if let Some(owner) = owner {
        settings.insert("owner".into(), owner.into());
    }
    let mut agent_tables = Table::new();
    for a in &agents {
        let executable = text(&a.executable)?;
        let mut t = Table::new();
        if a.driver == DriverKind::Claude {
            t.insert("driver".into(), "claude".into());
            t.insert("executable".into(), executable.into());
        } else {
            t.insert("driver".into(), "acp".into());
            t.insert(
                "command".into(),
                Value::Array(vec![executable.into(), "acp".into()]),
            );
        }
        agent_tables.insert(a.id.clone(), t.into());
    }
    // Without a sign-in, every account on this computer could use a web listener.
    let mut http = Table::new();
    http.insert("enabled".into(), false.into());
    settings.insert("http".into(), http.into());
    settings.insert("agents".into(), agent_tables.into());
    let mut folder_table = Table::new();
    for w in &workspaces {
        folder_table.insert(w.id.clone(), text(&w.path)?.into());
    }
    settings.insert("workspaces".into(), folder_table.into());
    let content = toml::to_string(&settings).map_err(|e| format!("Nothing was written: {e}."))?;
    crate::config::parse::parse(&content).map_err(|e| format!("Nothing was written: {e}"))?;

    let failed = |e: std::io::Error| format!("Could not write {}: {e}.", config.display());
    if let Some(dir) = config.parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&config)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                format!(
                    "{} already exists, and init only writes the first config.",
                    config.display()
                )
            } else {
                failed(e)
            }
        })?;
    file.write_all(content.as_bytes()).map_err(failed)?;
    Ok(Initialized {
        config,
        agents,
        workspaces,
        content,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_config_opens_no_web_listener() {
        let dir = tempfile::tempdir().unwrap();
        crate::testing::script(dir.path(), "claude", "");
        let config = dir.path().join("config.toml");
        let search = dir.path().as_os_str();
        let made = write(&config, &[dir.path().to_owned()], None, search).unwrap();
        let read = crate::config::parse::parse(&made.content).unwrap();
        assert!(!read.http_enabled, "{}", made.content);
    }
}
