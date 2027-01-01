//! Restarts, wanted and not.

use super::*;
use crate::core::leftovers::testing::{GONE, alive, attended_agent, launched, orphan};

const CUT: &str = "switchboard restarted; the last turn was interrupted";

async fn started_again(db: &Db, driver: &Arc<FakeDriver>) -> Rig {
    let rig = boot(db, driver.clone()).await;
    rig.when_recovered().await;
    rig
}

fn carries_on(rig: &Rig, name: &str) -> bool {
    let row = rig.0.store.read(|rows| rows.get(name));
    row.unwrap().unwrap().carry_on
}

#[tokio::test(start_paused = true)]
async fn after_a_crash_cut_off_work_goes_on_with_its_queue_and_idle_sessions_rest() {
    let driver = fake();
    let first = boot(&memory(), driver.clone()).await;
    let idle = first.finished("count").await;
    let busy = first.begin("slow 600000").await;
    first.tell(&busy, "reply A").await;
    first.tell(&busy, "reply B").await;
    let asking = first.begin("ask which? | a | b").await;
    first.reach(&asking, SessionState::Waiting).await;
    let background = first.finished("bgsubagent 600000").await;
    let held = first.begin("slow 600000").await;
    first.tell(&held, "reply held").await;
    first.stop(&held, StopMode::Interrupt, &me()).await.unwrap();
    first.reach(&held, SessionState::Idle).await;
    let (_dir, db) = first.killed();

    let second = started_again(&db, &driver).await;
    assert_eq!(second.state(&idle), SessionState::Parked);
    assert_eq!(second.prompts(&idle), ["count"]);
    assert!(second.texts(&idle, "note").is_empty());

    let resumed = second.prompts(&busy)[1].clone();
    assert!(resumed.starts_with("Switchboard restarted while you were working"));
    assert!(resumed.contains("Carry on where you left off"));
    assert!(resumed.ends_with("reply A\n\nreply B"));
    assert_eq!(second.queued(&busy), 0);
    assert_eq!(second.texts(&busy, "note"), [CUT]);
    assert!(!carries_on(&second, &busy));

    for name in [&asking, &background] {
        assert!(second.prompts(name)[1].contains("cut off"));
    }
    assert_eq!(second.summary(&asking).pending, None);
    assert_eq!(second.summary(&background).subagents.unwrap().running, 0);
    assert_eq!(second.prompts(&held), ["slow 600000", "reply held"]);

    second.tell(&idle, "count").await;
    assert_eq!(second.waits(&idle).await.reply.as_deref(), Some("turn 2"));
}

#[tokio::test(start_paused = true)]
async fn it_is_quiet_only_when_a_restart_would_change_nothing() {
    let rig = boot(&memory(), fake()).await;
    assert!(!rig.quiet(), "before it has looked at what was cut off");
    rig.when_recovered().await;
    assert!(rig.quiet());
    let done = rig.finished("count").await;
    assert!(rig.quiet(), "an idle session");
    rig.stop(&done, StopMode::Close, &me()).await.unwrap();

    let busy = rig.begin("slow 5000").await;
    assert!(!rig.quiet(), "a turn");
    rig.reach(&busy, SessionState::Idle).await;
    assert!(rig.quiet());

    let asking = rig.begin("ask which? | a | b").await;
    rig.reach(&asking, SessionState::Waiting).await;
    assert!(!rig.quiet(), "a question");
    rig.stop(&asking, StopMode::Close, &me()).await.unwrap();
    assert!(rig.quiet());

    let background = rig.finished("bgsubagent 5000").await;
    assert!(!rig.quiet(), "a subagent after its turn");
    rig.stop(&background, StopMode::Close, &me()).await.unwrap();

    let held = rig.begin("slow 600000").await;
    rig.tell(&held, "reply held").await;
    rig.stop(&held, StopMode::Interrupt, &me()).await.unwrap();
    rig.reach(&held, SessionState::Idle).await;
    assert!(!rig.quiet(), "a message that a restart would send");
    rig.stop(&held, StopMode::ClearQueue, &me()).await.unwrap();
    assert!(rig.quiet());
}

