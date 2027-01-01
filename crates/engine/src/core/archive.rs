//! Old sessions become markdown summaries plus a line in `index.jsonl`, and leave the database.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::config::{AgentKind, Config};
use crate::core::usage::{SingleFlight, Timer, soon};
use crate::db::Db;
use crate::drivers::{AgentSession, DriverEvent, DriverStart, Drivers};
use crate::time;
use crate::types::{PendingRequest, StopReason};

const FIRST_RUN: Duration = Duration::from_secs(10 * 60);
const INTERVAL: Duration = Duration::from_secs(24 * 3600);
const SUMMARIZER_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const EVENTS_BUDGET: usize = 50_000;
const NATIVE_BUDGET: usize = 100_000;
/// A longer line of a transcript, an image for example, is skipped instead of read into memory.
const LONGEST_LINE: u64 = 8 * 1024 * 1024;
const ITEM_CHARS: usize = 6_000;
const RESULT_CHARS: usize = 300;
const OUTLINE_PROMPT_CHARS: usize = 200;
const OUTLINE_MAX: usize = 100;
pub const INDEX: &str = "index.jsonl";

const INSTRUCTIONS: &str = "You are archiving a finished coding-agent session. Read the transcript below and write a detailed, factual summary in markdown. Use only what the transcript shows: do not invent anything, and say so when something is unknown. Do not use any tools.

Start with an abstract of 2-3 sentences, wrapped exactly like this:
<abstract>
...
</abstract>

Then write these sections in order as level-2 headings (\"None.\" when a section has nothing):
## Goal
## What happened (chronological)
## Changes (repos/files/commands/deploys)
## Decisions and why
## Outcome (URLs, results)
## Open issues / follow-ups
## Notable errors";

/// One line of `index.jsonl`.
#[serde_with::skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArchiveEntry {
    pub session: String,
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub cwd: String,
    pub owner: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub updated: String,
    #[serde(default)]
    pub archived: String,
    #[serde(default)]
    pub turns: u64,
    #[serde(default)]
    pub cost_usd: f64,
    pub agent_session_id: Option<String>,
    /// Path of the summary, relative to the archive directory.
    pub file: String,
    #[serde(default, rename = "abstract")]
    pub summary_line: String,
}

impl ArchiveEntry {
    pub fn id(&self) -> String {
        let name = self.file.rsplit('/').next().unwrap_or_default();
        name.strip_suffix(".md").unwrap_or(name).to_owned()
    }
}

/// Unreadable lines are skipped.
pub fn read_index(dir: &Path) -> Vec<ArchiveEntry> {
    let Ok(bytes) = std::fs::read(dir.join(INDEX)) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&bytes)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn append_index(dir: &Path, entry: &ArchiveEntry) -> std::io::Result<()> {
    make_dirs(dir)?;
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(dir.join(INDEX))?
        .write_all(&line)
}

/// The summary's path, or `None` if the index points outside the archive.
pub fn summary_path(dir: &Path, entry: &ArchiveEntry) -> Option<PathBuf> {
    let file = Path::new(&entry.file);
    let inside = file
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    (inside && !entry.file.is_empty()).then(|| dir.join(file))
}

fn make_dirs(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

fn atomic_write(file: &Path, content: &str) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        make_dirs(dir)?;
    }
    let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(content.as_bytes()))
        .and_then(|()| std::fs::rename(&tmp, file));
    if written.is_err() {
        // Best effort: the first error is the one to report.
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// Keeps the start and the end of a long text.
pub fn elide(text: &str, budget: usize) -> String {
    let mut elider = Elider::new(budget);
    elider.push(text);
    elider.finish()
}

/// `elide` over a text that arrives in pieces, holding no more than the budget.
struct Elider {
    budget: usize,
    head: String,
    head_chars: usize,
    tail: std::collections::VecDeque<char>,
    total: usize,
}

impl Elider {
    fn new(budget: usize) -> Self {
        Self {
            budget,
            head: String::new(),
            head_chars: 0,
            tail: Default::default(),
            total: 0,
        }
    }

    fn push(&mut self, text: &str) {
        let head = self.budget * 2 / 5;
        for c in text.chars() {
            self.total += 1;
            if self.head_chars < head {
                self.head.push(c);
                self.head_chars += 1;
            } else {
                if self.tail.len() == self.budget - head {
                    self.tail.pop_front();
                }
                self.tail.push_back(c);
            }
        }
    }

    fn finish(self) -> String {
        let mut out = self.head;
        if self.total > self.budget {
            let cut = self.total - self.budget;
            out.push_str(&format!("\n\n[... {cut} characters elided ...]\n\n"));
        }
        out.extend(self.tail);
        out
    }
}

fn clip(text: &str) -> String {
    elide(text.trim(), ITEM_CHARS)
}

fn shorten(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        None => text.to_owned(),
        Some(_) => {
            let kept: String = text.chars().take(max - 1).collect();
            format!("{kept}…")
        }
    }
}

fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(max) {
        None => flat,
        Some(_) => {
            let kept: String = flat.chars().take(max - 1).collect();
            format!("{}…", kept.trim_end())
        }
    }
}

struct StoredEvent {
    at: String,
    data: Value,
}

fn describe_request(request: &Value) -> Option<String> {
    Some(
        match serde_json::from_value::<PendingRequest>(request.clone()).ok()? {
            PendingRequest::Approval { tool, summary, .. } => {
                format!("wants approval: {tool} — {}", one_line(&summary, 120))
            }
            PendingRequest::Question { questions, .. } => {
                let first = questions.first().map_or("a question", |q| &q.question);
                format!("asked: {}", one_line(first, 160))
            }
        },
    )
}

