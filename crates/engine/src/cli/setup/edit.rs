//! Changing the config without losing what a person wrote in it, and putting it in place in one step.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use toml_edit::{Array, DocumentMut, Item, Table, TableLike, value};

use super::Tool;
use crate::config::parse::parse;
use crate::control::init::workspace_ids;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAgent {
    pub tool: Tool,
    pub executable: PathBuf,
}

/// Everything setup may change. What is not named here stays as it is, comments included.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub add_folders: Vec<PathBuf>,
    pub remove_folders: Vec<String>,
    pub add_agents: Vec<NewAgent>,
    pub remove_agents: Vec<String>,
    /// `Some(None)` takes the owner out.
    pub owner: Option<Option<String>>,
    pub listen: Option<String>,
    pub link_listen: Option<String>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

fn table<'a>(doc: &'a mut DocumentMut, key: &str) -> Result<&'a mut dyn TableLike, String> {
    let item = doc.entry(key).or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    item.as_table_like_mut()
        .ok_or_else(|| format!("`{key}` in the config is not a table"))
}

fn utf8(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| format!("{} is not UTF-8", path.display()))
}

/// The config after `changes`, checked the way the engine will read it. `None` starts a new one.
pub fn edit(existing: Option<&str>, changes: &Changes) -> Result<String, String> {
    let mut doc: DocumentMut = existing
        .unwrap_or_default()
        .parse()
        .map_err(|e| format!("the config is not valid TOML: {e}"))?;
    if let Some(listen) = &changes.listen {
        doc["listen"] = value(listen);
    }
    match &changes.owner {
        Some(Some(owner)) => {
            // Keeps a comment written beside it.
            let decor = doc
                .get("owner")
                .and_then(Item::as_value)
                .map(|v| v.decor().clone());
            doc["owner"] = value(owner);
            if let (Some(decor), Some(new)) = (decor, doc["owner"].as_value_mut()) {
                *new.decor_mut() = decor;
            }
        }
        Some(None) => {
            doc.remove("owner");
        }
        None => {}
    }
    // A first config: no sign-in is set up, so nothing is served over HTTP.
    if existing.is_none() {
        table(&mut doc, "http")?.insert("enabled", value(false));
        if let Some(http) = doc.get_mut("http").and_then(Item::as_table_mut) {
            http.set_implicit(false);
        }
    }
    if !changes.add_agents.is_empty() || !changes.remove_agents.is_empty() {
        let agents = table(&mut doc, "agents")?;
        for id in &changes.remove_agents {
            agents.remove(id);
        }
        for agent in &changes.add_agents {
            let mut id = agent.tool.id().to_owned();
            let mut n = 2;
            while agents.contains_key(&id) {
                id = format!("{}-{n}", agent.tool.id());
                n += 1;
            }
            let executable = utf8(&agent.executable)?;
            let mut entry = Table::new();
            match agent.tool {
                Tool::Claude => {
                    entry["driver"] = value("claude");
                    entry["executable"] = value(executable);
                }
                Tool::OpenCode => {
                    entry["driver"] = value("acp");
                    entry["command"] = value(Array::from_iter([executable, "acp"]));
                }
            }
            agents.insert(&id, Item::Table(entry));
        }
    }
    if !changes.add_folders.is_empty() || !changes.remove_folders.is_empty() {
        let workspaces = table(&mut doc, "workspaces")?;
        for id in &changes.remove_folders {
            workspaces.remove(id);
        }
        for folder in &changes.add_folders {
            let base = workspace_ids(std::slice::from_ref(folder))
                .pop()
                .map_or_else(|| "workspace".into(), |w| w.id);
            let mut id = base.clone();
            let mut n = 2;
            while workspaces.contains_key(&id) {
                id = format!("{base}-{n}");
                n += 1;
            }
            workspaces.insert(&id, value(utf8(folder)?));
        }
        if let Some(table) = doc.get_mut("workspaces").and_then(Item::as_table_mut) {
            table.set_implicit(false);
        }
    }
    if let Some(listen) = &changes.link_listen {
        table(&mut doc, "link")?.insert("listen", value(listen));
        if let Some(link) = doc.get_mut("link").and_then(Item::as_table_mut) {
            link.set_implicit(false);
        }
    }
    let text = doc.to_string();
    parse(&text).map_err(|e| e.to_string())?;
    Ok(text)
}

