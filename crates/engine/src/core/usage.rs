//! Plan windows, Ollama requests and what each turn cost.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use claude_driver::protocol::Start;
use claude_driver::usage::Usage as Probed;
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use http::header::{ACCEPT, AUTHORIZATION};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::config::{AgentKind, Config};
use crate::db::Db;
use crate::drivers::DriverEvent;
use crate::fetch::{Fetch, Request};
use crate::time;
use crate::types::{
    AgentUsage, ClaudePlan, DriverKind, OllamaDay, OllamaUsage, PlanSource, PlanStatus, PlanWindow,
    SessionUsage, TokenUsage, UsageSnapshot, UsageTotals,
};

pub const OLLAMA_REFRESH: Duration = Duration::from_secs(600);
pub const PROBE_AFTER: Duration = Duration::from_secs(900);
const RESET_TOLERANCE_SECS: i64 = 5 * 60;
const OLLAMA_BASE: &str = "https://ollama.com";
const OLLAMA_TIMEOUT: Duration = Duration::from_secs(10);
const KEEP_TURNS: SignedDuration = SignedDuration::from_hours(30 * 24);
const WEEK: SignedDuration = SignedDuration::from_hours(7 * 24);
const SESSIONS_SHOWN: usize = 20;
const CLAUDE_STATE: &str = "claude_plan";
const WINDOWS: [(&str, &str); 6] = [
    ("five_hour", "5-hour"),
    ("seven_day", "7-day"),
    ("seven_day_opus", "7-day Opus"),
    ("seven_day_sonnet", "7-day Sonnet"),
    ("seven_day_overage_included", "7-day (overage included)"),
    ("overage", "overage"),
];

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One refresh at a time: whoever asks while it runs gets the same one.
pub(crate) struct SingleFlight<T: Clone>(Mutex<Option<Shared<BoxFuture<'static, T>>>>);

impl<T: Clone> Default for SingleFlight<T> {
    fn default() -> Self {
        Self(Mutex::new(None))
    }
}

impl<T: Clone + Send + Sync + 'static> SingleFlight<T> {
    pub(crate) fn join<F: Future<Output = T> + Send + 'static>(
        &self,
        make: impl FnOnce() -> F,
    ) -> Shared<BoxFuture<'static, T>> {
        let mut slot = locked(&self.0);
        match &*slot {
            Some(running) if running.peek().is_none() => running.clone(),
            _ => {
                let started = make().boxed().shared();
                *slot = Some(started.clone());
                started
            }
        }
    }
}

/// A short random delay, so services that start together do not all fetch at once.
pub(crate) fn soon() -> Duration {
    Duration::from_millis(rand::random::<u64>() % 2_000)
}

/// A service's one background timer.
#[derive(Default)]
pub(crate) struct Timer(Mutex<Option<oneshot::Sender<()>>>);

impl Timer {
    /// Ticks after `first` and then every `every` plus up to a tenth. A tick under way finishes after
    /// `stop`. Does nothing outside a runtime or when already started.
    pub(crate) fn start<F: Future<Output = ()> + Send + 'static>(
        &self,
        first: Duration,
        every: Duration,
        mut tick: impl FnMut() -> F + Send + 'static,
    ) {
        let mut slot = locked(&self.0);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if slot.is_some() {
            return;
        }
        let (stop, mut stopped) = oneshot::channel();
        *slot = Some(stop);
        runtime.spawn(async move {
            let mut wait = first;
            loop {
                tokio::select! {
                    biased;
                    _ = &mut stopped => return,
                    () = tokio::time::sleep(wait) => {}
                }
                tick().await;
                wait = every.mul_f64(1.0 + rand::random::<f64>() / 10.0);
            }
        });
    }

    pub(crate) fn stop(&self) {
        locked(&self.0).take();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredWindow {
    #[serde(skip_serializing_if = "Option::is_none")]
    utilization: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resets_at: Option<String>,
    status: PlanStatus,
    seen_at: String,
    source: PlanSource,
}

/// The row in `usage_state`, in the shape the TypeScript engine wrote.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PlanState {
    #[serde(skip_serializing_if = "Option::is_none")]
    subscription_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable: Option<bool>,
    windows: BTreeMap<String, StoredWindow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_event_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_probe_at: Option<String>,
}

pub fn window_label(window: &str) -> String {
    match WINDOWS.iter().find(|(id, _)| *id == window) {
        Some((_, label)) => (*label).into(),
        None => match window.strip_prefix("model:") {
            Some(model) => format!("7-day {model}"),
            None => window.into(),
        },
    }
}

fn instant(text: &str) -> Option<Timestamp> {
    text.parse().ok()
}

/// The probe and live events write the same reset time differently, and may drift a little.
fn same_reset(a: Option<&str>, b: &str) -> bool {
    let Some(a) = a else { return false };
    match (instant(a), instant(b)) {
        (Some(a), Some(b)) => a.duration_since(b).as_secs().abs() <= RESET_TOLERANCE_SECS,
        _ => a == b,
    }
}

/// The probe reports no status, so derive one from the utilization.
fn status_for(utilization: Option<f64>) -> PlanStatus {
    match utilization {
        Some(u) if u >= 1.0 => PlanStatus::Rejected,
        Some(u) if u >= 0.8 => PlanStatus::Warning,
        _ => PlanStatus::Allowed,
    }
}