fn render_events(events: &[StoredEvent]) -> String {
    let mut items: Vec<String> = Vec::new();
    let mut tools: HashMap<&str, (usize, &str)> = HashMap::new();
    for StoredEvent { at, data } in events {
        let field = |name: &str| data[name].as_str().unwrap_or_default();
        match field("type") {
            "prompt" => items.push(format!("[{at}] USER: {}", clip(field("text")))),
            "text" if !field("text").trim().is_empty() => {
                items.push(format!("[{at}] ASSISTANT: {}", clip(field("text"))));
            }
            "tool" => {
                let (status, title) = (field("status"), field("title"));
                if let Some((index, first)) = tools.get(field("id")) {
                    items[*index] = format!("[{first}] TOOL ({status}): {title}");
                } else {
                    tools.insert(field("id"), (items.len(), at));
                    items.push(format!("[{at}] TOOL ({status}): {title}"));
                }
            }
            "request" => {
                if let Some(line) = describe_request(&data["request"]) {
                    items.push(format!("[{at}] REQUEST: {line}"));
                }
            }
            "answer" => items.push(format!("[{at}] ANSWER: {}", clip(field("text")))),
            "note" => items.push(format!("[{at}] NOTE: {}", field("text"))),
            "turn_end" => {
                let cost = data["costUsd"]
                    .as_f64()
                    .map(|c| format!(", ${c}"))
                    .unwrap_or_default();
                let result = match field("result") {
                    "" => String::new(),
                    r => format!(": {}", clip(r)),
                };
                items.push(format!(
                    "[{at}] TURN END ({}{cost}){result}",
                    field("stopReason")
                ));
            }
            "error" => {
                let fatal = if data["fatal"] == Value::Bool(true) {
                    " (fatal)"
                } else {
                    ""
                };
                items.push(format!("[{at}] ERROR{fatal}: {}", clip(field("message"))));
            }
            _ => {}
        }
    }
    items.join("\n\n")
}

/// Claude Code names a project folder after its cwd with every non-alphanumeric character as `-`.
pub fn claude_project_slug(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn summarize_tool(name: &str, input: &Value) -> String {
    const KEYS: [&str; 8] = [
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "description",
        "query",
        "prompt",
    ];
    for key in KEYS {
        let Some(value) = input[key].as_str().filter(|v| !v.trim().is_empty()) else {
            continue;
        };
        let line = value.trim().lines().next().unwrap_or_default();
        let line = if line.chars().count() > 100 {
            format!("{}...", line.chars().take(97).collect::<String>())
        } else {
            line.to_owned()
        };
        return format!("{name}: {line}");
    }
    name.to_owned()
}

fn result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn transcript_items(line: &str, out: &mut Vec<String>) {
    let Ok(entry) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let who = match entry["type"].as_str() {
        Some("user") => "USER",
        Some("assistant") => "ASSISTANT",
        _ => return,
    };
    if entry["isMeta"] == Value::Bool(true) {
        return;
    }
    let at = entry["timestamp"]
        .as_str()
        .map(|t| format!("[{t}] "))
        .unwrap_or_default();
    let content = &entry["message"]["content"];
    if let Some(text) = content.as_str() {
        if !text.trim().is_empty() {
            out.push(format!("{at}{who}: {}", clip(text)));
        }
        return;
    }
    for block in content.as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => {
                if let Some(text) = block["text"].as_str().filter(|t| !t.trim().is_empty()) {
                    out.push(format!("{at}{who}: {}", clip(text)));
                }
            }
            Some("tool_use") => out.push(format!(
                "{at}TOOL: {}",
                summarize_tool(block["name"].as_str().unwrap_or("tool"), &block["input"])
            )),
            Some("tool_result") => {
                let text = result_text(&block["content"]);
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                if !text.is_empty() {
                    out.push(format!("{at}RESULT: {}", shorten(&text, RESULT_CHARS)));
                }
            }
            _ => {}
        }
    }
}

/// Claude Code's own transcript, already within budget.
fn read_transcript(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut elider = Elider::new(NATIVE_BUDGET);
    let mut items = Vec::new();
    let mut file = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut file)
            .take(LONGEST_LINE)
            .read_until(b'\n', &mut line)
            .ok()?;
        if read == 0 {
            break;
        }
        if read as u64 == LONGEST_LINE && line.last() != Some(&b'\n') {
            file.skip_until(b'\n').ok()?;
            items.push("[a very long entry is left out]".to_owned());
        } else {
            transcript_items(&String::from_utf8_lossy(&line), &mut items);
        }
        for item in items.drain(..) {
            if elider.total > 0 {
                elider.push("\n\n");
            }
            elider.push(&item);
        }
    }
    (elider.total > 0).then(|| elider.finish())
}

fn parse_summary(text: &str) -> (String, String) {
    let lower = text.to_ascii_lowercase();
    let (open, close) = ("<abstract>", "</abstract>");
    let flat = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(start) = lower.find(open)
        && let Some(length) = lower[start + open.len()..].find(close)
    {
        let inner = start + open.len();
        let end = inner + length + close.len();
        let body = format!("{}{}", &text[..start], &text[end..]);
        return (flat(&text[inner..inner + length]), body.trim().to_owned());
    }
    let body = text.trim();
    let first = body
        .split("\n\n")
        .find(|p| !p.trim().is_empty() && !p.trim_start().starts_with('#'))
        .unwrap_or_default();
    let summary = flat(first).chars().take(400).collect();
    (summary, body.to_owned())
}

