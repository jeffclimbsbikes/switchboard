//! A killed server.

use blackbox::{Exit, until};
use rustix::process::Signal;

use crate::agent::{Agent, RESTARTED, TURN, gone};

#[tokio::test]
async fn kill_9_inside_a_command_and_the_same_session_carries_on_by_itself() {
    let Some(mut agent) = Agent::create("bypassPermissions").await else {
        return;
    };
    let step = agent.gate();
    let session = agent.start_at_gate(&step).await;
    let conversation = agent.conversation().id;
    assert_eq!(agent.agent_processes().len(), 1);
    let before = agent.cursor(&session).await;

    agent.kill9().await;
    agent.boot().await;

    until(
        "the resumed agent to use a tool or finish",
        TURN,
        async || {
            let activity = agent.activity(&session, before).await;
            let used = activity
                .lines()
                .any(|l| l.starts_with("running:") || l.starts_with("done:"));
            (used || agent.info(&session).await["state"] == "idle").then_some(())
        },
    )
    .await;
    let resumed = agent.agent_processes();
    assert_eq!(resumed.len(), 1);
    assert!(
        resumed[0].args.contains(&conversation),
        "{}",
        resumed[0].args
    );
    assert!(agent.cursor(&session).await > before);
    assert!(agent.activity(&session, before).await.contains(RESTARTED));

    step.open();
    agent.finished(&session).await;
    assert_eq!(agent.conversation().id, conversation);
    assert_eq!(agent.conversation().occurrences(&step.command), 1);
    assert_eq!(agent.sessions().await.len(), 1);
}

#[tokio::test]
async fn kill_9_leaves_no_old_agent_behind_once_the_server_is_back() {
    let Some(mut agent) = Agent::create("bypassPermissions").await else {
        return;
    };
    let step = agent.gate();
    agent.start_at_gate(&step).await;
    let old = agent.descendants();

    agent.kill9().await;
    agent.boot().await;

    gone(&old).await;
    assert_eq!(step.passed(), 0);
}

#[tokio::test]
async fn a_second_signal_during_the_drain_exits_1_at_once_and_the_next_start_carries_on() {
    let Some(mut agent) = Agent::create("bypassPermissions").await else {
        return;
    };
    let step = agent.gate();
    let session = agent.start_at_gate(&step).await;
    let old = agent.descendants();

    agent.proc().signal(Signal::TERM);
    until("the drain to begin", 10_000, async || {
        agent.proc().output().contains("draining").then_some(())
    })
    .await;
    agent.proc().signal(Signal::INT);
    let exit = agent.proc().exited_within(5_000).await;
    assert_eq!(
        exit,
        Exit {
            code: Some(1),
            signal: None
        }
    );
    assert_eq!(step.passed(), 0);

    agent.boot().await;
    gone(&old).await;
    assert!(agent.activity(&session, 0).await.contains(RESTARTED));
    step.open();
    agent.finished(&session).await;
    agent.conversation();
    assert_eq!(agent.agent_processes().len(), 1);
}
