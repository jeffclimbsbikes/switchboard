//! Switchboards in a row: the one above uses everything the one below it can use, to any depth.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::support::*;
use crate::api::*;
use crate::link::client::{Call, CallError, Trouble};
use crate::link::keys::Identity;
use crate::link::pair::{Code, Transcript, encode, random};
use crate::link::wire::{PairAnswer, PairState};
use crate::link::{Links, Machine, Times};
use crate::types::*;

const STUDIO: &str = "homeserver/workstation/studio";

fn me() -> Caller {
    Caller::owner()
}

fn start(agent: &str, prompt: &str) -> StartInput {
    StartInput {
        prompt: prompt.into(),
        agent: Some(agent.into()),
        ..StartInput::default()
    }
}

fn named(name: &str, prompt: &str) -> StartInput {
    StartInput {
        name: Some(name.into()),
        ..start("claude", prompt)
    }
}

fn sends() -> SendOptions {
    SendOptions::default()
}

fn agents(node: &Node) -> Vec<String> {
    let agents = node.fleet().agents(&me());
    agents.into_iter().map(|a| a.id).collect()
}

fn listed(node: &Node) -> Vec<String> {
    let list = node.fleet().list(None, &me());
    let mut names: Vec<String> = list.into_iter().map(|s| s.view.session).collect();
    names.sort();
    names
}

fn turns(node: &Node, name: &str) -> u64 {
    node.core.sessions.lock().unwrap()[name].turns
}

async fn knows(node: &Node, agent: &str) {
    let what = format!("{} knows {agent}", node.name);
    eventually(&what, || agents(node).iter().any(|a| a == agent)).await;
}

async fn forgets(node: &Node, agent: &str) {
    let what = format!("{} forgets {agent}", node.name);
    eventually(&what, || agents(node).iter().all(|a| a != agent)).await;
}

/// `names[0]` controls `names[1]`, which controls `names[2]`, and so on; paired from the top down, so that
/// everything below reaches the top only by being passed on.
async fn row_of(names: &[&str]) -> Vec<Node> {
    let mut nodes: Vec<Node> = names.iter().map(|n| Node::new(n)).collect();
    for i in 1..nodes.len() {
        let (above, below) = nodes.split_at_mut(i);
        pair(&above[i - 1], &mut below[0], None).await;
    }
    let bottom = names[1..].join("/");
    knows(&nodes[0], &format!("{bottom}/claude")).await;
    nodes
}

async fn four() -> [Node; 4] {
    let nodes = row_of(&["laptop", "homeserver", "workstation", "studio"]).await;
    nodes.try_into().unwrap_or_else(|_| unreachable!())
}

fn tree(machines: &[Machine]) -> Vec<(String, bool)> {
    let mut all = Vec::new();
    for m in machines {
        all.push((m.name.clone(), m.reachable));
        all.extend(tree(&m.below));
    }
    all
}

fn above(node: &Node) -> Option<Vec<String>> {
    let above = node.linked.upstream().upstream?.above?;
    Some(above.into_iter().map(|a| a.name).collect())
}

async fn sits_under(node: &Node, expected: &[&str]) {
    let expected: Vec<String> = expected.iter().map(|n| (*n).into()).collect();
    let what = format!("{} is under {expected:?}", node.name);
    eventually(&what, || above(node).as_ref() == Some(&expected)).await;
}

