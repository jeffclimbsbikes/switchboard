//! What the driver tests share: the repo's fake agents (Node scripts, so `node` on `PATH` and `npm ci`),
//! and a recorder of a session's events.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use switchboard::drivers::acp::AcpDriver;
use switchboard::drivers::claude::ClaudeDriver;
use switchboard::drivers::{AgentSession, Driver, DriverEvent, DriverStart};
use switchboard::types::{PendingRequest, SubagentStatus};
use tempfile::TempDir;
use tokio::sync::mpsc;

pub const WAIT: Duration = Duration::from_secs(20);

pub fn fixture(name: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../test/fixtures");
    root.join(name).to_string_lossy().into_owned()
}

pub fn claude(executable: String) -> ClaudeDriver {
    ClaudeDriver {
        executable: Some(executable),
        model: None,
        permission_mode: "default".to_owned(),
        append_system_prompt: None,
    }
}

pub fn acp(env: BTreeMap<String, String>) -> AcpDriver {
    AcpDriver::new(
        vec!["node".to_owned(), fixture("fake-acp-agent.mjs")],
        env,
        None,
    )
}

pub fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

pub struct Rig {
    pub driver: Arc<dyn Driver>,
    pub dir: TempDir,
    pub env: BTreeMap<String, String>,
}

impl Rig {
    pub fn path(&self, name: &str) -> String {
        self.dir.path().join(name).to_string_lossy().into_owned()
    }

    pub fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
    }

    pub fn options(&self) -> (DriverStart, Recorder) {
        let (events, rx) = mpsc::unbounded_channel();
        let options = DriverStart {
            cwd: self.dir.path().to_owned(),
            model: None,
            resume: None,
            prior_cost_usd: None,
            append_system_prompt: None,
            env: self.env.clone(),
            events,
        };
        (
            options,
            Recorder {
                rx,
                events: Vec::new(),
            },
        )
    }

    pub async fn start(&self) -> (Arc<dyn AgentSession>, Recorder) {
        let (options, recorder) = self.options();
        (self.driver.start(options).await.unwrap(), recorder)
    }

    pub async fn resume(&self, id: &str) -> (Arc<dyn AgentSession>, Recorder) {
        let (mut options, recorder) = self.options();
        options.resume = Some(id.to_owned());
        (self.driver.start(options).await.unwrap(), recorder)
    }
}

pub fn claude_rig() -> Rig {
    claude_rig_with(claude(fixture("fake-claude.mjs")))
}

pub fn claude_rig_with(driver: ClaudeDriver) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().to_string_lossy().into_owned();
    Rig {
        driver: Arc::new(driver),
        env: vars(&[("FAKE_CLAUDE_STATE", &state)]),
        dir,
    }
}

pub fn acp_rig(mode: &str) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state").to_string_lossy().into_owned();
    Rig {
        driver: Arc::new(acp(BTreeMap::new())),
        env: vars(&[
            ("FAKE_ACP_STATE_DIR", &state),
            ("FAKE_ACP_RESUME_MODE", mode),
        ]),
        dir,
    }
}

pub struct Recorder {
    rx: mpsc::UnboundedReceiver<DriverEvent>,
    pub events: Vec<DriverEvent>,
}

impl Recorder {
    /// The first event at or after `from` that matches, waiting for it.
    pub async fn wait_from(
        &mut self,
        from: usize,
        matches: impl Fn(&DriverEvent) -> bool,
    ) -> DriverEvent {
        let mut at = from;
        loop {
            if let Some(found) = self.events.iter().skip(at).find(|e| matches(e)) {
                return found.clone();
            }
            at = at.max(self.events.len());
            match tokio::time::timeout(WAIT, self.rx.recv()).await {
                Ok(Some(event)) => self.events.push(event),
                _ => panic!("no such event; so far: {:#?}", self.events),
            }
        }
    }

    pub async fn wait(&mut self, matches: impl Fn(&DriverEvent) -> bool) -> DriverEvent {
        self.wait_from(0, matches).await
    }

    /// Everything that arrives within `quiet`.
    pub async fn settle(&mut self, quiet: Duration) {
        while let Ok(Some(event)) = tokio::time::timeout(quiet, self.rx.recv()).await {
            self.events.push(event);
        }
    }

    /// The result of the next turn that `session` is prompted with.
    pub async fn turn(&mut self, session: &Arc<dyn AgentSession>, text: &str) -> DriverEvent {
        let mark = self.events.len();
        session.prompt(text).await.unwrap();
        self.wait_from(mark, is_turn_end).await
    }

    pub async fn request(&mut self) -> PendingRequest {
        match self
            .wait(|e| matches!(e, DriverEvent::Request { .. }))
            .await
        {
            DriverEvent::Request { request } => request,
            other => panic!("{other:?}"),
        }
    }

    pub async fn session_id(&mut self) -> String {
        match self
            .wait(|e| matches!(e, DriverEvent::Session { .. }))
            .await
        {
            DriverEvent::Session { agent_session_id } => agent_session_id,
            other => panic!("{other:?}"),
        }
    }

    pub async fn fatal(&mut self) -> String {
        match self
            .wait(|e| matches!(e, DriverEvent::Error { fatal: true, .. }))
            .await
        {
            DriverEvent::Error { message, .. } => message,
            other => panic!("{other:?}"),
        }
    }

    pub fn pid(&self) -> u32 {
        self.events
            .iter()
            .find_map(|e| match e {
                DriverEvent::Process { pid } => Some(*pid),
                _ => None,
            })
            .expect("no process event")
    }

    pub fn turn_ends(&self) -> Vec<&DriverEvent> {
        self.events.iter().filter(|e| is_turn_end(e)).collect()
    }

    pub fn tools(&self) -> Vec<(String, String)> {
        self.events
            .iter()
            .filter_map(|e| match e {
                DriverEvent::Tool { title, status, .. } => {
                    Some((title.clone(), format!("{status:?}")))
                }
                _ => None,
            })
            .collect()
    }

    pub fn subagents(&self) -> Vec<(String, SubagentStatus)> {
        self.events
            .iter()
            .filter_map(|e| match e {
                DriverEvent::Subagent { id, status, .. } => Some((id.clone(), *status)),
                _ => None,
            })
            .collect()
    }

    pub fn statuses(&self) -> Vec<SubagentStatus> {
        self.subagents().into_iter().map(|(_, s)| s).collect()
    }
}

pub fn is_turn_end(event: &DriverEvent) -> bool {
    matches!(event, DriverEvent::TurnEnd { .. })
}

pub fn result_of(event: &DriverEvent) -> &str {
    match event {
        DriverEvent::TurnEnd { result, .. } => result.as_deref().unwrap_or(""),
        other => panic!("not a turn end: {other:?}"),
    }
}

pub fn alive(pid: u32) -> bool {
    let pid = rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
    rustix::process::test_kill_process(pid).is_ok()
}
