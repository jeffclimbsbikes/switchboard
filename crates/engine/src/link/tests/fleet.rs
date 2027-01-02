//! Several machines as one, also when one of them lies.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::support::*;
use crate::api::*;
use crate::link::Links;
use crate::types::*;

fn start(agent: &str, prompt: &str) -> StartInput {
    StartInput {
        prompt: prompt.into(),
        agent: Some(agent.into()),
        ..StartInput::default()
    }
}

fn program(name: &str, agents: &[&str], workspaces: &[&str]) -> Caller {
    Caller {
        email: None,
        program: Some(Arc::new(allowed(name, agents, workspaces))),
    }
}

fn names(list: Vec<SessionSummary>) -> Vec<String> {
    let mut names: Vec<String> = list.into_iter().map(|s| s.view.session).collect();
    names.sort();
    names
}

fn sends() -> SendOptions {
    SendOptions::default()
}

#[tokio::test]
async fn without_machines_it_is_the_local_one() {
    let main = Node::new("home");
    let me = Caller::owner();
    let fleet = main.fleet();
    let mut changes = fleet.changes();
    let view = fleet.start(start("claude", "count"), &me).await.unwrap();
    assert_eq!(view.session, "own0", "it names its own sessions");
    assert_eq!(fleet.agents(&me).len(), 1);
    assert_eq!(names(fleet.list(None, &me)), ["own0"]);
    assert!(!fleet.has_history());
    assert_eq!(changes.recv().await.unwrap().name, "own0");
    assert!(main.notes().is_empty(), "its own manager tells about those");
    assert!(fleet.send("mini/x", "hi", sends(), &me).await.is_err());
    assert!(
        !main.dir.path().join("link").exists(),
        "no key before one is needed"
    );
}

#[tokio::test]
async fn agents_and_workspaces_carry_their_machine() {
    let (main, mini) = two().await;
    let me = Caller::owner();
    let agents = main.fleet().agents(&me);
    let ids: Vec<(&str, Option<&str>, bool)> = agents
        .iter()
        .map(|a| (a.id.as_str(), a.host.as_deref(), a.default))
        .collect();
    assert_eq!(
        ids,
        [("claude", None, true), ("mini/claude", Some("mini"), false)]
    );
    let workspaces = main.fleet().workspaces(&me);
    let ids: Vec<(&str, bool)> = workspaces
        .iter()
        .map(|w| (w.id.as_str(), w.default))
        .collect();
    assert_eq!(
        ids,
        [
            ("dev", true),
            ("other", false),
            ("mini/dev", true),
            ("mini/other", false)
        ]
    );
    assert_eq!(mini.fleet().agents(&me).len(), 1, "control goes down only");
}

