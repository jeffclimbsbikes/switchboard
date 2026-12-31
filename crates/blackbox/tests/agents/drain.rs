//! A graceful restart.

use blackbox::{EXIT_OK, sleep, until};
use rustix::process::Signal;
use serde_json::json;

use crate::agent::{Agent, RESTARTED, distinct, run};

fn tools(activity: &str) -> Vec<&str> {
    activity
        .lines()
        .filter(|l| {
            ["running:", "done:", "failed:"]
                .iter()
                .any(|p| l.starts_with(p))
        })
        .collect()
}

#[tokio::test]
async fn sigterm_waits_for_the_turn_and_what_arrives_meanwhile_is_delivered_after() {
    let Some(mut agent) = Agent::create("bypassPermissions").await else {
        return;
    };
    let step = agent.gate();
    let session = agent.start_at_gate(&step).await;

    agent.proc().signal(Signal::TERM);
    until("the drain to begin", 10_000, async || {
        agent.proc().output().contains("draining").then_some(())
    })
    .await;
    let sent = agent
        .send(&session, &run("echo later | tee -a later.txt", ""))
        .await;
    assert_eq!(sent["delivery"], "queued");
    assert_eq!(sent["position"], 1);
    let refused = agent.tool("start", json!({ "prompt": "Reply OK." })).await;
    assert!(refused.is_err());
    sleep(2_000).await;
    assert_eq!(agent.proc().result(), None);
    assert_eq!(step.passed(), 0);
    assert_eq!(agent.file("later.txt"), "");

    step.open();
    assert_eq!(agent.proc().exited_within(150_000).await, EXIT_OK);
    assert_eq!(step.passed(), 1);
    assert_eq!(step.reached(), 1);
    assert_eq!(agent.file("later.txt"), "");

    agent.boot().await;
    agent.ran("later.txt", &["later"]).await;
    agent.finished(&session).await;
    assert_eq!(distinct(&agent.file("later.txt")), ["later"]);
    assert!(!agent.activity(&session, 0).await.contains(RESTARTED));
    let conversation = agent.conversation();
    assert_eq!(conversation.occurrences("echo later | tee -a later.txt"), 1);
    assert!(!conversation.all().contains("Switchboard restarted"));
}

#[tokio::test]
async fn wait_cursors_have_no_gap_and_no_duplicate_across_restarts() {
    let Some(mut agent) = Agent::create("bypassPermissions").await else {
        return;
    };
    let session = agent.start(&run("echo apple | tee -a turns.txt", "")).await;
    agent.ran("turns.txt", &["apple"]).await;
    agent.finished(&session).await;
    let first = agent.read(&session, 0).await;
    let first_cursor = first["cursor"].as_u64().expect("a cursor");

    agent.server.stop().await;
    agent.boot().await;
    let again = agent.read(&session, 0).await;
    assert_eq!(again["cursor"], first["cursor"]);
    assert_eq!(again["activity"], first["activity"]);
    let nothing = agent.read(&session, first_cursor).await;
    assert_eq!(nothing["cursor"], first["cursor"]);
    assert_eq!(nothing["activity"], json!([]));

    agent
        .send(&session, &run("echo river | tee -a turns.txt", ""))
        .await;
    agent.ran("turns.txt", &["river"]).await;
    agent.finished(&session).await;
    let second = agent.read(&session, first_cursor).await;
    let second_cursor = second["cursor"].as_u64().expect("a cursor");
    assert!(second_cursor > first_cursor);
    let said = crate::agent::joined(&second["activity"]);
    assert!(
        said.contains("echo river") && !said.contains("echo apple"),
        "{said}"
    );

    agent.kill9().await;
    agent.boot().await;
    let all = agent.read(&session, 0).await;
    assert_eq!(all["cursor"], second_cursor);
    let text = crate::agent::joined(&all["activity"]);
    let kept = tools(&text);
    assert!(!kept.is_empty());
    let both = format!("{}\n{said}", crate::agent::joined(&first["activity"]));
    let expected = tools(&both);
    assert!(
        expected.ends_with(&kept),
        "{kept:?} is not the end of {expected:?}"
    );
    let nothing = agent.read(&session, second_cursor).await;
    assert_eq!(nothing["cursor"], second_cursor);
    assert_eq!(nothing["activity"], json!([]));
}