fn iso_day(value: &Value) -> Option<String> {
    let at = match value {
        Value::String(text) => match instant(text) {
            Some(at) => at,
            None => return Some(text.chars().take(10).collect()),
        },
        Value::Number(n) => {
            let n = n.as_f64()?;
            let millis = if n < 1e12 { n * 1000.0 } else { n };
            Timestamp::from_millisecond(millis as i64).ok()?
        }
        _ => return None,
    };
    Some(at.strftime("%Y-%m-%d").to_string())
}

fn count(value: &Value) -> Option<u64> {
    value.as_f64().filter(|n| *n >= 0.0).map(|n| n as u64)
}

/// `/api/usage` is undocumented, so read it defensively: find the array of objects carrying a numeric
/// `request_count`, whichever key holds it. Returns the last seven days and the total.
pub fn parse_ollama_usage(body: &Value) -> Option<(Vec<OllamaDay>, u64)> {
    let requests = |o: &Value| count(&o["request_count"]);
    let list = match body {
        Value::Array(list) => list,
        Value::Object(root) => root
            .values()
            .filter_map(Value::as_array)
            .find(|a| a.iter().any(|o| requests(o).is_some()))?,
        _ => return None,
    };
    let mut by_day: BTreeMap<String, u64> = BTreeMap::new();
    for bucket in list {
        let Some(n) = requests(bucket) else { continue };
        let day = [
            "from",
            "date",
            "day",
            "start",
            "start_time",
            "timestamp",
            "time",
            "period",
        ]
        .iter()
        .find_map(|key| iso_day(&bucket[*key]))
        .unwrap_or_default();
        let total = by_day.entry(day).or_default();
        *total = total.saturating_add(n);
    }
    let skip = by_day.len().saturating_sub(7);
    let days: Vec<OllamaDay> = by_day
        .into_iter()
        .skip(skip)
        .map(|(date, requests)| OllamaDay { date, requests })
        .collect();
    let total = ["total_requests", "request_count", "total"]
        .iter()
        .map(|key| &body[*key])
        .find(|v| !v.is_null())
        .and_then(|v| count(v).or_else(|| requests(v)))
        .unwrap_or_else(|| days.iter().map(|d| d.requests).fold(0, u64::saturating_add));
    Some((days, total))
}

/// A session's running totals, as the store keeps them.
#[derive(Debug, Clone, Default)]
pub struct UsageRow {
    pub name: String,
    pub agent: String,
    pub title: String,
    pub updated_at: String,
    pub usage: UsageTotals,
}

/// Blocks while it asks `claude` for the plan windows.
pub type Probe = Arc<dyn Fn() -> Result<Probed, String> + Send + Sync>;

/// Reads an environment variable.
pub type Env = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub struct UsageOptions {
    pub fetch: Arc<dyn Fetch>,
    pub env: Env,
    pub now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    /// `None`: the usage request of the first Claude agent when `[usage.claude] probe = true`.
    pub probe: Option<Probe>,
}

impl UsageOptions {
    pub fn new(fetch: Arc<dyn Fetch>) -> Self {
        Self {
            fetch,
            env: Arc::new(|name| std::env::var(name).ok()),
            now: Arc::new(Timestamp::now),
            probe: None,
        }
    }
}

fn default_probe(config: &Config) -> Option<Probe> {
    if config.usage.claude_probe != Some(true) {
        return None;
    }
    let executable = config.agents.iter().find_map(|a| match &a.kind {
        AgentKind::Claude { executable, .. } => {
            Some(executable.clone().unwrap_or_else(|| "claude".into()))
        }
        _ => None,
    })?;
    Some(Arc::new(move || {
        let env = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        claude_driver::usage::probe(&Start {
            executable: executable.clone(),
            cwd: std::env::temp_dir().display().to_string(),
            env,
            permission_mode: "default".into(),
            ..Default::default()
        })
    }))
}

#[derive(Default)]
struct State {
    plan: PlanState,
    ollama: Option<OllamaUsage>,
    ollama_attempt: Option<Timestamp>,
    probe_attempt: Option<Timestamp>,
}

struct Inner {
    db: Db,
    fetch: Arc<dyn Fetch>,
    env: Env,
    now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    ollama_key_env: Option<String>,
    probe: Option<Probe>,
    state: Mutex<State>,
    ollama_flight: SingleFlight<()>,
    probe_flight: SingleFlight<()>,
}

#[derive(Clone)]
pub struct UsageService {
    inner: Arc<Inner>,
    timer: Arc<Timer>,
}

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS usage_turns (
           session TEXT NOT NULL,
           agent TEXT NOT NULL,
           at TEXT NOT NULL,
           cost_usd REAL NOT NULL,
           input INTEGER NOT NULL,
           output INTEGER NOT NULL,
           cache_read INTEGER NOT NULL,
           cache_write INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS usage_turns_at ON usage_turns (at);
         CREATE TABLE IF NOT EXISTS usage_state (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    )
}

fn zero() -> UsageTotals {
    UsageTotals::default()
}

