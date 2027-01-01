//! OpenCode runs subagents in the background: its `task` tool call completes the moment the child session
//! is launched. Each subagent is a child session in OpenCode's own SQLite database, which records when it
//! became busy and when it went idle again, so that is where the real lifetime is read from (read-only,
//! never written). Any surprise (missing file, other schema, repeated read errors) makes the watcher
//! unavailable and the caller falls back to the tool call's own lifecycle.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, ErrorCode, OpenFlags};

use super::DriverEvent;
use crate::types::SubagentStatus;

const MAX_READ_FAILURES: u32 = 10;
const BUSY_TIMEOUT: Duration = Duration::from_millis(500);
const COLUMNS: [&str; 10] = [
    "id",
    "parent_id",
    "title",
    "agent",
    "model",
    "time_created",
    "time_busy",
    "time_idle",
    "idle_outcome",
    "time_archived",
];

#[derive(Debug, Clone)]
pub struct WatchOptions {
    /// Default: where OpenCode itself keeps it.
    pub db_path: Option<PathBuf>,
    /// Poll interval while subagents are running.
    pub poll: Duration,
    /// How long a launch waits for its child session before the tool call is trusted on its own.
    pub grace: Duration,
}

impl Default for WatchOptions {
    fn default() -> Self {
        Self {
            db_path: None,
            poll: Duration::from_millis(2_500),
            grace: Duration::from_secs(15),
        }
    }
}

pub fn is_opencode(agent_name: Option<&str>, command: &[String]) -> bool {
    agent_name.is_some_and(|name| name.to_ascii_lowercase().contains("opencode"))
        || command
            .first()
            .is_some_and(|c| Path::new(c).file_name().is_some_and(|f| f == "opencode"))
}

/// Where OpenCode keeps its database, by the environment the agent runs in.
pub(super) fn default_db_path(env: impl Fn(&str) -> Option<String>) -> PathBuf {
    let data = env("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env("HOME").unwrap_or_default())
                .join(".local")
                .join("share")
        });
    data.join("opencode").join("opencode.db")
}

pub(super) struct ChildRow {
    id: String,
    parent_id: Option<String>,
    title: Option<String>,
    agent: Option<String>,
    model: Option<String>,
    time_busy: Option<i64>,
    time_idle: Option<i64>,
    idle_outcome: Option<String>,
    time_archived: Option<i64>,
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(BUSY_TIMEOUT)?;
    Ok(db)
}

pub(super) fn read_children(
    path: &Path,
    root: &str,
    since_ms: i64,
) -> rusqlite::Result<Vec<ChildRow>> {
    let db = open(path)?;
    let columns = COLUMNS.map(|c| format!("s.{c}")).join(", ");
    let mut query = db.prepare(&format!(
        "WITH RECURSIVE tree(id) AS (
           SELECT id FROM session_v2 WHERE parent_id = ?1
           UNION
           SELECT s.id FROM session_v2 s JOIN tree t ON s.parent_id = t.id
         )
         SELECT {columns} FROM session_v2 s JOIN tree ON tree.id = s.id
         WHERE s.time_created >= ?2 ORDER BY s.time_created, s.id LIMIT 1000"
    ))?;
    let rows = query.query_map((root, since_ms), |row| {
        Ok(ChildRow {
            id: row.get(0)?,
            parent_id: row.get(1)?,
            title: row.get(2)?,
            agent: row.get(3)?,
            model: row.get(4)?,
            time_busy: row.get(6)?,
            time_idle: row.get(7)?,
            idle_outcome: row.get(8)?,
            time_archived: row.get(9)?,
        })
    })?;
    rows.collect()
}

