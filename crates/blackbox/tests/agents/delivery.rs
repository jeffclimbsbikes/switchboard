//! An acknowledged message is not lost.

use blackbox::until;
use serde_json::json;

use crate::agent::{Agent, TURN, run};

const MESSAGE: &str = "echo hello | tee -a kept.txt";

async fn agent() -> Option<Agent> {
    Agent::with("bypassPermissions", json!({ "max_wait": "1ms" })).await
}

async fn recovered(agent: &Agent, session: &str) {
    let gave_up = until(
        "the restart to take up the cut turn or give up",
        TURN,
        async || {
            if agent
                .activity(session, 0)
                .await
                .contains("could not continue")
            {
                return Some(true);
            }
            let state = agent.info(session).await["state"].clone();
            (state == "working" || state == "idle").then_some(false)
        },
    )
    .await;
    if gave_up {
        return;
    }
    until(
        "the message to be acted on or the turn to end",
        TURN,
        async || {
            (!agent.file("kept.txt").is_empty() || agent.info(session).await["state"] == "idle")
                .then_some(())
        },
    )
    .await;
    agent.finished(session).await;
}

fn last_told(agent: &Agent) -> String {
    agent
        .conversation()
        .told
        .into_iter()
        .rfind(|text| !text.starts_with("[Request interrupted"))
        .unwrap_or_default()
}

#[tokio::test]
async fn is_not_lost_by_kill_9_right_after_send_on_an_idle_session() {
    let Some(mut agent) = agent().await else {
        return;
    };
    let session = agent.start("Reply with the single word OK.").await;
    agent.finished(&session).await;

    let sent = agent.send(&session, &run(MESSAGE, "")).await;
    assert_eq!(sent["state"], "working");
    agent.kill9().await;
    agent.boot().await;
    recovered(&agent, &session).await;

    assert!(last_told(&agent).contains(MESSAGE));
    assert!(agent.file("kept.txt").contains("hello"));
}

#[tokio::test]
async fn is_not_lost_by_kill_9_right_after_send_to_a_parked_session() {
    let Some(mut agent) = agent().await else {
        return;
    };
    let session = agent.start("Reply with the single word OK.").await;
    agent.finished(&session).await;
    agent.server.stop().await;
    agent.boot().await;
    assert_eq!(agent.info(&session).await["state"], "parked");

    let sent = agent.send(&session, &run(MESSAGE, "")).await;
    assert_eq!(sent["state"], "working");
    agent.kill9().await;
    agent.boot().await;
    recovered(&agent, &session).await;

    assert!(last_told(&agent).contains(MESSAGE));
    assert!(agent.file("kept.txt").contains("hello"));
}

#[tokio::test]
async fn is_not_lost_by_kill_9_right_after_start() {
    let Some(mut agent) = agent().await else {
        return;
    };
    let session = agent.start(&run(MESSAGE, "")).await;
    agent.kill9().await;
    agent.boot().await;
    recovered(&agent, &session).await;

    let activity = agent.activity(&session, 0).await;
    assert!(!activity.contains("could not continue"), "{activity}");
    assert!(agent.file("kept.txt").contains("hello"));
}
