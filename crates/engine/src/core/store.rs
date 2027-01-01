//! Sessions, their event log, queues and subagents in SQLite. The tables and the JSON in them are those of
//! the TypeScript engine, so either can open the other's database.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, OptionalExtension, Result, Row, Transaction, TransactionBehavior};
use rusqlite::{named_params, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::leftovers::AgentProcess;
use crate::api::Caller;
use crate::api::{Error, ErrorCode};
use crate::db::Db;
use crate::drivers::DriverEvent;
use crate::types::{
    PendingRequest, SessionState, SubagentCounts, SubagentInfo, SubagentStatus, TokenUsage,
    UsageTotals,
};

/// What the event log holds: what drivers report, and what the engine adds.
#[derive(Debug, Clone, PartialEq)]
pub enum EventData {
    Driver(DriverEvent),
    /// What the agent was told.
    Prompt {
        text: String,
    },
    Note {
        text: String,
    },
    Answer {
        request_id: String,
        text: String,
    },
    /// Written by a newer or older engine.
    Unknown,
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum OwnEvent {
    Prompt { text: String },
    Note { text: String },
    Answer { request_id: String, text: String },
}

impl EventData {
    pub fn note(text: impl Into<String>) -> Self {
        Self::Note { text: text.into() }
    }

    pub fn read(json: &Value) -> Self {
        if let Ok(event) = DriverEvent::deserialize(json) {
            return Self::Driver(event);
        }
        match OwnEvent::deserialize(json) {
            Ok(OwnEvent::Prompt { text }) => Self::Prompt { text },
            Ok(OwnEvent::Note { text }) => Self::Note { text },
            Ok(OwnEvent::Answer { request_id, text }) => Self::Answer { request_id, text },
            Err(_) => Self::Unknown,
        }
    }

    fn write(self) -> Value {
        let json = match self {
            Self::Driver(event) => serde_json::to_value(event),
            Self::Prompt { text } => serde_json::to_value(OwnEvent::Prompt { text }),
            Self::Note { text } => serde_json::to_value(OwnEvent::Note { text }),
            Self::Answer { request_id, text } => {
                serde_json::to_value(OwnEvent::Answer { request_id, text })
            }
            Self::Unknown => Ok(Value::Null),
        };
        json.unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredEvent {
    pub seq: u64,
    pub at: String,
    /// As stored, whatever wrote it.
    pub event: Value,
}

impl StoredEvent {
    pub fn data(&self) -> EventData {
        EventData::read(&self.event)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionRow {
    pub name: String,
    pub agent: String,
    pub workspace: String,
    pub cwd: String,
    pub model: Option<String>,
    pub title: String,
    pub owner: Option<String>,
    pub state: SessionState,
    pub agent_session_id: Option<String>,
    pub pending: Option<PendingRequest>,
    pub created_at: String,
    pub updated_at: String,
    /// When the session entered its current `state`.
    pub state_since: Option<String>,
    pub last_activity: Option<String>,
    /// A restart cut the session's work short; it is continued by the next start or message.
    pub carry_on: bool,
    pub usage: UsageTotals,
}

impl SessionRow {
    pub fn open_to(&self, caller: &Caller) -> bool {
        caller.may_use(self.owner.as_deref(), &self.agent, &self.workspace)
    }
}

pub struct NewSession<'a> {
    pub name: &'a str,
    pub agent: &'a str,
    pub workspace: &'a str,
    pub cwd: &'a str,
    pub model: Option<&'a str>,
    pub title: &'a str,
    pub owner: Option<&'a str>,
    pub at: &'a str,
}

/// What to change in a session's row; everything left `None` stays.
#[derive(Debug, Clone, Default)]
pub struct Patch {
    pub state: Option<SessionState>,
    /// `Some(None)` clears it.
    pub pending: Option<Option<PendingRequest>>,
    pub agent_session_id: Option<String>,
    pub last_activity: Option<String>,
    pub carry_on: Option<bool>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRow {
    pub id: i64,
    pub text: String,
    pub at: String,
}

pub struct SubagentStart<'a> {
    /// Unique across sessions.
    pub id: &'a str,
    pub session: &'a str,
    pub description: Option<&'a str>,
    pub agent_type: Option<&'a str>,
    pub model: Option<&'a str>,
    pub at: &'a str,
}

const TABLES: &str = "
CREATE TABLE IF NOT EXISTS sessions (
  name TEXT PRIMARY KEY,
  agent TEXT NOT NULL,
  workspace TEXT NOT NULL,
  cwd TEXT NOT NULL,
  model TEXT,
  title TEXT NOT NULL,
  state TEXT NOT NULL,
  agent_session_id TEXT,
  pending TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  last_activity TEXT,
  owner TEXT
);
CREATE TABLE IF NOT EXISTS events (
  session TEXT NOT NULL,
  seq INTEGER NOT NULL,
  at TEXT NOT NULL,
  kind TEXT NOT NULL,
  data TEXT NOT NULL,
  PRIMARY KEY (session, seq)
);
CREATE TABLE IF NOT EXISTS subagents (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL,
  description TEXT NOT NULL,
  agent_type TEXT,
  model TEXT,
  status TEXT NOT NULL,
  started_at TEXT NOT NULL,
  ended_at TEXT
);
CREATE INDEX IF NOT EXISTS subagents_session ON subagents (session_id, status);
CREATE TABLE IF NOT EXISTS queued_messages (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  session TEXT NOT NULL,
  text TEXT NOT NULL,
  at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS queued_messages_session ON queued_messages (session, id);
CREATE TABLE IF NOT EXISTS agent_processes (
  session TEXT PRIMARY KEY,
  pid INTEGER NOT NULL,
  server INTEGER NOT NULL,
  started_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS agent_defaults (
  agent TEXT PRIMARY KEY,
  model TEXT NOT NULL,
  updated_at TEXT NOT NULL,
  updated_by TEXT
);
";

/// Columns added since the first release, in the order they were.
const ADDED_COLUMNS: [(&str, &str); 9] = [
    ("owner", "owner TEXT"),
    ("carry_on", "carry_on INTEGER NOT NULL DEFAULT 0"),
    ("state_since", "state_since TEXT"),
    ("turns", "turns INTEGER NOT NULL DEFAULT 0"),
    ("cost_usd", "cost_usd REAL NOT NULL DEFAULT 0"),
    ("tokens_input", "tokens_input INTEGER NOT NULL DEFAULT 0"),
    ("tokens_output", "tokens_output INTEGER NOT NULL DEFAULT 0"),
    (
        "tokens_cache_read",
        "tokens_cache_read INTEGER NOT NULL DEFAULT 0",
    ),
    (
        "tokens_cache_write",
        "tokens_cache_write INTEGER NOT NULL DEFAULT 0",
    ),
];

pub fn migrate(conn: &Connection) -> Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    tx.execute_batch(TABLES)?;
    let columns: BTreeSet<String> = tx
        .prepare("SELECT name FROM pragma_table_info('sessions')")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_>>()?;
    for (name, definition) in ADDED_COLUMNS {
        if columns.contains(name) {
            continue;
        }
        tx.execute_batch(&format!("ALTER TABLE sessions ADD COLUMN {definition}"))?;
        if name == "state_since" {
            tx.execute_batch("UPDATE sessions SET state_since = updated_at")?;
        }
    }
    tx.commit()
}

/// Per turn. A nonsense count from an agent must not overflow the total, which would make the row unreadable.
const MOST_TOKENS: u64 = 1 << 50;

impl From<rusqlite::Error> for Error {
    fn from(err: rusqlite::Error) -> Self {
        Self::new(
            ErrorCode::Internal,
            format!("switchboard could not use its database: {err}"),
        )
    }
}

#[derive(Clone)]
pub struct SessionStore(Db);

impl SessionStore {
    pub fn new(db: Db) -> Result<Self> {
        migrate(&db.lock())?;
        Ok(Self(db))
    }

    pub fn read<T>(&self, f: impl FnOnce(&Rows<'_>) -> Result<T>) -> Result<T> {
        f(&Rows(&self.0.lock()))
    }

    /// Everything `f` writes happens, or nothing of it: also when the engine is killed halfway.
    pub fn write<T, E: From<rusqlite::Error>>(
        &self,
        f: impl FnOnce(&Rows<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let conn = self.0.lock();
        let tx = Transaction::new_unchecked(&conn, TransactionBehavior::Immediate)?;
        let done = f(&Rows(&tx))?;
        tx.commit()?;
        Ok(done)
    }
}

pub struct Rows<'c>(&'c Connection);

impl Rows<'_> {
    pub fn create(&self, s: &NewSession<'_>) -> Result<()> {
        self.0
            .prepare_cached(
                "INSERT INTO sessions (name, agent, workspace, cwd, model, title, owner, state,
                   created_at, updated_at, state_since)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'starting', ?8, ?8, ?8)",
            )?
            .execute(params![
                s.name,
                s.agent,
                s.workspace,
                s.cwd,
                s.model,
                s.title,
                s.owner,
                s.at
            ])?;
        Ok(())
    }

    pub fn get(&self, name: &str) -> Result<Option<SessionRow>> {
        self.0
            .prepare_cached("SELECT * FROM sessions WHERE name = ?")?
            .query_row([name], session_row)
            .optional()
    }

    pub fn list(&self, state: Option<SessionState>) -> Result<Vec<SessionRow>> {
        self.0
            .prepare_cached(
                "SELECT * FROM sessions WHERE ?1 IS NULL OR state = ?1 ORDER BY created_at, name",
            )?
            .query_map([state.map(SessionState::as_str)], session_row)?
            .collect()
    }

    pub fn names(&self) -> Result<BTreeSet<String>> {
        self.0
            .prepare_cached("SELECT name FROM sessions")?
            .query_map([], |r| r.get(0))?
            .collect()
    }

    /// Fails with `QueryReturnedNoRows` when there is no such session.
    pub fn update(&self, name: &str, patch: &Patch) -> Result<()> {
        let pending = patch
            .pending
            .as_ref()
            .map(|p| p.as_ref().and_then(|p| serde_json::to_string(p).ok()));
        let changed = self
            .0
            .prepare_cached(
                "UPDATE sessions SET
                   state_since = CASE WHEN :state IS NULL OR state = :state THEN state_since
                     ELSE COALESCE(:updated_at, updated_at) END,
                   state = COALESCE(:state, state),
                   pending = CASE WHEN :set_pending THEN :pending ELSE pending END,
                   agent_session_id = COALESCE(:agent_session_id, agent_session_id),
                   last_activity = COALESCE(:last_activity, last_activity),
                   carry_on = COALESCE(:carry_on, carry_on),
                   updated_at = COALESCE(:updated_at, updated_at)
                 WHERE name = :name",
            )?
            .execute(named_params! {
                ":name": name,
                ":state": patch.state.map(SessionState::as_str),
                ":set_pending": pending.is_some(),
                ":pending": pending.flatten(),
                ":agent_session_id": patch.agent_session_id,
                ":last_activity": patch.last_activity,
                ":carry_on": patch.carry_on,
                ":updated_at": patch.updated_at,
            })?;
        if changed == 0 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        Ok(())
    }

    /// Deletes the session with everything kept about it.
    pub fn remove(&self, name: &str) -> Result<()> {
        for sql in [
            "DELETE FROM events WHERE session = ?",
            "DELETE FROM subagents WHERE session_id = ?",
            "DELETE FROM queued_messages WHERE session = ?",
            "DELETE FROM agent_processes WHERE session = ?",
            "DELETE FROM sessions WHERE name = ?",
        ] {
            self.0.execute(sql, [name])?;
        }
        let has_usage: bool = self.0.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'usage_turns')",
            [],
            |r| r.get(0),
        )?;
        if has_usage {
            self.0
                .execute("DELETE FROM usage_turns WHERE session = ?", [name])?;
        }
        Ok(())
    }

    /// Counts one finished turn and adds what the agent reported for it.
    pub fn add_turn(
        &self,
        name: &str,
        cost_usd: Option<f64>,
        tokens: Option<TokenUsage>,
    ) -> Result<()> {
        let t = tokens.unwrap_or_default();
        self.0
            .prepare_cached(
                "UPDATE sessions SET turns = turns + 1, cost_usd = cost_usd + ?,
                   tokens_input = tokens_input + ?, tokens_output = tokens_output + ?,
                   tokens_cache_read = tokens_cache_read + ?, tokens_cache_write = tokens_cache_write + ?
                 WHERE name = ?",
            )?
            .execute(params![
                cost_usd.filter(|c| c.is_finite()).unwrap_or(0.0),
                t.input.min(MOST_TOKENS),
                t.output.min(MOST_TOKENS),
                t.cache_read.min(MOST_TOKENS),
                t.cache_write.min(MOST_TOKENS),
                name
            ])?;
        Ok(())
    }

    pub fn note_process(&self, p: &AgentProcess) -> Result<()> {
        self.0
            .prepare_cached(
                "INSERT OR REPLACE INTO agent_processes (session, pid, server, started_at)
                 VALUES (?, ?, ?, ?)",
            )?
            .execute(params![p.session, p.pid, p.server, p.started_at])?;
        Ok(())
    }

    pub fn processes(&self) -> Result<Vec<AgentProcess>> {
        self.0
            .prepare_cached("SELECT session, pid, server, started_at FROM agent_processes")?
            .query_map([], |r| {
                Ok(AgentProcess {
                    session: r.get(0)?,
                    pid: r.get(1)?,
                    server: r.get(2)?,
                    started_at: r.get(3)?,
                })
            })?
            .collect()
    }

    pub fn forget_process(&self, p: &AgentProcess) -> Result<()> {
        self.0
            .prepare_cached("DELETE FROM agent_processes WHERE session = ? AND pid = ?")?
            .execute(params![p.session, p.pid])?;
        Ok(())
    }

    /// Starts a subagent, or refreshes the details of one already running.
    pub fn start_subagent(&self, s: &SubagentStart<'_>) -> Result<()> {
        self.0
            .prepare_cached(
                "INSERT INTO subagents (id, session_id, description, agent_type, model, status, started_at)
                 VALUES (?, ?, ?, ?, ?, 'running', ?)
                 ON CONFLICT(id) DO UPDATE SET
                   description = CASE WHEN excluded.description <> '' THEN excluded.description
                     ELSE description END,
                   agent_type = COALESCE(excluded.agent_type, agent_type),
                   model = COALESCE(excluded.model, model),
                   started_at = CASE WHEN status = 'running' THEN started_at ELSE excluded.started_at END,
                   ended_at = NULL,
                   status = 'running'",
            )?
            .execute(params![
                s.id,
                s.session,
                s.description.unwrap_or_default(),
                s.agent_type,
                s.model,
                s.at
            ])?;
        Ok(())
    }

    /// Does nothing when it is unknown or already ended.
    pub fn end_subagent(&self, id: &str, status: SubagentStatus, at: &str) -> Result<()> {
        self.0
            .prepare_cached(
                "UPDATE subagents SET status = ?, ended_at = ? WHERE id = ? AND status = 'running'",
            )?
            .execute(params![subagent_status(status), at, id])?;
        Ok(())
    }

    pub fn stop_subagents(&self, session: &str, at: &str) -> Result<()> {
        self.0
            .prepare_cached(
                "UPDATE subagents SET status = 'stopped', ended_at = ?
                 WHERE status = 'running' AND session_id = ?",
            )?
            .execute([at, session])?;
        Ok(())
    }

    /// Sessions that never had one are absent.
    pub fn subagent_counts(&self) -> Result<BTreeMap<String, SubagentCounts>> {
        self.0
            .prepare_cached(
                "SELECT session_id, SUM(status = 'running'), COUNT(*) FROM subagents GROUP BY session_id",
            )?
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    SubagentCounts {
                        running: r.get(1)?,
                        total: r.get(2)?,
                    },
                ))
            })?
            .collect()
    }

    pub fn running_subagents(&self, session: &str) -> Result<u32> {
        self.0
            .prepare_cached(
                "SELECT COUNT(*) FROM subagents WHERE session_id = ? AND status = 'running'",
            )?
            .query_row([session], |r| r.get(0))
    }

    /// Running ones first, oldest start first, then at most `finished` of the most recently finished.
    pub fn subagents(&self, session: &str, finished: u32) -> Result<Vec<SubagentInfo>> {
        let mut running = self.0.prepare_cached(
            "SELECT * FROM subagents WHERE session_id = ? AND status = 'running' ORDER BY started_at, id",
        )?;
        let mut done = self.0.prepare_cached(
            "SELECT * FROM subagents WHERE session_id = ? AND status <> 'running'
             ORDER BY ended_at DESC, id LIMIT ?",
        )?;
        running
            .query_map([session], subagent_info)?
            .chain(done.query_map(params![session, finished], subagent_info)?)
            .collect()
    }

    pub fn enqueue(&self, session: &str, text: &str, at: &str) -> Result<i64> {
        self.0
            .prepare_cached("INSERT INTO queued_messages (session, text, at) VALUES (?, ?, ?)")?
            .execute([session, text, at])?;
        Ok(self.0.last_insert_rowid())
    }

    /// Oldest first.
    pub fn queue(&self, session: &str) -> Result<Vec<QueuedRow>> {
        self.0
            .prepare_cached(
                "SELECT id, text, at FROM queued_messages WHERE session = ? ORDER BY id",
            )?
            .query_map([session], |r| {
                Ok(QueuedRow {
                    id: r.get(0)?,
                    text: r.get(1)?,
                    at: r.get(2)?,
                })
            })?
            .collect()
    }

    pub fn queue_count(&self, session: &str) -> Result<u32> {
        self.0
            .prepare_cached("SELECT COUNT(*) FROM queued_messages WHERE session = ?")?
            .query_row([session], |r| r.get(0))
    }

    pub fn queue_counts(&self) -> Result<BTreeMap<String, u32>> {
        self.0
            .prepare_cached("SELECT session, COUNT(*) FROM queued_messages GROUP BY session")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    pub fn is_queued(&self, id: i64) -> Result<bool> {
        self.0
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM queued_messages WHERE id = ?)")?
            .query_row([id], |r| r.get(0))
    }

    /// Removes and returns the whole queue, oldest first.
    pub fn take_queue(&self, session: &str) -> Result<Vec<QueuedRow>> {
        let rows = self.queue(session)?;
        self.clear_queue(session)?;
        Ok(rows)
    }

    /// Puts rows taken with `take_queue` back in their old places.
    pub fn restore_queue(&self, session: &str, rows: &[QueuedRow]) -> Result<()> {
        let mut insert = self.0.prepare_cached(
            "INSERT OR REPLACE INTO queued_messages (id, session, text, at) VALUES (?, ?, ?, ?)",
        )?;
        for row in rows {
            insert.execute(params![row.id, session, row.text, row.at])?;
        }
        Ok(())
    }

    pub fn clear_queue(&self, session: &str) -> Result<()> {
        self.0
            .prepare_cached("DELETE FROM queued_messages WHERE session = ?")?
            .execute([session])?;
        Ok(())
    }

    pub fn agent_defaults(&self) -> Result<BTreeMap<String, String>> {
        self.0
            .prepare_cached("SELECT agent, model FROM agent_defaults")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    pub fn set_agent_default(
        &self,
        agent: &str,
        model: &str,
        at: &str,
        by: Option<&str>,
    ) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO agent_defaults (agent, model, updated_at, updated_by)
             VALUES (?, ?, ?, ?)",
            params![agent, model, at, by],
        )?;
        Ok(())
    }

    pub fn clear_agent_default(&self, agent: &str) -> Result<()> {
        self.0
            .execute("DELETE FROM agent_defaults WHERE agent = ?", [agent])?;
        Ok(())
    }

    /// Events are numbered from 1 in each session.
    pub fn append_event(&self, session: &str, at: &str, data: EventData) -> Result<u64> {
        let seq = self.last_seq(session)? + 1;
        let json = data.write();
        self.0
            .prepare_cached(
                "INSERT INTO events (session, seq, at, kind, data) VALUES (?, ?, ?, ?, ?)",
            )?
            .execute(params![
                session,
                signed(seq),
                at,
                json["type"].as_str().unwrap_or("unknown"),
                json.to_string()
            ])?;
        Ok(seq)
    }

    pub fn last_seq(&self, session: &str) -> Result<u64> {
        self.0
            .prepare_cached("SELECT COALESCE(MAX(seq), 0) FROM events WHERE session = ?")?
            .query_row([session], |r| r.get(0))
    }

    pub fn last_prompt_seq(&self, session: &str) -> Result<Option<u64>> {
        self.0
            .prepare_cached("SELECT MAX(seq) FROM events WHERE session = ? AND kind = 'prompt'")?
            .query_row([session], |r| r.get(0))
    }

    /// Whether anything, and anything a waiter should hear of at once, happened after `seq`.
    pub fn news_after(&self, session: &str, seq: u64) -> Result<News> {
        self.0
            .prepare_cached(
                "SELECT COUNT(*) > 0, COALESCE(MAX(kind = 'turn_end' OR (kind = 'error'
                   AND json_valid(data) AND json_extract(data, '$.fatal') = 1)), 0)
                 FROM events WHERE session = ? AND seq > ?",
            )?
            .query_row(params![session, signed(seq)], |r| {
                Ok(News {
                    any: r.get(0)?,
                    turn_over: r.get(1)?,
                })
            })
    }

    pub fn events_after(&self, session: &str, seq: u64) -> Result<Vec<StoredEvent>> {
        self.events_page(session, seq, u32::MAX)
    }

    pub fn events_page(&self, session: &str, since: u64, limit: u32) -> Result<Vec<StoredEvent>> {
        self.0
            .prepare_cached(
                "SELECT seq, at, data FROM events WHERE session = ? AND seq > ? ORDER BY seq LIMIT ?",
            )?
            .query_map(params![session, signed(since), limit], stored_event)?
            .collect()
    }

    /// The newest `limit`, oldest of them first.
    pub fn last_events(&self, session: &str, limit: u32) -> Result<Vec<StoredEvent>> {
        let mut events: Vec<StoredEvent> = self
            .0
            .prepare_cached(
                "SELECT seq, at, data FROM events WHERE session = ? ORDER BY seq DESC LIMIT ?",
            )?
            .query_map(params![session, limit], stored_event)?
            .collect::<Result<_>>()?;
        events.reverse();
        Ok(events)
    }

    /// The last prompt, when nothing shows that the agent acted on it.
    pub fn unanswered_prompt(&self, session: &str) -> Result<Option<String>> {
        let Some(seq) = self.last_prompt_seq(session)? else {
            return Ok(None);
        };
        let acted: bool = self
            .0
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM events WHERE session = ? AND seq > ?
                   AND kind NOT IN ('session', 'note', 'error'))",
            )?
            .query_row(params![session, signed(seq)], |r| r.get(0))?;
        if acted {
            return Ok(None);
        }
        let prompt = self.events_page(session, seq.saturating_sub(1), 1)?;
        Ok(prompt.first().and_then(|e| match e.data() {
            EventData::Prompt { text } => Some(text),
            _ => None,
        }))
    }
}

