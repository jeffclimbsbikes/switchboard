//! A session's normal life: talking, parking, making room, refreshing.

use super::*;
use crate::types::SubagentStatus::{Completed, Running, Stopped};

fn request_id(result: &WaitResult) -> String {
    result.pending.as_ref().unwrap().id().to_owned()
}

#[tokio::test(start_paused = true)]
async fn a_full_conversation() {
    let rig = rig().await;
    let view = rig
        .start(asks("reply hello there from the fake agent today"), &me())
        .await
        .unwrap();
    assert_eq!(view.title, "reply hello there from the fake");
    let name = &view.session;
    let first = rig.waits(name).await;
    assert_eq!(first.state, SessionState::Idle);
    assert_eq!(
        first.reply.as_deref(),
        Some("hello there from the fake agent today")
    );

    rig.tell(name, "count").await;
    assert_eq!(rig.waits(name).await.reply.as_deref(), Some("turn 2"));

    rig.tell(name, "ask which colour? | red | blue").await;
    let asked = rig.waits(name).await;
    assert_eq!(asked.state, SessionState::Waiting);
    assert_eq!(asked.activity.last().unwrap(), "asked: which colour?");
    let id = request_id(&asked);
    assert_eq!(
        code(rig.respond(name, "nope", "red", &me()).await),
        ErrorCode::NoPendingRequest
    );
    assert_eq!(
        code(rig.respond(name, &id, "   ", &me()).await),
        ErrorCode::BadAnswer
    );
    rig.respond(name, &id, "2", &me()).await.unwrap();
    let answered = rig.waits(name).await;
    assert_eq!(answered.reply.as_deref(), Some("answered: blue"));
    assert_eq!(answered.pending, None);

    rig.tell(name, "approve deploy").await;
    let id = request_id(&rig.waits(name).await);
    rig.respond(name, &id, "no, too risky", &me())
        .await
        .unwrap();
    assert_eq!(
        rig.waits(name).await.reply.as_deref(),
        Some("denied deploy")
    );
    let answer = rig
        .events(name)
        .into_iter()
        .rfind(|e| e["type"] == "answer");
    assert_eq!(
        answer.unwrap(),
        serde_json::json!({ "type": "answer", "requestId": id, "text": "no, too risky" })
    );

    rig.tell(name, "slow 60000").await;
    let running = rig.waits(name).await;
    assert_eq!(running.state, SessionState::Working);
    assert_eq!(running.reply, None);
    assert_eq!(running.activity, ["running: sleeping"]);
    rig.stop(name, StopMode::Interrupt, &me()).await.unwrap();
    rig.reach(name, SessionState::Idle).await;
    let stopped = rig.since(name, running.cursor).await;
    assert!(stopped.activity.contains(&"stopped".to_owned()));

    let closed = rig.stop(name, StopMode::Close, &me()).await.unwrap();
    assert_eq!(closed.state, SessionState::Closed);
    let refused = rig.send(name, "count", SendOptions::default(), &me()).await;
    assert_eq!(code(refused), ErrorCode::Closed);
    assert_eq!(rig.list(Some(SessionState::Closed), &me()).len(), 1);
    assert_eq!(rig.list(Some(SessionState::Idle), &me()).len(), 0);
}