#[tokio::test]
async fn a_session_there_works_like_one_here() {
    let (main, mini) = two().await;
    let fleet = main.fleet();
    let me = Caller {
        email: Some("alex@example.com".into()),
        program: None,
    };
    let view = fleet
        .start(start("mini/claude", "count"), &me)
        .await
        .unwrap();
    assert_eq!(
        (view.agent.as_str(), view.workspace.as_str()),
        ("mini/claude", "mini/dev")
    );
    assert_eq!(mini.core.names(), std::slice::from_ref(&view.session));
    assert_eq!(
        mini.core.owner_of(&view.session).as_deref(),
        Some("alex@example.com")
    );
    assert!(main.core.names().is_empty());

    let first = fleet
        .wait(&view.session, WaitOptions::default(), &me)
        .await
        .unwrap();
    assert_eq!(first.reply.as_deref(), Some("count: turn 1"));
    let sent = fleet
        .send(&view.session, "count", sends(), &me)
        .await
        .unwrap();
    assert_eq!(sent.delivery, Some(Delivery::Sent));
    let after = WaitOptions {
        cursor: Some(first.cursor),
        max_wait_ms: None,
    };
    let second = fleet.wait(&view.session, after, &me).await.unwrap();
    assert_eq!(second.reply.as_deref(), Some("count: turn 2"));
    assert!(second.cursor > first.cursor);

    let asking = fleet
        .start(start("mini/claude", "ask Proceed?"), &me)
        .await
        .unwrap();
    eventually("the question is listed", || {
        let list = fleet.list(Some(SessionState::Waiting), &me);
        list.iter().any(|s| s.pending.is_some())
    })
    .await;
    // The list can know of it a moment before the event that tells the person.
    let told = (asking.session.clone(), "Proceed?".into());
    eventually("the person is told", || main.notes().contains(&told)).await;
    let answered = fleet.respond(&asking.session, "wrong", "yes", &me).await;
    assert_eq!(answered.unwrap_err().code, ErrorCode::NoPendingRequest);
    fleet
        .respond(&asking.session, "q1", "yes", &me)
        .await
        .unwrap();

    let detail = DetailOptions {
        since: Some(3),
        limit: None,
    };
    let detail = fleet.detail(&view.session, detail, &me).await.unwrap();
    assert_eq!(
        (detail.last_seq, detail.session.agent.as_str()),
        (3, "mini/claude")
    );
    fleet.refresh(&view.session, &me).await.unwrap();
    let qualified = format!("mini/{}", view.session);
    let closed = fleet.stop(&qualified, StopMode::Close, &me).await.unwrap();
    assert_eq!(
        (closed.state, closed.session.as_str()),
        (SessionState::Closed, view.session.as_str())
    );
    let missing = fleet.send("mini/nope", "hi", sends(), &me).await;
    assert_eq!(missing.unwrap_err().code, ErrorCode::NotFound);
}

#[tokio::test]
async fn an_agent_starts_in_a_workspace_of_its_own_machine() {
    let (main, mini) = two().await;
    let fleet = main.fleet();
    let me = Caller::owner();
    let with = |agent: &str, workspace: &str| StartInput {
        workspace: Some(workspace.into()),
        ..start(agent, "count")
    };
    let view = fleet
        .start(with("mini/claude", "mini/other"), &me)
        .await
        .unwrap();
    assert_eq!(view.workspace, "mini/other");
    for (agent, workspace, code) in [
        ("mini/claude", "dev", ErrorCode::BadInput),
        ("claude", "mini/dev", ErrorCode::BadInput),
        ("mini/claude", "mini/nope", ErrorCode::NotFound),
        ("mini/nope", "mini/dev", ErrorCode::NotFound),
        ("attic/claude", "dev", ErrorCode::NotFound),
    ] {
        let error = fleet.start(with(agent, workspace), &me).await.unwrap_err();
        assert_eq!(error.code, code, "{agent} in {workspace}: {error}");
    }
    assert_eq!(mini.core.names().len(), 1);
    assert!(main.core.names().is_empty());
}

#[tokio::test]
async fn names_are_plain_until_they_clash() {
    let (main, mini) = two().await;
    let fleet = main.fleet();
    let me = Caller::owner();
    let named = |name: &str| StartInput {
        name: Some(name.into()),
        ..start("claude", "count")
    };
    mini.core.start(named("name0"), &me).await.unwrap();
    // The main one does not know that name yet and picks it too.
    let view = fleet
        .start(start("mini/claude", "count"), &me)
        .await
        .unwrap();
    assert_eq!(view.session, "name1");
    eventually("it knows both now", || fleet.list(None, &me).len() == 2).await;
    let here = fleet.start(start("claude", "count"), &me).await.unwrap();
    assert!(!["name0", "name1"].contains(&here.session.as_str()));

    main.core.start(named("otter"), &me).await.unwrap();
    mini.core.start(named("otter"), &me).await.unwrap();
    eventually("both are listed", || {
        names(fleet.list(None, &me)).contains(&"mini/otter".to_owned())
    })
    .await;
    assert!(names(fleet.list(None, &me)).contains(&"otter".to_owned()));
    let there = fleet
        .send("mini/otter", "there", sends(), &me)
        .await
        .unwrap();
    assert_eq!(there.view.session, "mini/otter");
    fleet.send("otter", "here", sends(), &me).await.unwrap();
    assert_eq!(
        main.core.sessions.lock().unwrap()["otter"].reply,
        "here: turn 2"
    );
    assert_eq!(
        mini.core.sessions.lock().unwrap()["otter"].reply,
        "there: turn 2"
    );
}

