//! Model rankings: LMArena, Artificial Analysis and Terminal-Bench as one lookup, and ranks within a
//! catalog.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::{BoxFuture, Shared};
use http::header::HeaderName;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::Config;
use crate::core::catalog::{aa_refs, arena_refs, tbench_refs};
use crate::core::pricing::get_text;
use crate::core::terminal_bench::TerminalBenchBoard;
use crate::core::usage::{SingleFlight, Timer, soon};
use crate::db::Db;
use crate::fetch::{Fetch, Request};
use crate::time;
use crate::types::{
    BenchBoard, BenchEntry, IntelligenceBench, ModelBench, ModelInfo, ModelRanks, SpeedBench,
};

pub const LEADERBOARD_URL: &str = "https://lmarena.ai/leaderboard";
pub const AA_URL: &str = "https://artificialanalysis.ai";

const ARENA_API: &str = "https://datasets-server.huggingface.co/filter";
const ARENA_DATASET: &str = "lmarena-ai/leaderboard-dataset";
const PAGE_SIZE: usize = 100;
const PAGE_GAP: Duration = Duration::from_millis(1_500);
const ARENA_BACKOFF: [u64; 3] = [2, 5, 10];
const MAX_PAGES: usize = 50;
const REFRESH: Duration = Duration::from_secs(24 * 3600);
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
const AA_BOARD: &str = "aa";
const AA_PAGE_GAP: Duration = Duration::from_secs(1);
const AA_BACKOFF: [u64; 2] = [2, 5];
const AA_FRESH: Duration = Duration::from_secs(20 * 3600);
const AA_MIN_REMAINING: u64 = 10;
const AA_MAX_PAGES: u64 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BenchAxis {
    Coding,
    Reasoning,
}

struct ArenaBoard {
    axis: BenchAxis,
    key: &'static str,
    config: &'static str,
    category: &'static str,
    label: &'static str,
}

const BOARDS: [ArenaBoard; 2] = [
    ArenaBoard {
        axis: BenchAxis::Coding,
        key: "coding",
        config: "webdev",
        category: "overall",
        label: "LMArena WebDev",
    },
    ArenaBoard {
        axis: BenchAxis::Reasoning,
        key: "reasoning",
        config: "text",
        category: "hard_prompts",
        label: "LMArena Text · Hard Prompts",
    },
];

pub type Sleep = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;

#[derive(Clone)]
pub struct BoardOptions {
    pub fetch: Arc<dyn Fetch>,
    pub now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    /// The pauses between pages and retries.
    pub sleep: Sleep,
}

impl BoardOptions {
    pub fn new(fetch: Arc<dyn Fetch>) -> Self {
        Self {
            fetch,
            now: Arc::new(Timestamp::now),
            sleep: Arc::new(|wait| Box::pin(tokio::time::sleep(wait))),
        }
    }
}

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS bench_boards (
           board TEXT PRIMARY KEY,
           published TEXT,
           fetched_at TEXT NOT NULL,
           rows TEXT NOT NULL
         );",
    )
}

pub(crate) struct BoardRecord {
    pub published: Option<String>,
    pub fetched_at: String,
    pub rows: String,
}

pub(crate) fn load_board(db: &Db, board: &str) -> Option<BoardRecord> {
    let conn = db.lock();
    let found = migrate(&conn).and_then(|()| {
        conn.query_row(
            "SELECT published, fetched_at, rows FROM bench_boards WHERE board = ?1",
            [board],
            |r| {
                Ok(BoardRecord {
                    published: r.get(0)?,
                    fetched_at: r.get(1)?,
                    rows: r.get(2)?,
                })
            },
        )
        .optional()
    });
    found
        .inspect_err(|e| tracing::warn!("could not read the stored {board} board: {e}"))
        .ok()
        .flatten()
}

pub(crate) fn save_board(
    db: &Db,
    board: &str,
    published: Option<&str>,
    fetched_at: &str,
    rows: &str,
) {
    let written = db.lock().execute(
        "INSERT INTO bench_boards (board, published, fetched_at, rows) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(board) DO UPDATE SET published = excluded.published,
           fetched_at = excluded.fetched_at, rows = excluded.rows",
        params![board, published, fetched_at, rows],
    );
    if let Err(e) = written {
        tracing::warn!("could not store the {board} board: {e}");
    }
}

#[derive(Debug, Clone)]
struct Stored<Row> {
    published: Option<String>,
    fetched_at: String,
    rows: Vec<Row>,
}

fn load_rows<Row: serde::de::DeserializeOwned>(db: &Db, board: &str) -> Option<Stored<Row>> {
    let record = load_board(db, board)?;
    let rows = serde_json::from_str(&record.rows)
        .inspect_err(|_| tracing::warn!("ignoring unreadable stored {board} board"))
        .ok()?;
    Some(Stored {
        published: record.published,
        fetched_at: record.fetched_at,
        rows,
    })
}