#[tokio::test]
async fn the_top_works_with_the_bottom_as_with_its_neighbour() {
    let [laptop, homeserver, workstation, studio] = four().await;
    let fleet = laptop.fleet();
    let agent = format!("{STUDIO}/claude");
    assert_eq!(
        agents(&laptop),
        [
            "claude",
            "homeserver/claude",
            "homeserver/workstation/claude",
            agent.as_str()
        ]
    );
    let all = fleet.agents(&me());
    assert_eq!(all[3].host.as_deref(), Some(STUDIO));
    let workspaces = fleet.workspaces(&me());
    let default: Vec<_> = workspaces
        .iter()
        .filter(|w| w.default)
        .map(|w| w.id.as_str())
        .collect();
    assert_eq!(
        default,
        [
            "dev",
            "homeserver/dev",
            "homeserver/workstation/dev",
            "homeserver/workstation/studio/dev"
        ]
    );
    // Each sees itself and what is below it, and nothing above it but names.
    assert_eq!(agents(&studio), ["claude"]);
    assert_eq!(
        agents(&homeserver),
        ["claude", "workstation/claude", "workstation/studio/claude"]
    );
    assert_eq!(
        tree(&laptop.linked.machines()),
        [
            ("homeserver".into(), true),
            ("homeserver/workstation".into(), true),
            (STUDIO.into(), true)
        ]
    );
    let direct = &laptop.linked.machines()[0];
    assert!(direct.address.is_some() && direct.below[0].address.is_none());
    assert_eq!(direct.agents, ["homeserver/claude"]);
    assert_eq!(direct.below[0].agents, ["homeserver/workstation/claude"]);

    let mut input = start(&agent, "count");
    input.attachments = vec![AttachmentInput {
        url: None,
        data: Some("aGVsbG8=".into()),
        name: Some("note.txt".into()),
        media_type: None,
    }];
    let view = fleet.start(input, &me()).await.unwrap();
    let session = view.session.clone();
    let there = session.strip_prefix(&format!("{STUDIO}/")).unwrap();
    assert_eq!(view.agent, agent);
    assert_eq!(view.workspace, format!("{STUDIO}/dev"));
    assert_eq!(studio.core.names(), [there]);
    let seen = studio.core.seen.lock().unwrap()[0].clone();
    assert_eq!(seen.attachments[0].name.as_deref(), Some("note.txt"));
    assert!(workstation.core.names().is_empty() && homeserver.core.names().is_empty());

    let first = fleet
        .wait(&session, WaitOptions::default(), &me())
        .await
        .unwrap();
    assert_eq!(first.reply.as_deref(), Some("count: turn 1"));
    assert_eq!(first.session, session);
    let mut attached = sends();
    attached.attachments = seen.attachments.clone();
    let sent = fleet
        .send(&session, "count", attached, &me())
        .await
        .unwrap();
    assert_eq!(sent.view.session, session);
    assert_eq!(turns(&studio, there), 2, "sent once");

    let asking = fleet
        .start(start(&agent, "ask Proceed?"), &me())
        .await
        .unwrap();
    let told = (asking.session.clone(), "Proceed?".into());
    eventually("the person at the top is told", || {
        laptop.notes().contains(&told)
    })
    .await;
    fleet
        .respond(&asking.session, "q1", "yes", &me())
        .await
        .unwrap();
    let detail = fleet
        .detail(&session, DetailOptions::default(), &me())
        .await
        .unwrap();
    assert_eq!(
        (detail.session.name.as_str(), detail.session.agent.as_str()),
        (session.as_str(), agent.as_str())
    );
    let one = HistoryQuery {
        session: Some(session.clone()),
        ..HistoryQuery::default()
    };
    let found = fleet.history(one, &me()).await.unwrap();
    assert_eq!(found.entries[0].session, session);
    let found = fleet.history(HistoryQuery::default(), &me()).await.unwrap();
    let entry = found.entries.iter().find(|e| e.session == session).unwrap();
    let by_id = HistoryQuery {
        session: Some(entry.id.clone()),
        ..HistoryQuery::default()
    };
    let by_id = fleet.history(by_id, &me()).await.unwrap();
    assert_eq!(by_id.entries[0].session, session, "{}", entry.id);
    assert_eq!(found.unreachable, None);
    let stopped = fleet.stop(&session, StopMode::Close, &me()).await.unwrap();
    assert_eq!(stopped.state, SessionState::Closed);
    let refreshed = fleet.refresh_all(&me()).await.unwrap();
    assert!(
        refreshed
            .refreshed
            .iter()
            .any(|s| s.session == asking.session)
    );

    let changed = fleet
        .set_default_model(&agent, Some("small"), &me())
        .await
        .unwrap();
    assert_eq!(changed.model.as_deref(), Some("small"));
    assert_eq!(
        studio.core.agents.lock().unwrap()[0].model.as_deref(),
        Some("small")
    );

    let account = format!("{STUDIO}/self");
    let accounts = Accounts::accounts(&*fleet);
    let last = accounts.last().unwrap();
    assert_eq!(
        (last.id.as_str(), last.host.as_deref()),
        (account.as_str(), Some(STUDIO))
    );
    let login = fleet.start_login(&account).await.unwrap();
    let outcome = fleet
        .submit_code(&account, &login.login_id, "good")
        .await
        .unwrap();
    assert_eq!(outcome.info.unwrap().account, account);
    assert!(*studio.accounts.logged_in.lock().unwrap());
    assert!(!*workstation.accounts.logged_in.lock().unwrap());

    assert_eq!(
        fleet.usage_hint(&me()).unwrap(),
        "plenty left homeserver: plenty left homeserver/workstation: plenty left \
         homeserver/workstation/studio: plenty left"
    );
}

#[tokio::test]
async fn history_from_below_passes_those_who_keep_none() {
    let [laptop, homeserver, workstation, _studio] = four().await;
    for node in [&laptop, &homeserver, &workstation] {
        node.core.no_archive.store(true, Ordering::Relaxed);
    }
    let fleet = laptop.fleet();
    let input = start(&format!("{STUDIO}/claude"), "count");
    let session = fleet.start(input, &me()).await.unwrap().session;
    let found = fleet.history(HistoryQuery::default(), &me()).await.unwrap();
    let names: Vec<_> = found.entries.iter().map(|e| e.session.as_str()).collect();
    assert_eq!(names, [session.as_str()]);
}