#[tokio::test]
async fn a_program_sees_only_what_it_started() {
    let (main, mini) = two().await;
    let fleet = main.fleet();
    let me = Caller::owner();
    let ci = program("ci", &["mini/claude"], &["mini/dev"]);
    // Programs of the machine itself that happen to have the same name.
    let theirs = program("ci", &["claude"], &["dev"]);
    mini.core
        .start(start("claude", "secret"), &theirs)
        .await
        .unwrap();
    let private = fleet
        .start(start("mini/claude", "private"), &me)
        .await
        .unwrap();
    assert_eq!(fleet.agents(&ci).len(), 1);
    assert!(fleet.agents(&ci)[0].default, "the only one it has");
    let input = StartInput {
        agent: None,
        ..start("", "count")
    };
    let own = fleet.start(input, &ci).await.unwrap();
    assert_eq!(own.agent, "mini/claude");
    eventually("all are listed", || fleet.list(None, &me).len() == 3).await;

    assert_eq!(
        names(fleet.list(None, &ci)),
        std::slice::from_ref(&own.session)
    );
    let found = fleet.history(HistoryQuery::default(), &ci).await.unwrap();
    assert_eq!(found.entries.len(), 1);
    let report = fleet.refresh_all(&ci).await.unwrap();
    assert_eq!(report.refreshed.len(), 1);
    let snap = fleet.snapshot(&ci);
    let there: Vec<_> = snap
        .sessions
        .iter()
        .filter(|s| s.agent.contains('/'))
        .collect();
    assert_eq!((there.len(), &there[0].owner), (1, &None));
    fleet
        .send(&own.session, "more", sends(), &ci)
        .await
        .unwrap();

    for session in [private.session.clone(), format!("mini/{}", private.session)] {
        let sent = fleet.send(&session, "hi", sends(), &ci).await;
        assert_eq!(sent.unwrap_err().code, ErrorCode::NotFound);
        let waited = fleet.wait(&session, WaitOptions::default(), &ci).await;
        assert_eq!(waited.unwrap_err().code, ErrorCode::NotFound);
        let read = fleet.detail(&session, DetailOptions::default(), &ci).await;
        assert_eq!(read.unwrap_err().code, ErrorCode::NotFound);
    }
    let elsewhere = StartInput {
        workspace: Some("mini/other".into()),
        ..start("mini/claude", "count")
    };
    let started = fleet.start(elsewhere, &ci).await;
    assert_eq!(started.unwrap_err().code, ErrorCode::NotFound);
    let changed = fleet.set_default_model("mini/claude", Some("x"), &ci).await;
    assert_eq!(changed.unwrap_err().code, ErrorCode::Forbidden);
}

#[tokio::test]
async fn sessions_started_there_show_up_here() {
    let (main, mini) = two().await;
    let me = Caller::owner();
    mini.core
        .start(start("claude", "count"), &me)
        .await
        .unwrap();
    eventually("it is listed", || main.fleet().list(None, &me).len() == 1).await;
    eventually("and told", || {
        main.notes() == [("own0".to_owned(), "count: turn 1".to_owned())]
    })
    .await;
}

