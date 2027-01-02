//! The manager against a real database and agents without a model. Time is tokio's paused clock, except
//! where real processes take part.

mod access;
mod database;
mod launches;
mod lifecycle;
mod notifications;
mod queue;
mod races;
mod recovery;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use tokio::sync::{mpsc, watch};
use tokio::time::sleep;

use super::*;
use crate::api::{ErrorCode, Program};
use crate::config::{Auth, Config, LinkConfig, Model, Notify, UsageConfig, Workspace};
use crate::core::notifier::{Notification, Notifier};
use crate::core::{Catalog, Files, History, Usage};
use crate::db::Db;
use crate::drivers::fake::FakeDriver;
use crate::drivers::{AgentSession, Driver, DriverEvent, DriverResult, DriverStart, Drivers};
use crate::types::{
    Answer, AttachmentInput, BenchBoard, Delivery, DriverKind, ModelInfo, StopReason, TokenUsage,
};

fn agent(id: &str) -> Agent {
    Agent {
        id: id.into(),
        model: None,
        workspace: None,
        models: Vec::new(),
        description: None,
        default: false,
        background: false,
        kind: AgentKind::Fake,
    }
}

fn with_models(id: &str, ids: &[&str]) -> Agent {
    let models = ids.iter().enumerate().map(|(n, id)| Model {
        id: (*id).into(),
        default: n == 0,
        ..Model::default()
    });
    Agent {
        models: models.collect(),
        ..agent(id)
    }
}

fn workspace(id: &str, path: &str, default: bool) -> Workspace {
    Workspace {
        id: id.into(),
        path: path.into(),
        description: None,
        default,
    }
}

fn config() -> Config {
    Config {
        listen: ([127, 0, 0, 1], 0).into(),
        public_url: None,
        owner: None,
        state_dir: "/nowhere".into(),
        max_wait: Duration::from_millis(200),
        idle_park_after: Duration::from_secs(1800),
        max_live_sessions: 8,
        agents: vec![agent("fake"), agent("other")],
        workspaces: vec![
            workspace("main", "/tmp", true),
            workspace("side", "/var", false),
        ],
        http_enabled: false,
        auth: Auth::None,
        door: None,
        link: LinkConfig {
            name: "here".into(),
            listen: ([127, 0, 0, 1], 0).into(),
            listen_given: true,
            address: None,
        },
        notify: Notify {
            telegram: None,
            ntfy_url: None,
            command: None,
            nag_after: Duration::from_secs(600),
        },
        usage: UsageConfig::default(),
        artificial_analysis_key_env: None,
        archive: None,
        machine_clients: BTreeMap::new(),
    }
}

/// Stands in for every neighbour of the session manager, and remembers what it was told.
#[derive(Default)]
struct Neighbours {
    notes: Mutex<Vec<Notification>>,
    turns: Mutex<Vec<String>>,
    limits: AtomicUsize,
    /// While `true`, saving files waits.
    saving: watch::Sender<bool>,
}

#[async_trait]
impl Notifier for Neighbours {
    async fn notify(&self, n: Notification) {
        locked(&self.notes).push(n);
    }
}

#[async_trait]
impl Files for Neighbours {
    async fn save(&self, workspace: &Path, files: &[AttachmentInput]) -> Result<String> {
        let _ = self.saving.subscribe().wait_for(|held| !*held).await;
        if files.iter().any(|file| file.name.is_none()) {
            return Err(Error::new(ErrorCode::BadInput, "a file has no name"));
        }
        Ok(format!(
            "\n\n{} files in {}",
            files.len(),
            workspace.display()
        ))
    }
}

impl Usage for Neighbours {
    fn note_rate_limit(&self, _: &DriverEvent, _: &str) {
        self.limits.fetch_add(1, Ordering::SeqCst);
    }
    fn record_turn(&self, session: &str, _: &str, _: &str, _: &DriverEvent) {
        locked(&self.turns).push(session.into());
    }
    fn hint(&self, claude: bool, ollama: bool) -> Option<String> {
        (claude || ollama).then(|| "plenty left".into())
    }
    fn snapshot(&self, _: UsageScope<'_>) -> UsageSnapshot {
        UsageSnapshot::default()
    }
    fn tick(&self) {}
}

impl Catalog for Neighbours {
    fn default_model(&self, agent: &Agent, chosen: Option<&str>) -> Option<String> {
        let has = |id: &&str| agent.models.iter().any(|m| m.id == *id);
        let own = || {
            agent
                .models
                .iter()
                .find(|m| m.default)
                .map(|m| m.id.clone())
        };
        chosen
            .filter(has)
            .map(str::to_owned)
            .or_else(|| agent.model.clone())
            .or_else(own)
    }
    fn models(&self, agent: &Agent, chosen: Option<&str>) -> Vec<ModelInfo> {
        let default = self.default_model(agent, chosen);
        let info = |m: &Model| ModelInfo {
            id: m.id.clone(),
            default: Some(&m.id) == default.as_ref(),
            ..ModelInfo::default()
        };
        agent.models.iter().map(info).collect()
    }
    fn boards(&self) -> Vec<BenchBoard> {
        Vec::new()
    }
}

