//! Past work: live sessions and archived summaries, as the `history` tool and the dashboard see them.

use std::path::{Path, PathBuf};

use crate::api::{Caller, Error, ErrorCode, Result};
use crate::config::Config;
use crate::core::archive::{ArchiveEntry, read_index, summary_path};
use crate::db::Db;
use crate::types::{
    DashboardArchive, HistoryEntry, HistoryQuery, HistoryResult, HistoryState, SessionState,
};

const DEFAULT_LIMIT: u32 = 10;
const MAX_LIMIT: u32 = 50;
pub const DASHBOARD_ARCHIVE_SHOWN: usize = 20;

#[derive(Clone)]
pub struct HistoryService {
    db: Db,
    /// `None` without `[archive]`.
    dir: Option<PathBuf>,
}

struct Live {
    entry: HistoryEntry,
    owner: Option<String>,
    workspace: String,
}

fn matches(text: &str, words: &[String]) -> bool {
    let text = text.to_lowercase();
    words.iter().all(|w| text.contains(w))
}

fn newest_first(a: &HistoryEntry, b: &HistoryEntry) -> std::cmp::Ordering {
    b.updated.cmp(&a.updated)
}

fn read(dir: &Path, entry: &ArchiveEntry) -> Option<String> {
    std::fs::read_to_string(summary_path(dir, entry)?).ok()
}

impl HistoryService {
    pub fn new(config: &Config, db: Db) -> Self {
        Self {
            db,
            dir: config.archive.as_ref().map(|a| a.dir.clone()),
        }
    }

    fn query_live(&self) -> rusqlite::Result<Vec<Live>> {
        let conn = self.db.lock();
        let mut query = conn.prepare(
            "SELECT name, agent, title, created_at, updated_at, state, last_activity, owner, workspace
             FROM sessions ORDER BY created_at, name",
        )?;
        let rows = query.query_map([], |r| {
            let name: String = r.get(0)?;
            let state: String = r.get(5)?;
            Ok(Live {
                entry: HistoryEntry {
                    id: name.clone(),
                    session: name,
                    agent: r.get(1)?,
                    workspace: r.get(8)?,
                    title: r.get(2)?,
                    created: r.get(3)?,
                    updated: r.get(4)?,
                    state: HistoryState::Live,
                    session_state: SessionState::parse(&state),
                    summary_line: r.get::<_, Option<String>>(6)?.filter(|a| !a.is_empty()),
                    path: None,
                },
                owner: r.get(7)?,
                workspace: r.get(8)?,
            })
        })?;
        rows.collect()
    }

    fn live(&self, caller: &Caller) -> Vec<HistoryEntry> {
        let rows = self.query_live().unwrap_or_else(|e| {
            tracing::warn!("history: could not read the sessions: {e}");
            Vec::new()
        });
        rows.into_iter()
            .filter(|r| caller.may_use(r.owner.as_deref(), &r.entry.agent, &r.workspace))
            .map(|r| r.entry)
            .collect()
    }

    fn archived(&self, caller: &Caller) -> Vec<ArchiveEntry> {
        let Some(dir) = &self.dir else {
            return Vec::new();
        };
        let mut entries = read_index(dir);
        entries.retain(|e| caller.may_use(e.owner.as_deref(), &e.agent, &e.workspace));
        entries
    }

    fn archived_entry(&self, e: &ArchiveEntry, caller: &Caller) -> HistoryEntry {
        let path = self
            .dir
            .as_deref()
            .filter(|_| !caller.restricted())
            .and_then(|dir| summary_path(dir, e))
            .map(|p| p.display().to_string());
        HistoryEntry {
            id: e.id(),
            session: e.session.clone(),
            agent: e.agent.clone(),
            workspace: Some(e.workspace.clone()).filter(|w| !w.is_empty()),
            title: e.title.clone(),
            created: e.created.clone(),
            updated: e.updated.clone(),
            state: HistoryState::Archived,
            session_state: None,
            summary_line: Some(e.summary_line.clone()).filter(|a| !a.is_empty()),
            path,
        }
    }

