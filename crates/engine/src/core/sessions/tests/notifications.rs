use super::*;
use crate::api::AttentionKind::{Done, Failed, Waiting};

fn texts(notes: &[(crate::api::AttentionKind, String)]) -> Vec<(crate::api::AttentionKind, &str)> {
    notes.iter().map(|(kind, text)| (*kind, &**text)).collect()
}

#[tokio::test(start_paused = true)]
async fn tells_when_a_session_is_done_asks_or_failed_and_nobody_waits() {
    let rig = rig().await;
    let name = rig.finished(&format!("reply {}", "x".repeat(500))).await;
    until("the first", || rig.notes().len() == 1).await;
    assert_eq!(rig.notes(), [(Done, "x".repeat(300))]);

    rig.tell(&name, "ask which? | a | b").await;
    until("the second", || rig.notes().len() == 2).await;
    let id = rig.waits(&name).await.pending.unwrap().id().to_owned();
    rig.respond(&name, &id, "a", &me()).await.unwrap();
    until("the third", || rig.notes().len() == 3).await;
    rig.tell(&name, "crash").await;
    until("the fourth", || rig.notes().len() == 4).await;
    assert_eq!(
        texts(&rig.notes())[1..],
        [
            (Waiting, "asked: which?"),
            (Done, "answered: a"),
            (Failed, "fake agent crashed")
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn keeps_quiet_towards_someone_who_waits() {
    let rig = rig().await;
    let name = rig.begin("slow 3000").await;
    let long = WaitOptions {
        max_wait_ms: Some(60_000),
        ..WaitOptions::default()
    };
    rig.wait(&name, long, &me()).await.unwrap();
    sleep(Duration::from_secs(1)).await;
    assert!(rig.notes().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_turn_and_one_that_goes_on_with_the_queue_are_not_done() {
    let rig = rig().await;
    let name = rig.begin("slow 3000").await;
    rig.tell(&name, "slow 600000").await;
    until("the next turn", || rig.prompts(&name).len() == 2).await;
    rig.stop(&name, StopMode::Interrupt, &me()).await.unwrap();
    rig.reach(&name, SessionState::Idle).await;
    sleep(Duration::from_secs(1)).await;
    assert!(rig.notes().is_empty());
}

#[tokio::test(start_paused = true)]
async fn reminds_once_of_an_open_request() {
    let rig = rig().await;
    rig.begin("approve deploy").await;
    sleep(Duration::from_secs(9 * 60)).await;
    assert_eq!(rig.notes().len(), 1);
    sleep(Duration::from_secs(2 * 60)).await;
    let notes = rig.notes();
    assert_eq!(notes.len(), 2);
    assert!(
        notes[1]
            .1
            .starts_with("still waiting: wants approval: deploy")
    );
    sleep(Duration::from_secs(60 * 60)).await;
    assert_eq!(rig.notes().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn does_not_remind_of_an_answered_one() {
    let rig = rig().await;
    let name = rig.begin("approve deploy").await;
    let id = rig.waits(&name).await.pending.unwrap().id().to_owned();
    rig.respond(&name, &id, "allow", &me()).await.unwrap();
    sleep(Duration::from_secs(30 * 60)).await;
    let kinds: Vec<_> = rig.notes().into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, [Waiting, Done]);
}

#[tokio::test(start_paused = true)]
async fn changes_are_broadcast_with_their_owner_and_what_needs_attention() {
    let rig = rig().await;
    let mut changes = rig.changes();
    let name = rig.finished("count").await;
    let mut seen = Vec::new();
    while let Ok(change) = changes.try_recv() {
        assert_eq!(change.name, name);
        seen.push((change.state, change.attention.map(|a| a.kind)));
    }
    assert_eq!(seen.first(), Some(&(SessionState::Starting, None)));
    assert_eq!(seen.last(), Some(&(SessionState::Idle, Some(Done))));
}