fn save_rows<Row: Serialize>(db: &Db, board: &str, s: &Stored<Row>) {
    match serde_json::to_string(&s.rows) {
        Ok(rows) => save_board(db, board, s.published.as_deref(), &s.fetched_at, &rows),
        Err(e) => tracing::warn!("could not store the {board} board: {e}"),
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardRow {
    pub name: String,
    pub rating: f64,
    pub rank: u32,
    pub votes: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArenaPage {
    pub rows: Vec<BoardRow>,
    pub total: usize,
    pub published: Option<String>,
}

const BAD_SHAPE: &str = "unexpected response shape";

/// Rows of one datasets-server page; rows without a name or rating are dropped.
pub fn parse_arena_page(body: &Value) -> Result<ArenaPage, String> {
    let (Some(found), Some(total)) = (body["rows"].as_array(), body["num_rows_total"].as_u64())
    else {
        return Err(BAD_SHAPE.into());
    };
    let mut rows = Vec::new();
    let mut published: Option<String> = None;
    for item in found {
        let row = &item["row"];
        let (Some(name), Some(rating)) = (row["model_name"].as_str(), row["rating"].as_f64())
        else {
            continue;
        };
        rows.push(BoardRow {
            name: name.into(),
            rating,
            rank: row["rank"].as_f64().map_or(0, |r| r as u32),
            votes: row["vote_count"].as_f64().map_or(0, |v| v as u64),
        });
        if let Some(date) = row["leaderboard_publish_date"].as_str()
            && published.as_deref().is_none_or(|p| date > p)
        {
            published = Some(date.into());
        }
    }
    Ok(ArenaPage {
        rows,
        total: usize::try_from(total).unwrap_or(usize::MAX),
        published,
    })
}

pub fn arena_matches(model: &str, reference: &str) -> bool {
    model
        .strip_prefix(reference)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(" ("))
}

struct ArenaInner {
    empty: bool,
    db: Db,
    options: BoardOptions,
    /// In the order of `BOARDS`.
    data: Mutex<[Option<Stored<BoardRow>>; 2]>,
    flight: SingleFlight<()>,
}

/// LMArena leaderboards for the `arena` references in the config. Fetched at start and then daily, and
/// stored so a restart or an outage keeps the last good board.
pub struct ArenaBoards {
    inner: Arc<ArenaInner>,
    timer: Timer,
}

fn arena_url(board: &ArenaBoard, offset: usize) -> Result<String, String> {
    let filter = format!("\"category\"='{}'", board.category);
    let mut url = url::Url::parse(ARENA_API).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("dataset", ARENA_DATASET)
        .append_pair("config", board.config)
        .append_pair("split", "latest")
        .append_pair("where", &filter)
        .append_pair("offset", &offset.to_string())
        .append_pair("length", &PAGE_SIZE.to_string());
    Ok(url.into())
}

impl ArenaBoards {
    pub fn new(refs: &[String], db: Db, options: BoardOptions) -> Self {
        let data = [load_rows(&db, BOARDS[0].key), load_rows(&db, BOARDS[1].key)];
        Self {
            inner: Arc::new(ArenaInner {
                empty: refs.is_empty(),
                db,
                options,
                data: Mutex::new(data),
                flight: Default::default(),
            }),
            timer: Timer::default(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.inner.empty
    }

    pub fn start(&self) {
        if self.is_empty() {
            return;
        }
        let inner = self.inner.clone();
        self.timer.start(soon(), REFRESH, move || inner.join());
    }

    pub fn stop(&self) {
        self.timer.stop();
    }

    pub async fn refresh(&self) {
        self.inner.join().await;
    }

    /// The highest rated row any of the references names.
    pub fn lookup(&self, axis: BenchAxis, refs: &[String]) -> Option<BenchEntry> {
        let data = locked(&self.inner.data);
        let at = BOARDS.iter().position(|b| b.axis == axis)?;
        let best = data[at]
            .as_ref()?
            .rows
            .iter()
            .filter(|row| refs.iter().any(|r| arena_matches(&row.name, r)))
            .reduce(|best, r| if r.rating > best.rating { r } else { best })?;
        Some(BenchEntry {
            rating: best.rating,
            arena_rank: best.rank,
            arena_name: best.name.clone(),
        })
    }

    pub fn boards(&self) -> Vec<BenchBoard> {
        if self.is_empty() {
            return Vec::new();
        }
        let data = locked(&self.inner.data);
        BOARDS
            .iter()
            .zip(data.iter())
            .filter_map(|(board, stored)| {
                let stored = stored.as_ref()?;
                Some(BenchBoard {
                    axis: Some(board.key.into()),
                    axes: vec![board.key.into()],
                    label: board.label.into(),
                    url: LEADERBOARD_URL.into(),
                    published: stored.published.clone(),
                    fetched_at: stored.fetched_at.clone(),
                })
            })
            .collect()
    }
}

impl ArenaInner {
    fn join(self: &Arc<Self>) -> Shared<BoxFuture<'static, ()>> {
        self.flight.join(|| self.clone().refresh_all())
    }

    async fn fetch_page(&self, url: &str) -> Result<ArenaPage, String> {
        let mut attempt = 0;
        loop {
            let page = async {
                let request = Request::get(url).map_err(|e| e.to_string())?;
                let (body, _) =
                    get_text(self.options.fetch.as_ref(), request, FETCH_TIMEOUT).await?;
                if body.trim().is_empty() {
                    return Err("empty body".to_owned());
                }
                parse_arena_page(&serde_json::from_str(&body).map_err(|e| e.to_string())?)
            };
            match (page.await, ARENA_BACKOFF.get(attempt)) {
                (Ok(page), _) => return Ok(page),
                (Err(e), None) => return Err(e),
                (Err(_), Some(wait)) => (self.options.sleep)(Duration::from_secs(*wait)).await,
            }
            attempt += 1;
        }
    }

    async fn fetch_board(
        &self,
        board: &ArenaBoard,
        first: &mut bool,
    ) -> Result<Stored<BoardRow>, String> {
        let mut rows = Vec::new();
        let mut published: Option<String> = None;
        let mut total = usize::MAX;
        for pages in 0.. {
            let offset = pages * PAGE_SIZE;
            if offset >= total {
                break;
            }
            if pages >= MAX_PAGES {
                return Err("too many pages".into());
            }
            if !*first {
                (self.options.sleep)(PAGE_GAP).await;
            }
            *first = false;
            let page = self.fetch_page(&arena_url(board, offset)?).await?;
            if page.rows.is_empty() {
                return Err(format!("empty page at offset {offset}"));
            }
            total = page.total;
            rows.extend(page.rows);
            published = published.max(page.published);
        }
        Ok(Stored {
            published,
            fetched_at: time::iso((self.options.now)()),
            rows,
        })
    }

    async fn refresh_all(self: Arc<Self>) {
        let mut first = true;
        for (at, board) in BOARDS.iter().enumerate() {
            match self.fetch_board(board, &mut first).await {
                Ok(stored) => {
                    save_rows(&self.db, board.key, &stored);
                    locked(&self.data)[at] = Some(stored);
                }
                Err(e) => tracing::warn!("arena refresh failed for {}: {e}", board.label),
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AaRow {
    pub slug: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intelligence: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
}

/// Rows of one Artificial Analysis page, and how many pages there are.
pub fn parse_aa_page(body: &Value) -> Result<(Vec<AaRow>, u64), String> {
    let (Some(data), Some(pages)) = (
        body["data"].as_array(),
        body["pagination"]["total_pages"].as_u64(),
    ) else {
        return Err(BAD_SHAPE.into());
    };
    let rows = data
        .iter()
        .filter_map(|item| {
            Some(AaRow {
                slug: item["slug"].as_str()?.into(),
                name: item["name"].as_str()?.into(),
                intelligence: item["evaluations"]["artificial_analysis_intelligence_index"]
                    .as_f64(),
                speed: item["performance_v3"]["mean_output_tokens_per_second"].as_f64(),
            })
        })
        .collect();
    Ok((rows, pages))
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AaMatch {
    pub intelligence: Option<IntelligenceBench>,
    pub speed: Option<SpeedBench>,
}

struct AaInner {
    /// Sent in a header only; never logged.
    key: String,
    db: Db,
    options: BoardOptions,
    stored: Mutex<Option<Stored<AaRow>>>,
    flight: SingleFlight<()>,
}

/// The Artificial Analysis free-tier board (intelligence index and output speed). The free tier allows 100
/// requests a day, so a fresh stored board is reused across restarts.
pub struct ArtificialAnalysisBoard {
    inner: Arc<AaInner>,
    timer: Timer,
}

impl ArtificialAnalysisBoard {
    pub fn new(key: String, db: Db, options: BoardOptions) -> Self {
        let stored = load_rows(&db, AA_BOARD);
        Self {
            inner: Arc::new(AaInner {
                key,
                db,
                options,
                stored: Mutex::new(stored),
                flight: Default::default(),
            }),
            timer: Timer::default(),
        }
    }

    /// Fetches soon unless the stored board is fresh, then daily.
    pub fn start(&self) {
        let first = match self.inner.age().filter(|age| *age < AA_FRESH) {
            Some(age) => REFRESH.saturating_sub(age),
            None => soon(),
        };
        let inner = self.inner.clone();
        self.timer
            .start(first, REFRESH, move || inner.join_if_stale());
    }

    pub fn stop(&self) {
        self.timer.stop();
    }

    /// Fetches the board even when the stored one is fresh.
    pub async fn refresh(&self) {
        self.inner.flight.join(|| self.inner.clone().fetch()).await;
    }

    /// Does nothing while the stored board is under the freshness limit.
    pub async fn refresh_if_stale(&self) {
        self.inner.join_if_stale().await;
    }

    pub fn lookup(&self, slug: &str) -> Option<AaMatch> {
        let stored = locked(&self.inner.stored);
        let row = stored.as_ref()?.rows.iter().find(|r| r.slug == slug)?;
        let found = AaMatch {
            intelligence: row.intelligence.map(|score| IntelligenceBench {
                score,
                name: row.name.clone(),
            }),
            speed: row.speed.map(|tokens_per_second| SpeedBench {
                tokens_per_second,
                name: row.name.clone(),
            }),
        };
        (found != AaMatch::default()).then_some(found)
    }

    pub fn board(&self) -> Option<BenchBoard> {
        let stored = locked(&self.inner.stored);
        let stored = stored.as_ref()?;
        Some(BenchBoard {
            axis: None,
            axes: vec!["intelligence".into(), "speed".into()],
            label: "Artificial Analysis".into(),
            url: AA_URL.into(),
            published: stored.published.clone(),
            fetched_at: stored.fetched_at.clone(),
        })
    }
}

impl AaInner {
    /// How old the stored board is; `None` without one, or when it claims to be from the future.
    fn age(&self) -> Option<Duration> {
        let fetched: Timestamp = locked(&self.stored).as_ref()?.fetched_at.parse().ok()?;
        let age = (self.options.now)().duration_since(fetched);
        Duration::try_from(age).ok()
    }

    fn join_if_stale(self: &Arc<Self>) -> BoxFuture<'static, ()> {
        if self.age().is_some_and(|age| age < AA_FRESH) {
            return Box::pin(std::future::ready(()));
        }
        Box::pin(self.flight.join(|| self.clone().fetch()))
    }

    async fn fetch_page(&self, page: u64) -> Result<(Vec<AaRow>, u64, Option<u64>), String> {
        let url = format!("{AA_URL}/api/v2/language/models/free?page={page}");
        let mut attempt = 0;
        loop {
            let found = async {
                let request = Request::get(&url)
                    .and_then(|r| r.header(HeaderName::from_static("x-api-key"), &self.key))
                    .map_err(|e| e.to_string())?;
                let (body, headers) =
                    get_text(self.options.fetch.as_ref(), request, FETCH_TIMEOUT).await?;
                if body.trim().is_empty() {
                    return Err("empty body".to_owned());
                }
                let remaining = headers
                    .get("x-ratelimit-remaining")
                    .and_then(|v| v.to_str().ok()?.trim().parse().ok());
                let body = serde_json::from_str(&body).map_err(|e| e.to_string())?;
                let (rows, pages) = parse_aa_page(&body)?;
                Ok((rows, pages, remaining))
            };
            match (found.await, AA_BACKOFF.get(attempt)) {
                (Ok(found), _) => return Ok(found),
                (Err(e), None) => return Err(e),
                (Err(_), Some(wait)) => (self.options.sleep)(Duration::from_secs(*wait)).await,
            }
            attempt += 1;
        }
    }

    async fn fetch_all(&self) -> Result<Vec<AaRow>, String> {
        let mut rows = Vec::new();
        let (mut page, mut total) = (1, 1);
        while page <= total {
            if page > 1 {
                (self.options.sleep)(AA_PAGE_GAP).await;
            }
            let (found, pages, remaining) = self.fetch_page(page).await?;
            if page == 1 {
                if pages > AA_MAX_PAGES {
                    return Err("too many pages".into());
                }
                total = pages;
            }
            rows.extend(found);
            if page < total
                && let Some(left) = remaining.filter(|r| *r < AA_MIN_REMAINING)
            {
                return Err(format!(
                    "only {left} requests left in the daily quota, keeping the stored board"
                ));
            }
            page += 1;
        }
        Ok(rows)
    }

    async fn fetch(self: Arc<Self>) {
        match self.fetch_all().await {
            Ok(rows) => {
                let fetched_at = time::iso((self.options.now)());
                let stored = Stored {
                    published: fetched_at.get(..10).map(str::to_owned),
                    fetched_at,
                    rows,
                };
                save_rows(&self.db, AA_BOARD, &stored);
                *locked(&self.stored) = Some(stored);
            }
            Err(e) => tracing::warn!("artificial analysis refresh skipped: {e}"),
        }
    }
}

/// LMArena, Terminal-Bench and, when a key and `aa` slugs are configured, Artificial Analysis.
pub struct BenchBoards {
    arena: ArenaBoards,
    aa: Option<ArtificialAnalysisBoard>,
    tbench: TerminalBenchBoard,
}

impl BenchBoards {
    /// `env` reads the variable holding the Artificial Analysis key.
    pub fn new(
        config: &Config,
        db: Db,
        options: BoardOptions,
        env: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let key = config
            .artificial_analysis_key_env
            .as_deref()
            .and_then(env)
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty() && !aa_refs(config).is_empty());
        Self {
            arena: ArenaBoards::new(&arena_refs(config), db.clone(), options.clone()),
            aa: key.map(|key| ArtificialAnalysisBoard::new(key, db.clone(), options.clone())),
            tbench: TerminalBenchBoard::new(&tbench_refs(config), db, options),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.arena.is_empty() && self.aa.is_none() && self.tbench.is_empty()
    }

    pub fn start(&self) {
        self.arena.start();
        if let Some(aa) = &self.aa {
            aa.start();
        }
        self.tbench.start();
    }

    pub fn stop(&self) {
        self.arena.stop();
        if let Some(aa) = &self.aa {
            aa.stop();
        }
        self.tbench.stop();
    }

    pub async fn refresh(&self) {
        let aa = async {
            if let Some(aa) = &self.aa {
                aa.refresh_if_stale().await;
            }
        };
        tokio::join!(self.arena.refresh(), aa, self.tbench.refresh());
    }

    /// What the boards say about one catalog model.
    pub fn lookup(
        &self,
        arena: &[String],
        aa: Option<&str>,
        tbench: Option<&str>,
    ) -> Option<ModelBench> {
        let aa = aa.and_then(|slug| self.aa.as_ref()?.lookup(slug));
        let aa = aa.unwrap_or_default();
        let found = ModelBench {
            coding: self.arena.lookup(BenchAxis::Coding, arena),
            reasoning: self.arena.lookup(BenchAxis::Reasoning, arena),
            terminal: tbench.and_then(|name| self.tbench.lookup(name)),
            intelligence: aa.intelligence,
            speed: aa.speed,
        };
        (found != ModelBench::default()).then_some(found)
    }

    pub fn boards(&self) -> Vec<BenchBoard> {
        let mut boards = self.arena.boards();
        boards.extend(self.tbench.board());
        boards.extend(self.aa.as_ref().and_then(ArtificialAnalysisBoard::board));
        boards
    }
}

/// Blended list price in USD per million tokens, input to output 3:1.
pub fn blended_price(m: &ModelInfo) -> Option<f64> {
    Some((3.0 * m.input_price? + m.output_price?) / 4.0)
}

/// Rating above 1000 (mean of the available LMArena axes) per blended dollar.
pub fn value_score(m: &ModelInfo) -> Option<f64> {
    let price = blended_price(m).filter(|p| *p > 0.0)?;
    let bench = m.bench.as_ref()?;
    let ratings: Vec<f64> = [&bench.coding, &bench.reasoning]
        .into_iter()
        .flatten()
        .map(|e| e.rating)
        .collect();
    if ratings.is_empty() {
        return None;
    }
    let mean = ratings.iter().sum::<f64>() / ratings.len() as f64;
    Some((mean - 1000.0).max(0.0) / price)
}

fn rounded_value(m: &ModelInfo) -> Option<f64> {
    value_score(m).map(|v| (v * 1e6).round() / 1e6)
}

/// Each model's place on one axis among those that have a score; ties share a rank.
fn places(models: &[ModelInfo], score: impl Fn(&ModelInfo) -> Option<f64>) -> Vec<Option<u32>> {
    let scores: Vec<Option<f64>> = models.iter().map(score).collect();
    scores
        .iter()
        .map(|mine| {
            let mine = (*mine)?;
            let better = scores.iter().flatten().filter(|s| **s > mine).count();
            u32::try_from(better + 1).ok()
        })
        .collect()
}

/// Adds `ranks` to every model, ranking only against the others in the list.
pub fn with_ranks(mut models: Vec<ModelInfo>) -> Vec<ModelInfo> {
    let bench = |m: &ModelInfo| m.bench.clone().unwrap_or_default();
    let coding = places(&models, |m| bench(m).coding.map(|e| e.rating));
    let terminal = places(&models, |m| bench(m).terminal.map(|t| t.accuracy));
    let reasoning = places(&models, |m| bench(m).reasoning.map(|e| e.rating));
    let intelligence = places(&models, |m| bench(m).intelligence.map(|i| i.score));
    let speed = places(&models, |m| bench(m).speed.map(|s| s.tokens_per_second));
    let value = places(&models, rounded_value);
    for (i, model) in models.iter_mut().enumerate() {
        let ranks = ModelRanks {
            coding: coding[i],
            terminal: terminal[i],
            reasoning: reasoning[i],
            intelligence: intelligence[i],
            speed: speed[i],
            value: value[i],
        };
        if ranks != ModelRanks::default() {
            model.value_score = rounded_value(model);
            model.ranks = Some(ranks);
        }
    }
    models
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use http::HeaderValue;
    use serde_json::json;

    use super::*;
    use crate::fetch::Response;
    use crate::fetch::fake::{FakeFetch, answer};
    use crate::types::TerminalBench;

    const WEBDEV: &str = include_str!("../../../../test/fixtures/arena/webdev.json");
    const TEXT: &str = include_str!("../../../../test/fixtures/arena/text.json");
    const AA1: &str = include_str!("../../../../test/fixtures/aa/page1.json");
    const AA2: &str = include_str!("../../../../test/fixtures/aa/page2.json");
    const REFS: [&str; 3] = ["Claude Opus 5.5", "GLM-5.3", "GLM-5.3-Flash"];

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn query(request: &Request) -> HashMap<String, String> {
        request.url.query_pairs().into_owned().collect()
    }

    /// Options whose clock can be moved and whose pauses are only recorded, in milliseconds.
    pub(crate) struct Harness {
        pub fetch: Arc<FakeFetch>,
        pub options: BoardOptions,
        pub db: Db,
        pauses: Arc<Mutex<Vec<u128>>>,
        hours: Arc<AtomicUsize>,
    }

    impl Harness {
        pub(crate) fn new(answer: impl Fn(&Request) -> Response + Send + Sync + 'static) -> Self {
            Self::on(Db::in_memory().unwrap(), answer)
        }

        fn on(db: Db, answer: impl Fn(&Request) -> Response + Send + Sync + 'static) -> Self {
            let fetch = Arc::new(FakeFetch::new(move |r| Ok(answer(r))));
            let pauses: Arc<Mutex<Vec<u128>>> = Arc::default();
            let hours: Arc<AtomicUsize> = Arc::default();
            let (recorded, passed) = (pauses.clone(), hours.clone());
            let options = BoardOptions {
                fetch: fetch.clone(),
                now: Arc::new(move || {
                    let start: Timestamp = "2026-12-12T08:00:00Z".parse().unwrap();
                    let passed = passed.load(Ordering::SeqCst) as i64;
                    start + jiff::SignedDuration::from_hours(passed)
                }),
                sleep: Arc::new(move |wait| {
                    recorded.lock().unwrap().push(wait.as_millis());
                    Box::pin(async {})
                }),
            };
            Self {
                fetch,
                options,
                db,
                pauses,
                hours,
            }
        }

        fn pauses(&self) -> Vec<u128> {
            self.pauses.lock().unwrap().clone()
        }

        fn arena(&self, refs: &[&str]) -> ArenaBoards {
            ArenaBoards::new(&strings(refs), self.db.clone(), self.options.clone())
        }

        fn aa(&self) -> ArtificialAnalysisBoard {
            let key = "test-key-123".into();
            ArtificialAnalysisBoard::new(key, self.db.clone(), self.options.clone())
        }
    }

    pub(crate) fn arena_answer(request: &Request) -> Response {
        let source = if query(request)["config"] == "webdev" {
            WEBDEV
        } else {
            TEXT
        };
        answer(200, source)
    }

    pub(crate) fn aa_answer(request: &Request) -> Response {
        let source = if query(request)["page"] == "1" {
            AA1
        } else {
            AA2
        };
        let mut response = answer(200, source);
        response
            .headers
            .insert("x-ratelimit-remaining", HeaderValue::from_static("90"));
        response
    }

    fn name_of(entry: Option<BenchEntry>) -> Option<String> {
        entry.map(|e| e.arena_name)
    }

    #[test]
    fn reads_arena_pages() {
        let page = parse_arena_page(&serde_json::from_str(WEBDEV).unwrap()).unwrap();
        assert_eq!(page.total, 8);
        assert_eq!(page.published.as_deref(), Some("2026-12-10"));
        assert_eq!(page.rows[0].name, "Claude Opus 5.5 (Max)");
        assert_eq!((page.rows[0].rank, page.rows[0].votes), (1, 6167));
        assert!((page.rows[0].rating - 1817.36).abs() < 0.01);
        let page = parse_arena_page(&json!({"num_rows_total": 2, "rows": [
            {"row": {"model_name": "A", "rating": 1500, "rank": 3, "vote_count": 10}},
            {"row": {"model_name": "B"}},
        ]}))
        .unwrap();
        assert_eq!(page.rows.len(), 1);
        assert!(parse_arena_page(&json!({"error": "rate limited"})).is_err());
    }

    #[test]
    fn matches_a_name_or_the_name_before_a_parenthesis() {
        assert!(arena_matches("GLM-5.3 (Max)", "GLM-5.3"));
        assert!(arena_matches("GLM-5.3", "GLM-5.3"));
        assert!(!arena_matches("GLM-5.3-Flash", "GLM-5.3"));
        assert!(!arena_matches(
            "DeepSeek-V4-Pro Preview (High)",
            "DeepSeek-V4-Pro"
        ));
    }

    #[tokio::test]
    async fn fetches_both_boards_in_turn_and_takes_the_best_rating() {
        let h = Harness::new(arena_answer);
        let arena = h.arena(&REFS);
        arena.refresh().await;
        let asked: Vec<(String, String)> = h
            .fetch
            .requests()
            .iter()
            .map(|r| (query(r)["config"].clone(), query(r)["offset"].clone()))
            .collect();
        assert_eq!(
            asked,
            [("webdev".into(), "0".into()), ("text".into(), "0".into())]
        );
        assert_eq!(h.pauses(), [1500]);
        let opus = strings(&["Claude Opus 5.5"]);
        let coding = arena.lookup(BenchAxis::Coding, &opus).unwrap();
        assert_eq!(
            (coding.arena_name.as_str(), coding.arena_rank),
            ("Claude Opus 5.5 (Max)", 1)
        );
        let reasoning = arena.lookup(BenchAxis::Reasoning, &opus).unwrap();
        assert_eq!(
            (reasoning.arena_name.as_str(), reasoning.arena_rank),
            ("Claude Opus 5.5 (High)", 4)
        );
        let flash = arena.lookup(BenchAxis::Coding, &strings(&["GLM-5.3-Flash"]));
        assert_eq!(name_of(flash).unwrap(), "GLM-5.3-Flash");
        let both = arena.lookup(BenchAxis::Coding, &strings(&["GLM-5.3", "GLM-5.3-Flash"]));
        assert_eq!(name_of(both).unwrap(), "GLM-5.3 (Max)");
        let dated = strings(&["DeepSeek-V4.1-Flash-20261017"]);
        assert_eq!(
            name_of(arena.lookup(BenchAxis::Coding, &dated)).unwrap(),
            "DeepSeek-V4.1-Flash-20261017 (Max)"
        );
        assert_eq!(arena.lookup(BenchAxis::Reasoning, &dated), None);
        assert_eq!(arena.lookup(BenchAxis::Coding, &strings(&["Gemini"])), None);
        let published: Vec<(String, String)> = arena
            .boards()
            .into_iter()
            .map(|b| (b.label, b.published.unwrap()))
            .collect();
        assert_eq!(
            published,
            [
                ("LMArena WebDev".into(), "2026-12-10".into()),
                ("LMArena Text · Hard Prompts".into(), "2026-11-22".into()),
            ]
        );
    }

    #[tokio::test]
    async fn pages_until_the_reported_total() {
        let h = Harness::new(|request| {
            if query(request)["config"] == "text" {
                return answer(500, "{}");
            }
            let offset: usize = query(request)["offset"].parse().unwrap();
            let rows: Vec<Value> = (offset..(offset + 100).min(230))
                .map(|i| json!({"row": {"model_name": format!("M{i}"), "rating": 1000 + i}}))
                .collect();
            answer(
                200,
                json!({"num_rows_total": 230, "rows": rows}).to_string(),
            )
        });
        let arena = h.arena(&["M229"]);
        arena.refresh().await;
        let offsets: Vec<String> = h
            .fetch
            .requests()
            .iter()
            .filter(|r| query(r)["config"] == "webdev")
            .map(|r| query(r)["offset"].clone())
            .collect();
        assert_eq!(offsets, ["0", "100", "200"]);
        let found = arena.lookup(BenchAxis::Coding, &strings(&["M229"]));
        assert_eq!(found.unwrap().rating, 1229.0);
    }

    #[tokio::test]
    async fn retries_with_backoff_and_keeps_the_last_good_board() {
        let broken = Arc::new(AtomicBool::new(false));
        let failing = broken.clone();
        let calls = AtomicUsize::new(0);
        let h = Harness::new(move |request| {
            if calls.fetch_add(1, Ordering::SeqCst) < 2 {
                return answer(200, "");
            }
            if failing.load(Ordering::SeqCst) && query(request)["config"] == "webdev" {
                return answer(200, "not json");
            }
            arena_answer(request)
        });
        let arena = h.arena(&REFS);
        arena.refresh().await;
        assert_eq!(h.pauses()[..2], [2000, 5000]);
        let glm = strings(&["GLM-5.3"]);
        let before = arena.lookup(BenchAxis::Coding, &glm);
        assert!(before.is_some());
        broken.store(true, Ordering::SeqCst);
        let asked = h.fetch.requests().len();
        arena.refresh().await;
        assert!(h.pauses().contains(&10_000));
        assert_eq!(h.fetch.requests().len() - asked, 4 + 1);
        assert_eq!(arena.lookup(BenchAxis::Coding, &glm), before);
        assert_eq!(arena.boards().len(), 2);
    }

    #[tokio::test]
    async fn stores_the_arena_boards_and_does_nothing_without_references() {
        let h = Harness::new(arena_answer);
        let arena = h.arena(&REFS);
        arena.refresh().await;
        let next = Harness::on(h.db.clone(), arena_answer);
        let again = next.arena(&REFS);
        assert_eq!(again.boards(), arena.boards());
        assert!(
            again
                .lookup(BenchAxis::Coding, &strings(&["Claude Opus 5.5"]))
                .is_some()
        );
        assert!(next.fetch.requests().is_empty());

        let idle = next.arena(&[]);
        idle.start();
        idle.stop();
        assert!(idle.boards().is_empty() && next.fetch.requests().is_empty());
    }

    #[test]
    fn reads_artificial_analysis_pages() {
        let (mut rows, pages) = parse_aa_page(&serde_json::from_str(AA1).unwrap()).unwrap();
        assert_eq!(pages, 2);
        rows.extend(
            parse_aa_page(&serde_json::from_str(AA2).unwrap())
                .unwrap()
                .0,
        );
        let find = |slug: &str| rows.iter().find(|r| r.slug == slug).unwrap().clone();
        let opus = find("claude-opus-5-5");
        assert_eq!((opus.intelligence, opus.speed), (Some(59.0), Some(116.0)));
        let kimi = find("kimi-k3");
        assert_eq!((kimi.intelligence, kimi.speed), (None, Some(47.0)));
        let none = find("glm-4-5v");
        assert_eq!((none.intelligence, none.speed), (None, None));
        let old = json!({"pagination": {"total_pages": 1}, "data": [{
            "slug": "x", "name": "X", "performance": {"median_output_tokens_per_second": 99},
        }]});
        assert_eq!(parse_aa_page(&old).unwrap().0[0].speed, None);
        assert!(parse_aa_page(&json!({"error": "nope"})).is_err());
        assert!(parse_aa_page(&Value::Null).is_err());
    }

    #[tokio::test]
    async fn fetches_artificial_analysis_with_the_key_in_a_header() {
        let h = Harness::new(aa_answer);
        let aa = h.aa();
        aa.refresh().await;
        let requests = h.fetch.requests();
        let urls: Vec<&str> = requests.iter().map(|r| r.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://artificialanalysis.ai/api/v2/language/models/free?page=1",
                "https://artificialanalysis.ai/api/v2/language/models/free?page=2",
            ]
        );
        assert_eq!(h.pauses(), [1000]);
        assert!(
            requests
                .iter()
                .all(|r| r.headers["x-api-key"] == "test-key-123")
        );
        let found = aa.lookup("claude-opus-5-5").unwrap();
        assert_eq!(found.intelligence.unwrap().score, 59.0);
        assert_eq!(found.speed.unwrap().tokens_per_second, 116.0);
        assert_eq!(aa.lookup("kimi-k3").unwrap().intelligence, None);
        assert_eq!(aa.lookup("glm-4-5v"), None);
        assert_eq!(aa.lookup("claude-opus"), None);
        let board = aa.board().unwrap();
        assert_eq!(board.published.as_deref(), Some("2026-12-12"));
        assert_eq!(board.fetched_at, "2026-12-12T08:00:00.000Z");
    }

    #[tokio::test]
    async fn keeps_the_stored_board_when_a_page_fails_or_the_quota_is_low() {
        let broken = Arc::new(AtomicBool::new(false));
        let failing = broken.clone();
        let h = Harness::new(move |request| {
            if failing.load(Ordering::SeqCst) && query(request)["page"] == "2" {
                return answer(500, "oops");
            }
            aa_answer(request)
        });
        let aa = h.aa();
        aa.refresh().await;
        let before = aa.board();
        broken.store(true, Ordering::SeqCst);
        h.hours.store(25, Ordering::SeqCst);
        let asked = h.fetch.requests().len();
        aa.refresh().await;
        assert_eq!(h.fetch.requests().len() - asked, 1 + 3);
        assert_eq!(aa.board(), before);

        let low = Harness::new(|request| {
            let mut response = aa_answer(request);
            response
                .headers
                .insert("x-ratelimit-remaining", HeaderValue::from_static("9"));
            response
        });
        let aa = low.aa();
        aa.refresh().await;
        assert_eq!(low.fetch.requests().len(), 1);
        assert_eq!(aa.board(), None);
    }

    #[tokio::test]
    async fn reuses_a_stored_board_under_twenty_hours_old() {
        let first = Harness::new(aa_answer);
        first.aa().refresh().await;
        let next = Harness::on(first.db.clone(), aa_answer);
        let aa = next.aa();
        assert!(aa.lookup("glm-5-3").is_some());
        next.hours.store(19, Ordering::SeqCst);
        aa.refresh_if_stale().await;
        assert!(next.fetch.requests().is_empty());
        next.hours.store(21, Ordering::SeqCst);
        aa.refresh_if_stale().await;
        assert_eq!(next.fetch.requests().len(), 2);
    }

    fn model(
        id: &str,
        price: Option<(f64, f64)>,
        coding: Option<f64>,
        reasoning: Option<f64>,
    ) -> ModelInfo {
        let entry = |rating| BenchEntry {
            rating,
            arena_rank: 1,
            arena_name: "x".into(),
        };
        ModelInfo {
            id: id.into(),
            input_price: price.map(|p| p.0),
            output_price: price.map(|p| p.1),
            bench: (coding.is_some() || reasoning.is_some()).then(|| ModelBench {
                coding: coding.map(entry),
                reasoning: reasoning.map(entry),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn ranks_each_axis_with_ties_sharing_a_place() {
        let mut fast = model("e", None, None, None);
        fast.bench = Some(ModelBench {
            terminal: Some(TerminalBench {
                accuracy: 40.0,
                board_rank: 1,
                name: "e".into(),
                agent: "a".into(),
                effort: None,
            }),
            speed: Some(SpeedBench {
                tokens_per_second: 200.0,
                name: "e".into(),
            }),
            ..Default::default()
        });
        let ranked = with_ranks(vec![
            model("a", None, Some(1500.0), Some(1400.0)),
            model("b", None, Some(1600.0), None),
            model("c", None, Some(1500.0), Some(1450.0)),
            model("d", None, None, None),
            fast,
        ]);
        let ranks = |i: usize| ranked[i].ranks.clone().unwrap_or_default();
        assert_eq!((ranks(1).coding, ranks(1).reasoning), (Some(1), None));
        assert_eq!((ranks(0).coding, ranks(0).reasoning), (Some(2), Some(2)));
        assert_eq!((ranks(2).coding, ranks(2).reasoning), (Some(2), Some(1)));
        assert_eq!(ranked[3].ranks, None);
        assert_eq!((ranks(4).terminal, ranks(4).speed), (Some(1), Some(1)));
    }

    #[test]
    fn values_rating_above_a_thousand_per_blended_dollar() {
        let m = model("a", Some((2.0, 6.0)), Some(1600.0), Some(1400.0));
        assert_eq!(value_score(&m), Some(500.0 / 3.0));
        assert_eq!(value_score(&model("c", Some((1.0, 1.0)), None, None)), None);
        let free = model("d", Some((0.0, 0.0)), Some(1500.0), None);
        assert_eq!(value_score(&free), None);
        let weak = model("e", Some((1.0, 1.0)), Some(900.0), None);
        assert_eq!(value_score(&weak), Some(0.0));
        let ranked = with_ranks(vec![
            model("cheap", Some((1.0, 1.0)), Some(1500.0), None),
            model("pricey", Some((4.0, 4.0)), Some(1700.0), None),
            model("tie", Some((1.0, 1.0)), Some(1500.0), None),
            model("unpriced", None, Some(1900.0), None),
        ]);
        let value: Vec<Option<u32>> = ranked
            .iter()
            .map(|m| m.ranks.as_ref().and_then(|r| r.value))
            .collect();
        assert_eq!(value, [Some(1), Some(3), Some(1), None]);
    }
}
