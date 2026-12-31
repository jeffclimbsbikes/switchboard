//! A second server on the same state.

use crate::agent::{Agent, processes};

#[tokio::test]
async fn refuses_to_start_and_leaves_the_running_session_alone() {
    let Some(agent) = Agent::create("bypassPermissions").await else {
        return;
    };
    let step = agent.gate();
    let session = agent.start_at_gate(&step).await;
    let before = agent.cursor(&session).await;
    let conversation = agent.conversation().id;
    let resumed = || {
        processes()
            .iter()
            .filter(|p| p.args.contains(&conversation))
            .count()
    };
    let running = resumed();

    let second = agent
        .sandbox
        .spawn(&["serve", "--config", &agent.server.config]);
    assert_eq!(second.exited().await.code, Some(4));

    assert_eq!(agent.info(&session).await["state"], "working");
    assert_eq!(agent.activity(&session, before).await, "");
    assert_eq!(resumed(), running, "nothing new took the conversation up");
    assert!(second.stderr().contains("already running"));
    step.open();
    agent.finished(&session).await;
    assert_eq!(step.passed(), 1);
    agent.conversation();
}
