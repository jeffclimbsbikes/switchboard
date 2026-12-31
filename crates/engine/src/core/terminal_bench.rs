//! The public Terminal-Bench leaderboard for the `tbench` names in the config.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::pricing::get_text;
use crate::core::rankings::{BoardOptions, load_board, save_board};
use crate::core::usage::{SingleFlight, Timer, soon};
use crate::db::Db;
use crate::fetch::Request;
use crate::time;
use crate::types::{BenchBoard, TerminalBench};

pub const TBENCH_URL: &str = "https://www.tbench.ai/leaderboard";

const BOARD: &str = "tbench";
const BACKOFF: [u64; 3] = [2, 5, 10];
const REFRESH: Duration = Duration::from_secs(24 * 3600);
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TbenchRow {
    pub model: String,
    pub agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub accuracy: f64,
    pub rank: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Leaderboard {
    pub label: String,
    #[serde(skip_serializing)]
    pub published: Option<String>,
    pub rows: Vec<TbenchRow>,
}

#[derive(Debug, Clone)]
struct Stored {
    board: Leaderboard,
    fetched_at: String,
}

/// The React Server Components payload of a Next.js page, as one string.
fn flight_data(html: &str) -> String {
    static PUSH: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r#"self\.__next_f\.push\(\[1,("(?:[^"\\]|\\.)*")\]\)"#).ok());
    PUSH.iter()
        .flat_map(|push| push.captures_iter(html))
        .filter_map(|c| serde_json::from_str::<String>(&c[1]).ok())
        .collect()
}

fn label(value: &Value) -> Option<String> {
    let label = value["label"].as_str()?.trim();
    (!label.is_empty()).then(|| label.to_owned())
}

fn row(item: &Value) -> Option<TbenchRow> {
    let meta = &item["metadata"];
    Some(TbenchRow {
        model: label(&meta["model_display"])?,
        agent: label(&meta["agent_display"])?,
        effort: meta["reasoning_effort"]
            .as_str()
            .filter(|e| !e.is_empty())
            .map(str::to_owned),
        accuracy: item["metrics"]["accuracy"].as_f64()?,
        rank: item["rank"].as_f64().map_or(0, |r| r as u32),
    })
}

fn date(text: &str) -> Option<String> {
    let day = text.get(..10)?;
    let shaped = day.bytes().enumerate().all(|(i, b)| match i {
        4 | 7 => b == b'-',
        _ => b.is_ascii_digit(),
    });
    shaped.then(|| day.to_owned())
}

/// Reads the `{"leaderboard":…,"rows":[…]}` record the page renders from. Rows without a model, an agent
/// or an accuracy are dropped.
pub fn parse_tbench_page(html: &str) -> Result<Leaderboard, String> {
    const START: &str = ":{\"leaderboard\":";
    for line in flight_data(html).lines() {
        let Some(at) = line.find(START) else {
            continue;
        };
        let record: Value = serde_json::from_str(&line[at + 1..]).map_err(|e| e.to_string())?;
        let (board, Some(rows)) = (&record["leaderboard"], record["rows"].as_array()) else {
            continue;
        };
        if !board.is_object() {
            continue;
        }
        let title = board["title"].as_str().map(str::trim);
        return Ok(Leaderboard {
            label: title
                .filter(|t| !t.is_empty())
                .unwrap_or("Terminal-Bench")
                .into(),
            published: board["updated_at"].as_str().and_then(date),
            rows: rows.iter().filter_map(row).collect(),
        });
    }
    Err("no leaderboard record in the page".into())
}

struct Inner {
    empty: bool,
    db: Db,
    options: BoardOptions,
    stored: std::sync::Mutex<Option<Stored>>,
    flight: SingleFlight<()>,
}

/// Fetched at start and then daily; a failed or empty fetch keeps the last good board, which is stored so a
/// restart keeps it too.
pub struct TerminalBenchBoard {
    inner: Arc<Inner>,
    timer: Timer,
}

impl TerminalBenchBoard {
    pub fn new(refs: &[String], db: Db, options: BoardOptions) -> Self {
        let stored = load_board(&db, BOARD).and_then(|row| {
            let mut board: Leaderboard = serde_json::from_str(&row.rows)
                .inspect_err(|_| tracing::warn!("ignoring unreadable stored Terminal-Bench board"))
                .ok()?;
            board.published = row.published;
            Some(Stored {
                board,
                fetched_at: row.fetched_at,
            })
        });
        Self {
            inner: Arc::new(Inner {
                empty: refs.is_empty(),
                db,
                options,
                stored: std::sync::Mutex::new(stored),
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

    /// The best run of exactly this model name, whatever the agent or effort.
    pub fn lookup(&self, name: &str) -> Option<TerminalBench> {
        let stored = self.inner.stored();
        let best = stored
            .as_ref()?
            .board
            .rows
            .iter()
            .filter(|r| r.model == name)
            .reduce(|best, r| if r.accuracy > best.accuracy { r } else { best })?;
        Some(TerminalBench {
            accuracy: best.accuracy,
            board_rank: best.rank,
            name: best.model.clone(),
            agent: best.agent.clone(),
            effort: best.effort.clone(),
        })
    }

    pub fn board(&self) -> Option<BenchBoard> {
        let stored = self.inner.stored();
        let stored = stored.as_ref().filter(|_| !self.is_empty())?;
        Some(BenchBoard {
            axis: None,
            axes: vec!["terminal".into()],
            label: stored.board.label.clone(),
            url: TBENCH_URL.into(),
            published: stored.board.published.clone(),
            fetched_at: stored.fetched_at.clone(),
        })
    }
}

impl Inner {
    fn stored(&self) -> std::sync::MutexGuard<'_, Option<Stored>> {
        self.stored
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn join(
        self: &Arc<Self>,
    ) -> futures_util::future::Shared<futures_util::future::BoxFuture<'static, ()>> {
        self.flight.join(|| self.clone().refresh_once())
    }

    async fn fetch_page(&self) -> Result<Leaderboard, String> {
        let mut attempt = 0;
        loop {
            let page = async {
                let request = Request::get(TBENCH_URL).map_err(|e| e.to_string())?;
                let (body, _) =
                    get_text(self.options.fetch.as_ref(), request, FETCH_TIMEOUT).await?;
                parse_tbench_page(&body)
            };
            match (page.await, BACKOFF.get(attempt)) {
                (Ok(page), _) => return Ok(page),
                (Err(e), None) => return Err(e),
                (Err(_), Some(wait)) => (self.options.sleep)(Duration::from_secs(*wait)).await,
            }
            attempt += 1;
        }
    }

    async fn refresh_once(self: Arc<Self>) {
        let page = self
            .fetch_page()
            .await
            .and_then(|page| match page.rows.is_empty() {
                true => Err("the leaderboard has no rows".into()),
                false => Ok(page),
            });
        match page {
            Ok(board) => {
                let fetched_at = time::iso((self.options.now)());
                match serde_json::to_string(&board) {
                    Ok(rows) => save_board(
                        &self.db,
                        BOARD,
                        board.published.as_deref(),
                        &fetched_at,
                        &rows,
                    ),
                    Err(e) => tracing::warn!("could not store the Terminal-Bench board: {e}"),
                }
                *self.stored() = Some(Stored { board, fetched_at });
            }
            Err(e) => {
                tracing::warn!("terminal-bench refresh failed, keeping the stored board: {e}");
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::fetch::fake::{FakeFetch, answer};

    pub(crate) const PAGE: &str = include_str!("../../../../test/fixtures/tbench/leaderboard.html");

    fn options(fetch: Arc<FakeFetch>) -> BoardOptions {
        BoardOptions {
            now: Arc::new(|| "2026-12-12T08:00:00Z".parse().unwrap()),
            sleep: Arc::new(|_| Box::pin(async {})),
            ..BoardOptions::new(fetch)
        }
    }

    fn page() -> Arc<FakeFetch> {
        Arc::new(FakeFetch::new(|_| Ok(answer(200, PAGE))))
    }

    fn board(names: &[&str], fetch: Arc<FakeFetch>, db: Db) -> TerminalBenchBoard {
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        TerminalBenchBoard::new(&names, db, options(fetch))
    }

    #[test]
    fn reads_the_record_from_the_page() {
        let found = parse_tbench_page(PAGE).unwrap();
        assert_eq!(found.label, "Terminal-Bench 4.1");
        assert_eq!(found.published.as_deref(), Some("2026-12-12"));
        assert_eq!(found.rows.len(), 7);
        assert_eq!(
            found.rows[0],
            TbenchRow {
                model: "Opus 5.5".into(),
                agent: "Claude Code".into(),
                effort: Some("max".into()),
                accuracy: 65.76,
                rank: 3,
            }
        );
        assert_eq!(
            found.rows.iter().filter(|r| r.model == "Opus 5.5").count(),
            1
        );
        let err = parse_tbench_page("<html><body>maintenance</body></html>").unwrap_err();
        assert!(err.contains("no leaderboard record"));
    }

    #[tokio::test]
    async fn takes_the_best_run_of_the_exact_name() {
        let fetch = page();
        let tb = board(&["GLM-5.3"], fetch.clone(), Db::in_memory().unwrap());
        tb.refresh().await;
        assert_eq!(fetch.requests()[0].url.as_str(), TBENCH_URL);
        assert_eq!(
            tb.lookup("GLM-5.3"),
            Some(TerminalBench {
                accuracy: 41.21,
                board_rank: 35,
                name: "GLM-5.3".into(),
                agent: "Claude Code".into(),
                effort: Some("max".into()),
            })
        );
        assert_eq!(tb.lookup("GLM-5.3-Flash").unwrap().accuracy, 36.97);
        assert_eq!(tb.lookup("GLM 5.3"), None);
        assert_eq!(tb.lookup("MiniMax M3").unwrap().agent, "mini-swe-agent");
        let meta = tb.board().unwrap();
        assert_eq!(meta.label, "Terminal-Bench 4.1");
        assert_eq!(meta.published.as_deref(), Some("2026-12-12"));
    }

    #[tokio::test]
    async fn keeps_the_last_good_board() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let fetch = Arc::new(FakeFetch::new(move |_| {
            let empty = r#"self.__next_f.push([1,"1:{\"leaderboard\":{},\"rows\":[]}"])"#;
            Ok(match counted.fetch_add(1, Ordering::SeqCst) {
                0 => answer(200, PAGE),
                1..=4 => answer(503, ""),
                _ => answer(200, empty),
            })
        }));
        let tb = board(&["Opus 5.5"], fetch, Db::in_memory().unwrap());
        for _ in 0..3 {
            tb.refresh().await;
        }
        assert_eq!(tb.lookup("Opus 5.5").unwrap().accuracy, 65.76);
        assert_eq!(calls.load(Ordering::SeqCst), 6);
    }

    #[tokio::test]
    async fn stores_the_board_for_the_next_start() {
        let db = Db::in_memory().unwrap();
        board(&["Kimi K3"], page(), db.clone()).refresh().await;
        let fetch = page();
        let again = board(&["Kimi K3"], fetch.clone(), db);
        assert_eq!(again.lookup("Kimi K3").unwrap().accuracy, 23.03);
        assert_eq!(
            again.board().unwrap().fetched_at,
            "2026-12-12T08:00:00.000Z"
        );
        assert!(fetch.requests().is_empty());
    }

    #[tokio::test]
    async fn does_nothing_without_names() {
        let fetch = page();
        let tb = board(&[], fetch.clone(), Db::in_memory().unwrap());
        tb.start();
        tb.stop();
        assert_eq!(tb.board(), None);
        assert!(fetch.requests().is_empty());
    }
}
