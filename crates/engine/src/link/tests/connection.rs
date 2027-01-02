//! What happens to a pair afterwards: drops, restarts, silence, a changed key, a goodbye.

use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

use super::support::*;
use crate::api::*;
use crate::link::Links;
use crate::link::client::{Call, CallError, Trouble};
use crate::link::keys::Identity;

fn start(agent: &str, prompt: &str) -> StartInput {
    StartInput {
        prompt: prompt.into(),
        agent: Some(agent.into()),
        ..StartInput::default()
    }
}

async fn with_proxy() -> (Node, Node, Proxy) {
    let main = Node::new("home");
    let mut mini = Node::new("mini");
    let proxy = Proxy::new().await;
    pair(&main, &mut mini, Some(&proxy)).await;
    (main, mini, proxy)
}

/// Starts a session and a `wait` on it that has nothing to come back for.
async fn hanging(main: &Node) -> tokio::task::JoinHandle<Result<crate::types::WaitResult>> {
    let me = Caller::owner();
    let view = main.fleet().start(start("mini/claude", "hang"), &me).await;
    let (fleet, session) = (main.fleet(), view.unwrap().session);
    let options = WaitOptions {
        cursor: None,
        max_wait_ms: Some(60_000),
    };
    let waiting = tokio::spawn(async move { fleet.wait(&session, options, &me).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waiting.is_finished());
    waiting
}

#[tokio::test]
async fn leaving_ends_everything_at_once() {
    let (main, mini) = two().await;
    let waiting = hanging(&main).await;
    let address = main.machine("mini").address.unwrap();
    let began = Instant::now();
    mini.linked.leave().await.unwrap();
    assert!(waiting.await.unwrap().is_err());
    main.away("mini").await;
    assert!(began.elapsed() < Duration::from_secs(5));
    let before = mini.core.names();
    let started = main
        .fleet()
        .start(start("mini/claude", "count"), &Caller::owner())
        .await;
    assert_eq!(started.unwrap_err().code, ErrorCode::Unreachable);
    assert_eq!(mini.core.names(), before);
    assert_eq!(mini.linked.upstream(), Default::default());
    eventually("it stops listening", || {
        std::net::TcpStream::connect(&address).is_err()
    })
    .await;
    assert!(mini.linked.leave().await.is_err());
}

#[tokio::test]
async fn an_old_yes_is_worth_nothing_after_leaving() {
    let main = Node::new("home");
    let mut mini = Node::new("mini");
    let (address, code) = mini.invite().await;
    let id = waiting(
        main.linked
            .add(typed(&address.to_string(), &code))
            .await
            .unwrap(),
    );
    let request = mini.linked.upstream().request.unwrap();
    mini.linked.answer(&request.id, true).await.unwrap();
    main.connected("mini").await;
    mini.linked.leave().await.unwrap();
    let (address, _) = mini.invite().await;
    let old = client(&main.key(), address, None);
    let asked = old
        .call::<serde_json::Value>(Call::get(&format!("pair/{id}")))
        .await;
    assert!(
        matches!(asked, Err(CallError::Trouble(Trouble::NotPaired))),
        "{asked:?}"
    );
}

#[tokio::test]
async fn a_machine_that_left_is_not_taken_for_the_old_one_when_it_listens_again() {
    let (main, mut mini) = two().await;
    mini.settle_on_port(&main).await;
    let mut attic = Node::new("attic");
    mini.linked.leave().await.unwrap();
    mini.invite().await;
    let reason = |text: &'static str| {
        let reason = main.machine("mini").reason;
        reason.is_some_and(|r| r.contains(text))
    };
    eventually("it has a new key", || reason("key has changed")).await;

    // With a machine below it keeps its key, and says no itself.
    main.linked.remove("mini").await.unwrap();
    pair(&main, &mut mini, None).await;
    pair(&mini, &mut attic, None).await;
    mini.linked.leave().await.unwrap();
    mini.invite().await;
    eventually("it says no", || reason("no longer lets")).await;
}

#[tokio::test]
async fn a_copied_key_ends_with_the_last_machine_that_knows_it() {
    let (main, mini) = two().await;
    let mut attic = Node::new("attic");
    let mut shed = Node::new("shed");
    pair(&mini, &mut attic, None).await;
    pair(&mini, &mut shed, None).await;
    let file = mini.dir.path().join("link/key.pem");
    mini.linked.remove("shed").await.unwrap();
    assert!(file.exists(), "its main one and attic know it");
    mini.linked.leave().await.unwrap();
    assert!(file.exists(), "attic knows it");
    mini.linked.remove("attic").await.unwrap();
    assert!(!file.exists());
    drop(main);
}

