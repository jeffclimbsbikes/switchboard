//! Stand-ins for the parts on the other side of [`Core`] and [`Links`], and small helpers for tests.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::broadcast;

use crate::api::{
    Caller, Core, DetailOptions, Error, ErrorCode, Result, SendOptions, SessionChange, StartInput,
    StopMode, WaitOptions,
};
use crate::link::{Add, Added, Invitation, Links, Machine, UpstreamState};
use crate::types::*;

/// An executable shell script. Written by another process, so that no test thread's fork holds it open
/// for writing while it is run.
pub fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::io::Write;
    let path = dir.join(name);
    let mut writer = Command::new("sh")
        .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
        .arg(&path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("sh");
    writer
        .stdin
        .take()
        .expect("piped")
        .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
        .expect("write the script");
    assert!(writer.wait().expect("sh").success());
    path
}

pub fn wait_until(mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < end, "timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn view(session: &str) -> SessionView {
    SessionView {
        session: session.into(),
        agent: "claude".into(),
        workspace: "app".into(),
        title: "Fix login".into(),
        state: SessionState::Working,
        created_at: "2026-01-05T09:00:00.000Z".into(),
        updated_at: "2026-01-05T09:00:00.000Z".into(),
        queued: None,
        unreachable: None,
    }
}

pub fn row(name: &str, state: SessionState, since: &str) -> StatusRow {
    StatusRow {
        name: name.into(),
        title: format!("title of {name}"),
        agent: "claude".into(),
        state,
        since: since.into(),
        host: None,
        pending: None,
    }
}

/// Sessions are whatever the test puts here. Calls that change something are recorded, and the session
/// named `missing` does not exist.
pub struct StubCore {
    /// The error every call that can fail returns while it is set.
    pub fails: Mutex<Option<Error>>,
    /// The same for `wait` alone.
    pub wait_fails: Mutex<Option<Error>>,
    pub no_history: Mutex<bool>,
    pub history: Mutex<HistoryResult>,
    pub agents: Mutex<Vec<AgentInfo>>,
    pub workspaces: Mutex<Vec<WorkspaceInfo>>,
    pub usage_hint: Mutex<Option<String>>,
    pub listed: Mutex<Vec<SessionSummary>>,
    pub refreshed: Mutex<RefreshReport>,
    /// What `wait` answers; unset, there is no session. The waits asked for are in `waits`.
    pub waited: Mutex<Option<WaitResult>>,
    pub waits: Mutex<Vec<WaitOptions>>,
    /// Makes `wait` never return.
    pub hangs: Mutex<bool>,
    /// Makes `send` say the message is number 2 in line.
    pub queues: Mutex<bool>,
    pub rows: Mutex<Vec<StatusRow>>,
    pub snapshot: Mutex<DashboardSnapshot>,
    pub detail: Mutex<Option<SessionDetail>>,
    pub draining: Mutex<bool>,
    pub calls: Mutex<Vec<String>>,
    pub changes: broadcast::Sender<SessionChange>,
}

