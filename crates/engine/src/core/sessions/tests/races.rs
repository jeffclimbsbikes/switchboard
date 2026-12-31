//! Things that happen at the same time.

use super::*;
use crate::types::{ApprovalKind, ApprovalOption, PendingRequest};

fn session(id: &str) -> DriverEvent {
    DriverEvent::Session {
        agent_session_id: id.into(),
    }
}

fn approval(id: &str) -> DriverEvent {
    DriverEvent::Request {
        request: PendingRequest::Approval {
            id: id.into(),
            tool: "deploy".into(),
            summary: "run deploy".into(),
            input: None,
            options: vec![ApprovalOption {
                id: "allow".into(),
                label: "Allow".into(),
                kind: ApprovalKind::AllowOnce,
            }],
        },
    }
}

fn spawn_send(
    rig: &Rig,
    name: &str,
    text: &str,
    now: bool,
) -> tokio::task::JoinHandle<Result<SendResult>> {
    let (manager, name, text) = (rig.manager.clone(), name.to_owned(), text.to_owned());
    tokio::spawn(async move {
        let options = SendOptions {
            now,
            ..SendOptions::default()
        };
        manager.send(&name, &text, options, &me()).await
    })
}

/// A session that finished its first turn.
async fn idle(rig: &Rig, puppet: &Puppet) -> String {
    let name = rig.begin("one").await;
    puppet.say(session("c1"));
    puppet.end_turn("ok");
    rig.reach(&name, SessionState::Idle).await;
    name
}

async fn parked(rig: &Rig, puppet: &Puppet) -> String {
    let name = idle(rig, puppet).await;
    rig.reach_after(&name, SessionState::Parked, 1900).await;
    name
}

#[tokio::test(start_paused = true)]
async fn a_message_during_the_launch_follows_the_first_prompt() {
    let (rig, puppet) = puppet_rig().await;
    puppet.starting.send_replace(true);
    let manager = rig.manager.clone();
    let start = tokio::spawn(async move { manager.start(asks("one"), &me()).await });
    until("the start", || puppet.started() == 1).await;
    let name = rig.list(None, &me())[0].view.session.clone();
    assert_eq!(
        rig.tell(&name, "two").await.delivery,
        Some(Delivery::Queued)
    );
    puppet.starting.send_replace(false);
    start.await.unwrap().unwrap();
    assert_eq!(puppet.prompts(), ["one"]);
    puppet.end_turn("ok");
    until("the message", || puppet.prompts().len() == 2).await;
    assert_eq!(puppet.prompts()[1], "two");
}

#[tokio::test(start_paused = true)]
async fn two_messages_to_a_parked_session_start_one_agent() {
    let (rig, puppet) = puppet_rig().await;
    let name = parked(&rig, &puppet).await;
    let both = [
        spawn_send(&rig, &name, "A", false),
        spawn_send(&rig, &name, "B", false),
    ];
    for sent in both {
        sent.await.unwrap().unwrap();
    }
    assert_eq!(puppet.started(), 2);
    puppet.end_turn("ok");
    let told = || puppet.prompts()[1..].join(" ");
    until("both", || told().contains('A') && told().contains('B')).await;
    assert_eq!(told().matches('A').count(), 1);
    assert_eq!(told().matches('B').count(), 1);
}