#[derive(Debug, Clone)]
struct Row {
    name: String,
    agent: String,
    workspace: String,
    cwd: String,
    model: Option<String>,
    title: String,
    state: String,
    agent_session_id: Option<String>,
    created: String,
    updated: String,
    owner: Option<String>,
    turns: u64,
    cost_usd: f64,
}

const ROW: &str =
    "SELECT name, agent, workspace, cwd, model, title, state, agent_session_id, created_at,
    updated_at, owner, turns, cost_usd FROM sessions";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok(Row {
        name: r.get(0)?,
        agent: r.get(1)?,
        workspace: r.get(2)?,
        cwd: r.get(3)?,
        model: r.get(4)?,
        title: r.get(5)?,
        state: r.get(6)?,
        agent_session_id: r.get(7)?,
        created: r.get(8)?,
        updated: r.get(9)?,
        owner: r.get(10)?,
        turns: r.get::<_, i64>(11)?.try_into().unwrap_or(0),
        cost_usd: r.get(12)?,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArchivedSession {
    pub name: String,
    pub agent: String,
    pub updated_at: String,
    pub title: String,
    /// Relative to the archive; `None` in a dry run.
    pub file: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Failed {
    pub name: String,
    pub error: String,
}

/// The sessions that were (or, in a dry run, would be) archived.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ArchiveRun {
    pub sessions: Vec<ArchivedSession>,
    pub failed: Vec<Failed>,
}

/// Deletes a session that has not changed since `updated_at` and says whether it did.
pub type Forget = Arc<dyn Fn(&str, &str) -> Result<bool, String> + Send + Sync>;

pub struct ArchiveHooks {
    /// A session with a running process is never archived.
    pub is_live: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// The running engine's way of deleting a session; `None` when no engine has this database open.
    pub forget: Option<Forget>,
    /// Told `archived 2 sessions` after a run that archived any.
    pub notify: Arc<dyn Fn(String) + Send + Sync>,
    pub now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    /// Where Claude Code keeps its transcripts from; `None` without a home directory.
    pub home: Option<PathBuf>,
}

impl Default for ArchiveHooks {
    fn default() -> Self {
        Self {
            is_live: Arc::new(|_| false),
            forget: None,
            notify: Arc::new(|_| {}),
            now: Arc::new(Timestamp::now),
            home: std::env::home_dir(),
        }
    }
}

struct Inner {
    archive: crate::config::Archive,
    claude_agents: HashSet<String>,
    db: Db,
    drivers: Drivers,
    hooks: ArchiveHooks,
}

pub struct ArchiveService {
    inner: Arc<Inner>,
    running: Arc<SingleFlight<ArchiveRun>>,
    timer: Timer,
}

impl ArchiveService {
    /// `None` without `[archive]`.
    pub fn new(config: &Config, db: Db, drivers: Drivers, hooks: ArchiveHooks) -> Option<Self> {
        let claude_agents = config
            .agents
            .iter()
            .filter(|a| matches!(a.kind, AgentKind::Claude { .. }))
            .map(|a| a.id.clone())
            .collect();
        Some(Self {
            inner: Arc::new(Inner {
                archive: config.archive.clone()?,
                claude_agents,
                db,
                drivers,
                hooks,
            }),
            running: Arc::default(),
            timer: Timer::default(),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.inner.archive.dir
    }

    /// Runs ten minutes from now and then daily.
    pub fn start(&self) {
        let (inner, running) = (self.inner.clone(), self.running.clone());
        self.timer.start(FIRST_RUN + soon(), INTERVAL, move || {
            let inner = inner.clone();
            let run = running.join(move || execute(inner));
            async move {
                run.await;
            }
        });
    }

    pub fn stop(&self) {
        self.timer.stop();
    }

    pub fn is_running(&self) -> bool {
        self.running.is_running()
    }

    pub async fn run(&self, dry_run: bool) -> ArchiveRun {
        if dry_run {
            let sessions = self
                .inner
                .eligible()
                .into_iter()
                .map(|r| ArchivedSession {
                    name: r.name,
                    agent: r.agent,
                    updated_at: r.updated,
                    title: r.title,
                    file: None,
                })
                .collect();
            return ArchiveRun {
                sessions,
                failed: Vec::new(),
            };
        }
        let inner = self.inner.clone();
        self.running.join(move || execute(inner)).await
    }
}

async fn execute(inner: Arc<Inner>) -> ArchiveRun {
    let mut result = ArchiveRun::default();
    for row in inner.eligible() {
        match inner.archive_one(&row).await {
            Ok(file) => result.sessions.push(ArchivedSession {
                name: row.name,
                agent: row.agent,
                updated_at: row.updated,
                title: row.title,
                file: Some(file),
            }),
            Err(error) => {
                tracing::warn!("archive: {} left in place: {error}", row.name);
                result.failed.push(Failed {
                    name: row.name,
                    error,
                });
            }
        }
    }
    let n = result.sessions.len();
    if n > 0 {
        let s = if n == 1 { "" } else { "s" };
        (inner.hooks.notify)(format!("archived {n} session{s}"));
    }
    result
}

impl Inner {
    fn rows(&self) -> rusqlite::Result<Vec<Row>> {
        let conn = self.db.lock();
        let mut query = conn.prepare(&format!(
            "{ROW} WHERE state IN ('idle', 'parked', 'failed', 'closed') ORDER BY updated_at, name"
        ))?;
        let rows = query.query_map([], row)?;
        rows.collect()
    }

    fn eligible(&self) -> Vec<Row> {
        let rows = self.rows().unwrap_or_else(|e| {
            tracing::warn!("archive: could not read the sessions: {e}");
            Vec::new()
        });
        let now = (self.hooks.now)();
        let after = i64::try_from(self.archive.after.as_secs()).unwrap_or(i64::MAX);
        rows.into_iter()
            .filter(|r| {
                r.updated
                    .parse::<Timestamp>()
                    .is_ok_and(|at| now.duration_since(at).as_secs() >= after)
            })
            .filter(|r| !(self.hooks.is_live)(&r.name))
            .take(self.archive.max_per_run)
            .collect()
    }

    fn unchanged(&self, was: &Row) -> bool {
        let updated: Option<String> = self
            .db
            .lock()
            .query_row(
                "SELECT updated_at FROM sessions WHERE name = ?1",
                [&was.name],
                |r| r.get(0),
            )
            .ok();
        updated.as_deref() == Some(&was.updated) && !(self.hooks.is_live)(&was.name)
    }

    fn events(&self, session: &str) -> rusqlite::Result<Vec<StoredEvent>> {
        let conn = self.db.lock();
        let mut query =
            conn.prepare("SELECT at, data FROM events WHERE session = ?1 ORDER BY seq")?;
        let events = query.query_map([session], |r| {
            let data: String = r.get(1)?;
            Ok(StoredEvent {
                at: r.get(0)?,
                data: serde_json::from_str(&data).unwrap_or_default(),
            })
        })?;
        events.collect()
    }

    fn transcript_path(&self, row: &Row) -> Option<PathBuf> {
        let id = row.agent_session_id.as_deref()?;
        let plain = !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c));
        if !plain || !self.claude_agents.contains(&row.agent) {
            return None;
        }
        let projects = self.hooks.home.as_ref()?.join(".claude").join("projects");
        Some(
            projects
                .join(claude_project_slug(&row.cwd))
                .join(format!("{id}.jsonl")),
        )
    }