fn add(total: &mut UsageTotals, more: &UsageTotals) {
    total.cost_usd += more.cost_usd;
    total.turns = total.turns.saturating_add(more.turns);
    let (into, from) = (&mut total.tokens, more.tokens);
    into.input = into.input.saturating_add(from.input);
    into.output = into.output.saturating_add(from.output);
    into.cache_read = into.cache_read.saturating_add(from.cache_read);
    into.cache_write = into.cache_write.saturating_add(from.cache_write);
}

struct Turn {
    session: String,
    agent: String,
    at: String,
    totals: UsageTotals,
}

fn signed(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

impl Inner {
    fn record(
        &self,
        session: &str,
        agent: &str,
        at: &str,
        cost: f64,
        tokens: TokenUsage,
    ) -> rusqlite::Result<()> {
        let cutoff = (self.now)().checked_sub(KEEP_TURNS).map(time::iso);
        let conn = self.db.lock();
        conn.execute(
            "INSERT INTO usage_turns (session, agent, at, cost_usd, input, output, cache_read, cache_write)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                session,
                agent,
                at,
                cost,
                signed(tokens.input),
                signed(tokens.output),
                signed(tokens.cache_read),
                signed(tokens.cache_write)
            ],
        )?;
        if let Ok(cutoff) = cutoff {
            conn.execute("DELETE FROM usage_turns WHERE at < ?1", [cutoff])?;
        }
        Ok(())
    }

    fn turns_since(&self, since: &str) -> rusqlite::Result<Vec<Turn>> {
        let conn = self.db.lock();
        let mut query = conn.prepare(
            "SELECT session, agent, at, cost_usd, input, output, cache_read, cache_write
             FROM usage_turns WHERE at >= ?1",
        )?;
        let turns = query.query_map([since], |r| {
            let n = |i| {
                r.get::<_, i64>(i)
                    .map(|v| u64::try_from(v).unwrap_or_default())
            };
            Ok(Turn {
                session: r.get(0)?,
                agent: r.get(1)?,
                at: r.get(2)?,
                totals: UsageTotals {
                    cost_usd: r.get(3)?,
                    turns: 1,
                    tokens: TokenUsage {
                        input: n(4)?,
                        output: n(5)?,
                        cache_read: n(6)?,
                        cache_write: n(7)?,
                    },
                },
            })
        })?;
        turns.collect()
    }

    fn save(&self, plan: &PlanState) {
        let Ok(value) = serde_json::to_string(plan) else {
            return;
        };
        let written = self.db.lock().execute(
            "INSERT INTO usage_state (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [CLAUDE_STATE, &value],
        );
        if let Err(e) = written {
            tracing::warn!("could not store the claude plan: {e}");
        }
    }

    async fn run_probe(self: Arc<Self>) {
        let Some(probe) = self.probe.clone() else {
            return;
        };
        let probed = tokio::task::spawn_blocking(move || probe())
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        let probed = match probed {
            Ok(probed) => probed,
            Err(e) => {
                tracing::warn!("claude usage probe failed: {e}");
                return;
            }
        };
        let at = time::iso((self.now)());
        let mut state = locked(&self.state);
        let plan = &mut state.plan;
        if probed.subscription_type.is_some() {
            plan.subscription_type = probed.subscription_type;
        }
        plan.unavailable = Some(!probed.available);
        for w in probed.windows {
            plan.windows.insert(
                w.window,
                StoredWindow {
                    status: status_for(w.utilization),
                    utilization: w.utilization,
                    resets_at: w.resets_at,
                    seen_at: at.clone(),
                    source: PlanSource::Probe,
                },
            );
        }
        plan.last_probe_at = Some(at);
        self.save(plan);
    }

    async fn get(&self, key: &str, path: &str, post: bool) -> Result<Value, String> {
        let url = format!("{OLLAMA_BASE}{path}");
        let request = if post {
            Request::post(&url, "")
        } else {
            Request::get(&url)
        };
        let mut request = request
            .and_then(|r| r.header(AUTHORIZATION, &format!("Bearer {key}")))
            .and_then(|r| r.header(ACCEPT, "application/json"))
            .map_err(|e| format!("{path}: {e}"))?;
        request.timeout = OLLAMA_TIMEOUT;
        let response = self
            .fetch
            .fetch(request)
            .await
            .map_err(|e| format!("{path}: {e}"))?;
        if !response.status.is_success() {
            return Err(format!("{path}: HTTP {}", response.status.as_u16()));
        }
        // The body is never quoted: it can hold personal details.
        serde_json::from_slice(&response.body).map_err(|_| format!("{path}: not JSON"))
    }

    /// Only `Plan` is taken from `/api/me`; the rest of that answer (email, name, ids) is never kept.
    async fn fetch_ollama(self: Arc<Self>) {
        let Some(key_env) = &self.ollama_key_env else {
            return;
        };
        let Some(key) = (self.env)(key_env).filter(|k| !k.is_empty()) else {
            let mut state = locked(&self.state);
            state.ollama.get_or_insert_default().error = Some(format!("{key_env} is not set"));
            return;
        };
        let (me, usage) = tokio::join!(
            self.get(&key, "/api/me", true),
            self.get(&key, "/api/usage", false)
        );
        let now = time::iso((self.now)());
        let mut state = locked(&self.state);
        let next = state.ollama.get_or_insert_default();
        let mut errors = Vec::new();
        match me {
            Ok(me) => {
                if let Some(plan) = me["Plan"].as_str().map(str::trim).filter(|p| !p.is_empty()) {
                    next.plan = Some(plan.chars().take(40).collect());
                }
            }
            Err(e) => errors.push(e),
        }
        match usage.map(|body| parse_ollama_usage(&body)) {
            Ok(Some((days, total))) => {
                next.days = days;
                next.total_requests = Some(total);
            }
            Ok(None) => errors.push("/api/usage: unrecognised response".into()),
            Err(e) => errors.push(e),
        }
        if errors.len() < 2 {
            next.fetched_at = Some(now);
        }
        next.error = (!errors.is_empty()).then(|| errors.join("; "));
    }

    fn join_ollama(self: &Arc<Self>) -> Shared<BoxFuture<'static, ()>> {
        self.ollama_flight.join(|| {
            locked(&self.state).ollama_attempt = Some((self.now)());
            self.clone().fetch_ollama()
        })
    }

    fn join_probe(self: &Arc<Self>) -> Shared<BoxFuture<'static, ()>> {
        self.probe_flight.join(|| {
            locked(&self.state).probe_attempt = Some((self.now)());
            self.clone().run_probe()
        })
    }

    /// Refreshes whatever is stale, in the background.
    fn tick(self: &Arc<Self>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let now = (self.now)();
        let due = |last: Option<Timestamp>, after: Duration| {
            last.is_none_or(|at| now.duration_since(at).as_secs() >= after.as_secs() as i64)
        };
        let (ollama, probe) = {
            let state = locked(&self.state);
            // Live sessions' events seldom carry the utilization, so the probe keeps a fixed cadence.
            let probed = state.plan.last_probe_at.as_deref().and_then(instant);
            (
                self.ollama_key_env.is_some() && due(state.ollama_attempt, OLLAMA_REFRESH),
                self.probe.is_some() && due(probed.max(state.probe_attempt), PROBE_AFTER),
            )
        };
        if ollama {
            runtime.spawn(self.join_ollama());
        }
        if probe {
            runtime.spawn(self.join_probe());
        }
    }
}

