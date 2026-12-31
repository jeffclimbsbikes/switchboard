//! Agents that do not start, or die right away.

use super::*;

const RETRIED: &str = "agent exited at launch; retried";

#[tokio::test(start_paused = true)]
async fn an_agent_that_dies_at_launch_gets_the_same_prompt_once_more() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("do the thing").await;
    puppet.die();
    until("the second try", || puppet.prompts().len() == 2).await;
    puppet.end_turn("fine");
    rig.reach(&name, SessionState::Idle).await;
    assert_eq!(rig.waits(&name).await.reply.as_deref(), Some("fine"));
    assert_eq!(puppet.prompts(), ["do the thing", "do the thing"]);
    assert_eq!(rig.texts(&name, "note"), [RETRIED]);
    assert_eq!(rig.prompts(&name).len(), 1);
    assert!(rig.events(&name).iter().all(|e| e["type"] != "error"));
    assert_eq!(puppet.most_running.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_second_death_fails_the_session() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("doomed").await;
    puppet.die();
    until("the second try", || puppet.prompts().len() == 2).await;
    puppet.die();
    let failed = rig.waits(&name).await;
    assert_eq!(failed.state, SessionState::Failed);
    assert_eq!(failed.error.as_deref(), Some("exited with code 1"));
    assert_eq!(puppet.started(), 2);
}

#[tokio::test(start_paused = true)]
async fn one_that_was_alive_or_took_long_is_not_started_again() {
    let (rig, puppet) = puppet_rig().await;
    let alive = rig.begin("late failure").await;
    puppet.say(DriverEvent::Session {
        agent_session_id: "c1".into(),
    });
    puppet.die();
    rig.reach(&alive, SessionState::Failed).await;
    let slow = rig.begin("slow death").await;
    sleep(Duration::from_secs(11)).await;
    puppet.die();
    rig.reach(&slow, SessionState::Failed).await;
    assert_eq!(puppet.started(), 2);
    assert!(rig.texts(&slow, "note").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_death_while_still_starting_is_retried_too() {
    let (rig, puppet) = puppet_rig().await;
    puppet.starting.send_replace(true);
    let manager = rig.manager.clone();
    let start = tokio::spawn(async move { manager.start(asks("early"), &me()).await });
    until("the start", || puppet.started() == 1).await;
    puppet.die();
    sleep(Duration::from_millis(50)).await;
    puppet.starting.send_replace(false);
    let name = start.await.unwrap().unwrap().session;
    until("the second try", || puppet.prompts() == ["early"]).await;
    assert_eq!(
        (puppet.started(), rig.state(&name)),
        (2, SessionState::Working)
    );
    assert_eq!(rig.texts(&name, "note"), [RETRIED]);
}

#[tokio::test(start_paused = true)]
async fn messages_survive_an_agent_that_dies_and_cannot_be_started_again() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("one").await;
    puppet.say(DriverEvent::Session {
        agent_session_id: "c1".into(),
    });
    rig.tell(&name, "reply A").await;
    puppet.cancel_turn();
    rig.reach_after(&name, SessionState::Parked, 1900).await;
    rig.tell(&name, "reply B").await;
    assert_eq!(rig.queued(&name), 0);
    puppet.bad_starts.store(1, Ordering::SeqCst);
    puppet.die();
    rig.reach(&name, SessionState::Failed).await;
    let error = rig.waits(&name).await.error.unwrap();
    assert_eq!(error, "Could not start the agent: no such program");
    rig.tell(&name, "reply C").await;
    let told = puppet.prompts().pop().unwrap();
    assert!(
        told.contains("before you acted on the message below"),
        "{told}"
    );
    for message in ["reply A", "reply B", "reply C"] {
        assert_eq!(told.matches(message).count(), 1, "{told}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_start_that_fails_says_why_and_a_resumed_session_can_try_again() {
    let (rig, puppet) = puppet_rig().await;
    puppet.bad_starts.store(1, Ordering::SeqCst);
    let err = rig.start(asks("one"), &me()).await.unwrap_err();
    assert_eq!(err.message, "Could not start the agent: no such program");
    assert_eq!(rig.list(Some(SessionState::Failed), &me()).len(), 1);

    let name = rig.begin("two").await;
    puppet.say(DriverEvent::Session {
        agent_session_id: "c1".into(),
    });
    puppet.end_turn("ok");
    rig.reach_after(&name, SessionState::Parked, 1900).await;
    puppet.bad_starts.store(1, Ordering::SeqCst);
    let failed = rig
        .send(&name, "three", SendOptions::default(), &me())
        .await;
    assert_eq!(code(failed), ErrorCode::BadInput);
    assert_eq!(rig.state(&name), SessionState::Parked);
    assert!(!rig.is_live(&name));
    rig.tell(&name, "three").await;
    assert_eq!(puppet.prompts(), ["two", "three"]);
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_goes_silent_for_good_fails_the_session() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("one").await;
    puppet.say(DriverEvent::Session {
        agent_session_id: "c1".into(),
    });
    locked(&puppet.said).clear();
    rig.reach(&name, SessionState::Failed).await;
    let error = rig.waits(&name).await.error.unwrap();
    assert_eq!(error, "the agent ended without saying why");
}