pub struct News {
    pub any: bool,
    /// A turn ended or the agent died.
    pub turn_over: bool,
}

/// A caller's cursor can be any number; SQLite's integers are signed.
fn signed(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn stored_event(r: &Row<'_>) -> Result<StoredEvent> {
    let data: String = r.get(2)?;
    Ok(StoredEvent {
        seq: r.get(0)?,
        at: r.get(1)?,
        event: serde_json::from_str(&data).unwrap_or_default(),
    })
}

fn session_row(r: &Row<'_>) -> Result<SessionRow> {
    let state: String = r.get("state")?;
    let pending: Option<String> = r.get("pending")?;
    Ok(SessionRow {
        name: r.get("name")?,
        agent: r.get("agent")?,
        workspace: r.get("workspace")?,
        cwd: r.get("cwd")?,
        model: r.get("model")?,
        title: r.get("title")?,
        owner: r.get("owner")?,
        state: SessionState::parse(&state).unwrap_or(SessionState::Failed),
        agent_session_id: r.get("agent_session_id")?,
        pending: pending.and_then(|json| serde_json::from_str(&json).ok()),
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
        state_since: r.get("state_since")?,
        last_activity: r.get("last_activity")?,
        carry_on: r.get("carry_on")?,
        usage: UsageTotals {
            tokens: TokenUsage {
                input: r.get("tokens_input")?,
                output: r.get("tokens_output")?,
                cache_read: r.get("tokens_cache_read")?,
                cache_write: r.get("tokens_cache_write")?,
            },
            cost_usd: r.get("cost_usd")?,
            turns: r.get("turns")?,
        },
    })
}

fn subagent_info(r: &Row<'_>) -> Result<SubagentInfo> {
    let status: String = r.get("status")?;
    Ok(SubagentInfo {
        id: r.get("id")?,
        description: r.get("description")?,
        agent_type: r.get("agent_type")?,
        model: r.get("model")?,
        status: match status.as_str() {
            "running" => SubagentStatus::Running,
            "completed" => SubagentStatus::Completed,
            "failed" => SubagentStatus::Failed,
            _ => SubagentStatus::Stopped,
        },
        started_at: r.get("started_at")?,
        ended_at: r.get("ended_at")?,
    })
}

fn subagent_status(status: SubagentStatus) -> &'static str {
    match status {
        SubagentStatus::Running => "running",
        SubagentStatus::Completed => "completed",
        SubagentStatus::Failed => "failed",
        SubagentStatus::Stopped => "stopped",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> SessionStore {
        SessionStore::new(Db::in_memory().unwrap()).unwrap()
    }

    fn add(rows: &Rows<'_>, name: &str) -> Result<()> {
        rows.create(&NewSession {
            name,
            agent: "fake",
            workspace: "main",
            cwd: "/tmp",
            model: None,
            title: "a title",
            owner: None,
            at: "2026-01-01T00:00:00.000Z",
        })
    }

    #[test]
    fn events_are_numbered_per_session_from_one() {
        let seqs = store().write(|rows| {
            let note = |name| rows.append_event(name, "t", EventData::note("n"));
            Ok::<_, rusqlite::Error>([note("a")?, note("a")?, note("b")?, note("a")?])
        });
        assert_eq!(seqs.unwrap(), [1, 2, 1, 3]);
    }

    #[test]
    fn a_failed_step_leaves_nothing_behind() {
        let store = store();
        let failed = store.write(|rows| {
            add(rows, "otter")?;
            rows.enqueue("otter", "hi", "t")?;
            add(rows, "otter")
        });
        assert!(failed.is_err());
        assert_eq!(store.read(|rows| rows.get("otter")).unwrap(), None);
        assert_eq!(store.read(|rows| rows.queue_count("otter")).unwrap(), 0);
    }

    #[test]
    fn messages_go_back_to_their_old_place_in_the_queue() {
        let texts = store().write(|rows| {
            rows.enqueue("otter", "one", "t")?;
            rows.enqueue("otter", "two", "t")?;
            let taken = rows.take_queue("otter")?;
            assert_eq!(rows.queue_count("otter")?, 0);
            rows.enqueue("otter", "three", "t")?;
            rows.restore_queue("otter", &taken)?;
            let queue = rows.queue("otter")?;
            Ok::<_, rusqlite::Error>(queue.into_iter().map(|q| q.text).collect::<Vec<_>>())
        });
        assert_eq!(texts.unwrap(), ["one", "two", "three"]);
    }

    #[test]
    fn a_removed_session_takes_everything_of_it_along() {
        let store = store();
        store
            .write(|rows| {
                for name in ["otter", "heron"] {
                    add(rows, name)?;
                    rows.append_event(name, "t", EventData::note("n"))?;
                    rows.enqueue(name, "hi", "t")?;
                    rows.start_subagent(&SubagentStart {
                        id: &format!("{name}:a"),
                        session: name,
                        description: None,
                        agent_type: None,
                        model: None,
                        at: "t",
                    })?;
                }
                rows.remove("otter")
            })
            .unwrap();
        let left = |name: &str| {
            store.read(|rows| {
                let subagents = rows.running_subagents(name)?;
                Ok((rows.last_seq(name)?, rows.queue_count(name)?, subagents))
            })
        };
        assert_eq!(left("otter").unwrap(), (0, 0, 0));
        assert_eq!(left("heron").unwrap(), (1, 1, 1));
    }

    #[test]
    fn nonsense_from_an_agent_does_not_spoil_the_totals() {
        let row = store().write(|rows| {
            add(rows, "otter")?;
            let huge = TokenUsage {
                input: u64::MAX,
                ..TokenUsage::default()
            };
            rows.add_turn("otter", Some(f64::NAN), Some(huge))?;
            rows.add_turn("otter", Some(0.5), None)?;
            rows.get("otter")
        });
        let usage = row.unwrap().unwrap().usage;
        assert_eq!((usage.turns, usage.cost_usd), (2, 0.5));
    }
}