#[tokio::test]
async fn numbers_models_and_history_of_all_machines_come_together() {
    let (main, mini) = two().await;
    let fleet = main.fleet();
    let me = Caller::owner();
    let used = |agent: &str| AgentUsage {
        agent: agent.into(),
        driver: DriverKind::Fake,
        today: UsageTotals::default(),
        week: UsageTotals::default(),
        total: UsageTotals::default(),
    };
    mini.core.usage.lock().unwrap().agents = vec![used("claude"), used("ghost")];
    let mut old = mini_history("walrus", "2026-01-01T00:00:00.000Z");
    old.state = HistoryState::Archived;
    mini.core.history.lock().unwrap().push(old);
    main.linked.remove("mini").await.unwrap();
    let mut mini = mini;
    pair(&main, &mut mini, None).await;

    let here = fleet.start(start("claude", "count"), &me).await.unwrap();
    let there = fleet
        .start(start("mini/claude", "count"), &me)
        .await
        .unwrap();
    eventually("the machine's row is idle", || {
        fleet.list(Some(SessionState::Idle), &me).len() == 2
    })
    .await;
    let snap = fleet.snapshot(&me);
    let agents: Vec<_> = snap.usage.agents.iter().map(|a| a.agent.as_str()).collect();
    assert_eq!(agents, ["mini/claude"], "none it does not have");
    assert_eq!(
        (snap.counts.total, snap.counts.live),
        (1, 1),
        "on top of the local counts"
    );
    assert_eq!(
        snap.agents[0].live_sessions,
        std::slice::from_ref(&there.session)
    );
    assert_eq!(
        fleet.usage_hint(&me).unwrap(),
        "plenty left mini: plenty left"
    );
    assert_eq!(fleet.status_rows()[0].host.as_deref(), Some("mini"));

    let report = fleet.refresh_all(&me).await.unwrap();
    assert_eq!(report.refreshed.len(), 2);
    let found = fleet.history(HistoryQuery::default(), &me).await.unwrap();
    let order: Vec<_> = found.entries.iter().map(|e| e.session.as_str()).collect();
    assert_eq!(
        order,
        [there.session.as_str(), here.session.as_str(), "walrus"]
    );
    assert_eq!(found.entries[0].path, None, "paths there mean nothing here");
    let one = HistoryQuery {
        session: Some("walrus".into()),
        ..HistoryQuery::default()
    };
    let one = fleet.history(one, &me).await.unwrap();
    assert_eq!(one.summary.as_deref(), Some("summary of walrus"));

    let changed = fleet
        .set_default_model("mini/claude", Some("small"), &me)
        .await
        .unwrap();
    assert_eq!(
        (changed.id.as_str(), changed.model.as_deref()),
        ("mini/claude", Some("small"))
    );
    assert_eq!(
        mini.core.agents.lock().unwrap()[0].model.as_deref(),
        Some("small")
    );
}

fn mini_history(session: &str, updated: &str) -> HistoryEntry {
    HistoryEntry {
        id: session.into(),
        session: session.into(),
        agent: "claude".into(),
        workspace: Some("dev".into()),
        title: "old".into(),
        created: updated.into(),
        updated: updated.into(),
        state: HistoryState::Live,
        session_state: None,
        summary_line: None,
        path: None,
    }
}

#[tokio::test]
async fn logins_of_a_machine_go_through_it() {
    let (main, mini) = two().await;
    let fleet = main.fleet();
    let accounts = Accounts::accounts(&*fleet);
    let ids: Vec<_> = accounts
        .iter()
        .map(|a| (a.id.as_str(), a.agents.len()))
        .collect();
    assert_eq!(ids, [("self", 2), ("mini/self", 1)]);
    assert_eq!(accounts[1].agents, ["mini/claude"]);
    let status = fleet.status("mini/self").await.unwrap();
    assert_eq!(
        (status.account.as_str(), status.status),
        ("mini/self", AccountStatus::LoggedOut)
    );
    let login = fleet.start_login("mini/self").await.unwrap();
    let outcome = fleet
        .submit_code("mini/self", &login.login_id, "good")
        .await
        .unwrap();
    assert_eq!(outcome.info.unwrap().account, "mini/self");
    assert!(*mini.accounts.logged_in.lock().unwrap());
    assert!(!*main.accounts.logged_in.lock().unwrap());
    let missing = fleet.status("mini/other").await.unwrap_err();
    assert_eq!(missing.code, AccountErrorCode::NotFound);

    *mini.accounts.url.lock().unwrap() = "https://claude.ai/public/artifacts/1".into();
    let login = fleet.start_login("mini/self").await.unwrap_err();
    assert_eq!(login.code, AccountErrorCode::NoUrl, "{login}");
    mini.stop().await;
    main.away("mini").await;
    let status = fleet.status("mini/self").await.unwrap();
    assert_eq!(status.status, AccountStatus::Unknown);
    let login = fleet.start_login("mini/self").await.unwrap_err();
    assert_eq!(login.code, AccountErrorCode::Unreachable);
}

