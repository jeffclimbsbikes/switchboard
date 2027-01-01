//! Where things are, without needing a config that works.

use std::path::{Path, PathBuf, absolute};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::config::parse::{default_state_dir, expand_home};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Paths {
    pub config: PathBuf,
    pub config_exists: bool,
    pub state_dir: PathBuf,
    pub socket: PathBuf,
}

fn state_dir_in(text: &str) -> Option<String> {
    match text.parse::<toml::Table>() {
        Ok(table) => table.get("state_dir")?.as_str().map(str::to_owned),
        // A typo elsewhere in the file must not hide a running engine from the app.
        Err(_) => {
            let line = Regex::new(r#"(?m)^\s*state_dir\s*=\s*(?:"(.*?)"|'(.*?)')"#).ok()?;
            let found = line.captures(text)?;
            Some(found.get(1).or_else(|| found.get(2))?.as_str().to_owned())
        }
    }
}

/// Reads only `state_dir`, so it answers for a config that is missing, not yet valid or not even TOML.
pub fn resolve(config: &Path) -> Paths {
    let config = absolute(config).unwrap_or_else(|_| config.to_owned());
    let config_exists = config.exists();
    let set = std::fs::read_to_string(&config)
        .ok()
        .and_then(|text| state_dir_in(&text));
    let state_dir = set.map_or_else(default_state_dir, |dir| expand_home(&dir));
    let state_dir = absolute(&state_dir).unwrap_or(state_dir);
    Paths {
        socket: state_dir.join("control.sock"),
        config,
        config_exists,
        state_dir,
    }
}