    async fn archive_one(&self, row: &Row) -> Result<String, String> {
        let text = |e: std::io::Error| e.to_string();
        let dir = &self.archive.dir;
        let prior = read_index(dir).into_iter().find(|e| {
            e.session == row.name && e.created == row.created && e.updated == row.updated
        });
        if let Some(prior) = prior {
            self.finish(row)?;
            return Ok(prior.file);
        }

        let events = self.events(&row.name).map_err(|e| e.to_string())?;
        let native = self.transcript_path(row).and_then(|p| read_transcript(&p));
        let about = [
            format!("name: {}", row.name),
            format!("agent: {}", row.agent),
            format!("workspace: {} ({})", row.workspace, row.cwd),
            format!("model: {}", row.model.as_deref().unwrap_or("default")),
            format!("title: {}", row.title),
            format!("final state: {}", row.state),
            format!("created: {}", row.created),
            format!("last updated: {}", row.updated),
            format!("turns: {}, cost: ${}", row.turns, row.cost_usd),
        ]
        .join("\n");
        let log = elide(&render_events(&events), EVENTS_BUDGET);
        let log = if log.is_empty() {
            "(no events)".into()
        } else {
            log
        };
        let mut prompt = [
            INSTRUCTIONS,
            "=== SESSION ===",
            &about,
            "=== SWITCHBOARD EVENT LOG ===",
            &log,
        ]
        .join("\n\n");
        if let Some(native) = native {
            prompt.push_str("\n\n=== THE AGENT'S OWN TRANSCRIPT ===\n\n");
            prompt.push_str(&native);
        }
        let (summary_line, body) = parse_summary(&self.summarize(&prompt).await?);
        if body.is_empty() {
            return Err("the summarizer returned nothing".into());
        }
        if !self.unchanged(row) {
            return Err("it was used while being summarized".into());
        }

        let outline: Vec<String> = events
            .iter()
            .filter(|e| e.data["type"] == "prompt")
            .take(OUTLINE_MAX)
            .map(|e| {
                let text = e.data["text"].as_str().unwrap_or_default();
                let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                format!("- {} — {}", e.at, shorten(&text, OUTLINE_PROMPT_CHARS))
            })
            .collect();
        let mut entry = ArchiveEntry {
            session: row.name.clone(),
            agent: row.agent.clone(),
            workspace: row.workspace.clone(),
            cwd: row.cwd.clone(),
            owner: row.owner.clone().filter(|o| !o.is_empty()),
            model: row.model.clone().filter(|m| !m.is_empty()),
            title: row.title.clone(),
            state: row.state.clone(),
            created: row.created.clone(),
            updated: row.updated.clone(),
            archived: time::iso((self.hooks.now)()),
            turns: row.turns,
            cost_usd: row.cost_usd,
            agent_session_id: row.agent_session_id.clone(),
            file: String::new(),
            summary_line,
        };
        entry.file = self.free_file(row);
        let path = dir.join(&entry.file);
        let outline = if outline.is_empty() {
            "None.".into()
        } else {
            outline.join("\n")
        };
        let lead = match entry.summary_line.as_str() {
            "" => String::new(),
            line => format!("{line}\n\n"),
        };
        let page = format!(
            "{}\n# {}\n\n{lead}{body}\n\n## Outline\n\n{outline}\n",
            front_matter(&entry),
            row.title
        );
        atomic_write(&path, &page).map_err(text)?;
        if let Err(e) = append_index(dir, &entry) {
            // Without its index line the summary would be an orphan.
            let _ = std::fs::remove_file(&path);
            return Err(text(e));
        }
        self.finish(row)?;
        Ok(entry.file)
    }

