//! What the engine sends on stdin.

use std::collections::BTreeMap;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    Start(Box<Start>),
    Prompt {
        text: String,
    },
    Respond {
        #[serde(rename = "requestId")]
        request_id: String,
        answer: Answer,
    },
    Interrupt,
    Close,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Start {
    pub executable: String,
    pub cwd: String,
    /// The whole environment of the process.
    pub env: BTreeMap<String, String>,
    /// The part of `env` that configuration set, which `runAs` and `ssh` must forward.
    #[serde(default)]
    pub explicit_env: BTreeMap<String, String>,
    pub permission_mode: String,
    pub model: Option<String>,
    pub resume: Option<String>,
    pub prior_cost_usd: Option<f64>,
    pub append_system_prompt: Option<String>,
    pub run_as: Option<RunAs>,
    pub ssh: Option<Ssh>,
    /// For `usage` only.
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunAs {
    pub user: String,
    pub sudo_path: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ssh {
    pub host: String,
    pub ssh_path: Option<String>,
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

pub fn parse_command(line: &[u8]) -> Result<Command, String> {
    serde_json::from_slice(line).map_err(|err| err.to_string())
}
