//! List prices read from the providers' pricing pages for the `price_ref`s in the config.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use http::HeaderMap;
use jiff::Timestamp;
use regex::Regex;

use crate::core::usage::{Timer, soon};
use crate::fetch::{Fetch, Request};
use crate::time;

const REFRESH: Duration = Duration::from_secs(12 * 3600);
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
const PAGE_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PriceSource {
    Ollama,
    Anthropic,
}

impl PriceSource {
    fn url(self) -> &'static str {
        match self {
            Self::Ollama => "https://ollama.com/pricing",
            Self::Anthropic => "https://platform.claude.com/docs/en/about-claude/pricing.md",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Ollama => "ollama.com/pricing",
            Self::Anthropic => "anthropic pricing",
        }
    }
}

/// USD per million tokens.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Prices {
    pub input: Option<f64>,
    pub output: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListPrice {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub source: &'static str,
    pub fetched_at: String,
}

/// Model name and prices, in page order; the first row of a name wins.
pub type Table = Vec<(String, Prices)>;

/// `<source>:<model>`.
pub fn parse_price_ref(reference: &str) -> Option<(PriceSource, &str)> {
    let (source, name) = reference.split_once(':')?;
    let source = match source {
        "ollama" => PriceSource::Ollama,
        "anthropic" => PriceSource::Anthropic,
        _ => return None,
    };
    let name = name.trim();
    (!name.is_empty()).then_some((source, name))
}

fn regex(cell: &'static LazyLock<Option<Regex>>) -> Option<&'static Regex> {
    cell.as_ref()
}

macro_rules! pattern {
    ($text:expr) => {{
        static PATTERN: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new($text).ok());
        regex(&PATTERN)
    }};
}

fn decode(text: &str) -> String {
    let Some(entity) = pattern!(r"(?i)&(#x[0-9a-f]+|#\d+|[a-z]+);") else {
        return text.into();
    };
    entity
        .replace_all(text, |c: &regex::Captures| {
            let body = &c[1];
            let decoded = match body.strip_prefix('#') {
                Some(number) => {
                    let code = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok(),
                        None => number.parse().ok(),
                    };
                    code.filter(|c| *c > 0).and_then(char::from_u32)
                }
                None => match body.to_ascii_lowercase().as_str() {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    _ => None,
                },
            };
            decoded.map_or_else(|| c[0].to_owned(), String::from)
        })
        .into_owned()
}

fn dollars(text: &str) -> Option<f64> {
    let found = pattern!(r"^\$\s*(\d[\d,]*(?:\.\d+)?)")?.captures(text.trim())?;
    found[1]
        .replace(',', "")
        .parse()
        .ok()
        .filter(|n: &f64| n.is_finite())
}

fn add_row(table: &mut Table, seen: &mut HashMap<String, ()>, name: &str, prices: Prices) {
    if !name.is_empty() && seen.insert(name.to_owned(), ()).is_none() {
        table.push((name.to_owned(), prices));
    }
}

/// Rows of the ollama.com/pricing table, keyed by the exact text of the Model cell.
pub fn parse_ollama_pricing(html: &str) -> Table {
    let (mut table, mut seen) = (Table::new(), HashMap::new());
    let (Some(row), Some(cell), Some(tag)) = (
        pattern!(r"(?is)<tr\b[^>]*>(.*?)</tr>"),
        pattern!(r"(?is)<td\b[^>]*>(.*?)</td>"),
        pattern!(r"<[^>]*>"),
    ) else {
        return table;
    };
    for found in row.captures_iter(html) {
        let cells: Vec<String> = cell
            .captures_iter(&found[1])
            .map(|c| decode(&tag.replace_all(&c[1], "")).trim().to_owned())
            .collect();
        if let [name, input, _, output, ..] = cells.as_slice() {
            let prices = Prices {
                input: dollars(input),
                output: dollars(output),
            };
            add_row(&mut table, &mut seen, name, prices);
        }
    }
    table
}

fn markdown_cell(cell: &str) -> String {
    let (Some(sup), Some(link)) = (
        pattern!(r"(?is)<sup>.*?</sup>"),
        pattern!(r"\[([^\]]*)\]\([^)]*\)"),
    ) else {
        return cell.into();
    };
    let cell = sup.replace_all(cell, "");
    let cell = link.replace_all(&cell, "$1");
    cell.replace(['*', '_', '`'], "").trim().to_owned()
}

/// Rows of the first model table on the pricing page. Input is the second column and output the last.
pub fn parse_anthropic_pricing(markdown: &str) -> Table {
    let (mut table, mut seen) = (Table::new(), HashMap::new());
    let Some(header) = pattern!(r"(?i)^\|\s*Model\s*\|\s*Base input tokens") else {
        return table;
    };
    let lines = markdown.lines().skip_while(|l| !header.is_match(l)).skip(2);
    for line in lines.map(str::trim).take_while(|l| l.starts_with('|')) {
        let inner = line.strip_prefix('|').unwrap_or(line);
        let inner = inner.strip_suffix('|').unwrap_or(inner);
        let cells: Vec<String> = inner.split('|').map(markdown_cell).collect();
        if let [name, input, .., output] = cells.as_slice() {
            let prices = Prices {
                input: dollars(input),
                output: dollars(output),
            };
            add_row(&mut table, &mut seen, name, prices);
        }
    }
    table
}

