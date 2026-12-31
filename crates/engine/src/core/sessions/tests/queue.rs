//! Messages that arrive while an agent is busy.

use super::*;

fn delivery(sent: &SendResult) -> (Option<Delivery>, Option<u32>, Option<u32>) {
    (sent.delivery, sent.position, sent.view.queued)
}

#[tokio::test(start_paused = true)]
async fn messages_during_a_turn_go_out_together_in_order_when_it_ends() {
    let rig = rig().await;
    let name = rig.begin("slow 5000").await;
    let queued = Some(Delivery::Queued);
    let a = rig.tell(&name, "reply A").await;
    assert_eq!(delivery(&a), (queued, Some(1), Some(1)));
    let b = rig.tell(&name, "  reply B  ").await;
    assert_eq!(delivery(&b), (queued, Some(2), Some(2)));
    let detail = rig.detail(&name, DetailOptions::default(), &me()).await;
    let texts: Vec<String> = detail.unwrap().queue.into_iter().map(|q| q.text).collect();
    assert_eq!(texts, ["reply A", "reply B"]);

    until("the queue", || rig.prompts(&name).len() == 2).await;
    rig.reach(&name, SessionState::Idle).await;
    assert_eq!(rig.prompts(&name), ["slow 5000", AB]);
    assert_eq!(rig.queued(&name), 0);
    assert_eq!(rig.waits(&name).await.reply.as_deref(), Some(AB));
}

#[tokio::test(start_paused = true)]
async fn one_queued_message_goes_out_as_it_is() {
    let rig = rig().await;
    let name = rig.begin("slow 5000").await;
    rig.tell(&name, "reply only me").await;
    until("the message", || rig.prompts(&name).len() == 2).await;
    assert_eq!(rig.prompts(&name)[1], "reply only me");
}

#[tokio::test(start_paused = true)]
async fn a_message_does_not_answer_a_request_but_follows_it() {
    let rig = rig().await;
    let name = rig.begin("ask which? | red | blue").await;
    let asked = rig.waits(&name).await;
    assert_eq!(rig.tell(&name, "reply A").await.position, Some(1));
    let id = asked.pending.unwrap().id().to_owned();
    rig.respond(&name, &id, "red", &me()).await.unwrap();
    until("the message", || rig.prompts(&name).len() == 2).await;
    assert_eq!(rig.prompts(&name)[1], "reply A");
}

#[tokio::test(start_paused = true)]
async fn messages_wait_for_background_subagents() {
    let rig = rig().await;
    let name = rig.finished("bgsubagent 5000").await;
    assert_eq!(
        rig.tell(&name, "reply A").await.delivery,
        Some(Delivery::Queued)
    );
    assert_eq!(rig.prompts(&name).len(), 1);
    until("the message", || rig.prompts(&name).len() == 2).await;
}

#[tokio::test(start_paused = true)]
async fn an_interrupt_keeps_the_queue_for_the_next_message() {
    let rig = rig().await;
    let name = rig.begin("slow 600000").await;
    rig.tell(&name, "reply A").await;
    rig.stop(&name, StopMode::Interrupt, &me()).await.unwrap();
    rig.reach(&name, SessionState::Idle).await;
    sleep(Duration::from_secs(5)).await;
    assert_eq!((rig.queued(&name), rig.prompts(&name).len()), (1, 1));
    rig.refresh(&name, &me()).await.unwrap();
    assert_eq!((rig.queued(&name), rig.prompts(&name).len()), (1, 1));
    let sent = rig.tell(&name, "reply B").await;
    assert_eq!(delivery(&sent), (Some(Delivery::Sent), None, None));
    assert_eq!(rig.prompts(&name)[1], AB);
}

#[tokio::test(start_paused = true)]
async fn send_now_interrupts_and_delivers_the_queue_with_it() {
    let rig = rig().await;
    let name = rig.begin("slow 600000").await;
    rig.tell(&name, "reply A").await;
    let sent = rig.tell_now(&name, "reply B").await;
    assert_eq!(delivery(&sent), (Some(Delivery::Sent), None, None));
    rig.reach(&name, SessionState::Idle).await;
    assert_eq!(rig.prompts(&name), ["slow 600000", AB]);
    let cancelled = serde_json::json!({ "type": "turn_end", "stopReason": "cancelled" });
    assert!(rig.events(&name).contains(&cancelled));
}

#[tokio::test(start_paused = true)]
async fn send_now_drops_a_pending_request() {
    let rig = rig().await;
    let name = rig.begin("approve deploy").await;
    rig.reach(&name, SessionState::Waiting).await;
    rig.tell_now(&name, "do it differently").await;
    until("the message", || rig.prompts(&name).len() == 2).await;
    assert_eq!(rig.prompts(&name)[1], "do it differently");
    assert_eq!(rig.summary(&name).pending, None);
}

#[tokio::test(start_paused = true)]
async fn send_now_to_an_idle_session_is_a_plain_message_even_with_subagents() {
    let rig = rig().await;
    let name = rig.finished("bgsubagent 600000").await;
    let sent = rig.tell_now(&name, "count").await;
    assert_eq!(sent.delivery, Some(Delivery::Sent));
    assert_eq!(rig.waits(&name).await.reply.as_deref(), Some("turn 2"));
}

#[tokio::test(start_paused = true)]
async fn send_now_gives_up_waiting_on_an_agent_that_ignores_it_but_the_message_stays() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("one").await;
    let sent = rig.tell_now(&name, "two").await;
    assert_eq!(delivery(&sent), (Some(Delivery::Queued), Some(1), Some(1)));
    puppet.cancel_turn();
    until("the message", || puppet.prompts().len() == 2).await;
    assert_eq!(puppet.prompts()[1], "two");
}

#[tokio::test(start_paused = true)]
async fn clearing_the_queue_leaves_the_turn_alone_and_closing_drops_it() {
    let rig = rig().await;
    let name = rig.begin("slow 5000").await;
    rig.tell(&name, "reply A").await;
    let cleared = rig.stop(&name, StopMode::ClearQueue, &me()).await.unwrap();
    assert_eq!(
        (cleared.state, cleared.queued),
        (SessionState::Working, None)
    );
    rig.reach(&name, SessionState::Idle).await;
    sleep(Duration::from_secs(5)).await;
    assert_eq!(rig.prompts(&name).len(), 1);

    rig.tell(&name, "slow 600000").await;
    rig.tell(&name, "reply B").await;
    rig.stop(&name, StopMode::Close, &me()).await.unwrap();
    assert_eq!(rig.queued(&name), 0);
}

#[tokio::test(start_paused = true)]
async fn queued_messages_the_agent_refuses_go_back_to_the_queue() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("one").await;
    puppet.say(DriverEvent::Session {
        agent_session_id: "c1".into(),
    });
    rig.tell(&name, "reply A").await;
    rig.tell(&name, "reply B").await;
    puppet.bad_prompts.store(1, Ordering::SeqCst);
    puppet.end_turn("ok");
    rig.reach(&name, SessionState::Failed).await;
    assert_eq!(rig.queued(&name), 2);
    let notes = rig.texts(&name, "note");
    assert!(
        notes[0].starts_with("queued messages could not be delivered"),
        "{notes:?}"
    );
    rig.tell(&name, "reply C").await;
    let last = puppet.prompts().pop().unwrap();
    assert!(last.starts_with("3 messages") && last.ends_with("reply A\n\nreply B\n\nreply C"));
}
