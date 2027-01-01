//! What a session is started with, and the answers to what claude asks.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use serde::Deserialize;

#[derive(Debug, Default)]
pub struct Start {
    /// A name is looked up on `env`'s `PATH`.
    pub executable: String,
    pub cwd: PathBuf,
    /// The whole environment of the process.
    pub env: BTreeMap<OsString, OsString>,
    pub permission_mode: String,
    pub model: Option<String>,
    pub resume: Option<String>,
    /// With `resume`: what that conversation has already cost.
    pub prior_cost_usd: Option<f64>,
    pub append_system_prompt: Option<String>,
    /// It and everything it starts give way to other work on the computer.
    pub background: bool,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Answer {
    Approval {
        #[serde(rename = "optionId")]
        option_id: String,
        message: Option<String>,
    },
    Question {
        answers: BTreeMap<String, Choice>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum Choice {
    One(String),
    Many(Vec<String>),
}

impl Choice {
    pub fn joined(&self) -> String {
        match self {
            Choice::One(label) => label.clone(),
            Choice::Many(labels) => labels.join(", "),
        }
    }
}