/// Kills the engine at every step from sending a message to its answer, and checks that the agent of the
/// next run is asked for it, and that no message is there twice.
#[tokio::test(start_paused = true)]
async fn a_message_survives_a_crash_at_any_moment_and_is_not_doubled() {
    #[derive(Clone, Copy, Debug)]
    enum At {
        Launching,
        Prompting,
        Prompted,
    }
    for at in [At::Launching, At::Prompting, At::Prompted] {
        for from_park in [false, true] {
            if matches!(at, At::Launching) && !from_park {
                continue;
            }
            let (rig, puppet) = puppet_rig().await;
            let name = rig.begin("one").await;
            puppet.say(DriverEvent::Session {
                agent_session_id: "c1".into(),
            });
            puppet.end_turn("ok");
            rig.reach(&name, SessionState::Idle).await;
            if from_park {
                rig.reach_after(&name, SessionState::Parked, 1900).await;
            }
            let gate = match at {
                At::Launching => &puppet.starting,
                _ => &puppet.prompting,
            };
            gate.send_replace(!matches!(at, At::Prompted));
            let (manager, session) = (rig.manager.clone(), name.clone());
            let send = tokio::spawn(async move {
                manager
                    .send(&session, "precious", SendOptions::default(), &me())
                    .await
            });
            until("that moment", || match at {
                At::Launching => puppet.started() == 2,
                _ => puppet.prompts().len() == 2,
            })
            .await;
            // While launching, the sender has no answer yet and knows to try again; nothing is promised.
            let promised = !matches!(at, At::Launching);
            let (_dir, db) = rig.killed();
            send.abort();

            let next = Arc::new(Puppet::default());
            let after = boot(&db, Arc::new(PuppetDriver(next.clone()))).await;
            after.when_recovered().await;
            assert_eq!(locked(&next.starts)[0].as_deref(), Some("c1"));
            let told = next.prompts();
            assert_eq!(told.len(), 1, "{at:?} {from_park}: {told:?}");
            let times = usize::from(promised);
            assert_eq!(told[0].matches("precious").count(), times, "{at:?}");
            assert_eq!(after.queued(&name), 0);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_first_prompt_whose_agent_had_no_conversation_yet_starts_over() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("precious").await;
    let (_dir, db) = rig.killed();
    drop(puppet);
    let next = Arc::new(Puppet::default());
    let after = boot(&db, Arc::new(PuppetDriver(next.clone()))).await;
    after.when_recovered().await;
    assert_eq!(*locked(&next.starts), [None]);
    assert_eq!(next.prompts(), ["precious"]);
    assert_eq!(after.state(&name), SessionState::Working);
}

#[tokio::test(start_paused = true)]
async fn a_drain_lets_turns_finish_and_keeps_what_arrives_for_the_next_start() {
    let (db, driver) = (memory(), fake());
    let first = boot(&db, driver.clone()).await;
    let busy = first.begin("slow 3000").await;
    let idle = first.finished("count").await;
    let manager = first.manager.clone();
    let drain = tokio::spawn(async move { manager.drain(Duration::from_secs(60)).await });
    until("the drain", || first.draining()).await;
    assert_eq!(first.snapshot(&me()).draining, Some(true));
    let refused = first.start(asks("count"), &me()).await.unwrap_err();
    assert_eq!(refused.code, ErrorCode::Busy);
    assert!(
        refused
            .message
            .contains("messages to existing sessions are queued")
    );
    for name in [&idle, &busy] {
        let sent = first.tell(name, "reply A").await;
        assert_eq!(sent.delivery, Some(Delivery::Queued));
    }
    let now = first.tell_now(&idle, "reply B").await;
    assert_eq!(now.delivery, Some(Delivery::Queued));
    assert!(drain.await.unwrap().is_empty());
    assert_eq!(first.state(&busy), SessionState::Idle);
    assert_eq!(first.prompts(&busy), ["slow 3000"]);
    first.shutdown().await;

    let second = started_again(&db, &driver).await;
    assert_eq!(second.prompts(&busy), ["slow 3000", "reply A"]);
    assert_eq!(second.prompts(&idle), ["count", AB]);
}

#[tokio::test(start_paused = true)]
async fn what_still_runs_at_the_limit_is_interrupted_and_continued() {
    let (db, driver) = (memory(), fake());
    let first = boot(&db, driver.clone()).await;
    let name = first.begin("slow 600000").await;
    first.tell(&name, "reply A").await;
    assert_eq!(first.drain(Duration::from_secs(1)).await, [&*name]);
    first.reach(&name, SessionState::Idle).await;
    assert!(carries_on(&first, &name));
    assert_eq!(first.queued(&name), 1);
    first.shutdown().await;

    let second = started_again(&db, &driver).await;
    let resumed = &second.prompts(&name)[1];
    assert!(resumed.starts_with("Switchboard restarted while you were working"));
    assert!(resumed.ends_with("reply A"));
    assert!(!carries_on(&second, &name));
}

#[tokio::test(start_paused = true)]
async fn a_drain_waits_for_self_started_turns_and_subagents_but_not_for_people() {
    let rig = rig().await;
    let waking = rig.begin("selfwake 100 5000").await;
    rig.reach(&waking, SessionState::Idle).await;
    rig.reach(&waking, SessionState::Working).await;
    let background = rig.finished("bgsubagent 9000").await;
    let asking = rig.begin("ask which? | a | b").await;
    rig.reach(&asking, SessionState::Waiting).await;
    assert!(rig.drain(Duration::from_secs(60)).await.is_empty());
    assert_eq!(rig.state(&waking), SessionState::Idle);
    assert_eq!(rig.summary(&background).subagents.unwrap().running, 0);
    assert_eq!(rig.state(&asking), SessionState::Waiting);
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_ignores_its_interrupt_does_not_hold_up_the_drain() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("one").await;
    puppet.interrupting.send_replace(true);
    let began = tokio::time::Instant::now();
    assert_eq!(rig.drain(Duration::from_secs(1)).await, [&*name]);
    assert!(began.elapsed() < Duration::from_secs(10));
    puppet.closing.send_replace(true);
    rig.shutdown().await;
    assert!(began.elapsed() < Duration::from_secs(40));
}

#[tokio::test(start_paused = true)]
async fn shutdown_ends_agents_and_lets_waiters_go() {
    let (rig, puppet) = puppet_rig().await;
    let name = rig.begin("one").await;
    let (manager, session) = (rig.manager.clone(), name.clone());
    let wait = tokio::spawn(async move {
        let long = WaitOptions {
            max_wait_ms: Some(3_600_000),
            ..WaitOptions::default()
        };
        manager.wait(&session, long, &me()).await
    });
    sleep(Duration::from_millis(50)).await;
    let began = tokio::time::Instant::now();
    rig.shutdown().await;
    assert_eq!(puppet.running.load(Ordering::SeqCst), 0);
    assert_eq!(wait.await.unwrap().unwrap().state, SessionState::Working);
    assert!(began.elapsed() < Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn stopping_again_before_a_session_was_continued_does_not_lose_its_work() {
    let first = boot(&memory(), fake()).await;
    let name = first.begin("slow 600000").await;
    let (_dir, db) = first.killed();
    let puppet = Arc::new(Puppet::default());
    puppet.starting.send_replace(true);
    let second = boot(&db, Arc::new(PuppetDriver(puppet.clone()))).await;
    until("the start", || puppet.started() == 1).await;
    let (_dir, db) = second.killed();

    let third = started_again(&db, &fake()).await;
    assert!(third.prompts(&name)[1].contains("Carry on where you left off"));
}

#[tokio::test(start_paused = true)]
async fn work_that_cannot_go_on_right_now_is_not_forgotten() {
    let first = boot(&memory(), fake()).await;
    let name = first.begin("slow 600000").await;
    let (_dir, db) = first.killed();
    let puppet = Arc::new(Puppet::default());
    puppet.bad_starts.store(1, Ordering::SeqCst);
    let second = boot(&db, Arc::new(PuppetDriver(puppet.clone()))).await;
    second.when_recovered().await;
    assert_eq!(second.state(&name), SessionState::Parked);
    let notes = second.texts(&name, "note");
    assert_eq!(
        notes[1],
        "could not continue after the restart: Could not start the agent: no such program"
    );
    second.tell(&name, "go on").await;
    let told = puppet.prompts().pop().unwrap();
    assert!(told.starts_with("Switchboard restarted while") && told.ends_with("go on"));
}

#[tokio::test(start_paused = true)]
async fn a_message_to_a_session_being_continued_reaches_its_one_agent_once() {
    let first = boot(&memory(), fake()).await;
    let name = first.begin("slow 600000").await;
    let (_dir, db) = first.killed();
    let puppet = Arc::new(Puppet::default());
    puppet.starting.send_replace(true);
    let second = boot(&db, Arc::new(PuppetDriver(puppet.clone()))).await;
    let sent = second.tell(&name, "precious").await;
    assert_eq!(sent.delivery, Some(Delivery::Queued));
    puppet.starting.send_replace(false);
    second.when_recovered().await;
    puppet.end_turn("ok");
    let told = || puppet.prompts().join(" ");
    until("the message", || told().contains("precious")).await;
    assert_eq!(
        (puppet.started(), told().matches("precious").count()),
        (1, 1)
    );
}

#[tokio::test(start_paused = true)]
async fn a_session_closed_while_it_is_being_continued_stays_closed() {
    let first = boot(&memory(), fake()).await;
    let name = first.begin("slow 600000").await;
    let (_dir, db) = first.killed();
    let puppet = Arc::new(Puppet::default());
    puppet.starting.send_replace(true);
    let second = boot(&db, Arc::new(PuppetDriver(puppet.clone()))).await;
    until("the start", || puppet.started() == 1).await;
    second.stop(&name, StopMode::Close, &me()).await.unwrap();
    puppet.starting.send_replace(false);
    second.when_recovered().await;
    assert_eq!(second.state(&name), SessionState::Closed);
    assert_eq!(puppet.running.load(Ordering::SeqCst), 0);
    assert!(puppet.prompts().is_empty());
    assert_eq!(second.texts(&name, "note"), [CUT, "session closed"]);
}

fn note_process(rig: &Rig, agent: &crate::core::leftovers::AgentProcess) {
    rig.0.store.write(|rows| rows.note_process(agent)).unwrap();
}

#[tokio::test]
async fn an_agent_left_running_is_ended_before_its_session_goes_on() {
    let first = boot(&memory(), fake()).await;
    let name = first.begin("slow 600000").await;
    let agent = orphan().await;
    let left = launched(&name, agent.0[0], GONE);
    note_process(&first, &left);
    let (_dir, db) = first.killed();
    assert!(alive(left.pid));
    let second = started_again(&db, &fake()).await;
    assert!(!alive(left.pid));
    assert_eq!(second.prompts(&name).len(), 2);
    assert!(
        second
            .0
            .store
            .read(|rows| rows.processes())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn sessions_another_engine_still_attends_are_left_alone() {
    let first = boot(&memory(), fake()).await;
    let name = first.begin("slow 600000").await;
    let (_server, agent, server) = attended_agent().await;
    let theirs = launched(&name, agent.0[0], server);
    note_process(&first, &theirs);
    let (_dir, db) = first.killed();
    let second = started_again(&db, &fake()).await;
    assert_eq!(second.state(&name), SessionState::Working);
    assert_eq!(second.prompts(&name), ["slow 600000"]);
    assert!(alive(theirs.pid));
    assert_eq!(
        second.0.store.read(|rows| rows.processes()).unwrap(),
        [theirs]
    );
}

#[tokio::test(start_paused = true)]
async fn a_message_to_a_session_whose_turn_to_be_continued_has_not_come_waits_for_it() {
    let first = boot(&memory(), fake()).await;
    let mut names = [first.begin("slow 600000").await, String::new()];
    names[1] = first.begin("slow 600000").await;
    let (_dir, db) = first.killed();
    let puppet = Arc::new(Puppet::default());
    puppet.starting.send_replace(true);
    let second = boot(&db, Arc::new(PuppetDriver(puppet.clone()))).await;
    until("the first start", || puppet.started() == 1).await;
    for name in &names {
        let sent = timeout(Duration::from_secs(60), second.tell(name, "precious")).await;
        assert_eq!(sent.unwrap().delivery, Some(Delivery::Queued));
    }
    assert_eq!(puppet.started(), 1);
    let busy = second.refresh(&names[1], &me()).await;
    assert_eq!(code(busy), ErrorCode::Busy);
    puppet.starting.send_replace(false);
    second.when_recovered().await;
    assert_eq!(puppet.started(), 2);
    for told in puppet.prompts() {
        assert!(told.starts_with("Switchboard restarted") && told.ends_with("precious"));
    }
}