/// Anthropic names rows with a parenthetical suffix, so the bare name matches too.
fn find(source: PriceSource, table: &Table, name: &str) -> Option<Prices> {
    let exact = table.iter().find(|(key, _)| key == name);
    let found = exact.or_else(|| {
        let prefix = format!("{name} (");
        table
            .iter()
            .filter(|_| source == PriceSource::Anthropic)
            .find(|(key, _)| key.starts_with(&prefix))
    })?;
    Some(found.1)
}

/// A GET that wants a whole 2xx answer.
pub(crate) async fn get_text(
    fetch: &dyn Fetch,
    mut request: Request,
    timeout: Duration,
) -> Result<(String, HeaderMap), String> {
    request.timeout = timeout;
    request.limit = PAGE_LIMIT;
    request.redirects = 5;
    let response = fetch.fetch(request).await.map_err(|e| e.to_string())?;
    if !response.status.is_success() {
        return Err(format!("HTTP {}", response.status.as_u16()));
    }
    Ok((
        String::from_utf8_lossy(&response.body).into_owned(),
        response.headers,
    ))
}

type Tables = HashMap<PriceSource, (Arc<Table>, String)>;

struct Inner {
    sources: Vec<PriceSource>,
    fetch: Arc<dyn Fetch>,
    now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    tables: Mutex<Tables>,
}

/// Fetches only the sources the references name; a failed fetch or parse keeps the last good values.
pub struct PriceBook {
    inner: Arc<Inner>,
    timer: Timer,
}

impl PriceBook {
    pub fn new(refs: &[String], fetch: Arc<dyn Fetch>) -> Self {
        Self::with_clock(refs, fetch, Arc::new(Timestamp::now))
    }