#[tokio::test]
async fn a_copied_key_ends_after_the_pairing_that_was_open_when_it_could_have() {
    let (main, mut mini) = two().await;
    let mut attic = Node::new("attic");
    pair(&mini, &mut attic, None).await;
    mini.linked.leave().await.unwrap();
    let old = mini.key().hash();

    let (address, _) = mini.invite().await;
    mini.linked.remove("attic").await.unwrap();
    assert_eq!(mini.key().hash(), old, "the code is about this key");
    let seen = client(&Identity::generate().unwrap(), address, None);
    assert_eq!(seen.key().await.unwrap(), old);
    mini.linked.uninvite().await.unwrap();
    let file = mini.dir.path().join("link/key.pem");
    eventually("the old key is gone", || !file.exists()).await;
    drop(main);
}

#[tokio::test]
async fn adding_a_machine_keeps_the_key_until_it_is_settled() {
    let (main, mini) = two().await;
    let mut attic = Node::new("attic");
    let old = main.key().hash();
    let (address, code) = attic.invite().await;
    waiting(
        main.linked
            .add(typed(&address.to_string(), &code))
            .await
            .unwrap(),
    );
    main.linked.remove("mini").await.unwrap();
    assert_eq!(main.key().hash(), old);
    let request = attic.linked.upstream().request.unwrap();
    attic.linked.answer(&request.id, true).await.unwrap();
    main.connected("attic").await;
    assert_eq!(main.key().hash(), old);
    main.linked.remove("attic").await.unwrap();
    let file = main.dir.path().join("link/key.pem");
    eventually("the old key is gone", || !file.exists()).await;
    drop(mini);
}

#[tokio::test]
async fn leaving_makes_a_new_key_unless_machines_know_the_old_one() {
    let (main, mut mini) = two().await;
    let key = |node: &Node| node.key().hash();
    let old = key(&mini);
    mini.linked.leave().await.unwrap();
    assert!(!mini.dir.path().join("link/key.pem").exists());
    // At once, so that it has to stop showing the old one.
    let (address, _) = mini.invite().await;
    assert_ne!(key(&mini), old);
    let seen = client(&Identity::generate().unwrap(), address, None);
    assert_eq!(seen.key().await.unwrap(), key(&mini));
    pair(&Node::new("office"), &mut mini, None).await;

    let mut attic = Node::new("attic");
    pair(&mini, &mut attic, None).await;
    let old = key(&mini);
    mini.linked.leave().await.unwrap();
    assert_eq!(key(&mini), old, "attic would not know it any more");
    mini.connected("attic").await;
    drop(main);
}

