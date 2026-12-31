//! Databases of the TypeScript engine. The fixture was written by its own `SessionManager` and `FakeDriver`
//! and left as a `kill -9` would, then dumped with `sqlite3 .dump`.

use super::*;
use crate::types::PendingRequest;

const FIXTURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/typescript-0.1.0.sql"
));

fn database(sql: &str) -> Db {
    let db = memory();
    db.lock().execute_batch(sql).unwrap();
    db
}

fn with_catalog() -> Config {
    Config {
        agents: vec![with_models("fake", &["a", "b"]), agent("paid")],
        ..config()
    }
}

#[tokio::test(start_paused = true)]
async fn sessions_of_the_typescript_engine_are_read_and_continued() {
    let rig = boot_with(with_catalog(), database(FIXTURE), fake()).await;
    rig.when_recovered().await;
    for name in ["idle", "paid", "answered"] {
        assert_eq!(rig.state(name), SessionState::Parked, "{name}");
        assert_eq!(rig.prompts(name).len(), 1);
    }
    assert_eq!(rig.state("failed"), SessionState::Failed);
    assert_eq!(rig.state("closed"), SessionState::Closed);
    let working = &rig.prompts("working")[1];
    assert!(working.starts_with("Switchboard restarted while you were working"));
    assert!(working.ends_with("reply first\n\nreply second"));
    for name in ["asked", "approving", "background"] {
        assert!(rig.prompts(name)[1].contains("cut off"), "{name}");
    }
    assert_eq!(rig.prompts("held")[1], "reply held back");

    let paid = rig.0.store.read(|rows| rows.get("paid")).unwrap().unwrap();
    assert_eq!((paid.usage.turns, paid.usage.cost_usd), (1, 0.5));
    assert_eq!(paid.usage.tokens.cache_read, 50);
    assert_eq!(paid.owner.as_deref(), Some("sam@example.com"));
    assert_eq!(rig.agents(&me())[0].model.as_deref(), Some("b"));
    let failed = rig.since("failed", 0).await;
    assert_eq!(failed.error.as_deref(), Some("fake agent crashed"));

    rig.tell("idle", "count").await;
    rig.reach("idle", SessionState::Idle).await;
}

#[test]
fn requests_and_events_keep_their_json() {
    let db = database(FIXTURE);
    let store = crate::core::store::SessionStore::new(db.clone()).unwrap();
    let column = |sql: &str| -> Vec<serde_json::Value> {
        let db = db.lock();
        let mut rows = db.prepare(sql).unwrap();
        let texts = rows.query_map([], |row| row.get::<_, String>(0)).unwrap();
        texts
            .map(|text| serde_json::from_str(&text.unwrap()).unwrap())
            .collect()
    };
    let pending = column("SELECT pending FROM sessions WHERE pending IS NOT NULL");
    assert_eq!(pending.len(), 2);
    for json in pending {
        let read: PendingRequest = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(read).unwrap(), json);
    }
    let events = column("SELECT data FROM events");
    assert!(events.len() > 30);
    for json in &events {
        let read = crate::core::store::EventData::read(json);
        assert!(
            !matches!(read, crate::core::store::EventData::Unknown),
            "{json}"
        );
    }
    let read = store.read(|rows| rows.events_after("answered", 0)).unwrap();
    assert_eq!(read.len(), 6);
}

#[tokio::test(start_paused = true)]
async fn the_log_is_written_as_the_typescript_engine_wrote_it() {
    let old = boot(&database(FIXTURE), fake()).await;
    let rig = rig().await;
    let name = rig.begin("approve deploy").await;
    let id = rig.waits(&name).await.pending.unwrap().id().to_owned();
    rig.respond(&name, &id, "no, too risky", &me())
        .await
        .unwrap();
    rig.reach(&name, SessionState::Idle).await;
    let same = |events: Vec<serde_json::Value>| -> Vec<serde_json::Value> {
        let mut events = events;
        // Reported while the prompt is being written down, so it lands before or after it.
        events.retain(|event| event["type"] != "session");
        for event in &mut events {
            for path in ["/requestId", "/request/id"] {
                if let Some(id) = event.pointer_mut(path) {
                    *id = "id".into();
                }
            }
        }
        events
    };
    assert_eq!(same(rig.events(&name)), same(old.events("answered")));
}

#[tokio::test(start_paused = true)]
async fn events_of_a_later_version_are_passed_over() {
    let rig = rig().await;
    let name = rig.finished("count").await;
    rig.sql(&format!(
        "INSERT INTO events VALUES ('{name}', 5, 't', 'hologram', '{{\"type\":\"hologram\",\"n\":1}}'),
         ('{name}', 6, 't', 'text', '{{\"type\":\"text\"}}')"
    ));
    let result = rig.since(&name, 0).await;
    assert_eq!(
        (result.cursor, result.reply.as_deref()),
        (6, Some("turn 1"))
    );
    let detail = rig.detail(&name, DetailOptions::default(), &me()).await;
    assert_eq!(detail.unwrap().events[4].event["type"], "hologram");
    rig.tell(&name, "count").await;
    assert_eq!(rig.waits(&name).await.reply.as_deref(), Some("turn 2"));
}

#[tokio::test(start_paused = true)]
async fn the_oldest_databases_are_brought_up_to_date() {
    let db = database(
        "CREATE TABLE sessions (
           name TEXT PRIMARY KEY, agent TEXT NOT NULL, workspace TEXT NOT NULL, cwd TEXT NOT NULL,
           model TEXT, title TEXT NOT NULL, state TEXT NOT NULL, agent_session_id TEXT, pending TEXT,
           created_at TEXT NOT NULL, updated_at TEXT NOT NULL, last_activity TEXT
         );
         CREATE TABLE events (
           session TEXT NOT NULL, seq INTEGER NOT NULL, at TEXT NOT NULL, kind TEXT NOT NULL,
           data TEXT NOT NULL, PRIMARY KEY (session, seq)
         );
         INSERT INTO sessions VALUES
           ('old', 'fake', 'main', '/tmp', NULL, 'old one', 'idle', 'c1', NULL, 't', 't', NULL);",
    );
    let rig = boot(&db, fake()).await;
    rig.when_recovered().await;
    assert_eq!(rig.state("old"), SessionState::Parked);
    rig.tell("old", "count").await;
    assert_eq!(rig.waits("old").await.reply.as_deref(), Some("turn 1"));
    rig.shutdown().await;
    let again = boot(&db, fake()).await;
    assert_eq!(again.list(None, &me()).len(), 1);
}