/// Writes `text` over the config at `path`, which must still say `before`. A config that was there is kept
/// as `<name>.bak`, or `.bak2` and so on when that is taken, and the path is returned. A link to the file stays a link.
pub fn replace(path: &Path, before: Option<&str>, text: &str) -> Result<Option<PathBuf>, String> {
    let failed = |e: std::io::Error| format!("could not write {}: {e}", path.display());
    let target = match std::fs::canonicalize(path) {
        Ok(real) => real,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => path.to_owned(),
        Err(e) => return Err(failed(e)),
    };
    let now = match std::fs::read_to_string(&target) {
        Ok(now) => Some(now),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(failed(e)),
    };
    if now.as_deref() != before {
        return Err(format!(
            "{} changed while setup was running; nothing was written",
            path.display()
        ));
    }
    let dir = target.parent().ok_or("the config has no folder")?;
    std::fs::create_dir_all(dir).map_err(failed)?;
    let mode = std::fs::metadata(&target).map_or(0o600, |m| m.permissions().mode() & 0o777);
    let beside = |suffix: &str| {
        let mut name = target.clone().into_os_string();
        name.push(suffix);
        PathBuf::from(name)
    };
    let backup = match before {
        Some(before) => {
            let names =
                std::iter::once(".bak".to_owned()).chain((2..1000).map(|n| format!(".bak{n}")));
            let is_free = |path: &PathBuf| match std::fs::read(path) {
                Ok(kept) => kept == before.as_bytes(),
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            };
            let backup = names.map(|n| beside(&n)).find(is_free);
            let backup = backup.ok_or("there is no name left for a copy of the config")?;
            put(&backup, before, mode).map_err(failed)?;
            Some(backup)
        }
        None => None,
    };
    put(&target, text, mode).map_err(failed)?;
    Ok(backup)
}

/// The file at `path` is either the old one or all of `text`, never part of it.
pub fn put(path: &Path, text: &str, mode: u32) -> std::io::Result<()> {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    let temporary = PathBuf::from(name);
    let written = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    const WRITTEN: &str = "# my switchboard\nlisten = \"127.0.0.1:8787\"\nowner = \"alex@example.com\" # me\n\n[agents.claude]\ndriver = \"claude\"\nexecutable = \"/bin/claude\" # pinned\n\n[workspaces]\n# the main one\napp = \"/srv/app\"\nold = \"/srv/old\"\n";

    #[test]
    fn a_new_config_reads_back_as_what_was_chosen() {
        let changes = Changes {
            add_folders: vec!["/srv/app".into(), "/tmp/app".into()],
            add_agents: vec![
                NewAgent {
                    tool: Tool::Claude,
                    executable: "/bin/claude".into(),
                },
                NewAgent {
                    tool: Tool::OpenCode,
                    executable: "/bin/opencode".into(),
                },
            ],
            owner: Some(Some("alex@example.com".into())),
            listen: Some("127.0.0.1:8790".into()),
            link_listen: Some("0.0.0.0:8791".into()),
            ..Default::default()
        };
        let config = parse(&edit(None, &changes).unwrap()).unwrap();
        assert_eq!(config.owner.as_deref(), Some("alex@example.com"));
        assert_eq!(config.listen.port(), 8790);
        assert!(!config.http_enabled);
        assert_eq!(config.link.listen.port(), 8791);
        let folders: Vec<_> = config.workspaces.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(folders, ["app", "app-2"]);
        let agents: Vec<_> = config.agents.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(agents, ["claude", "opencode"]);
    }

    #[test]
    fn changes_only_what_is_named_and_keeps_the_comments() {
        let changes = Changes {
            add_folders: vec!["/srv/app".into()],
            remove_folders: vec!["old".into()],
            owner: Some(Some("sam@example.com".into())),
            ..Default::default()
        };
        let text = edit(Some(WRITTEN), &changes).unwrap();
        for kept in ["# my switchboard", "# me", "# pinned", "# the main one"] {
            assert!(text.contains(kept), "{kept} in {text}");
        }
        assert!(text.contains("owner = \"sam@example.com\" # me"), "{text}");
        assert!(text.contains("app-2 = \"/srv/app\""), "{text}");
        assert!(!text.contains("old"), "{text}");
        assert_eq!(edit(Some(WRITTEN), &Changes::default()).unwrap(), WRITTEN);
    }

    #[test]
    fn a_change_that_would_not_load_is_refused() {
        let changes = Changes {
            remove_folders: vec!["app".into(), "old".into()],
            ..Default::default()
        };
        let refused = edit(Some(WRITTEN), &changes).unwrap_err();
        assert!(refused.contains("at least one workspace"), "{refused}");
    }

    #[test]
    fn replaces_in_one_step_keeping_a_backup_a_link_and_the_mode() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("dotfiles.toml");
        let path = dir.path().join("config.toml");
        std::fs::write(&real, "old").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();

        assert!(replace(&path, Some("something else"), "new").is_err());
        let backup = replace(&path, Some("old"), "new").unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
        assert!(path.symlink_metadata().unwrap().is_symlink());
        let mode = real.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);

        // The next copy does not take the place of the first, which may be the one written by hand.
        let second = replace(&path, Some("new"), "newer").unwrap().unwrap();
        assert!(second.ends_with("dotfiles.toml.bak2"), "{second:?}");
        assert_eq!(std::fs::read_to_string(second).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "old");

        let fresh = dir.path().join("new/config.toml");
        assert_eq!(replace(&fresh, None, "x").unwrap(), None);
        assert!(replace(&fresh, None, "y").is_err());
    }
}