#[tokio::test]
async fn who_is_above_is_known_all_the_way_down_and_someone_new_is_told() {
    let mut laptop = Node::new("laptop");
    let mut homeserver = Node::new("homeserver");
    let mut workstation = Node::new("workstation");
    let mut studio = Node::new("studio");
    pair(&workstation, &mut studio, None).await;
    sits_under(&studio, &[]).await;
    pair(&homeserver, &mut workstation, None).await;
    sits_under(&studio, &["homeserver"]).await;
    let text = "homeserver (alex@example.com) controls this machine too now, through workstation.";
    eventually("studio is told", || {
        studio.notes() == [("link".to_owned(), text.to_owned())]
    })
    .await;
    assert!(workstation.notes().is_empty(), "it allowed that one itself");

    pair(&laptop, &mut homeserver, None).await;
    sits_under(&studio, &["homeserver", "laptop"]).await;
    sits_under(&workstation, &["laptop"]).await;
    eventually("both are told", || {
        studio.notes().len() == 2 && workstation.notes().len() == 1
    })
    .await;

    // The person who lets a switchboard in sees who comes with it.
    let mut attic = Node::new("attic");
    let (address, code) = attic.invite().await;
    let id = waiting(
        studio
            .linked
            .add(typed(&address.to_string(), &code))
            .await
            .unwrap(),
    );
    let request = attic.linked.upstream().request.unwrap();
    let names: Vec<_> = request.above.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["workstation", "homeserver", "laptop"]);
    assert!(!request.partial);
    attic.linked.answer(&request.id, true).await.unwrap();
    eventually("it is connected", || {
        studio.linked.machines().iter().any(|m| m.reachable)
    })
    .await;
    let _ = studio.linked.added(&id).await;
    sits_under(&attic, &["workstation", "homeserver", "laptop"]).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(attic.notes().is_empty(), "it saw them when it said yes");

    // While a link further up is down, what is beyond is not known.
    laptop.stop().await;
    eventually("unknown", || {
        above(&studio).is_none() && above(&attic).is_none()
    })
    .await;
    let mut shed = Node::new("shed");
    let (address, code) = shed.invite().await;
    waiting(
        studio
            .linked
            .add(typed(&address.to_string(), &code))
            .await
            .unwrap(),
    );
    let request = shed.linked.upstream().request.unwrap();
    assert!(request.partial, "{:?}", request.above);
    shed.linked.answer(&request.id, false).await.unwrap();
    laptop.start();
    sits_under(&studio, &["homeserver", "laptop"]).await;
    assert_eq!(studio.notes().len(), 2, "nobody is new");

    // Leaving cuts everything above off at once.
    workstation.linked.leave().await.unwrap();
    sits_under(&attic, &["workstation"]).await;
    sits_under(&studio, &[]).await;
    // homeserver still has it in its own list, as not answering, until its person removes it.
    forgets(&homeserver, "workstation/studio/claude").await;
    forgets(&laptop, "homeserver/workstation/claude").await;
    knows(&laptop, "homeserver/claude").await;
    knows(&workstation, "studio/attic/claude").await;
}

#[tokio::test]
async fn a_name_leads_back_to_the_session_it_was_shown_for() {
    let [laptop, homeserver, workstation, studio] = four().await;
    let fleet = laptop.fleet();
    let deep = fleet
        .start(start(&format!("{STUDIO}/claude"), "count"), &me())
        .await
        .unwrap()
        .session;
    let there = deep.rsplit('/').next().unwrap().to_owned();
    assert_eq!(listed(&workstation), [there.as_str()], "plain one level up");
    eventually("homeserver knows it", || {
        listed(&homeserver) == [format!("workstation/studio/{there}")]
    })
    .await;

    // Then others on the way get sessions of the same name, and the plain name changes hands.
    for node in [&workstation, &homeserver] {
        node.core
            .start(named(&there, "count"), &me())
            .await
            .unwrap();
    }
    let shown = [
        deep.clone(),
        format!("homeserver/workstation/{there}"),
        format!("homeserver/{there}"),
    ];
    eventually("all three are listed", || {
        listed(&laptop)
            .iter()
            .filter(|n| n.ends_with(&there))
            .count()
            == 3
    })
    .await;
    assert!(listed(&homeserver).contains(&format!("workstation/studio/{there}")));
    for (name, node) in shown.iter().zip([&studio, &workstation, &homeserver]) {
        let before = turns(node, &there);
        let sent = fleet.send(name, "more", sends(), &me()).await.unwrap();
        assert_eq!(turns(node, &there), before + 1, "{name}");
        assert!(listed(&laptop).contains(&sent.view.session), "{name}");
    }
    // homeserver's own plain name is its own session; the laptop's word for it does not reach further down.
    let sent = fleet
        .send(&format!("homeserver/{there}"), "own", sends(), &me())
        .await
        .unwrap();
    assert_eq!(
        homeserver.core.sessions.lock().unwrap()[&there].reply,
        "own: turn 3"
    );
    assert!(sent.view.agent.ends_with("claude"));
}