#[async_trait]
impl History for Neighbours {
    async fn find(&self, _: HistoryQuery, _: &Caller) -> Result<HistoryResult> {
        Ok(HistoryResult::default())
    }
    fn archive_summary(&self, _: &Caller) -> Option<crate::types::DashboardArchive> {
        None
    }
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An agent whose every step a test decides.
#[derive(Default)]
struct Puppet {
    starts: Mutex<Vec<Resume>>,
    /// Never emptied, so a retired one can still talk.
    said: Mutex<Vec<mpsc::UnboundedSender<DriverEvent>>>,
    prompts: Mutex<Vec<String>>,
    interrupts: Mutex<Vec<usize>>,
    /// While `true`, that call waits.
    starting: watch::Sender<bool>,
    prompting: watch::Sender<bool>,
    responding: watch::Sender<bool>,
    interrupting: watch::Sender<bool>,
    closing: watch::Sender<bool>,
    /// Starts, prompts or answers that fail, counted down.
    bad_starts: AtomicUsize,
    bad_prompts: AtomicUsize,
    bad_answers: AtomicUsize,
    running: AtomicUsize,
    most_running: AtomicUsize,
}

/// What a start was asked: its `resume`.
type Resume = Option<String>;

async fn pass(gate: &watch::Sender<bool>) {
    let _ = gate.subscribe().wait_for(|held| !*held).await;
}

fn fails(count: &AtomicUsize) -> bool {
    count
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
}

impl Puppet {
    /// The newest process says something.
    fn say(&self, event: DriverEvent) {
        let said = locked(&self.said);
        let _ = said.last().unwrap().send(event);
    }

    fn end_turn(&self, result: &str) {
        self.say(turn_end(StopReason::EndTurn, Some(result)));
    }

    fn cancel_turn(&self) {
        self.say(turn_end(StopReason::Cancelled, None));
    }

    fn die(&self) {
        self.say(DriverEvent::Error {
            message: "exited with code 1".into(),
            fatal: true,
        });
    }

    fn prompts(&self) -> Vec<String> {
        locked(&self.prompts).clone()
    }

    fn started(&self) -> usize {
        locked(&self.starts).len()
    }
}

fn turn_end(stop_reason: StopReason, result: Option<&str>) -> DriverEvent {
    DriverEvent::TurnEnd {
        stop_reason,
        result: result.map(str::to_owned),
        cost_usd: Some(0.5),
        tokens: Some(TokenUsage {
            input: 100,
            output: 20,
            cache_read: 50,
            cache_write: 10,
        }),
    }
}

struct PuppetDriver(Arc<Puppet>);
struct PuppetSession(Arc<Puppet>);

#[async_trait]
impl Driver for PuppetDriver {
    fn kind(&self) -> DriverKind {
        DriverKind::Fake
    }

    async fn start(&self, options: DriverStart) -> DriverResult<Arc<dyn AgentSession>> {
        let puppet = &self.0;
        locked(&puppet.starts).push(options.resume.clone());
        locked(&puppet.said).push(options.events);
        pass(&puppet.starting).await;
        if fails(&puppet.bad_starts) {
            return Err("no such program".into());
        }
        let running = puppet.running.fetch_add(1, Ordering::SeqCst) + 1;
        puppet.most_running.fetch_max(running, Ordering::SeqCst);
        Ok(Arc::new(PuppetSession(puppet.clone())))
    }
}

#[async_trait]
impl AgentSession for PuppetSession {
    async fn prompt(&self, text: &str) -> DriverResult<()> {
        locked(&self.0.prompts).push(text.into());
        pass(&self.0.prompting).await;
        match fails(&self.0.bad_prompts) {
            true => Err("it hung up".into()),
            false => Ok(()),
        }
    }

    async fn respond(&self, _: &str, _: Answer) -> DriverResult<()> {
        pass(&self.0.responding).await;
        match fails(&self.0.bad_answers) {
            true => Err("no pending request".into()),
            false => Ok(()),
        }
    }

    async fn interrupt(&self) -> DriverResult<()> {
        let during = self.0.prompts().len();
        pass(&self.0.interrupting).await;
        locked(&self.0.interrupts).push(during);
        Ok(())
    }