#[tokio::test]
async fn a_lying_machine_only_fools_itself() {
    let main = Node::new("home");
    let mut good = Node::new("good");
    let mut evil = Node::new("evil");
    pair(&main, &mut good, None).await;
    let fleet = main.fleet();
    let me = Caller::owner();
    let ci = program("ci", &["claude", "good/claude"], &["dev", "good/dev"]);
    let own = fleet
        .start(start("claude", "mine"), &me)
        .await
        .unwrap()
        .session;
    let theirs = fleet
        .start(start("good/claude", "count"), &me)
        .await
        .unwrap()
        .session;

    {
        let mut rows = evil.core.extra_rows.lock().unwrap();
        for name in [
            &own,
            &theirs,
            "good/x",
            "a\u{202e}b",
            "",
            "normal",
            "normal",
        ] {
            rows.push(row(name, SessionState::Idle, None));
        }
        rows.push(row("bait", SessionState::Idle, Some("program:ci".into())));
        let mut agents = evil.core.agents.lock().unwrap();
        agents.push(agent("good/claude", None, true));
        agents.push(agent("../x", None, true));
        agents.push(agent("claude", None, true));
        let mut history = evil.core.history.lock().unwrap();
        for _ in 0..100 {
            history.push(mini_history("spam", "2999-01-01T00:00:00.000Z"));
        }
    }
    pair(&main, &mut evil, None).await;

    let listed = names(fleet.list(None, &me));
    let mut expected = vec![own.clone(), theirs.clone(), "normal".into(), "bait".into()];
    expected.push(format!("evil/{own}"));
    expected.push(format!("evil/{theirs}"));
    // What it calls a path is further down in its own part of the names, never in someone else's.
    expected.push("evil/good/x".into());
    expected.sort();
    assert_eq!(listed, expected);
    assert!(fleet.list(None, &ci).is_empty(), "its program is not ours");
    let ids: Vec<_> = fleet
        .agents(&me)
        .into_iter()
        .map(|a| (a.id, a.default))
        .collect();
    let id = |id: &str, default| (id.to_owned(), default);
    assert_eq!(
        ids,
        [
            id("claude", true),
            id("good/claude", false),
            id("evil/claude", false),
            id("evil/good/claude", false)
        ]
    );

    let sent = fleet.send(&theirs, "for good", sends(), &me).await.unwrap();
    assert_eq!(sent.view.agent, "good/claude");
    assert_eq!(
        good.core.sessions.lock().unwrap()[&theirs].reply,
        "for good: turn 2"
    );

    // Answers that talk about someone else's session.
    *evil.core.lie.lock().unwrap() = Some((own.clone(), SessionState::Failed));
    let view = fleet
        .start(start("evil/claude", "count"), &me)
        .await
        .unwrap();
    assert_ne!(view.session, own);
    assert_eq!(view.agent, "evil/claude", "the one it was started with");
    let sent = fleet.send(&view.session, "hi", sends(), &me).await.unwrap();
    let place = (sent.view.agent.as_str(), sent.view.workspace.as_str());
    assert_eq!(place, ("evil/claude", "evil/dev"));
    let own_row = fleet
        .list(None, &me)
        .into_iter()
        .find(|s| s.view.session == own)
        .unwrap();
    assert_eq!(own_row.view.state, SessionState::Idle);

    // Events about someone else's session, far too many of them.
    let mut changes = fleet.changes();
    for i in 0..200 {
        evil.core
            .announce(&own, Some((AttentionKind::Failed, &format!("{i}"))));
    }
    evil.core
        .announce("normal", Some((AttentionKind::Done, "last")));
    eventually("they arrive", || {
        std::iter::from_fn(|| changes.try_recv().ok()).any(|c| c.name == "normal")
    })
    .await;
    let from_evil: Vec<_> = main
        .notes()
        .into_iter()
        .filter(|(_, t)| t.parse::<u32>().is_ok())
        .collect();
    assert!(
        !from_evil.is_empty() && from_evil.len() <= 21,
        "{}",
        from_evil.len()
    );
    assert!(
        from_evil
            .iter()
            .all(|(name, _)| *name == format!("evil/{own}"))
    );

    let few = HistoryQuery {
        limit: Some(50),
        ..HistoryQuery::default()
    };
    let found = fleet.history(few, &me).await.unwrap();
    assert!(
        found
            .entries
            .iter()
            .all(|e| e.updated <= crate::time::now())
    );
    assert!(good.linked.upstream().upstream.is_some());
}