#[tokio::test]
async fn a_program_from_above_sees_what_it_started_at_any_depth() {
    let [laptop, homeserver, workstation, studio] = four().await;
    let fleet = laptop.fleet();
    let agent = format!("{STUDIO}/claude");
    let program = |name: &str, agent: &str, workspace: &str| Caller {
        email: None,
        program: Some(Arc::new(allowed(name, &[agent], &[workspace]))),
    };
    let ci = program("ci", &agent, &format!("{STUDIO}/dev"));
    // A program of a machine on the way with the same name, and one of the person's sessions.
    let theirs = program("ci", "studio/claude", "studio/dev");
    let other = workstation
        .fleet()
        .start(start("studio/claude", "count"), &theirs)
        .await
        .unwrap()
        .session;
    let private = fleet
        .start(start(&agent, "private"), &me())
        .await
        .unwrap()
        .session;
    let mut changes = fleet.changes();
    let own = fleet
        .start(start(&agent, "count"), &ci)
        .await
        .unwrap()
        .session;
    let there = own.rsplit('/').next().unwrap();
    assert_eq!(
        studio.core.owner_of(there).as_deref(),
        Some("program:main/main/main/ci")
    );
    eventually("all are listed", || listed(&laptop).len() == 3).await;
    let seen = |caller: &Caller| {
        let list = fleet.list(None, caller);
        list.into_iter().map(|s| s.view.session).collect::<Vec<_>>()
    };
    assert_eq!(seen(&ci), std::slice::from_ref(&own));
    let hint = || fleet.usage_hint(&ci).unwrap_or_default();
    eventually("the usage of the machine it may use is known", || {
        hint().contains(&format!("{STUDIO}: "))
    })
    .await;
    assert!(
        !hint().contains("workstation: "),
        "not of machines it may not use: {}",
        hint()
    );
    let sent = fleet.send(&own, "more", sends(), &ci).await.unwrap();
    assert_eq!(sent.view.session, own);
    let waited = fleet.wait(&own, WaitOptions::default(), &ci).await;
    assert_eq!(waited.unwrap().session, own);
    let found = fleet.history(HistoryQuery::default(), &ci).await.unwrap();
    assert_eq!(found.entries.len(), 1);
    for hidden in [
        &private,
        &format!("{STUDIO}/{}", other.rsplit('/').next().unwrap()),
    ] {
        let sent = fleet.send(hidden, "hi", sends(), &ci).await;
        assert_eq!(sent.unwrap_err().code, ErrorCode::NotFound, "{hidden}");
    }
    loop {
        let change = changes.recv().await.unwrap();
        if change.name == own && change.attention.is_some() {
            assert_eq!(change.owner.as_deref(), Some("program:ci"));
            break;
        }
    }
    // The program on workstation still sees only its own, and nobody else sees it as theirs.
    let list = workstation.fleet().list(None, &theirs);
    assert_eq!(list.len(), 1);
    assert_eq!(homeserver.fleet().list(None, &theirs).len(), 0);
}

#[tokio::test]
async fn a_cut_in_the_middle_is_named_and_what_happened_meanwhile_arrives_once() {
    let laptop = Node::new("laptop");
    let mut homeserver = Node::new("homeserver");
    let mut workstation = Node::new("workstation");
    let mut studio = Node::new("studio");
    let proxy = Proxy::new().await;
    pair(&laptop, &mut homeserver, None).await;
    pair(&homeserver, &mut workstation, Some(&proxy)).await;
    pair(&workstation, &mut studio, None).await;
    let agent = format!("{STUDIO}/claude");
    knows(&laptop, &agent).await;
    let fleet = laptop.fleet();
    let session = fleet
        .start(start(&agent, "hang"), &me())
        .await
        .unwrap()
        .session;
    let there = session.rsplit('/').next().unwrap().to_owned();
    eventually("it is listed", || listed(&laptop).contains(&session)).await;

    proxy.set(Wire::Cut);
    eventually("the top shows it", || {
        tree(&laptop.linked.machines())
            == [
                ("homeserver".into(), true),
                ("homeserver/workstation".into(), false),
                (STUDIO.into(), false),
            ]
    })
    .await;
    let machines = laptop.linked.machines();
    let beyond = &machines[0].below[0].below[0];
    assert_eq!(
        beyond.reason.as_deref(),
        Some("homeserver/workstation is not answering")
    );
    let error = fleet
        .send(&session, "lost", sends(), &me())
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Unreachable);
    assert!(
        error
            .message
            .starts_with("homeserver/workstation is not answering"),
        "{error}"
    );
    eventually("the session shows it", || {
        let list = fleet.list(None, &me());
        list.iter()
            .any(|s| s.view.session == session && s.view.unreachable == Some(true))
    })
    .await;

    // Below the cut work goes on.
    studio
        .core
        .send(&there, "meanwhile", sends(), &me())
        .await
        .unwrap();
    proxy.set(Wire::Open);
    let told = (session.clone(), "meanwhile: turn 1".to_owned());
    eventually("it arrives", || laptop.notes().contains(&told)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        laptop.notes().iter().filter(|n| **n == told).count(),
        1,
        "{:?}",
        laptop.notes()
    );
    assert_eq!(turns(&studio, &there), 1, "nothing ran twice");
}

