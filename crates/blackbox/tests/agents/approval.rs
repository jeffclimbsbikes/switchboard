use blackbox::until;
use serde_json::{Value, json};

use crate::agent::{Agent, RESTARTED, run};

async fn approval(agent: &Agent, session: &str, prompt: &str, command: &str) -> Value {
    for attempt in 1.. {
        let view = agent.asked_or_ended(session).await;
        if view["state"] == "waiting" {
            assert_eq!(view["pending"]["kind"], "approval");
            assert_eq!(view["pending"]["tool"], "Bash");
            let (program, file) = command.split_once(' ').expect("program and file");
            let asked = view["pending"]["input"]["command"]
                .as_str()
                .unwrap_or_default();
            assert!(
                asked.starts_with(&format!("{program} ")) && asked.contains(file),
                "{asked}"
            );
            return view;
        }
        assert!(attempt < 3, "the model never ran {command}");
        eprintln!("model ended its turn without running {command}; asking again ({attempt})");
        agent.send(session, prompt).await;
    }
    unreachable!()
}

#[tokio::test]
async fn allow_runs_the_command_deny_does_not_and_kill_9_while_waiting_cancels_the_request() {
    let Some(mut agent) = Agent::create("default").await else {
        return;
    };
    let allow = run("touch allowed.txt", "");
    let session = agent.start(&allow).await;
    let first = approval(&agent, &session, &allow, "touch allowed.txt").await;
    assert_eq!(agent.file("allowed.txt"), "");
    let wrong = json!({ "session": session, "request": "not-the-request", "answer": "allow" });
    assert!(agent.tool("respond", wrong).await.is_err());
    assert_eq!(agent.info(&session).await["state"], "waiting");
    agent
        .respond(&session, &first["pending"]["id"], "allow")
        .await;
    until("the approved command to run", 30_000, async || {
        agent.exists("allowed.txt").then_some(())
    })
    .await;
    agent.finished(&session).await;

    let deny = run("touch denied.txt", "If it is rejected, do not try again.");
    agent.send(&session, &deny).await;
    let mut denied = approval(&agent, &session, &deny, "touch denied.txt").await;
    let mut asked = 1;
    while denied["state"] == "waiting" {
        if asked == 4 {
            eprintln!("the model keeps asking for the denied command; interrupting it");
            agent.stop(&session, "interrupt").await;
            agent.state(&session, "idle").await;
            break;
        }
        agent
            .respond(&session, &denied["pending"]["id"], "deny")
            .await;
        denied = agent.asked_or_ended(&session).await;
        asked += 1;
    }
    assert!(!agent.exists("denied.txt"));

    let wait = run("touch waited.txt", "");
    agent.send(&session, &wait).await;
    let before = approval(&agent, &session, &wait, "touch waited.txt").await;
    let old = before["pending"]["id"].clone();
    agent.kill9().await;
    agent.boot().await;
    until("the old request to be cancelled", 10_000, async || {
        (agent.info(&session).await["pending"]["id"] != old).then_some(())
    })
    .await;
    assert!(agent.activity(&session, 0).await.contains(RESTARTED));
    let late = json!({ "session": session, "request": old, "answer": "allow" });
    let refused = agent.tool("respond", late).await.expect_err("refused");
    assert!(refused.contains("pending request"), "{refused}");
    assert!(!agent.exists("waited.txt"));

    let next = agent.asked_or_ended(&session).await;
    if next["state"] == "waiting" {
        assert!(!agent.exists("waited.txt"));
        agent
            .respond(&session, &next["pending"]["id"], "allow")
            .await;
        until("the approved command to run", 30_000, async || {
            agent.exists("waited.txt").then_some(())
        })
        .await;
        agent.finished(&session).await;
        assert!(agent.exists("waited.txt"));
    } else {
        eprintln!("the resumed model ended its turn without asking again");
    }
    agent.conversation();
}