#[tokio::test(start_paused = true)]
async fn closing_during_the_launch_ends_the_agent_and_drops_what_it_says() {
    let (rig, puppet) = puppet_rig().await;
    puppet.starting.send_replace(true);
    let manager = rig.manager.clone();
    let start = tokio::spawn(async move { manager.start(asks("one"), &me()).await });
    until("the start", || puppet.started() == 1).await;
    let name = rig.list(None, &me())[0].view.session.clone();
    rig.stop(&name, StopMode::Close, &me()).await.unwrap();
    puppet.starting.send_replace(false);
    assert_eq!(code(start.await.unwrap()), ErrorCode::Closed);
    let events = rig.events(&name).len();
    puppet.say(approval("r1"));
    puppet.end_turn("late");
    sleep(Duration::from_secs(1)).await;
    assert_eq!(rig.state(&name), SessionState::Closed);
    assert_eq!(rig.events(&name).len(), events);
    assert_eq!(puppet.running.load(Ordering::SeqCst), 0);
    assert!(puppet.prompts().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_retired_process_changes_nothing() {
    let (rig, puppet) = puppet_rig().await;
    let name = idle(&rig, &puppet).await;
    let old = locked(&puppet.said)[0].clone();
    rig.refresh(&name, &me()).await.unwrap();
    rig.tell(&name, "two").await;
    let before = rig.events(&name).len();
    let _ = old.send(turn_end(StopReason::EndTurn, Some("ghost")));
    let _ = old.send(DriverEvent::Error {
        message: "ghost".into(),
        fatal: true,
    });
    sleep(Duration::from_secs(1)).await;
    assert_eq!(rig.state(&name), SessionState::Working);
    assert_eq!(rig.events(&name).len(), before);
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_fails_opens_the_request_again() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("one").await;
    puppet.say(approval("r1"));
    rig.reach(&name, SessionState::Waiting).await;
    puppet.bad_answers.store(1, Ordering::SeqCst);
    let failed = rig.respond(&name, "r1", "yes", &me()).await;
    assert_eq!(code(failed), ErrorCode::Busy);
    assert_eq!(rig.state(&name), SessionState::Waiting);
    assert_eq!(rig.summary(&name).pending.unwrap().id(), "r1");
    rig.respond(&name, "r1", "yes", &me()).await.unwrap();
    assert_eq!(rig.state(&name), SessionState::Working);
}

#[tokio::test(start_paused = true)]
async fn an_answer_to_a_request_that_was_cancelled_meanwhile_does_not_bring_it_back() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("one").await;
    puppet.say(approval("r1"));
    rig.reach(&name, SessionState::Waiting).await;
    puppet.responding.send_replace(true);
    puppet.bad_answers.store(1, Ordering::SeqCst);
    let (manager, session) = (rig.manager.clone(), name.clone());
    let answer = tokio::spawn(async move { manager.respond(&session, "r1", "yes", &me()).await });
    rig.reach(&name, SessionState::Working).await;
    let twice = rig.respond(&name, "r1", "yes", &me()).await;
    assert_eq!(code(twice), ErrorCode::NoPendingRequest);
    puppet.cancel_turn();
    rig.reach(&name, SessionState::Idle).await;
    puppet.responding.send_replace(false);
    assert!(answer.await.unwrap().is_err());
    assert_eq!(rig.state(&name), SessionState::Idle);
    assert_eq!(rig.summary(&name).pending, None);
}

#[tokio::test(start_paused = true)]
async fn an_interrupt_on_its_way_cannot_hit_the_next_turn() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("one").await;
    puppet.say(session("c1"));
    rig.tell(&name, "two").await;
    puppet.interrupting.send_replace(true);
    let (manager, session) = (rig.manager.clone(), name.clone());
    let stop =
        tokio::spawn(async move { manager.stop(&session, StopMode::Interrupt, &me()).await });
    sleep(Duration::from_millis(50)).await;
    puppet.end_turn("ok");
    until("the next turn", || rig.prompts(&name).len() == 2).await;
    sleep(Duration::from_millis(50)).await;
    assert_eq!(puppet.prompts(), ["one"]);
    puppet.interrupting.send_replace(false);
    stop.await.unwrap().unwrap();
    until("the prompt", || puppet.prompts().len() == 2).await;
    assert_eq!(*locked(&puppet.interrupts), [1]);
    assert_eq!(rig.state(&name), SessionState::Working);
}