    fn free_file(&self, row: &Row) -> String {
        let part = |from: usize, to: usize| row.created.get(from..to).unwrap_or("unknown");
        let safe = |s: &str| s.replace(['/', '\\'], "_");
        let base = format!(
            "{}/{}/{}-{}-{}",
            safe(part(0, 4)),
            safe(part(5, 7)),
            safe(part(0, 10)),
            safe(&row.name),
            safe(&row.agent)
        );
        let mut file = format!("{base}.md");
        let mut n = 2;
        while self.archive.dir.join(&file).exists() {
            file = format!("{base}-{n}.md");
            n += 1;
        }
        file
    }

    /// Deletes the session's rows, unless it changed meanwhile.
    fn delete(&self, row: &Row) -> rusqlite::Result<bool> {
        let conn = self.db.lock();
        let tx = conn.unchecked_transaction()?;
        let gone = tx.execute(
            "DELETE FROM sessions WHERE name = ?1 AND updated_at = ?2",
            params![row.name, row.updated],
        )?;
        if gone == 0 {
            return Ok(false);
        }
        for (table, column) in [
            ("events", "session"),
            ("subagents", "session_id"),
            ("queued_messages", "session"),
            ("agent_processes", "session"),
            ("usage_turns", "session"),
        ] {
            let exists: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [table],
                |r| r.get(0),
            )?;
            if exists {
                tx.execute(
                    &format!("DELETE FROM {table} WHERE {column} = ?1"),
                    [&row.name],
                )?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    fn finish(&self, row: &Row) -> Result<(), String> {
        let gone = match &self.hooks.forget {
            Some(forget) => forget(&row.name, &row.updated)?,
            None => self.delete(row).map_err(|e| e.to_string())?,
        };
        if !gone {
            return Err("it was used while being summarized".into());
        }
        if self.archive.delete_agent_transcripts
            && let Some(path) = self.transcript_path(row)
            && let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!("archive: could not delete {}: {e}", path.display());
        }
        Ok(())
    }

    async fn summarize(&self, prompt: &str) -> Result<String, String> {
        let agent = &self.archive.summarizer_agent;
        let driver = self
            .drivers
            .get(agent)
            .ok_or_else(|| format!("summarizer agent {agent} is not available"))?;
        let cwd = std::env::temp_dir().join(format!(
            "switchboard-archive-{:016x}",
            rand::random::<u64>()
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&cwd)
            .map_err(|e| e.to_string())?;
        let (events, mut received) = mpsc::unbounded_channel();
        let options = DriverStart {
            cwd: cwd.clone(),
            model: self.archive.summarizer_model.clone(),
            resume: None,
            prior_cost_usd: None,
            append_system_prompt: None,
            env: Default::default(),
            events,
        };
        let mut session: Option<Arc<dyn AgentSession>> = None;
        let answer = async {
            let started = session.insert(driver.start(options).await?);
            let read = async {
                let mut texts = Vec::new();
                loop {
                    match received.recv().await {
                        Some(DriverEvent::Text { text }) => texts.push(text),
                        Some(DriverEvent::Request { .. }) => {
                            return Err("the summarizer asked for input".to_owned());
                        }
                        Some(DriverEvent::Error {
                            message,
                            fatal: true,
                        }) => return Err(format!("the summarizer failed: {message}")),
                        Some(DriverEvent::TurnEnd {
                            stop_reason,
                            result,
                            ..
                        }) => {
                            return match stop_reason {
                                StopReason::EndTurn | StopReason::MaxTokens => {
                                    Ok(result.unwrap_or_else(|| texts.join("\n\n")))
                                }
                                other => Err(format!(
                                    "the summarizer stopped: {}",
                                    serde_json::to_value(other)
                                        .ok()
                                        .and_then(|v| v.as_str().map(str::to_owned))
                                        .unwrap_or_default()
                                )),
                            };
                        }
                        Some(_) => {}
                        None => return Err("the summarizer ended without an answer".to_owned()),
                    }
                }
            };
            // An agent may ask for something while `prompt` is still pending.
            let send = async {
                started.prompt(prompt).await?;
                std::future::pending().await
            };
            tokio::select! {
                biased;
                answer = read => answer,
                failed = send => failed,
            }
        };
        let answer = tokio::time::timeout(SUMMARIZER_TIMEOUT, answer)
            .await
            .unwrap_or_else(|_| Err("the summarizer timed out".into()));
        if let Some(session) = session {
            session.close().await;
        }
        // Left to the system's own cleanup if it cannot be removed.
        let _ = std::fs::remove_dir_all(&cwd);
        answer
    }
}

fn front_matter(e: &ArchiveEntry) -> String {
    let quoted = |v: &str| Value::from(v).to_string();
    let mut lines = vec![
        format!("session: {}", quoted(&e.session)),
        format!("agent: {}", quoted(&e.agent)),
        format!("workspace: {}", quoted(&e.workspace)),
        format!("cwd: {}", quoted(&e.cwd)),
    ];
    lines.extend(e.owner.as_deref().map(|v| format!("owner: {}", quoted(v))));
    lines.extend(e.model.as_deref().map(|v| format!("model: {}", quoted(v))));
    lines.extend([
        format!("title: {}", quoted(&e.title)),
        format!("state: {}", quoted(&e.state)),
        format!("created: {}", quoted(&e.created)),
        format!("updated: {}", quoted(&e.updated)),
        format!("archived: {}", quoted(&e.archived)),
        format!("turns: {}", e.turns),
        format!("cost_usd: {}", e.cost_usd),
    ]);
    lines.extend(
        e.agent_session_id
            .as_deref()
            .map(|v| format!("agent_session_id: {}", quoted(v))),
    );
    format!("---\n{}\n---\n", lines.join("\n"))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use async_trait::async_trait;

    use super::*;
    use crate::drivers::{Driver, DriverResult};
    use crate::types::{Answer, DriverKind};

    const DAY: u64 = 86_400;

    /// The session tables.
    pub(crate) fn database() -> Db {
        let db = Db::in_memory().unwrap();
        db.lock()
            .execute_batch(
                "CREATE TABLE sessions (name TEXT PRIMARY KEY, agent TEXT NOT NULL, workspace TEXT NOT NULL,
                   cwd TEXT NOT NULL, model TEXT, title TEXT NOT NULL, state TEXT NOT NULL,
                   agent_session_id TEXT, pending TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
                   last_activity TEXT, owner TEXT, turns INTEGER NOT NULL DEFAULT 0,
                   cost_usd REAL NOT NULL DEFAULT 0);
                 CREATE TABLE events (session TEXT NOT NULL, seq INTEGER NOT NULL, at TEXT NOT NULL,
                   kind TEXT NOT NULL, data TEXT NOT NULL, PRIMARY KEY (session, seq));
                 CREATE TABLE usage_turns (session TEXT NOT NULL);",
            )
            .unwrap();
        db
    }

    #[test]
    fn a_huge_line_in_a_transcript_is_skipped_and_the_rest_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        let said = |text: &str| serde_json::json!({"type": "user", "message": {"role": "user", "content": text}});
        let huge = said(&"x".repeat(LONGEST_LINE as usize));
        std::fs::write(
            &path,
            format!("{}\n{huge}\n{}", said("before"), said("after")),
        )
        .unwrap();
        let text = read_transcript(&path).unwrap();
        assert!(text.contains("before") && text.contains("after"), "{text}");
        assert!(text.contains("[a very long entry is left out]"), "{text}");
        assert!(text.len() < 1_000, "{}", text.len());
    }

