//! What a program may use and see, and the choice of agents, models and workspaces.

use super::*;

fn program(name: &str, agents: &[&str], workspaces: &[&str]) -> Caller {
    let owned = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect();
    Caller {
        program: Some(
            Program {
                name: name.into(),
                agents: owned(agents),
                workspaces: owned(workspaces),
            }
            .into(),
        ),
        ..Caller::default()
    }
}

fn ids(agents: &[AgentInfo]) -> Vec<(&str, bool)> {
    agents.iter().map(|a| (&*a.id, a.default)).collect()
}

async fn with_agents(agents: Vec<Agent>, db: Db) -> Rig {
    let config = Config { agents, ..config() };
    boot_with(config, db, fake()).await
}

#[tokio::test(start_paused = true)]
async fn everyone_sees_all_agents_a_program_only_its_own_with_a_default_among_them() {
    let rig = rig().await;
    assert_eq!(ids(&rig.agents(&me())), [("fake", true), ("other", false)]);
    let bot = program("bot", &["other"], &["side"]);
    assert_eq!(ids(&rig.agents(&bot)), [("other", true)]);
    let places = rig.workspaces(&bot);
    assert_eq!(places.len(), 1);
    assert_eq!((&*places[0].id, places[0].default), ("side", true));

    let view = rig.start(asks("count"), &bot).await.unwrap();
    assert_eq!((&*view.agent, &*view.workspace), ("other", "side"));
    let refused = async |input| rig.start(input, &bot).await.unwrap_err();
    let err = refused(StartInput {
        agent: Some("fake".into()),
        ..asks("count")
    })
    .await;
    assert_eq!(err.code, ErrorCode::NotFound);
    assert!(err.message.contains("Available: other."), "{err}");
    let err = refused(StartInput {
        workspace: Some("main".into()),
        ..asks("count")
    })
    .await;
    assert_eq!(err.code, ErrorCode::NotFound);
    assert!(err.message.contains("Available: side."), "{err}");
}

#[tokio::test(start_paused = true)]
async fn another_programs_session_looks_as_if_it_did_not_exist() {
    let rig = rig().await;
    let (a, b) = (
        program("a", &["fake"], &["main"]),
        program("b", &["fake"], &["main"]),
    );
    let mine = rig.start(asks("count"), &a).await.unwrap().session;
    let theirs = rig
        .start(asks("ask which? | x | y"), &b)
        .await
        .unwrap()
        .session;
    rig.reach(&theirs, SessionState::Waiting).await;
    let results = [
        rig.send(&theirs, "hi", SendOptions::default(), &a)
            .await
            .map(drop),
        rig.wait(&theirs, WaitOptions::default(), &a)
            .await
            .map(drop),
        rig.respond(&theirs, "x", "x", &a).await.map(drop),
        rig.stop(&theirs, StopMode::ClearQueue, &a).await.map(drop),
        rig.refresh(&theirs, &a).await.map(drop),
        rig.detail(&theirs, DetailOptions::default(), &a)
            .await
            .map(drop),
        rig.stop(&theirs, StopMode::Close, &a).await.map(drop),
    ];
    for result in results {
        let err = result.unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
        assert_eq!(
            err.message,
            format!("There is no session called {theirs}. Sessions: {mine}.")
        );
    }
    let names = |caller: &Caller| {
        let all = rig.list(None, caller);
        all.into_iter().map(|s| s.view.session).collect::<Vec<_>>()
    };
    assert_eq!(names(&a), [&*mine]);
    assert_eq!(names(&me()).len(), 2);
    let seen = rig.snapshot(&a);
    assert_eq!((seen.counts.total, seen.sessions.len()), (1, 1));
    assert_eq!(seen.sessions[0].owner, None);
    let all = rig.snapshot(&me());
    assert!(
        all.sessions
            .iter()
            .any(|s| s.owner.as_deref() == Some("program:a"))
    );
    assert_eq!(rig.refresh_all(&a).await.unwrap().refreshed.len(), 1);

    let closed = rig.stop(&mine, StopMode::Close, &me()).await.unwrap();
    assert_eq!(closed.state, SessionState::Closed);
}

