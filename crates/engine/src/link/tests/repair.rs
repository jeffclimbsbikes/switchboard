//! Pairing that is cut short, and links that have to be put right afterwards.

use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::net::TcpListener;

use super::support::*;
use crate::api::{Caller, Core, Error, ErrorCode, StartInput};
use crate::link::client::{Call, CallError, Trouble};
use crate::link::wire::PairState;
use crate::link::{Add, Added, Links};
use crate::types::SessionState;

fn start(agent: &str, prompt: &str) -> StartInput {
    StartInput {
        prompt: prompt.into(),
        agent: Some(agent.into()),
        ..StartInput::default()
    }
}

async fn add(main: &Node, address: impl ToString, code: &str) -> Result<Added, Error> {
    main.linked.add(typed(&address.to_string(), code)).await
}

/// For a machine that is known here.
async fn add_again(main: &Node, address: impl ToString) -> Result<Added, Error> {
    let asked = Add {
        address: address.to_string(),
        ..Add::default()
    };
    main.linked.add(asked).await
}

async fn say(machine: &Node, allow: bool) {
    let request = machine.linked.upstream().request.unwrap();
    machine.linked.answer(&request.id, allow).await.unwrap();
}

/// How it ends, however long it waits.
async fn outcome(main: &Node, id: &str) -> Added {
    loop {
        match main.linked.added(id).await.unwrap() {
            Added::WaitingForApproval { .. } => {}
            done => return done,
        }
    }
}