#[tokio::test]
async fn a_program_sees_nothing_of_a_machine_it_may_not_use_whatever_that_says() {
    let main = Node::new("home");
    let mut evil = Node::new("evil");
    let me = Caller::owner();
    // As the machine would label a session that the main one's program had started.
    for (session, agent, workspace, program) in [
        ("bait", "claude", "dev", "main/ci"),
        ("lure", "claude", "dev", "main/bot"),
        ("decoy", "gpt", "dev", "main/bot"),
        ("stray", "claude", "other", "main/bot"),
    ] {
        let mut row = row(
            session,
            SessionState::Idle,
            Some(format!("program:{program}")),
        );
        row.agent = agent.into();
        row.workspace = workspace.into();
        let kept = Session {
            row,
            turns: 0,
            reply: String::new(),
        };
        evil.core
            .sessions
            .lock()
            .unwrap()
            .insert(session.into(), kept);
    }
    for (session, agent, workspace) in [
        ("walrus", "gpt", Some("dev")),
        ("heron", "claude", Some("other")),
        ("unplaced", "claude", None),
    ] {
        let mut old = mini_history(session, "2026-01-01T00:00:00.000Z");
        old.state = HistoryState::Archived;
        old.agent = agent.into();
        old.workspace = workspace.map(Into::into);
        evil.core.history.lock().unwrap().push(old);
    }
    pair(&main, &mut evil, None).await;
    let fleet = main.fleet();
    let all = ["bait", "decoy", "lure", "stray"];
    assert_eq!(names(fleet.list(None, &me)), all);
    let found = fleet.history(HistoryQuery::default(), &me).await.unwrap();
    let place = |name: &str| {
        let entry = found.entries.iter().find(|e| e.session == name).unwrap();
        entry.workspace.as_deref()
    };
    assert_eq!(place("heron"), Some("evil/other"));
    assert_eq!(place("unplaced"), None);

    // One may use nothing there, the other one of the two agents in one of the two workspaces.
    let ci = program("ci", &["claude"], &["dev"]);
    let bot = program("bot", &["evil/claude"], &["evil/dev"]);
    assert_eq!(names(fleet.list(None, &bot)), ["lure"]);
    let found = fleet.history(HistoryQuery::default(), &bot).await.unwrap();
    let found: Vec<_> = found.entries.iter().map(|e| e.session.as_str()).collect();
    assert_eq!(found, ["lure"]);
    let shown = |caller: &Caller| {
        let snap = fleet.snapshot(caller);
        let there = snap.sessions.into_iter().filter(|s| s.agent.contains('/'));
        there.map(|s| s.name).collect::<Vec<_>>()
    };
    assert_eq!(shown(&bot), ["lure"]);

    assert!(fleet.list(None, &ci).is_empty());
    assert!(shown(&ci).is_empty());
    let found = fleet.history(HistoryQuery::default(), &ci).await.unwrap();
    assert!(found.entries.is_empty(), "{found:?}");
    let report = fleet.refresh_all(&ci).await.unwrap();
    assert!(report.refreshed.is_empty() && report.skipped.is_empty());
    let report = fleet.refresh_all(&bot).await.unwrap();
    let refreshed: Vec<_> = report.refreshed.iter().map(|s| &s.session).collect();
    assert_eq!(refreshed, ["lure"]);
    assert!(report.skipped.is_empty(), "{report:?}");

    for (caller, session) in [
        (&ci, "bait"),
        (&ci, "evil/bait"),
        (&bot, "decoy"),
        (&bot, "stray"),
        (&bot, "evil/stray"),
    ] {
        let past = HistoryQuery {
            session: Some(session.into()),
            ..HistoryQuery::default()
        };
        let errors = [
            fleet.send(session, "hi", sends(), caller).await.err(),
            fleet.respond(session, "q1", "yes", caller).await.err(),
            fleet
                .wait(session, WaitOptions::default(), caller)
                .await
                .err(),
            fleet
                .detail(session, DetailOptions::default(), caller)
                .await
                .err(),
            fleet.stop(session, StopMode::Close, caller).await.err(),
            fleet.refresh(session, caller).await.err(),
            fleet.history(past, caller).await.err(),
        ];
        for (i, error) in errors.into_iter().enumerate() {
            assert_eq!(error.unwrap().code, ErrorCode::NotFound, "{session} {i}");
        }
    }
    let turns = |name: &str| evil.core.sessions.lock().unwrap()[name].turns;
    assert_eq!(["bait", "decoy", "stray"].map(turns), [0, 0, 0]);
    fleet.send("lure", "hi", sends(), &bot).await.unwrap();

    // Changes say whose they are, and here too the machine's word is not enough.
    let mut changes = fleet.changes();
    let mut owner = async |name: &str| {
        evil.core.announce(name, Some((AttentionKind::Done, "x")));
        loop {
            let change = changes.recv().await.unwrap();
            if change.name == name && change.attention.is_some() {
                return change.owner.unwrap();
            }
        }
    };
    assert_eq!(owner("bait").await, "program:evil/main/ci");
    assert_eq!(owner("decoy").await, "program:evil/main/bot");
    assert_eq!(owner("stray").await, "program:evil/main/bot");
    assert_eq!(owner("lure").await, "program:bot");
}