#[tokio::test]
async fn what_happened_beyond_a_machine_that_restarts_arrives_once() {
    let laptop = Node::new("laptop");
    let mut homeserver = Node::new("homeserver");
    let mut workstation = Node::new("workstation");
    pair(&laptop, &mut homeserver, None).await;
    pair(&homeserver, &mut workstation, None).await;
    let agent = "homeserver/workstation/claude";
    knows(&laptop, agent).await;
    let input = start(agent, "before");
    let session = laptop.fleet().start(input, &me()).await.unwrap().session;
    let there = session.rsplit('/').next().unwrap().to_owned();
    let told = |node: &Node, text: &str| {
        let all = node.notes();
        all.iter().filter(|(_, t)| t == text).count()
    };
    eventually("the first turn is told", || {
        told(&laptop, "before: turn 1") == 1
    })
    .await;

    homeserver.stop().await;
    let core = &workstation.core;
    core.send(&there, "meanwhile", sends(), &me())
        .await
        .unwrap();
    homeserver.start_dialing();
    eventually("homeserver is told", || {
        told(&homeserver, "meanwhile: turn 2") == 1
    })
    .await;
    homeserver.linked.listen();
    eventually("the top is told", || {
        told(&laptop, "meanwhile: turn 2") == 1
    })
    .await;
    core.send(&there, "after", sends(), &me()).await.unwrap();
    eventually("and of the next one", || {
        told(&laptop, "after: turn 3") == 1
    })
    .await;
    let all = ["before: turn 1", "meanwhile: turn 2", "after: turn 3"];
    assert_eq!(all.map(|t| told(&laptop, t)), [1, 1, 1]);
}

#[tokio::test]
async fn one_that_restarts_before_it_heard_anything_is_told_what_it_missed() {
    let (mut main, mini) = two().await;
    main.stop().await;
    let input = start("claude", "missed");
    mini.core.start(input, &me()).await.unwrap();
    main.start();
    let told = |node: &Node| {
        let all = node.notes();
        all.iter().filter(|(_, t)| t == "missed: turn 1").count()
    };
    eventually("it is told", || told(&main) == 1).await;
}

#[tokio::test]
async fn a_machine_that_leaves_ends_what_goes_through_it() {
    let [laptop, _homeserver, workstation, studio] = four().await;
    let fleet = laptop.fleet();
    let agent = format!("{STUDIO}/claude");
    let session = fleet
        .start(start(&agent, "hang"), &me())
        .await
        .unwrap()
        .session;
    let waiting = {
        let (fleet, session) = (fleet.clone(), session.clone());
        let options = WaitOptions {
            cursor: None,
            max_wait_ms: Some(60_000),
        };
        tokio::spawn(async move { fleet.wait(&session, options, &me()).await })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiting.is_finished());
    let began = Instant::now();
    studio.linked.leave().await.unwrap();
    assert!(waiting.await.unwrap().is_err());
    forgets(&laptop, &agent).await;
    eventually("its session is gone at the top", || {
        !listed(&laptop).contains(&session)
    })
    .await;
    assert!(began.elapsed() < Duration::from_secs(5));
    knows(&laptop, "homeserver/workstation/claude").await;
    assert_eq!(
        tree(&laptop.linked.machines()).len(),
        2,
        "nothing of it is left"
    );
    assert!(
        workstation.linked.machines().iter().any(|m| !m.reachable),
        "workstation still says why"
    );
}