    fn search(&self, query: &HistoryQuery, caller: &Caller) -> Result<HistoryResult> {
        if let Some(session) = query.session.as_deref().filter(|s| !s.is_empty()) {
            return self.lookup(session, caller);
        }
        let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        let words: Vec<String> = query
            .query
            .as_deref()
            .unwrap_or_default()
            .to_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let mut entries = self.live(caller);
        entries.retain(|e| {
            let text = format!(
                "{} {} {} {}",
                e.session,
                e.agent,
                e.title,
                e.summary_line.as_deref().unwrap_or_default()
            );
            matches(&text, &words)
        });
        for e in self.archived(caller) {
            let line = format!("{} {} {} {}", e.session, e.agent, e.title, e.summary_line);
            let found = matches(&line, &words)
                || self
                    .dir
                    .as_deref()
                    .and_then(|dir| read(dir, &e))
                    .is_some_and(|text| matches(&text, &words));
            if found {
                entries.push(self.archived_entry(&e, caller));
            }
        }
        entries.sort_by(newest_first);
        entries.truncate(limit as usize);
        Ok(HistoryResult {
            entries,
            ..Default::default()
        })
    }

    fn lookup(&self, session: &str, caller: &Caller) -> Result<HistoryResult> {
        let result = |entry, summary| {
            Ok(HistoryResult {
                entries: vec![entry],
                summary: Some(summary),
                unreachable: None,
            })
        };
        if let Some(entry) = self.live(caller).into_iter().find(|e| e.session == session) {
            let state = entry.session_state.map_or("unknown", SessionState::as_str);
            let mut summary = format!(
                "{} is still a live session ({state}): {}",
                entry.session, entry.title
            );
            if let Some(latest) = &entry.summary_line {
                summary.push_str(&format!("\nLatest activity: {latest}"));
            }
            return result(entry, summary);
        }
        let found = self
            .archived(caller)
            .into_iter()
            .filter(|e| e.session == session || e.id() == session)
            .max_by(|a, b| a.archived.cmp(&b.archived));
        match found
            .as_ref()
            .zip(self.dir.as_deref())
            .and_then(|(e, dir)| Some((e, read(dir, e)?)))
        {
            Some((entry, text)) => result(self.archived_entry(entry, caller), text),
            None => Err(Error::new(
                ErrorCode::NotFound,
                format!("There is no past session called {session}."),
            )),
        }
    }

    /// Searches the sessions the caller may see, or returns one session's summary.
    pub async fn find(&self, query: HistoryQuery, caller: &Caller) -> Result<HistoryResult> {
        let (service, caller) = (self.clone(), caller.clone());
        tokio::task::spawn_blocking(move || service.search(&query, &caller))
            .await
            .map_err(|e| Error::new(ErrorCode::NotFound, format!("History failed: {e}")))?
    }