fn refusal(added: Added) -> String {
    match added {
        Added::Refused { reason } => reason,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_connection_cut_while_waiting_for_the_yes_changes_nothing() {
    let (main, proxy) = (Node::new("home"), Proxy::new().await);
    let mut mini = Node::new("mini");
    let (address, code) = mini.invite().await;
    proxy.to(address);
    let id = waiting(add(&main, proxy.address, &code).await.unwrap());
    // In the middle of a question, which is then not known to have arrived.
    tokio::time::sleep(Duration::from_millis(100)).await;
    proxy.set(Wire::Cut);
    let Added::WaitingForApproval { reason, .. } = main.linked.added(&id).await.unwrap() else {
        panic!("it gave up");
    };
    assert!(reason.unwrap().contains("does not answer at the moment"));
    say(&mini, true).await;
    proxy.set(Wire::Open);
    assert!(matches!(outcome(&main, &id).await, Added::Connected { .. }));
    main.connected("mini").await;
    eventually("both know", || {
        let upstream = mini.linked.upstream().upstream.unwrap();
        upstream.connected && upstream.reason.is_none()
    })
    .await;
}

#[tokio::test]
async fn a_machine_restarted_before_the_yes_leaves_both_clean() {
    let main = Node::new("home");
    let mut mini = Node::new("mini");
    let (address, code) = mini.invite().await;
    let id = waiting(add(&main, address, &code).await.unwrap());
    mini.stop().await;
    mini.start();
    assert_eq!(mini.linked.upstream(), Default::default());
    // With a new code it listens again, and says that it knows nothing of the first request.
    let (address, code) = mini.invite().await;
    let reason = refusal(outcome(&main, &id).await);
    assert!(reason.contains("switchboard control open"), "{reason}");
    assert!(main.linked.machines().is_empty());
    let id = waiting(add(&main, address, &code).await.unwrap());
    say(&mini, true).await;
    assert!(matches!(outcome(&main, &id).await, Added::Connected { .. }));
}

#[tokio::test]
async fn a_main_one_restarted_before_the_yes_can_try_again_at_once() {
    let mut main = Node::new("home");
    let mut mini = Node::new("mini");
    let (address, code) = mini.invite().await;
    waiting(add(&main, address, &code).await.unwrap());
    main.stop().await;
    main.start();
    say(&mini, true).await;
    let half = mini.linked.upstream().upstream.unwrap();
    assert!(!half.connected);
    assert!(half.reason.unwrap().contains("has not connected since"));
    assert!(main.linked.machines().is_empty());
    pair(&main, &mut mini, None).await;
    assert!(mini.linked.upstream().upstream.unwrap().reason.is_none());
    let error = mini.linked.invite().await.unwrap_err();
    assert!(
        error.message.contains("switchboard control leave"),
        "{error}"
    );
}

#[tokio::test]
async fn a_yes_that_nothing_came_of_is_undone_also_after_a_restart() {
    for restart in [false, true] {
        let main = Node::new("home");
        let mut times = quick();
        times.pairing.answer = Duration::from_millis(600);
        let mut mini = Node::with("mini", times);
        let (address, code) = mini.invite().await;
        waiting(add(&main, address, &code).await.unwrap());
        main.stop().await;
        say(&mini, true).await;
        if restart {
            mini.stop().await;
            mini.start();
            assert!(mini.linked.upstream().upstream.is_some(), "not at once");
        }
        eventually("it is clean", || {
            mini.linked.upstream() == Default::default()
        })
        .await;
    }
}

#[tokio::test]
async fn a_yes_that_was_used_stays_however_long_the_main_one_is_away() {
    let main = Node::new("home");
    let mut times = quick();
    times.pairing.answer = Duration::from_millis(300);
    let mut mini = Node::with("mini", times);
    pair(&main, &mut mini, None).await;
    main.stop().await;
    mini.stop().await;
    mini.start();
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(mini.linked.upstream().upstream.is_some());
}

#[tokio::test]
async fn a_main_one_forgets_a_machine_that_undid_its_yes() {
    for keeps_its_key in [false, true] {
        let mut main = Node::new("home");
        let mut mini = Node::new("mini");
        let mut attic = Node::new("attic");
        if keeps_its_key {
            pair(&mini, &mut attic, None).await;
        }
        pair(&main, &mut mini, None).await;
        mini.settle_on_port(&main).await;
        main.stop().await;
        main.unconfirm();
        mini.linked.leave().await.unwrap();
        mini.invite().await;
        main.start();
        eventually("it is off the list", || main.linked.machines().is_empty()).await;
        pair(&main, &mut mini, None).await;
    }
}

#[tokio::test]
async fn a_known_machine_moves_to_a_new_address_without_a_code() {
    let mut main = Node::new("home");
    let (old, new) = (Proxy::new().await, Proxy::new().await);
    let mut mini = Node::new("mini");
    pair(&main, &mut mini, Some(&old)).await;
    new.to(mini.address());
    old.set(Wire::Cut);
    main.away("mini").await;

    let moved = add_again(&main, new.address).await.unwrap();
    let Added::Connected { machine, known } = moved else {
        panic!("{moved:?}");
    };
    assert!(known && machine.reachable, "{machine:?}");
    assert_eq!(machine.address, Some(new.address.to_string()));
    assert_eq!(main.linked.machines().len(), 1);
    main.stop().await;
    main.start();
    main.connected("mini").await;
    // Also while it still answers at the old one.
    old.set(Wire::Open);
    add_again(&main, old.address).await.unwrap();
    new.set(Wire::Cut);
    main.connected("mini").await;
}

#[tokio::test]
async fn adding_a_machine_that_is_back_at_its_address_does_not_wait_for_the_next_attempt() {
    let mut times = quick();
    let main = {
        times.remote.pause_min = Duration::from_secs(30);
        times.remote.pause_max = Duration::from_secs(30);
        Node::with("home", times)
    };
    let proxy = Proxy::new().await;
    let mut mini = Node::new("mini");
    pair(&main, &mut mini, Some(&proxy)).await;
    proxy.set(Wire::Cut);
    main.away("mini").await;
    proxy.set(Wire::Open);
    let added = add_again(&main, proxy.address).await.unwrap();
    let Added::Connected { machine, known } = added else {
        panic!("{added:?}");
    };
    assert!(known && machine.reachable, "{machine:?}");
}

#[tokio::test]
async fn another_machine_at_the_new_address_changes_nothing_and_needs_a_code() {
    let (main, _mini) = two().await;
    let mut attic = Node::new("attic");
    let (address, _) = attic.invite().await;
    let before = main.machine("mini").address;
    assert_eq!(
        add_again(&main, address).await.unwrap(),
        Added::CodeNeeded,
        "its key is not known here"
    );
    assert_eq!(main.machine("mini").address, before);
    assert!(attic.linked.upstream().request.is_none());
}

#[tokio::test]
async fn an_address_that_changes_hands_between_two_looks_is_not_taken_over() {
    let (main, mini) = two().await;
    let mut attic = Node::new("attic");
    pair(&main, &mut attic, None).await;
    let before = main.machine("mini").address;
    let proxy = Proxy::new().await;
    proxy.to(mini.address());
    proxy.then(attic.address());
    add_again(&main, proxy.address).await.unwrap_err();
    assert_eq!(main.machine("mini").address, before);
}

#[tokio::test]
async fn a_known_machine_that_let_go_needs_a_new_code_and_keeps_one_entry() {
    let (main, mut mini) = two().await;
    let mut attic = Node::new("attic");
    // So that it keeps its key.
    pair(&mini, &mut attic, None).await;
    mini.linked.leave().await.unwrap();
    let (address, code) = mini.invite().await;
    assert_eq!(add_again(&main, address).await.unwrap(), Added::CodeNeeded);
    let id = waiting(add(&main, address, &code).await.unwrap());
    say(&mini, true).await;
    assert!(matches!(outcome(&main, &id).await, Added::Connected { .. }));
    main.connected("mini").await;
    assert_eq!(main.linked.machines().len(), 1);
}

#[tokio::test]
async fn a_machine_set_up_again_replaces_its_old_entry_only_after_both_said_so() {
    let (main, mini) = two().await;
    mini.stop().await;
    main.away("mini").await;
    let mut again = Node::new("mini");
    let (address, code) = again.invite().await;

    let error = add(&main, address, &code).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::NameTaken);
    assert!(error.message.contains("--replace"), "{error}");
    assert!(again.linked.upstream().request.is_none());
    let replace = |code: &str| Add {
        replace: true,
        ..typed(&address.to_string(), code)
    };
    // The same code: it was not spent.
    let id = waiting(main.linked.add(replace(&code)).await.unwrap());
    say(&again, false).await;
    refusal(outcome(&main, &id).await);
    assert_eq!(main.linked.machines().len(), 1, "the old one is still here");

    let (address, code) = again.invite().await;
    let asked = Add {
        address: address.to_string(),
        ..replace(&code)
    };
    let id = waiting(main.linked.add(asked).await.unwrap());
    say(&again, true).await;
    assert!(matches!(outcome(&main, &id).await, Added::Connected { .. }));
    main.connected("mini").await;
    assert_eq!(main.linked.machines().len(), 1);
}

#[tokio::test]
async fn an_old_entry_that_answers_again_is_not_replaced() {
    let (main, mut mini) = two().await;
    mini.stop().await;
    main.away("mini").await;
    let mut twin = Node::new("mini");
    let (address, code) = twin.invite().await;
    let asked = Add {
        replace: true,
        ..typed(&address.to_string(), &code)
    };
    let id = waiting(main.linked.add(asked).await.unwrap());
    mini.start();
    eventually("it listens", || mini.linked.upstream().problem.is_none()).await;
    main.connected("mini").await;
    say(&twin, true).await;
    let reason = refusal(outcome(&main, &id).await);
    assert!(reason.contains("answers again"), "{reason}");
    eventually("the other one is let go", || {
        twin.linked.upstream().upstream.is_none()
    })
    .await;
    assert!(main.machine("mini").reachable);
}

#[tokio::test]
async fn a_second_person_gets_a_port_of_their_own_and_keeps_it() {
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let taken = first.local_addr().unwrap().port();
    let main = Node::new("home");
    let mut sam = Node::new("sam");
    sam.stop().await;
    sam.home.port = taken;
    sam.home.port_given = false;
    sam.start();
    let (address, code) = sam.invite().await;
    assert_ne!(address.port(), taken);
    sam.home.port = taken;
    let id = waiting(add(&main, address, &code).await.unwrap());
    say(&sam, true).await;
    assert!(matches!(outcome(&main, &id).await, Added::Connected { .. }));
    sam.stop().await;
    // Also when the first one has gone.
    drop(first);
    sam.start();
    main.away("sam").await;
    main.connected("sam").await;
}

#[tokio::test]
async fn a_port_in_the_config_is_not_exchanged_for_another() {
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = other.local_addr().unwrap().port();
    let mut mini = Node::new("mini");
    mini.stop().await;
    mini.home.port = port;
    mini.start();
    let error = mini.linked.invite().await.unwrap_err().message;
    assert!(
        error.contains(&port.to_string()) && error.contains("[link]"),
        "{error}"
    );
    assert!(mini.linked.upstream().invitation.is_none());
}

#[tokio::test]
async fn a_controlled_machine_that_cannot_listen_says_why_until_it_can() {
    let (_main, mut mini) = two().await;
    mini.stop().await;
    let other = TcpListener::bind(mini.address()).await.unwrap();
    mini.start();
    eventually("it says why", || {
        let problem = mini.linked.upstream().problem;
        problem.is_some_and(|p| p.contains("another program") && p.contains("switchboard add"))
    })
    .await;
    drop(other);
    eventually("it listens", || {
        mini.linked.upstream().problem.is_none() && mini.linked.upstream().upstream.is_some()
    })
    .await;
}

#[tokio::test]
async fn a_link_key_that_cannot_be_used_stops_only_the_links() {
    let (main, mut mini) = two().await;
    let mut attic = Node::new("attic");
    pair(&mini, &mut attic, None).await;
    let key = mini.dir.path().join("link/key.pem");
    let good = std::fs::read(&key).unwrap();
    mini.stop().await;
    main.away("mini").await;
    let mode = |mode| std::fs::set_permissions(&key, PermissionsExt::from_mode(mode)).unwrap();

    for broken in ["open to others", "empty", "gone"] {
        match broken {
            "open to others" => mode(0o644),
            "empty" => std::fs::write(&key, "").unwrap(),
            _ => std::fs::remove_file(&key).unwrap(),
        }
        mini.start();
        let me = Caller::owner();
        let started = mini.fleet().start(start("claude", "count"), &me).await;
        assert!(started.is_ok(), "{broken}: its own sessions work");
        eventually("it says why", || mini.linked.upstream().problem.is_some()).await;
        let problem = mini.linked.upstream().problem.unwrap();
        assert!(problem.contains("key.pem"), "{broken}: {problem}");
        assert!(problem.contains("control leave"), "{broken}: {problem}");
        eventually("so does the machine below", || {
            let reason = mini.machine("attic").reason.unwrap();
            reason.contains("own link key")
        })
        .await;
        assert!(!main.machine("mini").reachable);
        assert_eq!(std::fs::exists(&key).unwrap(), broken != "gone");
        // Put right, it goes on without a restart.
        std::fs::write(&key, &good).unwrap();
        mode(0o600);
        main.connected("mini").await;
        mini.connected("attic").await;
        mini.stop().await;
        main.away("mini").await;
    }
}

#[tokio::test]
async fn what_has_not_changed_is_not_sent_again_at_any_depth() {
    let mut times = quick();
    times.remote.refresh = Duration::from_millis(100);
    let (top, mut mini) = (Node::with("home", times.clone()), Node::with("mini", times));
    let mut attic = Node::new("attic");
    let rows = (0..100).map(|n| {
        let mut row = row(&format!("s{n}"), SessionState::Idle, None);
        row.last_activity = Some("x".repeat(1_900));
        row
    });
    *attic.core.extra_rows.lock().unwrap() = rows.collect();
    pair(&mini, &mut attic, None).await;
    let proxy = Proxy::new().await;
    pair(&top, &mut mini, Some(&proxy)).await;
    let title = || {
        let all = top.fleet().dashboard_sessions();
        let one = all.into_iter().find(|s| s.name == "mini/attic/s7");
        one.map(|s| s.title).unwrap_or_default()
    };
    eventually("the top knows all", || title() == "title of s7").await;
    for round in ["once", "twice", "title of s7"] {
        // Nothing tells of this one, so only reading again finds it.
        attic.core.extra_rows.lock().unwrap()[7].title = round.into();
        eventually("the top hears of it", || title() == round).await;
    }
    // What connecting set off comes in batches, each followed by the list, and on a busy computer takes a while.
    let mut idle = 0;
    for _ in 0..10 {
        let before = proxy.carried.load(Ordering::Relaxed);
        tokio::time::sleep(Duration::from_secs(1)).await;
        idle = proxy.carried.load(Ordering::Relaxed) - before;
        if idle < 190_000 {
            break;
        }
    }
    assert!(idle > 0, "it goes on asking");
    assert!(idle < 190_000, "{idle} bytes, as much as the whole list");
}

#[tokio::test]
async fn an_unchanged_list_is_answered_with_nothing() {
    let (main, mut mini) = two().await;
    mini.settle_on_port(&main).await;
    use crate::link::client::Fresh;
    let asking = client(&main.key(), mini.address(), None);
    type Rows = Vec<serde_json::Value>;
    for list in ["agents", "workspaces", "sessions", "accounts", "machines"] {
        let Fresh::New(_, tag) = asking.fresh::<Rows>(Call::get(list)).await.unwrap() else {
            panic!("{list}");
        };
        let call = || Call::get(list).known(tag.as_deref());
        let again = asking.fresh::<Rows>(call()).await.unwrap();
        assert!(matches!(again, Fresh::Same), "{list}");
        let other = Call::get(list).known(Some("another"));
        let other = asking.fresh::<Rows>(other).await.unwrap();
        assert!(matches!(other, Fresh::New(..)), "{list}");
    }
    let Fresh::New(_, tag) = asking.fresh::<Rows>(Call::get("sessions")).await.unwrap() else {
        panic!();
    };
    let me = Caller::owner();
    main.fleet()
        .start(start("mini/claude", "count"), &me)
        .await
        .unwrap();
    let call = Call::get("sessions").known(tag.as_deref());
    let changed = asking.fresh::<Rows>(call).await.unwrap();
    assert!(matches!(changed, Fresh::New(rows, _) if rows.len() == 1));
}

#[tokio::test]
async fn a_stranger_cannot_end_a_request_or_free_a_code() {
    let main = Node::new("home");
    let mut mini = Node::new("mini");
    let (address, code) = mini.invite().await;
    let id = waiting(add(&main, address, &code).await.unwrap());
    let path = format!("pair/{id}");
    for who in [main.key(), mini.key()] {
        let asking = client(&who, address, None);
        let ended = asking.call::<PairState>(Call::delete(&path)).await;
        assert!(matches!(ended, Err(CallError::Trouble(Trouble::NotPaired))));
    }
    assert!(mini.linked.upstream().request.is_some());
}