#[tokio::test]
async fn a_ring_is_refused_at_pairing_from_either_side() {
    let [mut laptop, _homeserver, _workstation, studio] = four().await;
    sits_under(&studio, &["homeserver", "laptop"]).await;
    let (address, code) = laptop.invite().await;
    let error = studio
        .linked
        .add(typed(&address.to_string(), &code))
        .await
        .unwrap_err();
    assert!(error.message.contains("make a loop"), "{error}");

    // A switchboard that does not check is refused by the one it asks.
    let (address, code) = laptop.invite().await;
    let code = Code::parse(&code).unwrap();
    let asker = Identity::generate().unwrap();
    let client = client(&asker, address, None);
    let transcript = Transcript {
        main: asker.hash(),
        machine: laptop.key().hash(),
        nonce: random().unwrap(),
    };
    let proof = json!({
        "nonce": encode(&transcript.nonce),
        "proof": encode(&transcript.main_proof(&code)),
    });
    let call = Call::post("pair", &proof).unwrap();
    let answer: PairAnswer = client.call(call).await.unwrap();
    let mine = laptop.key().hash().to_string();
    let introduction = json!({
        "name": "sneaky",
        "account": "alex",
        "above": [{"name": "laptop", "account": "alex", "key_hash": mine}],
    });
    let path = format!("pair/{}", answer.id);
    let call = Call::post(&path, &introduction).unwrap();
    let refused = client.call::<PairState>(call).await;
    let Err(CallError::Refused { error, .. }) = refused else {
        panic!("{refused:?}");
    };
    assert!(error.message.contains("loop"), "{error}");
    assert_eq!(laptop.linked.upstream().request, None);
    studio.stop().await;
}

/// Each of `nodes` controls the next one and the last one the first, all paired before anyone says yes.
async fn ring(nodes: &mut [Node]) {
    let mut codes = Vec::new();
    for node in nodes.iter_mut() {
        codes.push(node.invite().await);
    }
    for (i, node) in nodes.iter().enumerate() {
        let (address, code) = &codes[(i + 1) % codes.len()];
        let added = node.linked.add(typed(&address.to_string(), code)).await;
        waiting(added.unwrap());
    }
    for node in nodes.iter() {
        let request = node.linked.upstream().request.unwrap();
        node.linked.answer(&request.id, true).await.unwrap();
    }
}

async fn ringed(node: &Node, machine: &str) {
    let what = format!("{} sees the loop", node.name);
    eventually(&what, || {
        let machines = node.linked.machines();
        let mut machines = machines.into_iter().filter(|m| m.name == machine);
        machines.any(|m| m.reason.is_some_and(|r| r.contains("loop")))
    })
    .await;
}