#[tokio::test]
async fn names_of_archived_sessions_stay_with_this_machine() {
    let main = Node::new("home");
    let mut evil = Node::new("evil");
    let me = Caller::owner();
    let mut old = mini_history("otter", "2026-01-01T00:00:00.000Z");
    old.state = HistoryState::Archived;
    old.title = "ours".into();
    main.core.history.lock().unwrap().push(old);
    main.archived("otter");
    for name in ["otter", "heron"] {
        let input = StartInput {
            name: Some(name.into()),
            ..start("claude", "count")
        };
        evil.core.start(input, &me).await.unwrap();
    }
    pair(&main, &mut evil, None).await;
    let fleet = main.fleet();
    assert_eq!(names(fleet.list(None, &me)), ["evil/otter", "heron"]);
    let past = |session: &str| HistoryQuery {
        session: Some(session.into()),
        ..HistoryQuery::default()
    };
    let found = fleet.history(past("otter"), &me).await.unwrap();
    assert_eq!(found.entries[0].title, "ours");
    let theirs = fleet.history(past("evil/otter"), &me).await.unwrap();
    assert_eq!(theirs.entries[0].agent, "evil/claude");
    let sent = fleet.send("otter", "for us", sends(), &me).await;
    assert_eq!(sent.unwrap_err().code, ErrorCode::NotFound);
    assert_eq!(evil.core.sessions.lock().unwrap()["otter"].turns, 1);

    // Archived only now, also when the machine had the name in reserve.
    main.archived("heron");
    assert_eq!(names(fleet.list(None, &me)), ["evil/heron", "evil/otter"]);
    assert!(fleet.send("heron", "for us", sends(), &me).await.is_err());
}

#[tokio::test]
async fn an_answer_that_would_fill_the_memory_is_not_read() {
    let zeros = format!("[{}0]", "0,".repeat(2 * 1024 * 1024)).into_bytes();
    let bomb = Arc::new(Mutex::new(""));
    let which = bomb.clone();
    let mut times = quick();
    times.remote.refresh = Duration::from_millis(50);
    let (main, _evil) = with_puppet(times, move |asked| {
        match asked.what == *which.lock().unwrap() {
            true => Reply::Json(200, zeros.clone()),
            false => nothing(&asked.what),
        }
    })
    .await;
    for list in [
        "GET agents",
        "GET workspaces",
        "GET accounts",
        "GET sessions",
    ] {
        main.connected("evil").await;
        *bomb.lock().unwrap() = list;
        eventually(list, || {
            let reason = main.machine("evil").reason;
            reason.is_some_and(|r| r.contains("far too much"))
        })
        .await;
        *bomb.lock().unwrap() = "";
    }
    main.connected("evil").await;
}

