//! Queued messages.

use blackbox::{sleep, until};
use serde_json::{Value, json};

use crate::agent::{Agent, distinct, gone, run};

fn append(word: &str) -> String {
    format!("Also run this command with the Bash tool: echo {word} | tee -a log.txt")
}

fn echo(word: &str) -> String {
    format!("echo {word} | tee -a log.txt")
}

fn queued(view: &Value) -> Option<u64> {
    view["queued"].as_u64()
}

#[tokio::test]
async fn survive_kill_9_and_are_each_delivered_once_in_order() {
    let Some(mut agent) = Agent::create("bypassPermissions").await else {
        return;
    };
    let step = agent.gate();
    let session = agent.start_at_gate(&step).await;
    let words = ["apple", "river", "stone"];
    for (i, word) in words.iter().enumerate() {
        let sent = agent.send(&session, &append(word)).await;
        assert_eq!(sent["delivery"], "queued");
        assert_eq!(sent["position"], i + 1);
    }

    agent.kill9().await;
    step.open();
    agent.boot().await;
    agent.ran("log.txt", &words).await;
    agent.finished(&session).await;

    assert_eq!(distinct(&agent.file("log.txt")), words);
    let conversation = agent.conversation();
    let all = conversation.all();
    let order: Vec<Option<usize>> = words.iter().map(|w| all.find(&echo(w))).collect();
    for word in words {
        assert_eq!(conversation.occurrences(&echo(word)), 1, "{word}");
    }
    assert!(order.is_sorted(), "{order:?}");
    assert_eq!(queued(&agent.info(&session).await), None);
}

#[tokio::test]
async fn send_with_now_interrupts_the_turn_and_delivers_the_queue_plus_the_message() {
    let Some(agent) = Agent::create("bypassPermissions").await else {
        return;
    };
    let step = agent.gate();
    let session = agent.start_at_gate(&step).await;
    let sent = agent.send(&session, &append("queued")).await;
    assert_eq!(sent["delivery"], "queued");

    let interrupted = agent.shells(&step);
    assert_eq!(interrupted.len(), 1);
    let urgent = format!(
        "I stopped the sh command on purpose, do not run it again. {}\nRun both echo commands, the earlier one first.",
        append("urgent")
    );
    let sent = agent.send_now(&session, &urgent).await;
    assert_eq!(sent.get("delivery"), None);
    gone(&interrupted).await;
    assert_eq!(step.passed(), 0);
    step.open();
    agent.ran("log.txt", &["queued", "urgent"]).await;
    agent.finished(&session).await;

    assert_eq!(distinct(&agent.file("log.txt")), ["queued", "urgent"]);
    let conversation = agent.conversation();
    assert_eq!(conversation.occurrences(&echo("queued")), 1);
    assert_eq!(conversation.occurrences(&echo("urgent")), 1);
    assert_eq!(
        conversation.occurrences("2 messages arrived while you were busy, in order:"),
        1
    );
}

#[tokio::test]
async fn interrupt_keeps_the_queue_clear_queue_drops_it_and_close_ends_the_session() {
    let Some(mut agent) = Agent::create("bypassPermissions").await else {
        return;
    };
    let step = agent.gate();
    let session = agent.start_at_gate(&step).await;
    agent.send(&session, &append("dropped")).await;

    let interrupted = agent.shells(&step);
    assert_eq!(interrupted.len(), 1);
    agent.stop(&session, "interrupt").await;
    agent.state(&session, "idle").await;
    gone(&interrupted).await;
    sleep(2_000).await;
    let view = agent.info(&session).await;
    assert_eq!(
        (view["state"].as_str(), queued(&view)),
        (Some("idle"), Some(1))
    );
    assert_eq!(step.passed(), 0);
    assert_eq!(agent.file("log.txt"), "");
    step.open();

    agent.stop(&session, "clear_queue").await;
    assert_eq!(queued(&agent.info(&session).await), None);
    let kept = format!(
        "I stopped the sh command on purpose, do not run it again. {}",
        append("kept")
    );
    agent.send(&session, &kept).await;
    agent.ran("log.txt", &["kept"]).await;
    agent.finished(&session).await;
    assert_eq!(distinct(&agent.file("log.txt")), ["kept"]);
    assert_eq!(agent.conversation().occurrences(&echo("dropped")), 0);

    let again = agent.gate();
    let prompt = run(&again.command, "It waits for a while, let it finish.");
    agent.send(&session, &prompt).await;
    agent.reach(&session, &again, &prompt).await;
    agent.send(&session, &append("never")).await;
    let running = agent.descendants();
    agent.stop(&session, "close").await;
    until("the agent process to end", 10_000, async || {
        agent.agent_processes().is_empty().then_some(())
    })
    .await;
    gone(&running).await;
    let view = agent.info(&session).await;
    assert_eq!(
        (view["state"].as_str(), queued(&view)),
        (Some("closed"), None)
    );

    agent.server.stop().await;
    agent.boot().await;
    assert_eq!(agent.info(&session).await["state"], "closed");
    let args = json!({ "session": session, "message": append("never") });
    let refused = agent.tool("send", args).await.expect_err("refused");
    assert!(refused.contains("closed"), "{refused}");
    sleep(2_000).await;
    assert!(agent.agent_processes().is_empty());
    assert_eq!(again.passed(), 0);
    assert_eq!(distinct(&agent.file("log.txt")), ["kept"]);
}