impl Default for StubCore {
    fn default() -> Self {
        Self {
            fails: Mutex::default(),
            wait_fails: Mutex::default(),
            no_history: Mutex::default(),
            history: Mutex::default(),
            agents: Mutex::default(),
            workspaces: Mutex::default(),
            usage_hint: Mutex::default(),
            listed: Mutex::default(),
            refreshed: Mutex::default(),
            waited: Mutex::default(),
            waits: Mutex::default(),
            hangs: Mutex::default(),
            queues: Mutex::default(),
            rows: Mutex::default(),
            snapshot: Mutex::new(DashboardSnapshot {
                viewer: Viewer::default(),
                agents: Vec::new(),
                catalog: Default::default(),
                benchmarks: None,
                usage: UsageSnapshot::default(),
                workspaces: Vec::new(),
                sessions: Vec::new(),
                draining: None,
                counts: DashboardCounts::default(),
                archive: None,
            }),
            detail: Mutex::default(),
            draining: Mutex::default(),
            calls: Mutex::default(),
            changes: broadcast::channel(16).0,
        }
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl StubCore {
    pub fn set_rows(&self, rows: Vec<StatusRow>) {
        *locked(&self.rows) = rows;
    }

    pub fn calls(&self) -> Vec<String> {
        locked(&self.calls).clone()
    }

    fn failing(&self) -> Result<()> {
        locked(&self.fails).clone().map_or(Ok(()), Err)
    }

    fn called(&self, session: &str, what: String) -> Result<SessionView> {
        if session == "missing" {
            return Err(Error::new(ErrorCode::NotFound, "no session \"missing\""));
        }
        locked(&self.calls).push(what);
        self.failing()?;
        Ok(view(session))
    }
}

#[async_trait]
impl Core for StubCore {
    fn agents(&self, _: &Caller) -> Vec<AgentInfo> {
        locked(&self.agents).clone()
    }
    fn workspaces(&self, _: &Caller) -> Vec<WorkspaceInfo> {
        locked(&self.workspaces).clone()
    }
    async fn start(&self, input: StartInput, caller: &Caller) -> Result<SessionView> {
        let email = caller.email.clone().unwrap_or_default();
        let who = caller.owner_tag().filter(|_| caller.program.is_some());
        let mut what = format!("start {} as {}", input.prompt, who.unwrap_or(email));
        if !input.attachments.is_empty() {
            what += &format!(" with {} files", input.attachments.len());
        }
        self.called("heron", what)
    }
    async fn send(
        &self,
        session: &str,
        message: &str,
        options: SendOptions,
        _: &Caller,
    ) -> Result<SendResult> {
        let mut what = format!("send {session} {message} {}", options.now);
        if !options.attachments.is_empty() {
            what += &format!(" with {} files", options.attachments.len());
        }
        let queued = *locked(&self.queues);
        Ok(SendResult {
            view: self.called(session, what)?,
            delivery: Some(if queued {
                Delivery::Queued
            } else {
                Delivery::Sent
            }),
            position: queued.then_some(2),
        })
    }
    async fn respond(
        &self,
        session: &str,
        request_id: &str,
        answer: &str,
        _: &Caller,
    ) -> Result<SessionView> {
        if request_id == "gone" {
            return Err(Error::new(
                ErrorCode::NoPendingRequest,
                "nothing is pending",
            ));
        }
        self.called(session, format!("respond {session} {request_id} {answer}"))
    }
    async fn wait(&self, _: &str, options: WaitOptions, _: &Caller) -> Result<WaitResult> {
        locked(&self.waits).push(options);
        if *locked(&self.hangs) {
            std::future::pending::<()>().await;
        }
        self.failing()?;
        if let Some(error) = locked(&self.wait_fails).clone() {
            return Err(error);
        }
        locked(&self.waited)
            .clone()
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "no session"))
    }
    fn list(&self, _: Option<SessionState>, _: &Caller) -> Vec<SessionSummary> {
        locked(&self.listed).clone()
    }
    async fn stop(&self, session: &str, mode: StopMode, _: &Caller) -> Result<SessionView> {
        self.called(session, format!("stop {session} {mode:?}"))
    }
    async fn refresh(&self, session: &str, _: &Caller) -> Result<SessionView> {
        self.called(session, format!("refresh {session}"))
    }
    async fn refresh_all(&self, _: &Caller) -> Result<RefreshReport> {
        self.failing()?;
        Ok(locked(&self.refreshed).clone())
    }
    fn has_history(&self) -> bool {
        !*locked(&self.no_history)
    }
    async fn history(&self, query: HistoryQuery, _: &Caller) -> Result<HistoryResult> {
        locked(&self.calls).push(format!("history {query:?}"));
        self.failing()?;
        Ok(locked(&self.history).clone())
    }
    fn usage_hint(&self, _: &Caller) -> Option<String> {
        locked(&self.usage_hint).clone()
    }
    fn snapshot(&self, caller: &Caller) -> DashboardSnapshot {
        let mut snapshot = locked(&self.snapshot).clone();
        if caller.email.is_some() || caller.restricted() {
            snapshot.viewer = Viewer {
                email: caller.email.clone(),
                restricted: caller.restricted(),
            };
        }
        snapshot
    }
    async fn detail(
        &self,
        session: &str,
        options: DetailOptions,
        _: &Caller,
    ) -> Result<SessionDetail> {
        locked(&self.calls).push(format!(
            "detail {session} {:?} {:?}",
            options.since, options.limit
        ));
        self.failing()?;
        locked(&self.detail)
            .clone()
            .ok_or_else(|| Error::new(ErrorCode::NotFound, format!("no session \"{session}\"")))
    }
    fn touch_usage(&self) {}
    async fn set_default_model(
        &self,
        id: &str,
        model: Option<&str>,
        _: &Caller,
    ) -> Result<AgentInfo> {
        self.failing()?;
        let mut agent = locked(&self.agents)
            .iter()
            .find(|a| a.id == id)
            .cloned()
            .ok_or_else(|| Error::new(ErrorCode::NotFound, "no agent"))?;
        locked(&self.calls).push(format!("default_model {id} {model:?}"));
        agent.model = model.map(str::to_string);
        Ok(agent)
    }
    fn status_rows(&self) -> Vec<StatusRow> {
        locked(&self.rows).clone()
    }
    fn dashboard_sessions(&self) -> Vec<DashboardSession> {
        Vec::new()
    }
    fn usage(&self) -> UsageSnapshot {
        UsageSnapshot::default()
    }
    fn draining(&self) -> bool {
        *locked(&self.draining)
    }
    fn changes(&self) -> broadcast::Receiver<SessionChange> {
        self.changes.subscribe()
    }
}