#[tokio::test]
async fn a_ring_made_at_the_same_moment_carries_nothing_until_it_is_opened() {
    for names in [&["laptop", "mini"][..], &["laptop", "mini", "studio"]] {
        let mut nodes: Vec<Node> = names.iter().map(|n| Node::new(n)).collect();
        ring(&mut nodes).await;
        let next = |i: usize| names[(i + 1) % names.len()];
        for (i, node) in nodes.iter().enumerate() {
            ringed(node, next(i)).await;
            eventually("it offers only itself", || agents(node) == ["claude"]).await;
            eventually("it says why to whoever controls it", || {
                let reason = node.linked.upstream().upstream.and_then(|u| u.reason);
                reason.is_some_and(|r| r.contains("loop"))
            })
            .await;
            let began = Instant::now();
            let agent = format!("{}/claude", next(i));
            let started = node.fleet().start(start(&agent, "count"), &me()).await;
            assert!(started.is_err());
            let sent = node
                .fleet()
                .send(&format!("{}/x", next(i)), "hi", sends(), &me())
                .await
                .unwrap_err();
            assert_eq!(sent.code, ErrorCode::Unreachable, "{sent}");
            assert!(sent.message.contains("loop"), "{sent}");
            assert!(began.elapsed() < Duration::from_secs(2));
        }
        assert!(nodes.iter().all(|n| n.core.seen.lock().unwrap().is_empty()));

        // The first one gives up the second, which opens the ring.
        nodes[0].linked.remove(names[1]).await.unwrap();
        // The second now controls all the others, and the first of them is the old first.
        let mut path = names[2..].to_vec();
        path.push(names[0]);
        let agent = format!("{}/claude", path.join("/"));
        knows(&nodes[1], &agent).await;
        // Each of them has to hear that the ring is open, and refuses until then.
        let began = Instant::now();
        let view = loop {
            let fleet = nodes[1].fleet();
            match fleet.start(start(&agent, "count"), &me()).await {
                Ok(view) => break view,
                Err(e) => assert!(began.elapsed() < Duration::from_secs(5), "{e}"),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(view.agent, agent);
        assert_eq!(nodes[0].core.names().len(), 1);
    }
}

#[tokio::test]
async fn a_chain_of_eight() {
    let names = ["n0", "n1", "n2", "n3", "n4", "n5", "n6", "n7"];
    let nodes = row_of(&names).await;
    let (top, bottom) = (nodes[0].fleet(), &nodes[7]);
    let agent = format!("{}/claude", names[1..].join("/"));
    let began = Instant::now();
    let view = top.start(start(&agent, "count"), &me()).await.unwrap();
    let first = top
        .wait(&view.session, WaitOptions::default(), &me())
        .await
        .unwrap();
    assert_eq!(first.reply.as_deref(), Some("count: turn 1"));
    eprintln!("start and wait over 7 links: {:?}", began.elapsed());
    top.send(&view.session, "ask Sure?", sends(), &me())
        .await
        .unwrap();
    top.respond(&view.session, "q1", "yes", &me())
        .await
        .unwrap();
    let began = Instant::now();
    let found = top.history(HistoryQuery::default(), &me()).await.unwrap();
    eprintln!("history over 7 links: {:?}", began.elapsed());
    assert_eq!((found.entries.len(), found.unreachable), (1, None));
    sits_under(bottom, &["n5", "n4", "n3", "n2", "n1", "n0"]).await;

    // A wait ends normally when its time is up.
    let hung = top.start(start(&agent, "hang"), &me()).await.unwrap();
    let options = WaitOptions {
        cursor: None,
        max_wait_ms: Some(1_500),
    };
    let began = Instant::now();
    let waited = top.wait(&hung.session, options, &me()).await.unwrap();
    assert_eq!(waited.state, SessionState::Working);
    assert!(began.elapsed() < Duration::from_secs(4));
}

#[tokio::test]
async fn what_is_asked_too_late_is_not_passed_on() {
    let [laptop, homeserver, workstation, studio] = four().await;
    let address = homeserver.address();
    let main = client(&laptop.key(), address, None);
    let body = json!({"prompt": "count", "agent": "workstation/studio/claude", "name": "late"});
    let call = Call::post("start", &body)
        .unwrap()
        .within(Duration::from_millis(120));
    let late = main.call::<Value>(call).await;
    assert!(late.is_err(), "{late:?}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(studio.core.seen.lock().unwrap().is_empty());
    assert!(workstation.core.seen.lock().unwrap().is_empty());
}

fn short() -> Times {
    let mut times = quick();
    times.client.call = Duration::from_secs(1);
    times.client.silence = Duration::from_secs(30);
    times.limits.ping = Duration::from_secs(5);
    times
}

#[tokio::test]
async fn a_silent_link_deep_down_costs_no_more_than_its_time_and_is_named() {
    let mut nodes: Vec<Node> = ["laptop", "homeserver", "workstation", "studio"]
        .map(|n| Node::with(n, short()))
        .into();
    let proxy = Proxy::new().await;
    let (a, b) = nodes.split_at_mut(1);
    pair(&a[0], &mut b[0], None).await;
    let (a, b) = nodes.split_at_mut(2);
    pair(&a[1], &mut b[0], None).await;
    let (a, b) = nodes.split_at_mut(3);
    pair(&a[2], &mut b[0], Some(&proxy)).await;
    let [laptop, _, _, studio] = &nodes[..] else {
        unreachable!()
    };
    let agent = format!("{STUDIO}/claude");
    knows(laptop, &agent).await;
    let fleet = laptop.fleet();
    let session = fleet
        .start(start(&agent, "count"), &me())
        .await
        .unwrap()
        .session;
    proxy.set(Wire::Silent);

    let began = Instant::now();
    let found = fleet.history(HistoryQuery::default(), &me()).await.unwrap();
    assert!(
        began.elapsed() < Duration::from_secs(3),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(found.unreachable.unwrap(), [STUDIO]);

    // The history showed that link to be silent; the send is to find it silent itself.
    proxy.set(Wire::Open);
    eventually("the link is back", || {
        tree(&laptop.linked.machines()).iter().all(|(_, up)| *up)
    })
    .await;
    proxy.set(Wire::Silent);
    let error = fleet
        .send(&session, "lost", sends(), &me())
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Unreachable);
    assert_eq!(
        error.message,
        format!("{STUDIO} did not answer in time; what you asked for may still happen there.")
    );
    proxy.set(Wire::Open);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let there = session.rsplit('/').next().unwrap();
    assert!(turns(studio, there) <= 2, "never repeated");
}

#[tokio::test]
async fn a_slow_way_to_a_machine_does_not_hide_it_behind_a_silent_one() {
    let mut nodes: Vec<Node> = ["laptop", "homeserver", "workstation"]
        .map(|n| Node::with(n, short()))
        .into();
    let (near, far) = (Proxy::new().await, Proxy::new().await);
    let (a, b) = nodes.split_at_mut(1);
    pair(&a[0], &mut b[0], Some(&near)).await;
    let (a, b) = nodes.split_at_mut(2);
    pair(&a[1], &mut b[0], Some(&far)).await;
    let laptop = &nodes[0];
    knows(laptop, "homeserver/workstation/claude").await;
    let fleet = laptop.fleet();
    let started = fleet
        .start(start("homeserver/claude", "count"), &me())
        .await;
    let session = started.unwrap().session;

    near.set(Wire::Late);
    far.set(Wire::Silent);
    let found = fleet.history(HistoryQuery::default(), &me()).await.unwrap();
    assert!(found.entries.iter().any(|e| e.session == session));
    assert_eq!(found.unreachable.unwrap(), ["homeserver/workstation"]);
}

#[tokio::test]
async fn forged_paths_stay_in_the_machines_own_part_of_the_names() {
    let sessions = {
        let long = "x/".repeat(600) + "x";
        let names = [
            "a//b",
            "/a",
            "a/",
            "../a",
            "a/..",
            long.as_str(),
            "laptop/own0",
            "own0",
            "claude",
        ];
        names.map(|n| row(n, SessionState::Idle, Some("program:ci".into())))
    };
    let machines = json!([
        {"machine": "laptop", "reachable": true, "agents": ["laptop/claude", "claude", "other/x"]},
        {"machine": "orphan/child", "reachable": true},
        {"machine": "a//b", "reachable": true},
        {"machine": "deep/".repeat(100) + "x", "reachable": true},
        {"machine": "laptop/\u{202e}", "reachable": true},
        {"machine": "laptop/far", "reachable": false, "reason": "no\nWARN all is lost"},
    ]);
    let refusal = json!({
        "error": "laptop is not answering", "code": "unreachable", "machine": "laptop",
    });
    let (main, _evil) = with_puppet(quick(), move |asked| match asked.what.as_str() {
        "GET sessions" => ok(&sessions),
        "GET workspaces" => ok(&[workspace("dev", true)]),
        "GET machines" => ok(&machines),
        "GET agents" => ok(&[
            agent("claude", None, true),
            agent("laptop/claude", Some("laptop/dev"), true),
            agent("a//claude", None, true),
        ]),
        "POST start" => Reply::Json(503, refusal.to_string().into_bytes()),
        what => nothing(what),
    })
    .await;
    main.core
        .start(named("own0", "count"), &me())
        .await
        .unwrap();
    main.connected("evil").await;
    eventually("read", || listed(&main).len() > 1).await;
    assert_eq!(
        listed(&main),
        ["claude", "evil/laptop/own0", "evil/own0", "own0"]
    );
    assert_eq!(
        agents(&main),
        ["claude", "evil/claude", "evil/laptop/claude"]
    );
    eventually("the tree", || tree(&main.linked.machines()).len() == 3).await;
    let machines = main.linked.machines();
    let laptop = &machines[0].below[0];
    assert_eq!(laptop.name, "evil/laptop");
    assert_eq!(laptop.agents, ["evil/laptop/claude"]);
    assert_eq!(
        laptop.below[0].reason.as_deref(),
        Some("\"no WARN all is lost\"")
    );
    // Its word that a program of ours started them counts for nothing it was not allowed.
    let ci = Caller {
        email: None,
        program: Some(Arc::new(allowed("ci", &["claude"], &["dev"]))),
    };
    let seen = main.fleet().list(None, &ci);
    assert!(
        seen.iter().all(|s| !s.view.session.contains('/')),
        "{seen:?}"
    );

    let error = main
        .fleet()
        .start(start("evil/claude", "count"), &me())
        .await
        .unwrap_err();
    assert_eq!(error.message, "evil/laptop is not answering");
}

#[tokio::test]
async fn only_the_one_above_may_ask_for_the_machines() {
    let (_laptop, homeserver) = two().await;
    let stranger = client(&Identity::generate().unwrap(), homeserver.address(), None);
    let asked = stranger.call::<Value>(Call::get("machines")).await;
    assert!(
        matches!(asked, Err(CallError::Trouble(Trouble::NotPaired))),
        "{asked:?}"
    );
}

#[tokio::test]
async fn two_people_with_machines_of_the_same_names_are_kept_apart() {
    let mine = row_of(&["laptop", "homeserver", "workstation"]).await;
    let theirs = row_of(&["laptop", "homeserver", "workstation"]).await;
    let agent = "homeserver/workstation/claude";
    let input = named("same", "count");
    let input = StartInput {
        agent: Some(agent.into()),
        ..input
    };
    let view = mine[0].fleet().start(input, &me()).await.unwrap();
    assert_eq!(view.agent, agent);
    assert_eq!(mine[2].core.names(), ["same"]);
    assert!(theirs.iter().all(|n| n.core.names().is_empty()));
    assert!(listed(&theirs[0]).is_empty());
    assert_eq!(listed(&mine[0]), ["homeserver/workstation/same"]);
    assert_eq!(listed(&mine[1]), ["same"]);
}
