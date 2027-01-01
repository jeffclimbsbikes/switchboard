//! `background = true` in the config, looked at from outside: what the system says about the agent's process
//! and about processes that one starts later.

mod drivers_support;

use std::sync::Arc;

use drivers_support::*;
use switchboard::drivers::create_drivers;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Priority {
    priority: i32,
    nice: i32,
}

impl Priority {
    fn read(said: &str) -> Self {
        let mut numbers = said.split_whitespace().map(|n| n.parse().unwrap());
        Self {
            priority: numbers.next().unwrap(),
            nice: numbers.next().unwrap(),
        }
    }

    fn of(pid: u32) -> Self {
        let ps = std::process::Command::new("ps")
            .args(["-o", "pri=,ni=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        Self::read(&String::from_utf8_lossy(&ps.stdout))
    }

    /// On a Mac nothing in background mode is scheduled above 4, and its nice value stays.
    fn gives_way(self) -> bool {
        if cfg!(target_os = "macos") {
            self.priority <= 4
        } else {
            self.nice == 19
        }
    }
}

/// A shell the agent starts, and one started by that.
const CHILDREN: &str = "run ps -o pri=,ni= -p $$; /bin/sh -c 'ps -o pri=,ni= -p $$; exit'; exit";

fn configured(mut rig: Rig, agent: &str) -> Rig {
    let config = format!("[agents.a]\n{agent}\n[workspaces]\nws = \"/tmp\"\n");
    let config = switchboard::config::parse::parse(&config).unwrap();
    rig.driver = Arc::clone(&create_drivers(&config)["a"]);
    rig
}

async fn looked_at(rig: &Rig, resume: Option<&str>) -> (Vec<Priority>, String) {
    let (session, mut rec) = match resume {
        Some(id) => rig.resume(id).await,
        None => rig.start().await,
    };
    rec.turn(&session, "count").await;
    let mut all = vec![Priority::of(rec.pid())];
    let end = rec.turn(&session, CHILDREN).await;
    let said = result_of(&end);
    all.extend(said.lines().map(Priority::read));
    assert_eq!(all.len(), 3, "{said}");
    let id = rec.session_id().await;
    session.close().await;
    (all, id)
}

async fn gives_way_only_when_asked(rig: impl Fn() -> Rig, agent: &str) {
    let background = configured(rig(), &format!("{agent}\nbackground = true"));
    let (started, id) = looked_at(&background, None).await;
    assert!(started.iter().all(|p| p.gives_way()), "{started:?}");
    let (resumed, _) = looked_at(&background, Some(&id)).await;
    assert!(resumed.iter().all(|p| p.gives_way()), "{resumed:?}");

    let (usual, _) = looked_at(&configured(rig(), agent), None).await;
    assert!(!usual.iter().any(|p| p.gives_way()), "{usual:?}");
    let own = Priority::of(std::process::id());
    assert!(!own.gives_way(), "the engine's side: {own:?}");
}

#[tokio::test]
async fn claude_code_and_what_it_starts_give_way() {
    let agent = format!(
        "driver = \"claude\"\nexecutable = \"{}\"",
        fake("fake-claude")
    );
    gives_way_only_when_asked(claude_rig, &agent).await;
}

#[tokio::test]
async fn an_acp_agent_and_what_it_starts_give_way() {
    let agent = format!(
        "driver = \"acp\"\ncommand = [\"{}\"]",
        fake("fake-acp-agent")
    );
    gives_way_only_when_asked(|| acp_rig("resume"), &agent).await;
}

#[tokio::test]
async fn an_agent_that_is_not_there_is_still_named() {
    let agent = "driver = \"acp\"\ncommand = [\"/no/such/agent\"]\nbackground = true";
    let rig = configured(acp_rig("resume"), agent);
    let (options, _events) = rig.options();
    let Err(error) = rig.driver.start(options).await else {
        panic!("started");
    };
    assert!(
        error.starts_with("cannot start /no/such/agent: "),
        "{error}"
    );
}