#[tokio::test]
async fn one_failed_call_does_not_end_the_connection() {
    let mut times = quick();
    times.remote.settle = Duration::from_millis(500);
    let main = Node::with("home", times);
    let mut mini = Node::new("mini");
    let proxy = Proxy::new().await;
    pair(&main, &mut mini, Some(&proxy)).await;
    let connected = || mini.linked.upstream().upstream.unwrap().connected;
    eventually("it is connected", connected).await;
    // Whatever pairing still wanted to read is read.
    tokio::time::sleep(Duration::from_millis(700)).await;

    proxy.set(Wire::Closed);
    let me = Caller::owner();
    let started = main.fleet().start(start("mini/claude", "count"), &me).await;
    assert_eq!(started.unwrap_err().code, ErrorCode::Unreachable);
    proxy.set(Wire::Open);
    for _ in 0..100 {
        assert!(connected() && main.machine("mini").reachable);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn removing_ends_everything_at_once_on_both_sides() {
    let (main, mini) = two().await;
    let waiting = hanging(&main).await;
    let cache = main.dir.path().join("link/cache/mini.json");
    assert!(cache.exists());
    main.linked.remove("mini").await.unwrap();
    let error = waiting.await.unwrap().unwrap_err();
    assert!(error.message.contains("no longer controlled"), "{error}");
    assert!(main.linked.machines().is_empty());
    assert_eq!(main.fleet().agents(&Caller::owner()).len(), 1);
    assert!(main.fleet().list(None, &Caller::owner()).is_empty());
    assert!(!cache.exists());
    assert_eq!(mini.linked.upstream(), Default::default());
    assert!(main.linked.remove("mini").await.is_err());
}

#[tokio::test]
async fn either_side_can_go_while_the_other_is_away() {
    let (mut main, mini, proxy) = with_proxy().await;
    proxy.set(Wire::Cut);
    main.away("mini").await;
    main.linked.remove("mini").await.unwrap();
    assert!(main.linked.machines().is_empty());
    main.stop().await;
    main.start();
    assert!(main.linked.machines().is_empty(), "also after a restart");
    mini.linked.leave().await.unwrap();
    assert_eq!(mini.linked.upstream(), Default::default());
}

#[tokio::test]
async fn nothing_is_lost_while_the_connection_is_down() {
    let (main, mini, proxy) = with_proxy().await;
    let me = Caller::owner();
    let view = main.fleet().start(start("mini/claude", "count"), &me).await;
    let session = view.unwrap().session;
    eventually("the first turn is told", || main.notes().len() == 1).await;
    let mut changes = main.fleet().changes();
    for round in 0..3 {
        proxy.set(Wire::Cut);
        main.away("mini").await;
        let list = main.fleet().list(None, &me);
        assert_eq!(list[0].view.unreachable, Some(true));
        for i in 0..4 {
            mini.core.announce(
                &session,
                Some((AttentionKind::Done, &format!("{round}.{i}"))),
            );
        }
        proxy.set(Wire::Open);
        main.connected("mini").await;
    }
    let expected: Vec<String> = (0..12).map(|n| format!("{}.{}", n / 4, n % 4)).collect();
    eventually("all are told", || main.notes().len() >= 13).await;
    let told: Vec<String> = main.notes().into_iter().skip(1).map(|(_, t)| t).collect();
    assert_eq!(told, expected, "in order and once");
    let mut passed_on = Vec::new();
    while let Ok(change) = changes.try_recv() {
        passed_on.extend(change.attention.map(|a| a.text));
    }
    assert_eq!(passed_on, expected);
}

#[tokio::test]
async fn the_main_one_restarts() {
    let (mut main, mut mini) = two().await;
    let me = Caller::owner();
    let view = main.fleet().start(start("mini/claude", "count"), &me).await;
    let session = view.unwrap().session;
    eventually("the first turn is told", || main.notes().len() == 1).await;
    main.stop().await;
    mini.core
        .announce(&session, Some((AttentionKind::Done, "meanwhile")));
    main.start();
    main.connected("mini").await;
    eventually("what happened meanwhile is told", || {
        main.notes().len() == 2
    })
    .await;
    assert_eq!(main.notes()[1], (session.clone(), "meanwhile".into()));

    mini.stop().await;
    main.away("mini").await;
    main.stop().await;
    main.start();
    let agents = main.fleet().agents(&me);
    let known = agents.iter().find(|a| a.id == "mini/claude").unwrap();
    assert_eq!(known.unreachable, Some(true));
    let list = main.fleet().list(None, &me);
    assert_eq!(list[0].view.session, session, "still by its plain name");
    assert_eq!(list[0].view.unreachable, Some(true));
    let error = main.fleet().stop(&session, StopMode::Close, &me).await;
    let error = error.unwrap_err();
    assert_eq!(error.code, ErrorCode::Unreachable);
    assert!(error.message.contains("mini is not answering"), "{error}");
    mini.start();
    main.connected("mini").await;
}

#[tokio::test]
async fn a_main_one_that_has_settled_knows_who_is_there() {
    let (mut main, _mini) = two().await;
    main.stop().await;
    main.start();
    main.linked.settled().await;
    let agents = main.fleet().agents(&Caller::owner());
    let there = agents.iter().find(|a| a.id == "mini/claude").unwrap();
    assert_eq!(there.unreachable, None);
}

#[tokio::test]
async fn the_machine_restarts() {
    let (main, mut mini) = two().await;
    let me = Caller::owner();
    let first = main.fleet().start(start("mini/claude", "count"), &me).await;
    let first = first.unwrap().session;
    mini.stop().await;
    main.away("mini").await;
    mini.core
        .start(start("claude", "count"), &me)
        .await
        .unwrap();
    mini.start();
    main.connected("mini").await;
    assert_eq!(main.fleet().list(None, &me).len(), 2);
    let sent = main
        .fleet()
        .send(&first, "again", SendOptions::default(), &me)
        .await;
    assert_eq!(sent.unwrap().view.session, first);
    eventually("events flow again", || {
        main.notes()
            .contains(&(first.clone(), "again: turn 2".into()))
    })
    .await;
}

#[tokio::test]
async fn a_changed_key_is_refused_and_said() {
    let (main, mut mini) = two().await;
    mini.stop().await;
    let old = mini.key().hash();
    std::fs::remove_file(mini.dir.path().join("link/key.pem")).unwrap();
    assert_ne!(mini.key().hash(), old);
    mini.start();
    eventually("the reason is known", || {
        let reason = main.machine("mini").reason;
        reason.is_some_and(|r| r.contains("key has changed"))
    })
    .await;
    let started = main
        .fleet()
        .start(start("mini/claude", "count"), &Caller::owner())
        .await;
    let error = started.unwrap_err();
    assert!(error.message.contains("key has changed"), "{error}");
    assert!(mini.core.names().is_empty());
}

#[tokio::test]
async fn a_silent_machine_holds_up_nobody_else() {
    let (main, _mini, proxy) = with_proxy().await;
    let mut attic = Node::new("attic");
    pair(&main, &mut attic, None).await;
    let me = Caller::owner();
    let fleet = main.fleet();
    fleet
        .start(start("mini/claude", "count"), &me)
        .await
        .unwrap();
    proxy.set(Wire::Silent);

    let stuck = {
        let (fleet, me) = (fleet.clone(), me.clone());
        tokio::spawn(async move { fleet.start(start("mini/claude", "count"), &me).await })
    };
    let began = Instant::now();
    for _ in 0..5 {
        let view = fleet.start(start("attic/claude", "count"), &me).await;
        let session = view.unwrap().session;
        fleet
            .wait(&session, WaitOptions::default(), &me)
            .await
            .unwrap();
    }
    fleet.list(None, &me);
    fleet.snapshot(&me);
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "{:?}",
        began.elapsed()
    );
    let found = fleet.history(Default::default(), &me).await.unwrap();
    assert_eq!(found.unreachable, Some(vec!["mini".into()]));
    main.away("mini").await;
    assert_eq!(
        stuck.await.unwrap().unwrap_err().code,
        ErrorCode::Unreachable
    );
    assert!(main.machine("attic").reachable);
    proxy.set(Wire::Open);
    main.connected("mini").await;
}

#[tokio::test]
async fn a_main_one_that_stops_reading_is_dropped() {
    let (_main, mini, proxy) = with_proxy().await;
    let connected = || mini.linked.upstream().upstream.unwrap().connected;
    eventually("it is connected", connected).await;
    proxy.set(Wire::Silent);
    let long = "x".repeat(4_000);
    eventually("it is dropped", || {
        for _ in 0..50 {
            mini.core
                .announce("otter", Some((AttentionKind::Done, &long)));
        }
        !connected()
    })
    .await;
}

#[tokio::test]
async fn a_crowd_of_strangers_does_not_lock_the_main_one_out() {
    let (main, _mini) = two().await;
    let address = main.machine("mini").address.unwrap();
    let mut crowd = Vec::new();
    for _ in 0..120 {
        crowd.push(TcpStream::connect(&address).await.unwrap());
    }
    let me = Caller::owner();
    let view = main.fleet().start(start("mini/claude", "count"), &me).await;
    assert!(view.is_ok(), "{view:?}");
    let mut closed = 0;
    for socket in &mut crowd {
        let mut byte = [0];
        let read = tokio::time::timeout(Duration::from_millis(20), socket.read(&mut byte)).await;
        closed += usize::from(matches!(read, Ok(Ok(0) | Err(_))));
    }
    assert!(closed >= 56, "only some may stay: {closed} were closed");
}

#[tokio::test]
async fn strangers_are_cut_off_soon() {
    let mut times = quick();
    times.limits.handshake = Duration::from_millis(100);
    times.limits.headers = Duration::from_millis(100);
    let mut mini = Node::with("mini", times);
    let (address, _) = mini.invite().await;

    let mut silent = TcpStream::connect(address).await.unwrap();
    let read = tokio::time::timeout(Duration::from_secs(10), silent.read(&mut [0])).await;
    assert!(matches!(read, Ok(Ok(0) | Err(_))));

    let huge = serde_json::json!({"nonce": "x".repeat(100_000), "proof": ""});
    let stranger = client(&Identity::generate().unwrap(), address, None);
    let answer = stranger
        .call::<serde_json::Value>(Call::post("pair", &huge).unwrap())
        .await;
    assert!(
        !matches!(answer, Ok(_) | Err(CallError::Trouble(Trouble::Slow))),
        "{answer:?}"
    );
    assert!(mini.linked.upstream().invitation.is_some(), "not a try");
}

#[tokio::test]
async fn what_is_too_large_is_said_before_it_is_sent() {
    let (main, mini) = two().await;
    let mut input = start("mini/claude", "count");
    input.attachments.push(crate::types::AttachmentInput {
        data: Some("A".repeat(13 * 1024 * 1024)),
        name: Some("big.bin".into()),
        ..Default::default()
    });
    let me = Caller::owner();
    let error = main.fleet().start(input.clone(), &me).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::BadInput);
    assert!(error.message.contains("12 MB"), "{error}");
    input.attachments[0].data = Some("A".repeat(8 * 1024 * 1024));
    main.fleet().start(input, &me).await.unwrap();
    let seen = mini.core.seen.lock().unwrap();
    assert_eq!(seen[0].attachments[0].name.as_deref(), Some("big.bin"));
}