#[tokio::test(start_paused = true)]
async fn an_interrupt_before_the_prompt_was_accepted_is_repeated() {
    let (rig, puppet) = puppet_rig().await;
    puppet.prompting.send_replace(true);
    let manager = rig.manager.clone();
    let start = tokio::spawn(async move { manager.start(asks("one"), &me()).await });
    until("the prompt", || puppet.prompts().len() == 1).await;
    let name = rig.list(None, &me())[0].view.session.clone();
    rig.stop(&name, StopMode::Interrupt, &me()).await.unwrap();
    puppet.prompting.send_replace(false);
    start.await.unwrap().unwrap();
    assert_eq!(locked(&puppet.interrupts).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn two_messages_now_go_out_once_each() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("one").await;
    let sent = [
        spawn_send(&rig, &name, "A", true),
        spawn_send(&rig, &name, "B", true),
    ];
    until("both interrupts", || locked(&puppet.interrupts).len() == 2).await;
    puppet.cancel_turn();
    for one in sent {
        assert_eq!(one.await.unwrap().unwrap().delivery, Some(Delivery::Sent));
    }
    until("the prompt", || puppet.prompts().len() == 2).await;
    let told = puppet.prompts()[1].clone();
    assert!(told.starts_with("2 messages"), "{told}");
    assert!(told.contains('A') && told.contains('B'));
}

#[tokio::test(start_paused = true)]
async fn a_caller_that_stops_listening_does_not_cut_a_step_short() {
    let (rig, puppet) = puppet_rig().await;
    let name = parked(&rig, &puppet).await;
    puppet.starting.send_replace(true);
    let sent = spawn_send(&rig, &name, "two", false);
    until("the start", || puppet.started() == 2).await;
    sent.abort();
    let _ = sent.await;
    puppet.starting.send_replace(false);
    until("the prompt", || puppet.prompts().len() == 2).await;
    assert_eq!(rig.state(&name), SessionState::Working);
}

#[tokio::test(start_paused = true)]
async fn a_name_goes_to_only_one_of_two_starts() {
    let (rig, puppet) = puppet_rig().await;
    rig.around.saving.send_replace(true);
    let start = || {
        let manager = rig.manager.clone();
        let input = StartInput {
            name: Some("otter".into()),
            attachments: vec![AttachmentInput {
                name: Some("a".into()),
                ..AttachmentInput::default()
            }],
            ..asks("one")
        };
        tokio::spawn(async move { manager.start(input, &me()).await })
    };
    let (a, b) = (start(), start());
    sleep(Duration::from_millis(50)).await;
    rig.around.saving.send_replace(false);
    let results = [a.await.unwrap(), b.await.unwrap()];
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let refused = results.into_iter().find(Result::is_err).unwrap();
    assert_eq!(code(refused), ErrorCode::NameTaken);
    assert_eq!(puppet.started(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_start_that_was_checked_before_the_drain_began_is_still_refused() {
    let (rig, puppet) = puppet_rig().await;
    rig.around.saving.send_replace(true);
    let manager = rig.manager.clone();
    let input = StartInput {
        attachments: vec![AttachmentInput {
            name: Some("a".into()),
            ..AttachmentInput::default()
        }],
        ..asks("one")
    };
    let start = tokio::spawn(async move { manager.start(input, &me()).await });
    sleep(Duration::from_millis(50)).await;
    assert!(rig.drain(Duration::from_secs(60)).await.is_empty());
    rig.around.saving.send_replace(false);
    assert_eq!(code(start.await.unwrap()), ErrorCode::Busy);
    assert_eq!(puppet.started(), 0);
    assert!(rig.list(None, &me()).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_full_disk_delays_what_the_agent_said_but_does_not_lose_it() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("one").await;
    rig.sql(
        "CREATE TRIGGER full BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT, 'disk full'); END",
    );
    puppet.end_turn("precious");
    sleep(Duration::from_secs(5)).await;
    assert_eq!(rig.state(&name), SessionState::Working);
    let refused = rig.stop(&name, StopMode::Close, &me()).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::Internal);
    assert_eq!(rig.state(&name), SessionState::Working);
    rig.sql("DROP TRIGGER full");
    rig.reach(&name, SessionState::Idle).await;
    assert_eq!(rig.waits(&name).await.reply.as_deref(), Some("precious"));
    let usage = rig
        .0
        .store
        .read(|rows| rows.get(&name))
        .unwrap()
        .unwrap()
        .usage;
    assert_eq!(usage.turns, 1);
}

/// Real threads and real time: many callers at once, more sessions than places, and interrupts and
/// refreshes in between. Every message must reach an agent exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn under_load_every_message_arrives_exactly_once() {
    const SENDERS: usize = 4;
    const EACH: usize = 25;
    let small = Config {
        max_live_sessions: 2,
        ..config()
    };
    let rig = boot_with(small, memory(), fake()).await;
    let mut names = Vec::new();
    for _ in 0..3 {
        names.push(rig.finished("count").await);
    }
    let deliver = async |manager: &SessionManager, name: &str, text: &str, now: bool| loop {
        let options = SendOptions {
            now,
            ..SendOptions::default()
        };
        match manager.send(name, text, options, &me()).await {
            Ok(_) => return,
            Err(err) if err.code == ErrorCode::Capacity => {
                sleep(Duration::from_millis(2)).await;
            }
            Err(err) => panic!("{err}"),
        }
    };
    let mut work = tokio::task::JoinSet::new();
    for name in &names {
        for sender in 0..SENDERS {
            let (manager, name) = (rig.manager.clone(), name.clone());
            work.spawn(async move {
                for n in 0..EACH {
                    let text = format!("slow 3 <{sender}.{n}>");
                    deliver(&manager, &name, &text, n % 5 == 0).await;
                    if n % 7 == 0 {
                        manager
                            .stop(&name, StopMode::Interrupt, &me())
                            .await
                            .unwrap();
                    }
                    if n % 9 == 0 {
                        let _ = manager.refresh(&name, &me()).await;
                    }
                }
            });
        }
    }
    let all = async {
        while let Some(done) = work.join_next().await {
            done.unwrap();
        }
        for name in &names {
            deliver(&rig, name, "reply last", false).await;
            until("the queue", || rig.queued(name) == 0).await;
        }
    };
    timeout(Duration::from_secs(60), all).await.unwrap();
    for name in &names {
        let told = rig.prompts(name).join("\n");
        for sender in 0..SENDERS {
            let places: Vec<usize> = (0..EACH)
                .map(|n| {
                    let found: Vec<_> = told.match_indices(&format!("<{sender}.{n}>")).collect();
                    assert_eq!(found.len(), 1, "{name} {sender}.{n}");
                    found[0].0
                })
                .collect();
            assert!(
                places.is_sorted(),
                "{name}: {sender}'s messages out of order"
            );
        }
    }
    timeout(Duration::from_secs(20), rig.shutdown())
        .await
        .unwrap();
}