    pub fn with_clock(
        refs: &[String],
        fetch: Arc<dyn Fetch>,
        now: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    ) -> Self {
        let mut sources = Vec::new();
        for (source, _) in refs.iter().filter_map(|r| parse_price_ref(r)) {
            if !sources.contains(&source) {
                sources.push(source);
            }
        }
        Self {
            inner: Arc::new(Inner {
                sources,
                fetch,
                now,
                tables: Mutex::default(),
            }),
            timer: Timer::default(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.inner.sources.is_empty()
    }

    /// Fetches soon and then every 12 hours, in the background.
    pub fn start(&self) {
        if self.is_empty() {
            return;
        }
        let inner = self.inner.clone();
        self.timer.start(soon(), REFRESH, move || {
            let inner = inner.clone();
            async move { inner.refresh().await }
        });
    }

    pub fn stop(&self) {
        self.timer.stop();
    }

    pub async fn refresh(&self) {
        self.inner.refresh().await;
    }

    pub fn lookup(&self, reference: &str) -> Option<ListPrice> {
        let (source, name) = parse_price_ref(reference)?;
        let tables = self
            .inner
            .tables
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (table, fetched_at) = tables.get(&source)?;
        let prices = find(source, table, name)?;
        (prices != Prices::default()).then(|| ListPrice {
            input: prices.input,
            output: prices.output,
            source: source.label(),
            fetched_at: fetched_at.clone(),
        })
    }
}

impl Inner {
    async fn refresh(&self) {
        let sources = self.sources.iter().map(|s| self.fetch_source(*s));
        futures_util::future::join_all(sources).await;
    }

    async fn fetch_source(&self, source: PriceSource) {
        let table = async {
            let request = Request::get(source.url()).map_err(|e| e.to_string())?;
            let (body, _) = get_text(self.fetch.as_ref(), request, FETCH_TIMEOUT).await?;
            let table = match source {
                PriceSource::Ollama => parse_ollama_pricing(&body),
                PriceSource::Anthropic => parse_anthropic_pricing(&body),
            };
            if table.is_empty() {
                return Err("no price table found".to_owned());
            }
            Ok(table)
        };
        match table.await {
            Ok(table) => {
                let fetched = (Arc::new(table), time::iso((self.now)()));
                self.tables
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(source, fetched);
            }
            Err(e) => tracing::warn!("price refresh failed for {}: {e}", source.label()),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::fetch::fake::{FakeFetch, answer};

    pub(crate) const OLLAMA: &str = include_str!("../../../../test/fixtures/pricing/ollama.html");
    const ANTHROPIC: &str = include_str!("../../../../test/fixtures/pricing/anthropic.md");

    fn row(table: &Table, name: &str) -> Option<(Option<f64>, Option<f64>)> {
        let found = table.iter().find(|(n, _)| n == name)?;
        Some((found.1.input, found.1.output))
    }

    pub(crate) fn book(refs: &[&str], fetch: Arc<FakeFetch>) -> PriceBook {
        let refs: Vec<String> = refs.iter().map(|r| r.to_string()).collect();
        let now = Arc::new(|| "2026-01-02T03:04:05Z".parse().unwrap());
        PriceBook::with_clock(&refs, fetch, now)
    }

    #[test]
    fn reads_the_ollama_table() {
        let table = parse_ollama_pricing(OLLAMA);
        assert_eq!(row(&table, "glm-5.3"), Some((Some(1.4), Some(4.4))));
        assert_eq!(row(&table, "beam"), Some((Some(0.125), Some(0.4))));
        assert_eq!(
            row(&table, "deepseek-v4.1-flash"),
            Some((Some(0.3), Some(1.2)))
        );
        assert_eq!(
            row(&table, "deepseek-v4.1-flash (Off-Peak)"),
            Some((Some(0.15), Some(0.6)))
        );
        assert_eq!(row(&table, "deepseek-v4.1"), None);
        assert_eq!(row(&table, "clef"), Some((Some(0.24), None)));
        let html = "<tr><td><a>a&amp;b</a></td><td>$1.50</td><td>-</td><td>$&#50;.00</td></tr>";
        assert_eq!(
            row(&parse_ollama_pricing(html), "a&b"),
            Some((Some(1.5), Some(2.0)))
        );
    }

    #[test]
    fn reads_the_first_anthropic_table() {
        let table = parse_anthropic_pricing(ANTHROPIC);
        assert_eq!(
            row(&table, "Claude Opus 5.5"),
            Some((Some(4.0), Some(20.0)))
        );
        assert_eq!(row(&table, "Claude Opus 5"), Some((Some(5.0), Some(25.0))));
        assert_eq!(
            row(&table, "Claude Sonnet 5"),
            Some((Some(2.0), Some(10.0)))
        );
    }

    #[test]
    fn splits_a_reference_at_the_first_colon() {
        assert_eq!(
            parse_price_ref("ollama:glm-5.3"),
            Some((PriceSource::Ollama, "glm-5.3"))
        );
        assert_eq!(
            parse_price_ref("anthropic:Claude Opus 5.5"),
            Some((PriceSource::Anthropic, "Claude Opus 5.5"))
        );
        assert_eq!(parse_price_ref("other:x"), None);
        assert_eq!(parse_price_ref("nope"), None);
    }

    #[tokio::test]
    async fn fetches_only_referenced_sources() {
        let fetch = Arc::new(FakeFetch::new(|_| Ok(answer(200, OLLAMA))));
        let book = book(&["ollama:glm-5.3", "ollama:clef"], fetch.clone());
        book.refresh().await;
        let asked: Vec<String> = fetch.requests().iter().map(|r| r.url.to_string()).collect();
        assert_eq!(asked, ["https://ollama.com/pricing"]);
        assert_eq!(
            book.lookup("ollama:glm-5.3"),
            Some(ListPrice {
                input: Some(1.4),
                output: Some(4.4),
                source: "ollama.com/pricing",
                fetched_at: "2026-01-02T03:04:05.000Z".into(),
            })
        );
        assert_eq!(book.lookup("anthropic:Claude Opus 5.5"), None);
        assert_eq!(book.lookup("ollama:missing"), None);
    }

    #[tokio::test]
    async fn takes_the_first_row_of_a_model() {
        let fetch = Arc::new(FakeFetch::new(|_| Ok(answer(200, ANTHROPIC))));
        let refs = ["anthropic:Claude Haiku 5.5", "anthropic:Claude Haiku 4.5"];
        let book = book(&refs, fetch);
        book.refresh().await;
        let haiku = book.lookup(refs[0]).unwrap();
        assert_eq!((haiku.input, haiku.output), (Some(0.1), Some(0.5)));
        let older = book.lookup(refs[1]).unwrap();
        assert_eq!((older.input, older.output), (Some(1.0), Some(5.0)));
    }

    #[tokio::test]
    async fn keeps_the_last_good_values() {
        let broken = Arc::new(AtomicBool::new(false));
        let failing = broken.clone();
        let fetch = Arc::new(FakeFetch::new(move |_| {
            Ok(match failing.load(Ordering::SeqCst) {
                false => answer(200, OLLAMA),
                true => answer(200, "<html>changed</html>"),
            })
        }));
        let book = book(&["ollama:glm-5.3"], fetch);
        book.refresh().await;
        broken.store(true, Ordering::SeqCst);
        book.refresh().await;
        assert_eq!(book.lookup("ollama:glm-5.3").unwrap().input, Some(1.4));
    }

    #[tokio::test]
    async fn does_nothing_without_references() {
        let fetch = Arc::new(FakeFetch::new(|_| Ok(answer(500, ""))));
        let book = book(&[], fetch.clone());
        book.start();
        book.refresh().await;
        book.stop();
        assert!(fetch.requests().is_empty());
    }
}