fn schema_matches(path: &Path) -> rusqlite::Result<bool> {
    let db = open(path)?;
    let mut query = db.prepare("SELECT name FROM pragma_table_info('session_v2')")?;
    let have: BTreeSet<String> = query
        .query_map((), |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(COLUMNS.iter().all(|c| have.contains(*c)))
}

fn model_id(raw: &str) -> Option<String> {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(parsed) => parsed.get("id")?.as_str().map(str::to_owned),
        Err(_) => Some(raw.to_owned()),
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
struct Details {
    description: Option<String>,
    agent_type: Option<String>,
    model: Option<String>,
}

impl ChildRow {
    fn details(&self) -> Details {
        let filled = |v: &Option<String>| v.clone().filter(|v| !v.is_empty());
        Details {
            description: filled(&self.title),
            agent_type: filled(&self.agent),
            model: self.model.as_deref().and_then(model_id),
        }
    }

    fn running(&self) -> bool {
        self.time_archived.is_none_or(|t| t == 0)
            && self
                .time_idle
                .is_none_or(|idle| Some(idle) < self.time_busy)
    }

    fn outcome(&self) -> SubagentStatus {
        let outcome = self.idle_outcome.as_deref().filter(|o| !o.is_empty());
        match outcome {
            Some(o)
                if ["succeeded", "success", "completed", "ok"]
                    .iter()
                    .any(|s| o.eq_ignore_ascii_case(s)) =>
            {
                SubagentStatus::Completed
            }
            None if self.time_archived.is_some_and(|t| t != 0) => SubagentStatus::Stopped,
            _ => SubagentStatus::Failed,
        }
    }
}

fn event(id: &str, status: SubagentStatus, details: Details) -> DriverEvent {
    DriverEvent::Subagent {
        id: id.to_owned(),
        status,
        description: details.description,
        agent_type: details.agent_type,
        model: details.model,
    }
}

/// What the watcher asks of its caller, in order.
pub(super) enum Action {
    Emit(DriverEvent),
    /// A child session showed up for this launch: the tool call is no longer needed.
    Link(String),
    /// None showed up: the tool call is the record.
    Fallback(String),
}

#[derive(PartialEq)]
enum State {
    Unprobed,
    Ready,
    Unavailable,
}

enum Known {
    Running(Details),
    Done,
}

pub(super) struct Watcher {
    db_path: PathBuf,
    grace: Duration,
    since_ms: i64,
    known: BTreeMap<String, Known>,
    launches: VecDeque<(String, Instant)>,
    state: State,
    failures: u32,
}

impl Watcher {
    pub(super) fn new(db_path: PathBuf, grace: Duration) -> Self {
        Self {
            db_path,
            grace,
            since_ms: jiff::Timestamp::now().as_millisecond(),
            known: BTreeMap::new(),
            launches: VecDeque::new(),
            state: State::Unprobed,
            failures: 0,
        }
    }

    /// True when OpenCode's record can be read and has the shape this watcher knows.
    pub(super) fn available(&mut self) -> bool {
        if self.state == State::Unprobed {
            match schema_matches(&self.db_path) {
                Ok(true) => self.state = State::Ready,
                Ok(false) => {
                    self.report("its session table does not have the expected columns");
                    self.state = State::Unavailable;
                }
                Err(err) if is_busy(&err) => return false,
                Err(err) => {
                    if !is_unreadable(&err) {
                        self.report(&err.to_string());
                    }
                    self.state = State::Unavailable;
                }
            }
        }
        self.state == State::Ready
    }

    pub(super) fn expect(&mut self, launch: String) {
        self.launches.push_back((launch, Instant::now()));
    }

    pub(super) fn withdraw(&mut self, launch: &str) {
        self.launches.retain(|(id, _)| id != launch);
    }

    /// The turn was interrupted: running children count as stopped (the manager records that) and stay
    /// ignored.
    pub(super) fn abandon(&mut self) -> Vec<Action> {
        for known in self.known.values_mut() {
            *known = Known::Done;
        }
        self.launches
            .drain(..)
            .map(|(id, _)| Action::Link(id))
            .collect()
    }

    /// Where to read from, when there is something to watch.
    pub(super) fn wanted(&self) -> Option<(PathBuf, i64)> {
        let busy = !self.launches.is_empty()
            || self.known.values().any(|k| matches!(k, Known::Running(_)));
        (self.state == State::Ready && busy).then(|| (self.db_path.clone(), self.since_ms))
    }

    /// Takes in one read of the children of `root`.
    pub(super) fn apply(
        &mut self,
        read: rusqlite::Result<Vec<ChildRow>>,
        root: &str,
    ) -> Vec<Action> {
        let mut actions = Vec::new();
        match read {
            Ok(rows) => {
                self.failures = 0;
                self.take_in(rows, root, &mut actions);
            }
            Err(err) => {
                self.failures += 1;
                let text = err.to_string();
                let schema = text.contains("no such table") || text.contains("no such column");
                if schema || self.failures >= MAX_READ_FAILURES {
                    self.give_up(&text, &mut actions);
                    return actions;
                }
            }
        }
        let grace = self.grace;
        self.launches.retain(|(id, at)| {
            let late = at.elapsed() >= grace;
            if late {
                actions.push(Action::Fallback(id.clone()));
            }
            !late
        });
        actions
    }

    fn take_in(&mut self, rows: Vec<ChildRow>, root: &str, actions: &mut Vec<Action>) {
        let mut seen = BTreeSet::new();
        for row in rows {
            seen.insert(row.id.clone());
            let known = self.known.get(&row.id);
            if matches!(known, Some(Known::Done)) || row.time_busy.is_none() {
                continue;
            }
            let running = row.running();
            let details = row.details();
            let changed = match known {
                Some(Known::Running(before)) => running && *before != details,
                _ => {
                    if row.parent_id.as_deref() == Some(root)
                        && let Some((launch, _)) = self.launches.pop_front()
                    {
                        actions.push(Action::Link(launch));
                    }
                    true
                }
            };
            if changed {
                actions.push(Action::Emit(event(
                    &row.id,
                    SubagentStatus::Running,
                    details.clone(),
                )));
                self.known
                    .insert(row.id.clone(), Known::Running(details.clone()));
            }
            if !running {
                actions.push(Action::Emit(event(
                    &row.id,
                    row.outcome(),
                    Details::default(),
                )));
                self.known.insert(row.id, Known::Done);
            }
        }
        self.stop_running(|id| !seen.contains(id), actions);
    }

    fn stop_running(&mut self, which: impl Fn(&str) -> bool, actions: &mut Vec<Action>) {
        for (id, known) in &mut self.known {
            if matches!(known, Known::Running(_)) && which(id) {
                actions.push(Action::Emit(event(
                    id,
                    SubagentStatus::Stopped,
                    Details::default(),
                )));
                *known = Known::Done;
            }
        }
    }

    fn give_up(&mut self, why: &str, actions: &mut Vec<Action>) {
        self.report(why);
        self.state = State::Unavailable;
        self.stop_running(|_| true, actions);
        actions.extend(self.launches.drain(..).map(|(id, _)| Action::Fallback(id)));
    }

    fn report(&self, why: &str) {
        tracing::warn!("OpenCode subagent watcher disabled ({why}); using tool calls instead");
    }
}

fn is_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

fn is_unreadable(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::CannotOpen | ErrorCode::PermissionDenied | ErrorCode::ReadOnly)
    )
}