impl UsageService {
    pub fn new(config: &Config, db: Db, options: UsageOptions) -> rusqlite::Result<Self> {
        let plan = {
            let conn = db.lock();
            migrate(&conn)?;
            conn.query_row(
                "SELECT value FROM usage_state WHERE key = ?1",
                [CLAUDE_STATE],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_default()
        };
        let ollama_key_env = config.usage.ollama_key_env.clone();
        let state = State {
            plan,
            ollama: ollama_key_env.as_ref().map(|_| OllamaUsage::default()),
            ..Default::default()
        };
        Ok(Self {
            inner: Arc::new(Inner {
                db,
                fetch: options.fetch,
                env: options.env,
                now: options.now,
                ollama_key_env,
                probe: options.probe.or_else(|| default_probe(config)),
                state: Mutex::new(state),
                ollama_flight: Default::default(),
                probe_flight: Default::default(),
            }),
            timer: Arc::default(),
        })
    }

    pub fn start(&self) {
        if self.inner.ollama_key_env.is_none() && self.inner.probe.is_none() {
            return;
        }
        let inner = self.inner.clone();
        self.timer.start(soon(), OLLAMA_REFRESH, move || {
            inner.tick();
            std::future::ready(())
        });
    }

    pub fn stop(&self) {
        self.timer.stop();
    }

    /// Refreshes whatever is stale in the background; never fails and never blocks.
    pub fn tick(&self) {
        self.inner.tick();
    }

    pub async fn refresh_ollama(&self) {
        if self.inner.ollama_key_env.is_some() {
            self.inner.join_ollama().await;
        }
    }

    pub async fn probe_claude(&self) {
        if self.inner.probe.is_some() {
            self.inner.join_probe().await;
        }
    }

    /// Takes a `DriverEvent::TurnEnd`; other events are ignored.
    pub fn record_turn(&self, session: &str, agent: &str, at: &str, event: &DriverEvent) {
        let DriverEvent::TurnEnd {
            cost_usd, tokens, ..
        } = event
        else {
            return;
        };
        if cost_usd.is_none() && tokens.is_none() {
            return;
        }
        let cost = cost_usd.unwrap_or_default();
        let tokens = tokens.unwrap_or_default();
        if let Err(e) = self.inner.record(session, agent, at, cost, tokens) {
            tracing::warn!("could not record a turn's usage: {e}");
        }
    }

    /// Takes a `DriverEvent::RateLimit`; other events are ignored.
    pub fn note_rate_limit(&self, event: &DriverEvent, at: &str) {
        let DriverEvent::RateLimit {
            window,
            utilization,
            resets_at,
            status,
            ..
        } = event
        else {
            return;
        };
        let mut state = locked(&self.inner.state);
        let previous = state.plan.windows.get(window).filter(|p| {
            resets_at
                .as_deref()
                .is_none_or(|to| same_reset(p.resets_at.as_deref(), to))
        });
        let next = StoredWindow {
            utilization: utilization.or_else(|| previous.and_then(|p| p.utilization)),
            resets_at: resets_at
                .clone()
                .or_else(|| previous.and_then(|p| p.resets_at.clone())),
            status: *status,
            seen_at: at.into(),
            source: PlanSource::Session,
        };
        state.plan.windows.insert(window.clone(), next);
        state.plan.last_event_at = Some(at.into());
        state.plan.unavailable = Some(false);
        self.inner.save(&state.plan);
    }

    pub fn ollama(&self) -> Option<OllamaUsage> {
        locked(&self.inner.state).ollama.clone()
    }

    pub fn claude_plan(&self) -> ClaudePlan {
        let now = (self.inner.now)();
        let state = locked(&self.inner.state);
        let plan = &state.plan;
        let mut windows: Vec<PlanWindow> = plan
            .windows
            .iter()
            .filter(|(_, w)| {
                w.resets_at
                    .as_deref()
                    .is_none_or(|at| instant(at).is_some_and(|at| at > now))
            })
            .map(|(window, w)| PlanWindow {
                window: window.clone(),
                label: window_label(window),
                utilization: w.utilization,
                resets_at: w.resets_at.clone(),
                status: w.status,
                seen_at: w.seen_at.clone(),
                source: w.source,
            })
            .collect();
        windows.sort_by_key(|w| {
            let at = WINDOWS.iter().position(|(id, _)| *id == w.window);
            (at.unwrap_or(usize::MAX), w.window.clone())
        });
        let latest = plan
            .windows
            .values()
            .max_by(|a, b| a.seen_at.cmp(&b.seen_at));
        ClaudePlan {
            subscription_type: plan.subscription_type.clone(),
            unavailable: (plan.unavailable == Some(true) && windows.is_empty()).then_some(true),
            windows,
            last_seen_at: latest.map(|w| w.seen_at.clone()),
            source: latest.map(|w| w.source),
            probe: self.inner.probe.is_some(),
        }
    }

    /// One line a client can steer by, about the providers the caller can use.
    pub fn hint(&self, claude: bool, ollama: bool) -> Option<String> {
        let mut parts = Vec::new();
        if claude {
            let plan = self.claude_plan();
            let find = |id: &str| plan.windows.iter().find(|w| w.window == id);
            let shown: Vec<String> = ["five_hour", "seven_day"]
                .iter()
                .filter_map(|id| find(id))
                .filter_map(|w| {
                    let percent = (w.utilization? * 100.0).round();
                    Some(format!("{} {percent}%", w.label))
                })
                .collect();
            if !shown.is_empty() {
                let resets = find("seven_day")
                    .filter(|w| w.utilization.is_some())
                    .and_then(|w| instant(w.resets_at.as_deref()?))
                    .map(|at| {
                        let day = at
                            .to_zoned_datetime(TimeZone::system())
                            .strftime("%a")
                            .to_string();
                        format!(" (resets {day})")
                    })
                    .unwrap_or_default();
                let limited = if plan
                    .windows
                    .iter()
                    .any(|w| w.status == PlanStatus::Rejected)
                {
                    " — limit reached"
                } else {
                    ""
                };
                parts.push(format!(
                    "Claude plan: {}{resets}{limited}",
                    shown.join(", ")
                ));
            }
        }
        if ollama && let Some(o) = self.ollama().filter(|o| o.fetched_at.is_some()) {
            let mut bits = Vec::new();
            if let Some(plan) = &o.plan {
                let mut letters = plan.chars();
                let first = letters.next().into_iter().flat_map(char::to_uppercase);
                bits.push(first.chain(letters).collect::<String>());
            }
            if let Some(total) = o.total_requests {
                bits.push(format!("{total} requests this week"));
            }
            if !bits.is_empty() {
                parts.push(format!("Ollama: {}", bits.join(", ")));
            }
        }
        (!parts.is_empty()).then(|| format!("Usage: {}", parts.join("; ")))
    }

    /// `agents` and `rows` are the ones the viewer may see.
    pub fn snapshot(
        &self,
        agents: &[(String, DriverKind)],
        rows: &[UsageRow],
        include_claude: bool,
        include_ollama: bool,
    ) -> UsageSnapshot {
        let now = (self.inner.now)();
        let midnight = now
            .to_zoned_datetime(TimeZone::system())
            .start_of_day()
            .map_or(now, |z| z.timestamp());
        let week_start = now.checked_sub(WEEK).map(time::iso).unwrap_or_default();
        let mut by_agent: Vec<AgentUsage> = agents
            .iter()
            .map(|(agent, driver)| AgentUsage {
                agent: agent.clone(),
                driver: *driver,
                today: zero(),
                week: zero(),
                total: zero(),
            })
            .collect();
        let agent_at: HashMap<&str, usize> = agents
            .iter()
            .enumerate()
            .map(|(i, (id, _))| (id.as_str(), i))
            .collect();
        let mut eligible: Vec<&UsageRow> = rows
            .iter()
            .filter(|r| r.usage.turns > 0 || r.usage.cost_usd > 0.0)
            .collect();
        eligible.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        let mut sessions = Vec::new();
        let mut session_at = HashMap::new();
        for r in eligible {
            if let Some(i) = agent_at.get(r.agent.as_str()) {
                add(&mut by_agent[*i].total, &r.usage);
            }
            if sessions.len() < SESSIONS_SHOWN {
                session_at.insert(r.name.as_str(), sessions.len());
                sessions.push(SessionUsage {
                    name: r.name.clone(),
                    agent: r.agent.clone(),
                    title: r.title.clone(),
                    today: zero(),
                    week: zero(),
                    total: r.usage,
                });
            }
        }
        let visible: HashSet<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        let turns = self.inner.turns_since(&week_start).unwrap_or_else(|e| {
            tracing::warn!("could not read the usage of past turns: {e}");
            Vec::new()
        });
        for turn in turns
            .iter()
            .filter(|t| visible.contains(t.session.as_str()))
        {
            let today = instant(&turn.at).is_some_and(|at| at >= midnight);
            if let Some(i) = agent_at.get(turn.agent.as_str()) {
                add(&mut by_agent[*i].week, &turn.totals);
                if today {
                    add(&mut by_agent[*i].today, &turn.totals);
                }
            }
            if let Some(i) = session_at.get(turn.session.as_str()) {
                add(&mut sessions[*i].week, &turn.totals);
                if today {
                    add(&mut sessions[*i].today, &turn.totals);
                }
            }
        }
        UsageSnapshot {
            claude: include_claude.then(|| self.claude_plan()),
            ollama: include_ollama.then(|| self.ollama()).flatten(),
            agents: by_agent,
            sessions,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use claude_driver::usage::Window;
    use serde_json::json;

    use super::*;
    use crate::config::Agent;
    use crate::fetch::fake::{FakeFetch, answer};
    use crate::types::StopReason;

    const NOW: &str = "2026-12-20T12:00:00.000Z";

    fn later(secs: i64) -> String {
        time::iso(instant(NOW).unwrap() + SignedDuration::from_secs(secs))
    }

    fn config(ollama: bool, probe: bool) -> Config {
        let mut config = crate::core::catalog::tests::config(Vec::new());
        config.usage.ollama_key_env = ollama.then(|| "OLLAMA_API_KEY".into());
        config.usage.claude_probe = Some(probe);
        config
    }

    struct Setup {
        usage: UsageService,
        db: Db,
        clock: Arc<Mutex<Timestamp>>,
        fetch: Arc<FakeFetch>,
        broken: Arc<AtomicBool>,
    }

    impl Setup {
        fn pass(&self, secs: i64) {
            *self.clock.lock().unwrap() = instant(&later(secs)).unwrap();
        }
    }

    fn ollama_days() -> Value {
        let days: Vec<Value> = (0..9)
            .map(|i| json!({"date": format!("2026-11-{:02}T00:00:00Z", 5 + i), "request_count": if i == 8 { 100 } else { 39 }}))
            .collect();
        json!({"usage": days, "total": {"request_count": 412}})
    }

    fn setup_with(config: &Config, probe: Option<Probe>) -> Setup {
        let broken = Arc::new(AtomicBool::new(false));
        let failing = broken.clone();
        let fetch = Arc::new(FakeFetch::new(move |request| {
            let me = request.url.path() == "/api/me";
            if failing.load(Ordering::SeqCst) {
                return Ok(answer(if me { 500 } else { 401 }, "secret body"));
            }
            let body = if me {
                json!({"id": "u_123", "email": "sam@example.com", "name": "Sam", "Plan": "pro"})
            } else {
                ollama_days()
            };
            Ok(answer(200, body.to_string()))
        }));
        let clock = Arc::new(Mutex::new(instant(NOW).unwrap()));
        let db = Db::in_memory().unwrap();
        let time = clock.clone();
        let usage = UsageService::new(
            config,
            db.clone(),
            UsageOptions {
                env: Arc::new(|name| (name == "OLLAMA_API_KEY").then(|| "sk-test".into())),
                now: Arc::new(move || *time.lock().unwrap()),
                probe,
                ..UsageOptions::new(fetch.clone())
            },
        )
        .unwrap();
        Setup {
            usage,
            db,
            clock,
            fetch,
            broken,
        }
    }

    fn setup(ollama: bool) -> Setup {
        setup_with(&config(ollama, false), None)
    }

    fn limit(window: &str, utilization: Option<f64>, resets_at: Option<String>) -> DriverEvent {
        DriverEvent::RateLimit {
            provider: "claude".into(),
            window: window.into(),
            utilization,
            resets_at,
            status: PlanStatus::Allowed,
        }
    }

    fn turn(cost: f64) -> DriverEvent {
        DriverEvent::TurnEnd {
            stop_reason: StopReason::EndTurn,
            result: None,
            cost_usd: Some(cost),
            tokens: Some(TokenUsage {
                input: 100,
                output: 20,
                cache_read: 50,
                cache_write: 10,
            }),
        }
    }

    #[test]
    fn keeps_plan_windows_across_restarts_until_they_reset() {
        let s = setup(false);
        s.usage
            .note_rate_limit(&limit("five_hour", Some(0.34), Some(later(3600))), NOW);
        let expected = PlanWindow {
            window: "five_hour".into(),
            label: "5-hour".into(),
            utilization: Some(0.34),
            resets_at: Some(later(3600)),
            status: PlanStatus::Allowed,
            seen_at: NOW.into(),
            source: PlanSource::Session,
        };
        let plan = s.usage.claude_plan();
        assert_eq!(plan.windows, std::slice::from_ref(&expected));
        assert_eq!(plan.last_seen_at.as_deref(), Some(NOW));

        let mut options = UsageOptions::new(s.fetch.clone());
        options.now = Arc::new(|| instant(NOW).unwrap());
        let again = UsageService::new(&config(false, false), s.db.clone(), options).unwrap();
        assert_eq!(again.claude_plan().windows, [expected]);
        s.pass(7200);
        assert!(s.usage.claude_plan().windows.is_empty());
    }

    #[test]
    fn adds_up_today_the_week_and_all_time() {
        let s = setup(false);
        s.usage.record_turn("amber", "cl", NOW, &turn(0.5));
        s.pass(2 * 86_400);
        s.usage
            .record_turn("amber", "cl", &later(2 * 86_400), &turn(2.0));
        s.usage
            .record_turn("hidden", "cl", &later(2 * 86_400), &turn(9.0));
        let rows = [UsageRow {
            name: "amber".into(),
            agent: "cl".into(),
            title: "t".into(),
            updated_at: NOW.into(),
            usage: UsageTotals {
                cost_usd: 2.5,
                turns: 2,
                ..Default::default()
            },
        }];
        let snap = s
            .usage
            .snapshot(&[("cl".into(), DriverKind::Claude)], &rows, true, true);
        let agent = &snap.agents[0];
        assert_eq!((agent.today.cost_usd, agent.today.turns), (2.0, 1));
        assert_eq!((agent.week.cost_usd, agent.week.turns), (2.5, 2));
        assert_eq!((agent.total.cost_usd, agent.total.turns), (2.5, 2));
        assert_eq!(snap.sessions[0].week.tokens.input, 200);
        assert!(snap.claude.is_some() && snap.ollama.is_none());
    }

    #[tokio::test]
    async fn reads_the_ollama_plan_and_drops_everything_personal() {
        let s = setup(true);
        s.usage.refresh_ollama().await;
        let o = s.usage.ollama().unwrap();
        assert_eq!(o.plan.as_deref(), Some("pro"));
        assert_eq!(o.total_requests, Some(412));
        assert_eq!(o.fetched_at.as_deref(), Some(NOW));
        assert_eq!(o.days.len(), 7);
        assert_eq!(
            o.days.last().unwrap(),
            &OllamaDay {
                date: "2026-11-13".into(),
                requests: 100
            }
        );
        let shown = serde_json::to_string(&o).unwrap();
        for secret in ["sam@example.com", "Sam", "u_123", "sk-test"] {
            assert!(!shown.contains(secret), "{secret}");
        }
        let asked: Vec<(String, String)> = s
            .fetch
            .requests()
            .iter()
            .map(|r| {
                let auth = r.headers[AUTHORIZATION].to_str().unwrap().to_owned();
                (r.url.to_string(), auth)
            })
            .collect();
        assert_eq!(
            asked,
            [
                ("https://ollama.com/api/me".into(), "Bearer sk-test".into()),
                (
                    "https://ollama.com/api/usage".into(),
                    "Bearer sk-test".into()
                ),
            ]
        );
        assert_eq!(
            s.usage.hint(false, true).as_deref(),
            Some("Usage: Ollama: Pro, 412 requests this week")
        );
    }

    #[tokio::test]
    async fn caches_ollama_for_ten_minutes() {
        let s = setup(true);
        s.usage.tick();
        s.usage.refresh_ollama().await;
        s.usage.tick();
        assert_eq!(s.fetch.requests().len(), 2);
        s.pass(11 * 60);
        s.usage.tick();
        s.usage.refresh_ollama().await;
        assert_eq!(s.fetch.requests().len(), 4);
    }

    #[tokio::test]
    async fn keeps_the_last_good_ollama_data_when_it_fails() {
        let s = setup(true);
        s.usage.refresh_ollama().await;
        s.broken.store(true, Ordering::SeqCst);
        s.usage.refresh_ollama().await;
        let o = s.usage.ollama().unwrap();
        assert_eq!(o.plan.as_deref(), Some("pro"));
        assert_eq!(
            o.error.as_deref(),
            Some("/api/me: HTTP 500; /api/usage: HTTP 401")
        );
    }

    #[tokio::test]
    async fn says_when_the_key_is_missing_and_is_absent_when_not_configured() {
        let mut keyless = config(true, false);
        keyless.usage.ollama_key_env = Some("NOPE".into());
        let s = setup_with(&keyless, None);
        s.usage.refresh_ollama().await;
        assert_eq!(
            s.usage.ollama().unwrap().error.as_deref(),
            Some("NOPE is not set")
        );
        assert!(s.fetch.requests().is_empty());

        let off = setup(false);
        off.usage.refresh_ollama().await;
        assert_eq!(off.usage.ollama(), None);
        assert_eq!(off.usage.hint(true, true), None);
        assert_eq!(
            off.usage.claude_plan(),
            ClaudePlan {
                probe: false,
                ..Default::default()
            }
        );
    }

    #[test]
    fn reads_the_usage_answer_in_the_shapes_seen() {
        let dates = |body: Value| {
            let (days, total) = parse_ollama_usage(&body)?;
            let dates: Vec<String> = days.into_iter().map(|d| d.date).collect();
            Some((dates, total))
        };
        let day = |d: &str| vec![d.to_owned()];
        assert_eq!(
            dates(json!([{"date": "2026-11-01", "request_count": 3}])),
            Some((day("2026-11-01"), 3))
        );
        assert_eq!(
            dates(
                json!({"days": [{"day": "2026-11-02", "request_count": 4}], "total_requests": 9})
            ),
            Some((day("2026-11-02"), 9))
        );
        let production = json!({"totals": {"request_count": 16}, "buckets": [
            {"from": "2026-11-08T00:00:00Z", "request_count": 11},
            {"from": "2026-11-15T00:00:00Z", "partial": true, "request_count": 5},
        ]});
        assert_eq!(
            dates(production),
            Some((vec!["2026-11-08".into(), "2026-11-15".into()], 16))
        );
        assert_eq!(dates(json!({"hello": "world"})), None);
    }

    fn probed(windows: &[(&str, f64, i64)], available: bool) -> Probe {
        let windows: Vec<(String, f64, String)> = windows
            .iter()
            .map(|(w, u, reset)| (w.to_string(), *u, later(*reset)))
            .collect();
        Arc::new(move || {
            Ok(Probed {
                subscription_type: Some("max".into()),
                available,
                windows: windows
                    .iter()
                    .map(|(w, u, reset)| Window {
                        window: w.clone(),
                        utilization: Some(*u),
                        resets_at: Some(reset.replace(".000Z", ".127357+00:00")),
                    })
                    .collect(),
            })
        })
    }

    #[tokio::test]
    async fn stores_probed_windows_with_a_derived_status() {
        let probe = probed(
            &[("seven_day", 0.85, 86_400), ("five_hour", 0.34, 3600)],
            true,
        );
        let s = setup_with(&config(false, true), Some(probe));
        s.usage.probe_claude().await;
        let plan = s.usage.claude_plan();
        assert_eq!(plan.subscription_type.as_deref(), Some("max"));
        assert_eq!(plan.source, Some(PlanSource::Probe));
        let windows: Vec<(&str, PlanStatus)> = plan
            .windows
            .iter()
            .map(|w| (w.label.as_str(), w.status))
            .collect();
        assert_eq!(
            windows,
            [
                ("5-hour", PlanStatus::Allowed),
                ("7-day", PlanStatus::Warning)
            ]
        );
        let hint = s.usage.hint(true, false).unwrap();
        assert!(
            hint.starts_with("Usage: Claude plan: 5-hour 34%, 7-day 85% (resets "),
            "{hint}"
        );

        // A live event for the same cycle keeps the probed utilization; the next cycle drops it.
        s.usage
            .note_rate_limit(&limit("seven_day", None, Some(later(86_400))), NOW);
        let seven = |s: &Setup| s.usage.claude_plan().windows[1].clone();
        assert_eq!(seven(&s).utilization, Some(0.85));
        s.usage
            .note_rate_limit(&limit("seven_day", None, Some(later(8 * 86_400))), NOW);
        assert_eq!(seven(&s).utilization, None);
    }

    #[tokio::test]
    async fn probes_every_fifteen_minutes() {
        let count = Arc::new(AtomicUsize::new(0));
        let counted = count.clone();
        let inner = probed(&[], false);
        let s = setup_with(
            &config(false, true),
            Some(Arc::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                inner()
            })),
        );
        s.usage.probe_claude().await;
        assert_eq!(s.usage.claude_plan().unavailable, Some(true));
        s.pass(5 * 60);
        s.usage.tick();
        assert_eq!(count.load(Ordering::SeqCst), 1);
        s.pass(16 * 60);
        s.usage.tick();
        s.usage.tick();
        s.usage.probe_claude().await;
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_failed_probe_changes_nothing() {
        let s = setup_with(
            &config(false, true),
            Some(Arc::new(|| Err("no such method".into()))),
        );
        s.usage.probe_claude().await;
        assert!(s.usage.claude_plan().windows.is_empty());
    }

    #[tokio::test]
    async fn asks_claude_itself_when_enabled() {
        let fake = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../test/fixtures/fake-claude.mjs");
        let mut config = config(false, true);
        config.agents = vec![Agent {
            id: "cl".into(),
            model: None,
            workspace: None,
            models: Vec::new(),
            description: None,
            default: false,
            kind: AgentKind::Claude {
                executable: Some(fake.display().to_string()),
                permission_mode: "default".into(),
                append_system_prompt: None,
            },
        }];
        let options = UsageOptions::new(Arc::new(FakeFetch::new(|_| Ok(answer(500, "")))));
        let usage = UsageService::new(&config, Db::in_memory().unwrap(), options).unwrap();
        usage.probe_claude().await;
        let plan = usage.claude_plan();
        assert_eq!(plan.subscription_type.as_deref(), Some("max"));
        assert_eq!(plan.windows[0].utilization, Some(0.34));
    }
}
