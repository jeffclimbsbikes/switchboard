use blackbox::{events, listening};

use crate::agent::{Agent, run};

#[tokio::test]
async fn the_event_stream_follows_a_turn_from_working_to_waiting_with_a_question() {
    let Some(agent) = Agent::create("default").await else {
        return;
    };
    let socket = agent.sandbox.socket();
    listening(&socket).await;
    let stream = events(&socket);
    let prompt = run("touch asked.txt", "");
    let session = agent.start(&prompt).await;
    let working = stream
        .next("working", 10_000, 0, |s| s["counts"]["working"] == 1)
        .await;
    assert_eq!(working["sessions"][0]["name"], session.as_str());
    let state = working["sessions"][0]["state"].as_str().unwrap_or_default();
    assert!(state.ends_with("ing"), "{state}");

    for attempt in 1.. {
        if agent.asked_or_ended(&session).await["state"] == "waiting" {
            break;
        }
        assert!(attempt < 3, "the model never ran the command");
        agent.send(&session, &prompt).await;
    }
    let asked = stream
        .next("waiting", 10_000, 0, |s| s["counts"]["needsYou"] == 1)
        .await;
    let shown = &asked["sessions"][0];
    assert_eq!(shown["name"], session.as_str());
    assert_eq!(shown["state"], "waiting");
    assert_eq!(
        shown["question"],
        agent.info(&session).await["pending"]["summary"]
    );
    assert!(shown["question"].as_str().is_some_and(|q| !q.is_empty()));
}