#[tokio::test(start_paused = true)]
async fn refuses_what_does_not_exist_or_make_sense_and_says_what_does() {
    let rig = rig().await;
    let refused = async |input: StartInput| rig.start(input, &me()).await.unwrap_err();
    let err = refused(StartInput {
        agent: Some("zzz".into()),
        ..asks("count")
    })
    .await;
    assert_eq!(err.code, ErrorCode::NotFound);
    assert!(err.message.contains("fake, other"), "{err}");
    let err = refused(StartInput {
        workspace: Some("zzz".into()),
        ..asks("count")
    })
    .await;
    assert_eq!(err.code, ErrorCode::NotFound);
    assert!(err.message.contains("main, side"), "{err}");
    assert_eq!(refused(asks("  ")).await.code, ErrorCode::BadInput);
    let long = "a".repeat(41);
    for name in ["-x", "Otter", "a b", "", long.as_str()] {
        let err = refused(StartInput {
            name: Some(name.into()),
            ..asks("count")
        })
        .await;
        assert_eq!(err.code, ErrorCode::BadInput, "{name}");
    }
    let named = || StartInput {
        name: Some("otter-1".into()),
        ..asks("count")
    };
    rig.start(named(), &me()).await.unwrap();
    assert_eq!(refused(named()).await.code, ErrorCode::NameTaken);
    let ghost = rig
        .send("ghost", "x", SendOptions::default(), &me())
        .await
        .unwrap_err();
    assert_eq!(ghost.code, ErrorCode::NotFound);
    assert!(ghost.message.contains("otter-1"), "{ghost}");
    assert_eq!(
        code(rig.wait("ghost", WaitOptions::default(), &me()).await),
        ErrorCode::NotFound
    );
    assert_eq!(rig.list(None, &me()).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn uses_the_chosen_agent_workspace_and_title() {
    let rig = rig().await;
    let view = rig
        .start(
            StartInput {
                workspace: Some("side".into()),
                agent: Some("other".into()),
                title: Some("Counting".into()),
                ..asks("count")
            },
            &me(),
        )
        .await
        .unwrap();
    assert_eq!(
        (&*view.workspace, &*view.agent, &*view.title),
        ("side", "other", "Counting")
    );
}

#[tokio::test(start_paused = true)]
async fn attachments_are_saved_first_and_the_agent_told_where() {
    let rig = rig().await;
    let file = |name: Option<&str>| AttachmentInput {
        name: name.map(str::to_owned),
        ..AttachmentInput::default()
    };
    let with = |files| StartInput {
        attachments: files,
        ..asks("reply look")
    };
    let view = rig
        .start(with(vec![file(Some("a.png"))]), &me())
        .await
        .unwrap();
    assert_eq!(
        rig.prompts(&view.session),
        ["reply look\n\n1 files in /tmp"]
    );
    assert_eq!(view.title, "reply look");

    let refused = rig.start(with(vec![file(None)]), &me()).await;
    assert_eq!(code(refused), ErrorCode::BadInput);
    assert_eq!(rig.list(None, &me()).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn many_waiters_all_return_as_soon_as_the_turn_ends() {
    let rig = rig().await;
    let name = rig.begin("slow 3000").await;
    let long = || WaitOptions {
        max_wait_ms: Some(600_000),
        ..WaitOptions::default()
    };
    let began = tokio::time::Instant::now();
    let me = me();
    let waits = (0..20).map(|_| rig.wait(&name, long(), &me));
    for result in futures_util::future::join_all(waits).await {
        assert_eq!(result.unwrap().reply.as_deref(), Some("slept"));
    }
    assert!(began.elapsed() < Duration::from_secs(4));
}

#[tokio::test(start_paused = true)]
async fn cursors_neither_repeat_nor_skip() {
    let rig = rig().await;
    let name = rig.finished("count").await;
    let first = rig.since(&name, 0).await;
    let nothing = rig.since(&name, first.cursor).await;
    assert!(nothing.activity.is_empty());
    assert_eq!((nothing.cursor, nothing.reply), (first.cursor, None));
    assert!(rig.since(&name, u64::MAX).await.activity.is_empty());
    rig.tell(&name, "count").await;
    rig.reach(&name, SessionState::Idle).await;
    let next = rig.since(&name, first.cursor).await;
    assert_eq!(next.reply.as_deref(), Some("turn 2"));
}

#[tokio::test(start_paused = true)]
async fn a_crash_fails_the_session_and_the_next_message_resumes_it() {
    let rig = rig().await;
    let name = rig.finished("count").await;
    rig.tell(&name, "crash").await;
    let failed = rig.waits(&name).await;
    assert_eq!(failed.state, SessionState::Failed);
    assert_eq!(failed.error.as_deref(), Some("fake agent crashed"));
    rig.tell(&name, "count").await;
    assert_eq!(rig.waits(&name).await.reply.as_deref(), Some("turn 3"));
}

#[tokio::test(start_paused = true)]
async fn an_idle_session_parks_after_a_while_and_comes_back_with_its_conversation() {
    let rig = rig().await;
    let name = rig.finished("count").await;
    sleep(Duration::from_secs(1790)).await;
    assert_eq!(rig.state(&name), SessionState::Idle);
    sleep(Duration::from_secs(20)).await;
    assert_eq!(rig.state(&name), SessionState::Parked);
    assert!(!rig.is_live(&name));
    rig.tell(&name, "count").await;
    assert_eq!(rig.waits(&name).await.reply.as_deref(), Some("turn 2"));
}

#[tokio::test(start_paused = true)]
async fn the_longest_idle_session_makes_room_and_busy_ones_do_not() {
    let small = Config {
        max_live_sessions: 2,
        ..config()
    };
    let rig = boot_with(small, memory(), fake()).await;
    let a = rig.finished("count").await;
    let b = rig.begin("slow 600000").await;
    let c = rig.begin("slow 600000").await;
    assert_eq!(rig.state(&a), SessionState::Parked);
    assert_eq!(rig.state(&b), SessionState::Working);
    assert_eq!(
        code(rig.start(asks("count"), &me()).await),
        ErrorCode::Capacity
    );
    let full = rig.send(&a, "count", SendOptions::default(), &me()).await;
    assert_eq!(code(full), ErrorCode::Capacity);
    assert_eq!(rig.state(&a), SessionState::Parked);
    rig.stop(&c, StopMode::Interrupt, &me()).await.unwrap();
    rig.reach(&c, SessionState::Idle).await;
    rig.tell(&a, "count").await;
    assert_eq!(rig.waits(&a).await.reply.as_deref(), Some("turn 2"));
    assert_eq!(rig.state(&c), SessionState::Parked);
}

#[tokio::test(start_paused = true)]
async fn a_session_with_subagents_at_work_is_neither_parked_nor_moved_out() {
    let small = Config {
        max_live_sessions: 1,
        ..config()
    };
    let rig = boot_with(small, memory(), fake()).await;
    let name = rig.finished("bgsubagent 4000000").await;
    assert_eq!(
        code(rig.start(asks("count"), &me()).await),
        ErrorCode::Capacity
    );
    sleep(Duration::from_secs(3900)).await;
    assert_eq!(rig.state(&name), SessionState::Idle);
    rig.reach_after(&name, SessionState::Parked, 4000).await;
}

#[tokio::test(start_paused = true)]
async fn a_message_to_a_session_whose_old_process_still_ends_waits_for_that() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("one").await;
    puppet.say(DriverEvent::Session {
        agent_session_id: "c1".into(),
    });
    puppet.end_turn("ok");
    rig.reach(&name, SessionState::Idle).await;
    puppet.closing.send_replace(true);
    sleep(Duration::from_secs(1900)).await;
    assert_eq!(rig.state(&name), SessionState::Parked);

    let manager = rig.manager.clone();
    let again = name.clone();
    let sent = tokio::spawn(async move {
        manager
            .send(&again, "two", SendOptions::default(), &me())
            .await
    });
    sleep(Duration::from_secs(5)).await;
    assert_eq!(puppet.started(), 1);
    puppet.closing.send_replace(false);
    sent.await.unwrap().unwrap();
    assert_eq!(puppet.prompts(), ["one", "two"]);
    assert_eq!(puppet.most_running.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn refresh_replaces_the_process_keeps_the_conversation_and_starts_no_turn() {
    let rig = rig().await;
    let name = rig.finished("count").await;
    let view = rig.refresh(&name, &me()).await.unwrap();
    assert_eq!(view.state, SessionState::Idle);
    assert_eq!(rig.prompts(&name), ["count"]);
    rig.tell(&name, "count").await;
    assert_eq!(rig.waits(&name).await.reply.as_deref(), Some("turn 2"));

    sleep(Duration::from_secs(1900)).await;
    assert_eq!(rig.state(&name), SessionState::Parked);
    rig.refresh(&name, &me()).await.unwrap();
    assert_eq!(rig.state(&name), SessionState::Idle);
    sleep(Duration::from_secs(1900)).await;
    assert_eq!(rig.state(&name), SessionState::Parked);
}

#[tokio::test(start_paused = true)]
async fn refresh_refuses_what_it_would_disturb_or_cannot_bring_back() {
    let rig = rig().await;
    let refused = async |name: &str| rig.refresh(name, &me()).await.unwrap_err();
    let working = rig.begin("slow 600000").await;
    assert_eq!(refused(&working).await.code, ErrorCode::Busy);
    let asking = rig.begin("ask which? | a | b").await;
    rig.reach(&asking, SessionState::Waiting).await;
    let err = refused(&asking).await;
    assert_eq!(err.code, ErrorCode::Busy);
    assert!(err.message.contains("Respond"), "{err}");
    let subagents = rig.finished("bgsubagent 600000").await;
    assert_eq!(refused(&subagents).await.code, ErrorCode::Busy);
    let done = rig.finished("count").await;
    rig.stop(&done, StopMode::Close, &me()).await.unwrap();
    assert_eq!(refused(&done).await.code, ErrorCode::Closed);
    let crashed = rig.begin("crash").await;
    rig.reach(&crashed, SessionState::Failed).await;
    assert_eq!(refused(&crashed).await.code, ErrorCode::BadInput);
    assert_eq!(refused("nope").await.code, ErrorCode::NotFound);

    let nameless = rig.finished("count").await;
    rig.sql("UPDATE sessions SET agent_session_id = NULL");
    assert_eq!(refused(&nameless).await.code, ErrorCode::BadInput);
    rig.tell(&nameless, "count").await;
    assert_eq!(rig.waits(&nameless).await.reply.as_deref(), Some("turn 2"));
}

#[tokio::test(start_paused = true)]
async fn refresh_all_reports_what_it_skipped_and_why() {
    let rig = rig().await;
    let idle = rig.finished("count").await;
    let busy = rig.begin("slow 600000").await;
    let failed = rig.begin("crash").await;
    rig.reach(&failed, SessionState::Failed).await;
    let closed = rig.finished("count").await;
    rig.stop(&closed, StopMode::Close, &me()).await.unwrap();
    let report = rig.refresh_all(&me()).await.unwrap();
    let refreshed: Vec<&str> = report.refreshed.iter().map(|v| &*v.session).collect();
    assert_eq!(refreshed, [&idle]);
    let mut skipped: Vec<(&str, &str)> = report
        .skipped
        .iter()
        .map(|s| (&*s.session, &*s.reason))
        .collect();
    skipped.sort_unstable();
    let mut expected = [(&*busy, "busy"), (&*failed, "failed; send resumes it")];
    expected.sort_unstable();
    assert_eq!(skipped, expected);
}

#[tokio::test(start_paused = true)]
async fn costs_add_up_and_a_resumed_agent_is_told_what_was_spent() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("one").await;
    puppet.say(DriverEvent::Session {
        agent_session_id: "c1".into(),
    });
    puppet.end_turn("ok");
    rig.reach(&name, SessionState::Idle).await;
    rig.refresh(&name, &me()).await.unwrap();
    assert_eq!(*locked(&puppet.starts), [None, Some("c1".to_owned())]);
    rig.tell(&name, "two").await;
    puppet.end_turn("ok");
    rig.reach(&name, SessionState::Idle).await;
    let usage = rig
        .0
        .store
        .read(|rows| rows.get(&name))
        .unwrap()
        .unwrap()
        .usage;
    assert_eq!((usage.turns, usage.cost_usd), (2, 1.0));
    assert_eq!(usage.tokens.input, 200);
    assert_eq!(*locked(&rig.around.turns), [name.clone(), name]);
}

#[tokio::test(start_paused = true)]
async fn subagents_are_followed_from_start_to_end() {
    let rig = rig().await;
    let name = rig.begin("bgsubagent 5000").await;
    rig.reach(&name, SessionState::Idle).await;
    let snapshot = rig.snapshot(&me());
    assert_eq!(
        (snapshot.counts.executing, snapshot.counts.subagents_running),
        (1, 1)
    );
    let running = snapshot.sessions[0].running_subagents.as_ref().unwrap();
    assert_eq!(running[0].description, "survey the repo");
    let all_done = || rig.summary(&name).subagents.unwrap().running == 0;
    until("the subagent to finish", all_done).await;
    rig.tell(&name, "bgsubagent 600000 failed").await;
    rig.reach(&name, SessionState::Idle).await;
    let detail = async || {
        let detail = rig.detail(&name, DetailOptions::default(), &me()).await;
        let subagents = detail.unwrap().subagents;
        subagents.iter().map(|s| s.status).collect::<Vec<_>>()
    };
    assert_eq!(detail().await, [Running, Completed]);
    rig.stop(&name, StopMode::Close, &me()).await.unwrap();
    assert!(detail().await.contains(&Stopped));
    assert!(rig.events(&name).iter().all(|e| e["type"] != "subagent"));
}

#[tokio::test(start_paused = true)]
async fn an_interrupt_stops_foreground_subagents() {
    let rig = rig().await;
    let name = rig.begin("subagent 600000").await;
    let running = || rig.summary(&name).subagents.unwrap().running;
    until("the subagent", || running() == 1).await;
    rig.stop(&name, StopMode::Interrupt, &me()).await.unwrap();
    rig.reach(&name, SessionState::Idle).await;
    assert_eq!(running(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_turn_the_agent_starts_by_itself_counts_as_work() {
    let rig = rig().await;
    let name = rig.begin("selfwake 1000 5000").await;
    rig.reach(&name, SessionState::Idle).await;
    rig.reach(&name, SessionState::Working).await;
    assert_eq!(
        rig.tell(&name, "count").await.delivery,
        Some(Delivery::Queued)
    );
    until("the message", || rig.prompts(&name).len() == 2).await;
}

#[tokio::test(start_paused = true)]
async fn detail_pages_through_the_log() {
    let rig = rig().await;
    let name = rig.finished("count").await;
    let detail = async |since, limit| {
        let options = DetailOptions { since, limit };
        rig.detail(&name, options, &me()).await.unwrap()
    };
    let seqs = |d: &SessionDetail| d.events.iter().map(|e| e.seq).collect::<Vec<_>>();
    let all = detail(None, None).await;
    assert_eq!(seqs(&all), [1, 2, 3, 4]);
    assert!(!all.truncated && !all.has_more);
    let newest = detail(None, Some(2)).await;
    assert_eq!(seqs(&newest), [3, 4]);
    assert!(newest.truncated);
    let page = detail(Some(1), Some(2)).await;
    assert_eq!(seqs(&page), [2, 3]);
    assert!(page.has_more && page.last_seq == 4);
    assert_eq!(seqs(&detail(None, Some(0)).await), [4]);
    assert_eq!(seqs(&detail(Some(u64::MAX), None).await), [0; 0]);
}

#[tokio::test(start_paused = true)]
async fn the_archive_removes_only_what_did_not_change() {
    let rig = rig().await;
    let name = rig.finished("count").await;
    let at = || rig.summary(&name).view.updated_at;
    assert!(!rig.forget(&name, &at()).unwrap(), "it has a process");
    rig.stop(&name, StopMode::Close, &me()).await.unwrap();
    assert!(!rig.forget(&name, "2020-01-01T00:00:00.000Z").unwrap());
    assert!(rig.forget(&name, &at()).unwrap());
    assert!(rig.list(None, &me()).is_empty());
}