    pub(crate) struct Seed<'a> {
        pub name: &'a str,
        pub title: &'a str,
        pub state: &'a str,
        pub at: &'a str,
        pub owner: Option<&'a str>,
        pub agent: &'a str,
    }

    impl Default for Seed<'_> {
        fn default() -> Self {
            Self {
                name: "amber",
                title: "reply work",
                state: "closed",
                at: "2026-01-01T10:00:00.000Z",
                owner: None,
                agent: "fake",
            }
        }
    }

    pub(crate) fn seed(db: &Db, s: Seed) {
        let conn = db.lock();
        conn.execute(
            "INSERT INTO sessions (name, agent, workspace, cwd, title, state, agent_session_id,
               created_at, updated_at, last_activity, owner, turns)
             VALUES (?1, ?2, 'main', '/tmp/work.space_1', ?3, ?4, 'conv-1', ?5, ?5, ?3, ?6, 2)",
            params![s.name, s.agent, s.title, s.state, s.at, s.owner],
        )
        .unwrap();
        let prompt = serde_json::json!({"type": "prompt", "text": s.title}).to_string();
        conn.execute(
            "INSERT INTO events VALUES (?1, 1, ?2, 'prompt', ?3)",
            params![s.name, s.at, prompt],
        )
        .unwrap();
        conn.execute("INSERT INTO usage_turns VALUES (?1)", [s.name])
            .unwrap();
    }

    #[derive(Default)]
    pub(crate) struct Summarizer {
        pub prompts: Mutex<Vec<String>>,
        pub cwds: Mutex<Vec<PathBuf>>,
        pub fail: Mutex<Option<String>>,
        /// Runs while the summary is being written.
        pub meanwhile: Mutex<Option<Box<dyn Fn() + Send>>>,
    }

    struct Fake(Arc<Summarizer>, mpsc::UnboundedSender<DriverEvent>);

    #[async_trait]
    impl AgentSession for Fake {
        async fn prompt(&self, text: &str) -> DriverResult<()> {
            let n = {
                let mut prompts = self.0.prompts.lock().unwrap();
                prompts.push(text.to_owned());
                prompts.len()
            };
            if let Some(meanwhile) = self.0.meanwhile.lock().unwrap().as_ref() {
                meanwhile();
            }
            let event = match self.0.fail.lock().unwrap().clone() {
                Some(message) => DriverEvent::Error {
                    message,
                    fatal: true,
                },
                None => DriverEvent::TurnEnd {
                    stop_reason: StopReason::EndTurn,
                    result: Some(format!(
                        "<abstract>\nBuilt thing number {n} for the household.\n</abstract>\n\n## Goal\nBuild thing {n}.\n\nUnicorn-{n} was deployed.\n"
                    )),
                    cost_usd: None,
                    tokens: None,
                },
            };
            self.1.send(event).unwrap();
            Ok(())
        }
        async fn respond(&self, _: &str, _: Answer) -> DriverResult<()> {
            Ok(())
        }
        async fn interrupt(&self) -> DriverResult<()> {
            Ok(())
        }
        async fn close(&self) {}
    }

    struct FakeDriver(Arc<Summarizer>);

    #[async_trait]
    impl Driver for FakeDriver {
        fn kind(&self) -> DriverKind {
            DriverKind::Fake
        }
        async fn start(&self, options: DriverStart) -> DriverResult<Arc<dyn AgentSession>> {
            self.0.cwds.lock().unwrap().push(options.cwd);
            Ok(Arc::new(Fake(self.0.clone(), options.events)))
        }
    }

    pub(crate) fn settings(dir: PathBuf) -> crate::config::Archive {
        crate::config::Archive {
            after: Duration::from_secs(35 * DAY),
            dir,
            summarizer_agent: "sum".into(),
            summarizer_model: None,
            max_per_run: 20,
            delete_agent_transcripts: false,
            agent_hint: true,
        }
    }

    struct Setup {
        root: tempfile::TempDir,
        db: Db,
        summarizer: Arc<Summarizer>,
        notes: Arc<Mutex<Vec<String>>>,
        live: Arc<AtomicBool>,
    }

    impl Setup {
        fn new() -> Self {
            Self {
                root: tempfile::tempdir().unwrap(),
                db: database(),
                summarizer: Arc::default(),
                notes: Arc::default(),
                live: Arc::default(),
            }
        }

        fn dir(&self) -> PathBuf {
            self.root.path().join("archive")
        }

        fn service(&self, change: impl FnOnce(&mut crate::config::Archive)) -> ArchiveService {
            let agent = |id: &str, kind| crate::config::Agent {
                id: id.into(),
                model: None,
                workspace: None,
                models: Vec::new(),
                description: None,
                default: false,
                background: false,
                kind,
            };
            let mut config = crate::core::catalog::tests::config(vec![
                agent("fake", AgentKind::Fake),
                agent(
                    "claude",
                    AgentKind::Claude {
                        executable: None,
                        permission_mode: "default".into(),
                        append_system_prompt: None,
                    },
                ),
            ]);
            let mut archive = settings(self.dir());
            change(&mut archive);
            config.archive = Some(archive);
            let driver: Arc<dyn Driver> = Arc::new(FakeDriver(self.summarizer.clone()));
            let (notes, live) = (self.notes.clone(), self.live.clone());
            let hooks = ArchiveHooks {
                is_live: Arc::new(move |name| name == "live" && live.load(Ordering::SeqCst)),
                forget: None,
                notify: Arc::new(move |text| notes.lock().unwrap().push(text)),
                now: Arc::new(|| "2026-02-10T10:00:00Z".parse().unwrap()),
                home: Some(self.root.path().join("home")),
            };
            let drivers = Drivers::from([("sum".to_owned(), driver)]);
            ArchiveService::new(&config, self.db.clone(), drivers, hooks).unwrap()
        }

        fn count(&self, table: &str, session: &str) -> i64 {
            let column = if table == "sessions" {
                "name"
            } else {
                "session"
            };
            self.db
                .lock()
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE {column} = ?1"),
                    [session],
                    |r| r.get(0),
                )
                .unwrap()
        }
    }

    fn names(run: &ArchiveRun) -> Vec<&str> {
        run.sessions.iter().map(|s| s.name.as_str()).collect()
    }

    #[tokio::test]
    async fn only_takes_old_sessions_that_are_not_live() {
        let s = Setup::new();
        seed(&s.db, Seed::default());
        for (name, state, at) in [
            ("live", "idle", "2026-01-01T10:00:00.000Z"),
            ("busy", "working", "2026-01-01T10:00:00.000Z"),
            ("recent", "closed", "2026-02-01T10:00:00.000Z"),
        ] {
            seed(
                &s.db,
                Seed {
                    name,
                    state,
                    at,
                    ..Default::default()
                },
            );
        }
        s.live.store(true, Ordering::SeqCst);
        let service = s.service(|_| {});
        let dry = service.run(true).await;
        assert_eq!(names(&dry), ["amber"]);
        assert!(!s.dir().exists());
        assert_eq!(s.count("sessions", "amber"), 1);
        assert!(s.summarizer.prompts.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn writes_summary_and_index_then_deletes_the_rows() {
        let s = Setup::new();
        seed(&s.db, Seed::default());
        let service = s.service(|_| {});
        let mut run = std::pin::pin!(service.run(false));
        assert!(!service.is_running());
        assert!(futures_util::poll!(&mut run).is_pending());
        assert!(service.is_running());
        let run = run.await;
        assert!(!service.is_running());
        assert_eq!(run.failed, []);
        let file = "2026/01/2026-01-01-amber-fake.md";
        assert_eq!(run.sessions[0].file.as_deref(), Some(file));

        let text = std::fs::read_to_string(s.dir().join(file)).unwrap();
        assert!(text.starts_with("---\n"));
        for line in [
            "session: \"amber\"",
            "agent: \"fake\"",
            "workspace: \"main\"",
            "cwd: \"/tmp/work.space_1\"",
            "state: \"closed\"",
            "created: \"2026-01-01T10:00:00.000Z\"",
            "archived: \"2026-02-10T10:00:00.000Z\"",
            "turns: 2",
            "cost_usd: 0",
            "agent_session_id: \"conv-1\"",
            "Built thing number 1 for the household.",
            "## Goal",
            "## Outline\n\n- 2026-01-01T10:00:00.000Z — reply work",
        ] {
            assert!(text.contains(line), "{line}\n{text}");
        }
        assert!(!text.contains("<abstract>"));
        let index = read_index(&s.dir());
        assert_eq!(index.len(), 1);
        assert_eq!(
            index[0].summary_line,
            "Built thing number 1 for the household."
        );
        assert_eq!(
            (index[0].turns, index[0].id()),
            (2, "2026-01-01-amber-fake".into())
        );
        for table in ["sessions", "events", "usage_turns"] {
            assert_eq!(s.count(table, "amber"), 0, "{table}");
        }
        let prompt = s.summarizer.prompts.lock().unwrap()[0].clone();
        assert!(prompt.contains("## Notable errors") && prompt.contains("USER: reply work"));
        let cwd = s.summarizer.cwds.lock().unwrap()[0].clone();
        assert!(cwd.to_string_lossy().contains("switchboard-archive-") && !cwd.exists());
        assert_eq!(*s.notes.lock().unwrap(), ["archived 1 session"]);
    }

    #[tokio::test]
    async fn leaves_the_session_when_it_fails_and_retries() {
        let s = Setup::new();
        seed(&s.db, Seed::default());
        let service = s.service(|_| {});
        *s.summarizer.fail.lock().unwrap() = Some("boom".into());
        let failed = service.run(false).await;
        assert!(failed.sessions.is_empty());
        assert!(failed.failed[0].error.contains("boom"));
        assert_eq!(s.count("sessions", "amber"), 1);
        assert!(!s.dir().exists() && s.notes.lock().unwrap().is_empty());

        *s.summarizer.fail.lock().unwrap() = None;
        std::fs::write(s.root.path().join("blocker"), "x").unwrap();
        let blocker = s.root.path().join("blocker");
        let blocked = s.service(|a| a.dir = blocker).run(false).await;
        assert_eq!(blocked.failed.len(), 1);
        assert_eq!(s.count("sessions", "amber"), 1);

        assert_eq!(names(&service.run(false).await), ["amber"]);
        assert_eq!(s.count("sessions", "amber"), 0);
    }

    #[tokio::test]
    async fn keeps_a_session_used_while_it_was_summarized() {
        let s = Setup::new();
        seed(&s.db, Seed::default());
        let db = s.db.clone();
        *s.summarizer.meanwhile.lock().unwrap() = Some(Box::new(move || {
            db.lock()
                .execute(
                    "UPDATE sessions SET updated_at = '2026-02-10T09:00:00.000Z'",
                    [],
                )
                .unwrap();
        }));
        let run = s.service(|_| {}).run(false).await;
        assert_eq!(run.failed.len(), 1);
        assert_eq!(s.count("events", "amber"), 1);
        assert!(read_index(&s.dir()).is_empty());
    }

    #[tokio::test]
    async fn does_not_summarize_twice_when_only_the_deletion_was_missed() {
        let s = Setup::new();
        seed(&s.db, Seed::default());
        let service = s.service(|_| {});
        service.run(false).await;
        seed(&s.db, Seed::default());
        assert_eq!(names(&service.run(false).await), ["amber"]);
        assert_eq!(s.count("sessions", "amber"), 0);
        assert_eq!(s.summarizer.prompts.lock().unwrap().len(), 1);
        assert_eq!(read_index(&s.dir()).len(), 1);
    }

    #[tokio::test]
    async fn takes_the_oldest_first_up_to_the_limit() {
        let s = Setup::new();
        for (name, at) in [
            ("c", "2026-01-03T00:00:00.000Z"),
            ("a", "2026-01-01T00:00:00.000Z"),
            ("b", "2026-01-02T00:00:00.000Z"),
        ] {
            seed(
                &s.db,
                Seed {
                    name,
                    at,
                    ..Default::default()
                },
            );
        }
        let run = s.service(|a| a.max_per_run = 2).run(false).await;
        assert_eq!(names(&run), ["a", "b"]);
        assert_eq!(s.count("sessions", "c"), 1);
        assert_eq!(*s.notes.lock().unwrap(), ["archived 2 sessions"]);
    }

    #[tokio::test]
    async fn reads_claude_transcripts_and_deletes_them_only_when_asked() {
        for delete in [false, true] {
            let s = Setup::new();
            seed(
                &s.db,
                Seed {
                    agent: "claude",
                    ..Default::default()
                },
            );
            let project = s
                .root
                .path()
                .join("home/.claude/projects/-tmp-work-space-1");
            std::fs::create_dir_all(&project).unwrap();
            let transcript = project.join("conv-1.jsonl");
            let lines = [
                r#"{"type":"user","timestamp":"2026-01-01T10:00:00Z","message":{"content":"NATIVE-USER"}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hidden"},{"type":"text","text":"NATIVE-ASSISTANT"},{"type":"tool_use","name":"Bash","input":{"command":"ls -la"}}]}}"#,
                "not json",
                r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"total 0"}]}}"#,
            ];
            std::fs::write(&transcript, lines.join("\n")).unwrap();
            let run = s
                .service(|a| a.delete_agent_transcripts = delete)
                .run(false)
                .await;
            assert_eq!(run.failed, []);
            let prompt = s.summarizer.prompts.lock().unwrap()[0].clone();
            for expected in [
                "[2026-01-01T10:00:00Z] USER: NATIVE-USER",
                "NATIVE-ASSISTANT",
                "TOOL: Bash: ls -la",
                "RESULT: total 0",
            ] {
                assert!(prompt.contains(expected), "{expected}");
            }
            assert!(!prompt.contains("hidden"));
            assert_eq!(transcript.exists(), !delete);
        }
    }

    #[test]
    fn elides_long_text_and_slugs_like_claude() {
        let text = format!("{}{}", "a".repeat(1000), "b".repeat(1000));
        let out = elide(&text, 100);
        assert!(out.contains("[... 1900 characters elided ...]"));
        assert!(out.starts_with("aaaa") && out.ends_with("bbbb") && out.len() < 200);
        assert_eq!(elide("short", 100), "short");
        assert_eq!(
            claude_project_slug("/home/alex/dev/my.app_2"),
            "-home-alex-dev-my-app-2"
        );
    }
}