/// Adding with the code `GOOD-CODE` waits for one yes; any other code is refused.
#[derive(Default)]
pub struct StubLinks {
    pub machines: Mutex<Vec<Machine>>,
    pub upstream: Mutex<UpstreamState>,
    pub calls: Mutex<Vec<String>>,
}

impl StubLinks {
    pub fn calls(&self) -> Vec<String> {
        locked(&self.calls).clone()
    }
}

pub fn machine(name: &str, reachable: bool) -> Machine {
    Machine {
        name: name.into(),
        address: Some(format!("{name}.example.com:8788")),
        reachable,
        reason: (!reachable).then(|| "connection refused".into()),
        version: Some("1.0.0".into()),
        agents: vec![format!("{name}/claude")],
        below: Vec::new(),
    }
}

#[async_trait]
impl Links for StubLinks {
    fn machines(&self) -> Vec<Machine> {
        locked(&self.machines).clone()
    }
    async fn add(&self, asked: Add) -> Result<Added> {
        let (address, Some(code)) = (asked.address, asked.code) else {
            return Ok(Added::CodeNeeded);
        };
        if code == "TAKEN-NAME" && !asked.replace {
            let message = "There already is a machine called mini, which does not answer.";
            return Err(Error::new(ErrorCode::NameTaken, message));
        }
        locked(&self.calls).push(format!("add {address} {code}"));
        Ok(if code == "GOOD-CODE" {
            Added::WaitingForApproval {
                id: "p1".into(),
                name: "mini".into(),
                reason: None,
            }
        } else {
            Added::Refused {
                reason: "that code is wrong".into(),
            }
        })
    }
    async fn added(&self, id: &str) -> Result<Added> {
        locked(&self.calls).push(format!("added {id}"));
        Ok(Added::Connected {
            machine: machine("mini", true),
            known: false,
        })
    }
    async fn remove(&self, name: &str) -> Result<()> {
        let mut machines = locked(&self.machines);
        let before = machines.len();
        machines.retain(|m| m.name != name);
        if machines.len() == before {
            return Err(Error::new(
                ErrorCode::NotFound,
                format!("no machine \"{name}\""),
            ));
        }
        Ok(())
    }
    fn upstream(&self) -> UpstreamState {
        locked(&self.upstream).clone()
    }
    async fn invite(&self) -> Result<Invitation> {
        let invitation = Invitation {
            address: "mini.local:8788".into(),
            also: vec!["192.0.2.7:8788".into()],
            code: "ABCD-EFGH-JKMN".into(),
            expires_at: "2026-01-05T09:10:00.000Z".into(),
        };
        locked(&self.upstream).invitation = Some(invitation.clone());
        Ok(invitation)
    }
    async fn uninvite(&self) -> Result<()> {
        locked(&self.upstream).invitation = None;
        Ok(())
    }
    async fn answer(&self, request_id: &str, allow: bool) -> Result<UpstreamState> {
        locked(&self.calls).push(format!("answer {request_id} {allow}"));
        let mut state = locked(&self.upstream);
        state.request = None;
        Ok(state.clone())
    }
    async fn leave(&self) -> Result<()> {
        locked(&self.upstream).upstream = None;
        Ok(())
    }
}