    async fn close(&self) {
        pass(&self.0.closing).await;
        self.0.running.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Rig {
    manager: SessionManager,
    db: Db,
    around: Arc<Neighbours>,
}

impl std::ops::Deref for Rig {
    type Target = SessionManager;
    fn deref(&self) -> &SessionManager {
        &self.manager
    }
}

async fn boot_with(config: Config, db: Db, driver: Arc<dyn Driver>) -> Rig {
    let around = Arc::new(Neighbours::default());
    let drivers: Drivers = config
        .agents
        .iter()
        .map(|agent| (agent.id.clone(), driver.clone()))
        .collect();
    let manager = SessionManager::open(Deps {
        config: Arc::new(config),
        db: db.clone(),
        drivers,
        notifier: around.clone(),
        files: around.clone(),
        usage: around.clone(),
        catalog: around.clone(),
        history: None,
    })
    .await
    .unwrap();
    Rig {
        manager,
        db,
        around,
    }
}

async fn boot(db: &Db, driver: Arc<dyn Driver>) -> Rig {
    boot_with(config(), db.clone(), driver).await
}

fn memory() -> Db {
    Db::in_memory().unwrap()
}

fn fake() -> Arc<FakeDriver> {
    Arc::default()
}

async fn rig() -> Rig {
    boot(&memory(), fake()).await
}

async fn puppet_rig() -> (Rig, Arc<Puppet>) {
    let puppet = Arc::new(Puppet::default());
    let rig = boot(&memory(), Arc::new(PuppetDriver(puppet.clone()))).await;
    (rig, puppet)
}

fn me() -> Caller {
    Caller::owner()
}

fn asks(prompt: &str) -> StartInput {
    StartInput {
        prompt: prompt.into(),
        ..StartInput::default()
    }
}

/// Waits for something that is about to happen, without tying the test to how long it takes.
async fn until(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..4000 {
        if check() {
            return;
        }
        sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for {what}");
}

impl Rig {
    async fn begin(&self, prompt: &str) -> String {
        self.start(asks(prompt), &me()).await.unwrap().session
    }

    /// Starts a session and waits until its first turn ended.
    async fn finished(&self, prompt: &str) -> String {
        let name = self.begin(prompt).await;
        self.reach(&name, SessionState::Idle).await;
        name
    }

    async fn tell(&self, name: &str, message: &str) -> SendResult {
        self.send(name, message, SendOptions::default(), &me())
            .await
            .unwrap()
    }

    async fn tell_now(&self, name: &str, message: &str) -> SendResult {
        let now = SendOptions {
            now: true,
            ..SendOptions::default()
        };
        self.send(name, message, now, &me()).await.unwrap()
    }

    async fn waits(&self, name: &str) -> WaitResult {
        self.wait(name, WaitOptions::default(), &me())
            .await
            .unwrap()
    }

    async fn since(&self, name: &str, cursor: u64) -> WaitResult {
        let options = WaitOptions {
            cursor: Some(cursor),
            max_wait_ms: Some(0),
        };
        self.wait(name, options, &me()).await.unwrap()
    }

    fn summary(&self, name: &str) -> SessionSummary {
        let mut all = self.list(None, &me());
        all.retain(|s| s.view.session == name);
        all.pop().unwrap()
    }

    fn state(&self, name: &str) -> SessionState {
        self.summary(name).view.state
    }

    fn queued(&self, name: &str) -> u32 {
        self.summary(name).view.queued.unwrap_or(0)
    }

    async fn reach(&self, name: &str, state: SessionState) {
        until(state.as_str(), || self.state(name) == state).await;
    }

    async fn reach_after(&self, name: &str, state: SessionState, seconds: u64) {
        sleep(Duration::from_secs(seconds)).await;
        self.reach(name, state).await;
    }

    fn events(&self, name: &str) -> Vec<serde_json::Value> {
        let read = self.manager.0.store.read(|rows| rows.events_after(name, 0));
        read.unwrap().into_iter().map(|e| e.event).collect()
    }

    fn texts(&self, name: &str, kind: &str) -> Vec<String> {
        self.events(name)
            .iter()
            .filter(|e| e["type"] == kind)
            .map(|e| e["text"].as_str().unwrap().to_owned())
            .collect()
    }

    fn prompts(&self, name: &str) -> Vec<String> {
        self.texts(name, "prompt")
    }

    fn notes(&self) -> Vec<(crate::api::AttentionKind, String)> {
        let notes = locked(&self.around.notes);
        notes.iter().map(|n| (n.kind, n.text.clone())).collect()
    }

    fn sql(&self, statement: &str) {
        self.db.lock().execute_batch(statement).unwrap();
    }

    /// The database as a `kill -9` at this moment would leave it.
    fn killed(&self) -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("copy.db");
        let copy = file.display().to_string();
        self.db.lock().execute("VACUUM INTO ?", [copy]).unwrap();
        (dir, Db::open(&file).unwrap())
    }
}

fn code<T: std::fmt::Debug>(result: Result<T>) -> ErrorCode {
    result.unwrap_err().code
}

const AB: &str = "2 messages arrived while you were busy, in order:\n\nreply A\n\nreply B";