    pub fn archive_summary(&self, caller: &Caller) -> Option<DashboardArchive> {
        self.dir.as_ref()?;
        let all = self.archived(caller);
        let mut recent: Vec<HistoryEntry> =
            all.iter().map(|e| self.archived_entry(e, caller)).collect();
        recent.sort_by(newest_first);
        recent.truncate(DASHBOARD_ARCHIVE_SHOWN);
        Some(DashboardArchive {
            count: u32::try_from(all.len()).unwrap_or(u32::MAX),
            recent,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::api::Program;
    use crate::core::archive::tests::{Seed, database, seed, settings};

    struct Setup {
        root: tempfile::TempDir,
        history: HistoryService,
    }

    fn program() -> Caller {
        Caller {
            email: None,
            program: Some(Arc::new(Program {
                name: "bot".into(),
                agents: vec!["fake".into()],
                workspaces: vec!["main".into()],
            })),
        }
    }

    fn setup() -> Setup {
        let root = tempfile::tempdir().unwrap();
        let db = database();
        for (name, title, at, owner) in [
            (
                "live",
                "packing live thing",
                "2026-03-01T00:00:00.000Z",
                None,
            ),
            (
                "bots",
                "sprinkler live",
                "2026-03-02T00:00:00.000Z",
                Some("program:bot"),
            ),
        ] {
            seed(
                &db,
                Seed {
                    name,
                    title,
                    at,
                    owner,
                    state: "idle",
                    ..Default::default()
                },
            );
        }
        let dir = root.path().join("archive");
        std::fs::create_dir_all(dir.join("2026/01")).unwrap();
        let entry = |name: &str, day: u8, title: &str, owner: Option<&str>| {
            let file = format!("2026/01/2026-01-0{day}-{name}-fake.md");
            std::fs::write(
                dir.join(&file),
                format!("## Goal\nUnicorn-{day} was deployed.\n"),
            )
            .unwrap();
            serde_json::to_string(&ArchiveEntry {
                session: name.into(),
                agent: "fake".into(),
                title: title.into(),
                workspace: "main".into(),
                owner: owner.map(Into::into),
                updated: format!("2026-01-0{day}T00:00:00.000Z"),
                summary_line: "Built for the household.".into(),
                file,
                ..Default::default()
            })
            .unwrap()
        };
        let escape = r#"{"session":"evil","file":"../../secret.md"}"#;
        std::fs::write(root.path().join("secret.md"), "SECRET").unwrap();
        let index = [
            entry("first", 1, "packing list app", None),
            "not json".into(),
            entry("garden", 2, "sprinkler schedule", Some("program:bot")),
            entry("third", 3, "packing the garage", None),
            escape.into(),
        ];
        std::fs::write(dir.join("index.jsonl"), index.join("\n")).unwrap();
        let mut config = crate::core::catalog::tests::config(Vec::new());
        config.archive = Some(settings(dir));
        Setup {
            history: HistoryService::new(&config, db),
            root,
        }
    }

    async fn find(s: &Setup, caller: &Caller, query: &str, limit: Option<u32>) -> Vec<String> {
        let query = HistoryQuery {
            query: Some(query.into()),
            limit,
            session: None,
        };
        let found = s.history.find(query, caller).await.unwrap();
        found.entries.into_iter().map(|e| e.session).collect()
    }

    async fn one(s: &Setup, caller: &Caller, session: &str) -> Result<HistoryResult> {
        let query = HistoryQuery {
            session: Some(session.into()),
            ..Default::default()
        };
        s.history.find(query, caller).await
    }

    #[tokio::test]
    async fn a_program_loses_the_past_of_an_agent_or_workspace_taken_from_it() {
        let s = setup();
        for (agent, workspace) in [("other", "main"), ("fake", "other")] {
            let caller = Caller {
                email: None,
                program: Some(Arc::new(Program {
                    name: "bot".into(),
                    agents: vec![agent.into()],
                    workspaces: vec![workspace.into()],
                })),
            };
            assert!(find(&s, &caller, "sprinkler", None).await.is_empty());
            assert!(one(&s, &caller, "garden").await.is_err());
            assert!(one(&s, &caller, "bots").await.is_err());
            assert_eq!(s.history.archive_summary(&caller).unwrap().count, 0);
        }
    }

    #[tokio::test]
    async fn searches_live_and_archived_newest_first() {
        let s = setup();
        let me = Caller::owner();
        assert_eq!(
            find(&s, &me, "packing", None).await,
            ["live", "third", "first"]
        );
        assert_eq!(find(&s, &me, "PACKING garage", None).await, ["third"]);
        assert_eq!(find(&s, &me, "unicorn-2", None).await, ["garden"]);
        assert!(find(&s, &me, "packing sprinkler", None).await.is_empty());
        assert_eq!(find(&s, &me, "packing", Some(2)).await.len(), 2);
        assert_eq!(find(&s, &me, "", Some(0)).await.len(), 1);
    }

    #[tokio::test]
    async fn returns_a_summary_by_name_or_id() {
        let s = setup();
        let me = Caller::owner();
        let archived = one(&s, &me, "first").await.unwrap();
        assert!(archived.summary.as_ref().unwrap().contains("## Goal"));
        let entry = &archived.entries[0];
        assert_eq!(entry.id, "2026-01-01-first-fake");
        let path = s
            .root
            .path()
            .join("archive/2026/01/2026-01-01-first-fake.md");
        assert_eq!(entry.path.as_deref(), path.to_str());
        assert_eq!(one(&s, &me, &entry.id).await.unwrap(), archived);
        let live = one(&s, &me, "live").await.unwrap();
        let workspace = |found: &HistoryResult| found.entries[0].workspace.clone();
        assert_eq!(workspace(&archived).as_deref(), Some("main"));
        assert_eq!(workspace(&live).as_deref(), Some("main"));
        assert!(
            live.summary
                .unwrap()
                .starts_with("live is still a live session (idle): packing live thing\n")
        );
        for unknown in ["ghost", "evil"] {
            assert_eq!(
                one(&s, &me, unknown).await.unwrap_err().code,
                ErrorCode::NotFound
            );
        }
    }

    #[tokio::test]
    async fn a_program_sees_only_its_own_and_no_paths() {
        let s = setup();
        let bot = program();
        assert_eq!(find(&s, &bot, "", None).await, ["bots", "garden"]);
        assert_eq!(one(&s, &bot, "garden").await.unwrap().entries[0].path, None);
        assert_eq!(
            one(&s, &bot, "first").await.unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(s.history.archive_summary(&bot).unwrap().count, 1);
        let all = s.history.archive_summary(&Caller::owner()).unwrap();
        assert_eq!((all.count, all.recent[0].session.as_str()), (4, "third"));
    }

    #[test]
    fn has_no_archive_without_the_section() {
        let config = crate::core::catalog::tests::config(Vec::new());
        let history = HistoryService::new(&config, database());
        assert_eq!(history.archive_summary(&Caller::owner()), None);
    }
}