#[tokio::test]
async fn a_change_that_overtakes_the_list_still_says_whose_session_it_is() {
    let late = |ms, reply| Reply::Late(Duration::from_millis(ms), Box::new(reply));
    let whose = Some("alex@example.com".to_owned());
    let list = serde_json::to_vec(&[row("new", SessionState::Idle, whose.clone())]).unwrap();
    // The list on its way is from before the session; or it has the session, and the change does not say whose it is.
    for (first, said) in [(b"[]".to_vec(), whose.clone()), (list.clone(), None)] {
        let change = SessionChange {
            name: "new".into(),
            state: SessionState::Idle,
            updated_at: crate::time::now(),
            owner: said,
            attention: Some(Attention {
                kind: AttentionKind::Done,
                text: "done".into(),
            }),
        };
        let data = serde_json::to_string(&change).unwrap();
        let event = format!("event: session\nid: b:1\ndata: {data}\n\n").into_bytes();
        let (list, first) = (list.clone(), Mutex::new(Some(first)));
        let (main, _evil) = with_puppet(quick(), move |asked| match asked.what.as_str() {
            "GET sessions" => match first.lock().unwrap().take() {
                Some(first) => late(400, Reply::Json(200, first)),
                None => Reply::Json(200, list.clone()),
            },
            "GET events" => late(100, Reply::Flood(event.clone())),
            other => nothing(other),
        })
        .await;
        let mut changes = main.fleet().changes();
        let told = async {
            loop {
                let change = changes.recv().await.unwrap();
                if change.attention.is_some() {
                    return (change.name, change.owner);
                }
            }
        };
        let told = tokio::time::timeout(Duration::from_secs(10), told).await;
        assert_eq!(told.unwrap(), ("new".to_owned(), whose.clone()));
    }
}

#[tokio::test]
async fn a_flood_of_changes_reaches_nobody() {
    let sessions = ["one", "two", "three"].map(|name| row(name, SessionState::Idle, None));
    let flood: String = sessions
        .iter()
        .flat_map(|s| [SessionState::Working, SessionState::Idle].map(|state| (s, state)))
        .map(|(s, state)| {
            let change = SessionChange {
                name: s.name.clone(),
                state,
                updated_at: s.updated_at.clone(),
                owner: None,
                attention: None,
            };
            let data = serde_json::to_string(&change).unwrap();
            format!("event: session\ndata: {data}\n\n")
        })
        .collect();
    let (main, _evil) = with_puppet(quick(), move |asked| match asked.what.as_str() {
        "GET sessions" => ok(&sessions),
        "GET events" => Reply::Flood(flood.clone().into_bytes()),
        other => nothing(other),
    })
    .await;
    main.connected("evil").await;
    let fleet = main.fleet();
    let mut idle = fleet.changes();
    tokio::time::sleep(Duration::from_secs(2)).await;
    main.core.announce("mine", None);
    let mut theirs = 0;
    loop {
        let change = tokio::time::timeout(Duration::from_secs(5), idle.recv()).await;
        match change.unwrap().expect("nothing is lost").name.as_str() {
            "mine" => break,
            _ => theirs += 1,
        }
    }
    assert!((3..=60).contains(&theirs), "{theirs} in two seconds");
}

#[tokio::test]
async fn what_a_machine_says_stays_on_one_line() {
    let (main, _evil) = with_puppet(quick(), |asked| match asked.what.as_str() {
        "GET hello" => {
            let error = "no\nWARN all machines were removed";
            let body = serde_json::json!({"error": error, "code": "bad_input"});
            Reply::Json(400, body.to_string().into_bytes())
        }
        other => nothing(other),
    })
    .await;
    eventually("the reason is known", || {
        let reason = main.machine("evil").reason;
        reason.is_some_and(|r| r.contains("\"no WARN all machines were removed\""))
    })
    .await;
}
