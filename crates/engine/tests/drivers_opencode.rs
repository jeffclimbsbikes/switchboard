//! OpenCode's subagents are followed in its own database.

mod drivers_support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use drivers_support::*;
use switchboard::drivers::opencode::WatchOptions;
use switchboard::drivers::{AgentSession, DriverEvent};
use switchboard::types::SubagentStatus::{self, Completed, Failed, Running};

struct Setup {
    db: Option<String>,
    name: &'static str,
    schema: Option<&'static str>,
    grace: Duration,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            db: None,
            name: "opencode",
            schema: None,
            grace: Duration::from_secs(15),
        }
    }
}

async fn open(setup: Setup) -> (Rig, Arc<dyn AgentSession>, Recorder) {
    let mut rig = acp_rig("resume");
    let fake = rig.path("fake-opencode.db");
    rig.env.extend(vars(&[
        ("FAKE_ACP_AGENT_NAME", setup.name),
        ("FAKE_OPENCODE_DB", &fake),
    ]));
    if let Some(schema) = setup.schema {
        rig.env.extend(vars(&[("FAKE_OPENCODE_SCHEMA", schema)]));
    }
    let mut driver = acp(Default::default());
    driver.opencode = WatchOptions {
        db_path: Some(setup.db.unwrap_or(fake).into()),
        poll: Duration::from_millis(40),
        grace: setup.grace,
    };
    rig.driver = Arc::new(driver);
    let (session, rec) = rig.start().await;
    (rig, session, rec)
}

async fn ended(rec: &mut Recorder, count: usize) {
    let done = |rec: &Recorder| rec.statuses().iter().filter(|s| **s != Running).count();
    while done(rec) < count {
        let mark = rec.events.len();
        rec.wait_from(mark, |e| matches!(e, DriverEvent::Subagent { .. }))
            .await;
    }
}

fn descriptions(rec: &Recorder) -> Vec<(String, SubagentStatus)> {
    rec.events
        .iter()
        .filter_map(|e| match e {
            DriverEvent::Subagent {
                status,
                description: Some(d),
                ..
            } => Some((d.clone(), *status)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_subagent_runs_as_long_as_its_child_session() {
    let (_rig, session, mut rec) = open(Setup::default()).await;
    let began = Instant::now();
    rec.turn(&session, "bg-subagent 1500").await;
    ended(&mut rec, 1).await;
    assert!(began.elapsed() >= Duration::from_secs(1));
    assert_eq!(rec.statuses(), [Running, Completed]);
    assert!(rec.events.iter().any(|e| matches!(e,
        DriverEvent::Subagent { description: Some(d), agent_type: Some(a), model: Some(m), .. }
            if d == "Background job" && a == "general" && m == "fake-bg-model")));
    session.close().await;
}

#[tokio::test]
async fn a_child_that_did_not_succeed_failed() {
    let (_rig, session, mut rec) = open(Setup::default()).await;
    rec.turn(&session, "bg-subagent 150 failed").await;
    ended(&mut rec, 1).await;
    assert_eq!(rec.statuses(), [Running, Failed]);
    session.close().await;
}

#[tokio::test]
async fn nested_subagents_are_their_own() {
    let (_rig, session, mut rec) = open(Setup::default()).await;
    rec.turn(&session, "bg-subagent 900 nested").await;
    ended(&mut rec, 2).await;
    let names: Vec<_> = descriptions(&rec).into_iter().map(|(d, _)| d).collect();
    assert_eq!(names, ["Background job", "Nested job"]);
    let ids: std::collections::BTreeSet<_> = rec.subagents().into_iter().map(|s| s.0).collect();
    assert_eq!(ids.len(), 2);
    session.close().await;
}

#[tokio::test]
async fn an_interrupted_turn_leaves_them_to_the_manager_and_does_not_revive_them() {
    let (_rig, session, mut rec) = open(Setup::default()).await;
    rec.turn(&session, "bg-subagent 600").await;
    rec.wait(|e| matches!(e, DriverEvent::Subagent { .. }))
        .await;
    session.prompt("slow 60000").await.unwrap();
    session.interrupt().await.unwrap();
    rec.settle(Duration::from_millis(1200)).await;
    assert_eq!(rec.statuses(), [Running]);
    session.close().await;
}

#[tokio::test]
async fn nothing_is_reported_after_close() {
    let (_rig, session, mut rec) = open(Setup::default()).await;
    rec.turn(&session, "bg-subagent 60000").await;
    rec.wait(|e| matches!(e, DriverEvent::Subagent { .. }))
        .await;
    session.close().await;
    rec.settle(Duration::from_millis(200)).await;
    assert_eq!(rec.statuses(), [Running]);
}

#[tokio::test]
async fn a_launch_that_failed_does_not_take_the_next_ones_child() {
    let (_rig, session, mut rec) = open(Setup {
        grace: Duration::from_millis(200),
        ..Setup::default()
    })
    .await;
    rec.turn(&session, "failed-then-bg-subagent 300").await;
    ended(&mut rec, 2).await;
    rec.settle(Duration::from_millis(400)).await;
    assert_eq!(rec.statuses(), [Running, Failed, Running, Completed]);
    let names: Vec<_> = descriptions(&rec).into_iter().map(|(d, _)| d).collect();
    assert_eq!(names, ["bad launch", "Background job"]);
    session.close().await;
}

/// The tool call alone: `background job`, as the fake agent words it, running and completed at once.
async fn only_the_tool_call(setup: Setup) {
    let (_rig, session, mut rec) = open(setup).await;
    rec.turn(&session, "bg-subagent 100").await;
    ended(&mut rec, 1).await;
    rec.settle(Duration::from_millis(300)).await;
    assert_eq!(rec.statuses(), [Running, Completed]);
    assert_eq!(descriptions(&rec), [("background job".to_owned(), Running)]);
    session.close().await;
}

#[tokio::test]
async fn falls_back_when_the_schema_is_not_the_expected_one() {
    only_the_tool_call(Setup {
        schema: Some("old"),
        ..Setup::default()
    })
    .await;
}

#[tokio::test]
async fn falls_back_when_the_database_cannot_be_read() {
    only_the_tool_call(Setup {
        db: Some("/nonexistent/opencode.db".to_owned()),
        ..Setup::default()
    })
    .await;
}

#[tokio::test]
async fn leaves_other_agents_on_the_tool_call() {
    only_the_tool_call(Setup {
        name: "some-other-agent",
        ..Setup::default()
    })
    .await;
}

#[tokio::test]
async fn trusts_the_tool_call_when_no_child_shows_up() {
    let (_rig, session, mut rec) = open(Setup {
        grace: Duration::from_millis(150),
        ..Setup::default()
    })
    .await;
    rec.turn(&session, "instant-subagent").await;
    ended(&mut rec, 1).await;
    assert_eq!(descriptions(&rec), [("check the docs".to_owned(), Running)]);
    session.close().await;
}