#[tokio::test(start_paused = true)]
async fn an_agents_own_workspace_comes_before_the_default_one() {
    let homely = Agent {
        workspace: Some("side".into()),
        ..agent("fake")
    };
    let rig = with_agents(vec![homely, agent("other")], memory()).await;
    let workspace = async |input, caller: &Caller| {
        let view = rig.start(input, caller).await.unwrap();
        view.workspace
    };
    assert_eq!(rig.agents(&me())[0].workspace.as_deref(), Some("side"));
    assert_eq!(workspace(asks("count"), &me()).await, "side");
    let named = StartInput {
        workspace: Some("main".into()),
        ..asks("count")
    };
    assert_eq!(workspace(named, &me()).await, "main");
    let bot = program("bot", &["fake"], &["main"]);
    assert_eq!(rig.agents(&bot)[0].workspace, None);
    assert_eq!(workspace(asks("count"), &bot).await, "main");
}

#[tokio::test(start_paused = true)]
async fn a_chosen_default_model_applies_to_new_sessions_and_survives() {
    let db = memory();
    let agents = || vec![with_models("fake", &["a", "b"]), agent("other")];
    let rig = with_agents(agents(), db.clone()).await;
    let model = async |rig: &Rig, input| {
        let name = rig.start(input, &me()).await.unwrap().session;
        rig.0
            .store
            .read(|rows| rows.get(&name))
            .unwrap()
            .unwrap()
            .model
    };
    assert_eq!(model(&rig, asks("count")).await.as_deref(), Some("a"));
    let info = rig.set_default_model("fake", Some("b"), &me()).await;
    assert_eq!(info.unwrap().model.as_deref(), Some("b"));
    assert_eq!(model(&rig, asks("count")).await.as_deref(), Some("b"));
    let named = StartInput {
        model: Some("a".into()),
        ..asks("count")
    };
    assert_eq!(model(&rig, named).await.as_deref(), Some("a"));
    assert!(rig.snapshot(&me()).agents[0].default_overridden);
    rig.shutdown().await;

    let again = with_agents(agents(), db.clone()).await;
    assert_eq!(again.agents(&me())[0].model.as_deref(), Some("b"));
    let reset = again.set_default_model("fake", Some("a"), &me()).await;
    assert_eq!(reset.unwrap().model.as_deref(), Some("a"));
    let stored = again.0.store.read(|rows| rows.agent_defaults()).unwrap();
    assert!(stored.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_default_model_must_exist_and_only_people_choose_it() {
    let agents = vec![with_models("fake", &["a", "b"]), agent("other")];
    let rig = with_agents(agents, memory()).await;
    let bot = program("bot", &["fake"], &["main"]);
    let set = async |agent: &str, model: &str, caller: &Caller| {
        code(rig.set_default_model(agent, Some(model), caller).await)
    };
    assert_eq!(set("fake", "b", &bot).await, ErrorCode::Forbidden);
    assert_eq!(set("fake", "zzz", &me()).await, ErrorCode::BadInput);
    assert_eq!(set("zzz", "a", &me()).await, ErrorCode::NotFound);
    assert_eq!(set("other", "a", &me()).await, ErrorCode::BadInput);
    let unknown = StartInput {
        model: Some("zzz".into()),
        ..asks("count")
    };
    assert_eq!(code(rig.start(unknown, &me()).await), ErrorCode::BadInput);
}

#[tokio::test(start_paused = true)]
async fn a_program_loses_its_sessions_with_the_agent_or_the_workspace_they_use() {
    let rig = rig().await;
    let before = program("bot", &["fake"], &["main"]);
    let session = rig.start(asks("count"), &before).await.unwrap().session;
    rig.reach(&session, SessionState::Idle).await;
    assert_eq!(rig.list(None, &before).len(), 1);
    for now in [
        program("bot", &["other"], &["main"]),
        program("bot", &["fake"], &["side"]),
    ] {
        assert!(rig.list(None, &now).is_empty());
        assert!(rig.snapshot(&now).sessions.is_empty());
        let refreshed = rig.refresh_all(&now).await.unwrap();
        assert!(refreshed.refreshed.is_empty() && refreshed.skipped.is_empty());
        let results = [
            rig.send(&session, "hi", SendOptions::default(), &now)
                .await
                .map(drop),
            rig.wait(&session, WaitOptions::default(), &now)
                .await
                .map(drop),
            rig.respond(&session, "x", "x", &now).await.map(drop),
            rig.stop(&session, StopMode::Close, &now).await.map(drop),
            rig.refresh(&session, &now).await.map(drop),
            rig.detail(&session, DetailOptions::default(), &now)
                .await
                .map(drop),
        ];
        for result in results {
            assert_eq!(result.unwrap_err().code, ErrorCode::NotFound);
        }
    }
}
