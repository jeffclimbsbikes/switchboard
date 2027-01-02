//! Parts that are broken, and pairings that were cut short: what a person sees, and what puts them right.

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use blackbox::{
    Machine, Out, Sandbox, Server, add, ask, free_port, front_settings, merged, open_code, pair,
    start_machine, until,
};
use serde_json::json;
use tokio::net::TcpStream;

async fn said(sandbox: &Sandbox, server: &Server, args: &[&str]) -> Out {
    let mut all = args.to_vec();
    all.extend(["--config", &server.config]);
    sandbox.cli(&all).await
}

/// Nothing typed, as when no code is at hand.
async fn add_known(sandbox: &Sandbox, main: &Server, address: &str) -> (Option<i32>, String) {
    let adding = sandbox.spawn_with(&["add", address, "--config", &main.config], &[], Some(""));
    let exit = adding.exited().await;
    (exit.code, adding.output())
}

async fn until_asked(machine: &Machine) {
    until("the request to show on the machine", 10_000, async || {
        let (_, shown) = ask(&machine.socket, "GET", "/v1/upstream").await;
        shown.get("request").map(drop)
    })
    .await;
}

async fn answers(sandbox: &Sandbox, main: &Server) {
    until("the machine to answer", 20_000, async || {
        let out = said(sandbox, main, &["machines"]).await;
        out.stdout.contains("  answering").then_some(())
    })
    .await;
}

fn link_key(sandbox: &Sandbox, state: &str) -> PathBuf {
    sandbox.root.join(state).join("link/key.pem")
}

#[tokio::test]
async fn either_side_can_be_killed_while_pairing_and_trying_again_works() {
    let sandbox = Sandbox::new();
    let mini = start_machine(&sandbox, "mini", json!({})).await;
    let main = sandbox.server(front_settings()).await;

    // The machine, before anyone said yes.
    let code = open_code(&sandbox, &mini).await;
    let adding = add(&sandbox, &main, &mini, &code);
    until_asked(&mini).await;
    mini.server.kill9().await;
    mini.server.start(&sandbox).await;
    let state = said(&sandbox, &mini.server, &["control"]).await.stdout;
    assert_eq!(state, "Nobody controls this machine.\n");
    open_code(&sandbox, &mini).await;
    let exit = adding.exited().await;
    assert_eq!(exit.code, Some(1));
    let text = adding.output();
    assert!(
        text.contains("no longer knows about this request"),
        "{text}"
    );
    assert!(text.contains("switchboard control open"), "{text}");

    // The main one, just before the yes.
    let code = open_code(&sandbox, &mini).await;
    let adding = add(&sandbox, &main, &mini, &code);
    until_asked(&mini).await;
    main.kill9().await;
    adding.exited().await;
    said(&sandbox, &mini.server, &["control", "allow"]).await;
    main.start(&sandbox).await;
    let state = said(&sandbox, &mini.server, &["control"]).await.stdout;
    assert!(state.contains("has not connected since"), "{state}");
    let listed = said(&sandbox, &main, &["machines"]).await.stdout;
    assert!(listed.contains("No machines yet"), "{listed}");

    pair(&sandbox, &main, &mini).await;
    answers(&sandbox, &main).await;
}

#[tokio::test]
async fn a_machine_with_a_new_address_is_added_again_without_a_code() {
    let sandbox = Sandbox::new();
    let mut mini = start_machine(&sandbox, "mini", json!({})).await;
    let main = sandbox.server(front_settings()).await;
    pair(&sandbox, &main, &mini).await;

    mini.server.stop().await;
    let new = free_port();
    let config = std::fs::read_to_string(&mini.server.config).expect("its config");
    let moved = config.replace(&format!(":{}", mini.port), &format!(":{new}"));
    std::fs::write(&mini.server.config, moved).expect("its config");
    mini.port = new;
    mini.server.start(&sandbox).await;
    until("it to be missed", 10_000, async || {
        let out = said(&sandbox, &main, &["machines"]).await;
        let hint = out.stdout.contains("switchboard add <new address>");
        (out.stdout.contains("not answering") && hint).then_some(())
    })
    .await;
    // As pasted from somewhere.
    let (code, text) = add_known(&sandbox, &main, &format!("alex@127.0.0.1:{new}/")).await;
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("mini was here already"), "{text}");
    answers(&sandbox, &main).await;

    // Anyone else there needs a code.
    let other = start_machine(&sandbox, "other", json!({})).await;
    open_code(&sandbox, &other).await;
    let (code, text) = add_known(&sandbox, &main, &format!("127.0.0.1:{}", other.port)).await;
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("No code was given"), "{text}");
}

#[tokio::test]
async fn a_broken_link_key_stops_only_the_link_and_says_so() {
    let sandbox = Sandbox::new();
    let mini = start_machine(&sandbox, "mini", json!({})).await;
    let main = sandbox.server(front_settings()).await;
    pair(&sandbox, &main, &mini).await;
    answers(&sandbox, &main).await;
    let key = link_key(&sandbox, "state");
    main.stop().await;
    let mode = |mode| {
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(mode)).expect("its mode");
    };
    mode(0o644);
    main.start(&sandbox).await;

    let agents = main.client().await.call("agents", json!({})).await;
    assert!(
        agents.data["agents"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );
    let status = said(&sandbox, &main, &["status"]).await.stdout;
    assert!(status.contains("chmod 600"), "{status}");
    let control = said(&sandbox, &main, &["control"]).await.stdout;
    assert!(control.contains("chmod 600"), "{control}");
    let log = main.proc().output();
    assert!(log.contains("chmod 600"), "{log}");
    let machines = said(&sandbox, &main, &["machines"]).await.stdout;
    assert!(machines.contains("own link key"), "{machines}");

    mode(0o600);
    answers(&sandbox, &main).await;
    let (_, status) = ask(&sandbox.socket(), "GET", "/v1/status").await;
    assert_eq!(status.get("problems"), None);
}

#[tokio::test]
async fn a_front_door_that_is_missing_stops_only_itself() {
    let sandbox = Sandbox::new();
    let (door, port) = (sandbox.at("door/engine.sock"), free_port());
    let over = |user: &str| {
        json!({
            "http": { "enabled": false },
            "door": { "socket": door, "user": user },
        })
    };
    let owner = json!({ "owner": "alex@example.com" });
    let account = std::env::var("USER").unwrap_or_else(|_| "root".into());
    for (user, why) in [
        ("no-such-account", "there is no account no-such-account"),
        (account.as_str(), "There is no directory"),
    ] {
        let server = sandbox
            .server_on(port, merged(over(user), owner.clone()))
            .await;
        let (_, status) = ask(&sandbox.socket(), "GET", "/v1/status").await;
        let problem = status["problems"][0].as_str().expect("a problem");
        assert!(problem.contains(why), "{problem}");
        assert!(status["dashboardUrl"].is_null());
        let text = said(&sandbox, &server, &["status"]).await.stdout;
        assert!(text.contains(why), "{text}");
        assert!(server.proc().output().contains(why));
        // Nobody gets in another way instead.
        assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
        server.stop().await;
    }
}

/// The Mac app's engine writes its own log, which nobody else keeps small.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn the_log_of_the_service_stays_small_while_it_runs() {
    let sandbox = Sandbox::new();
    let config = sandbox.write_config(&sandbox.settings(free_port(), json!({})));
    sandbox.spawn_with(
        &["serve", "--config", &config, "--look-every", "100"],
        &[("SHELL", "/bin/sh"), ("SWITCHBOARD_SERVICE", "1")],
        None,
    );
    let logs = sandbox.root.join("home/Library/Logs/Switchboard");
    let log = logs.join("engine.log");
    until("the server", 15_000, async || {
        sandbox.socket().exists().then_some(())
    })
    .await;
    // As an agent that fills it.
    let writer = std::fs::OpenOptions::new().append(true).open(&log);
    let mut writer = writer.expect("the log");
    std::io::Write::write_all(&mut writer, &vec![b'x'; 11 << 20]).expect("written");
    until("it to be emptied", 10_000, async || {
        let size = std::fs::metadata(&log).ok()?.len();
        (size < 1 << 20).then_some(())
    })
    .await;
    std::io::Write::write_all(&mut writer, b"still here").expect("written");
    let text = std::fs::read_to_string(&log).expect("the log");
    assert!(text.ends_with("still here"));
    assert!(
        std::fs::metadata(logs.join("engine.log.1"))
            .expect("the old one")
            .len()
            > 10 << 20
    );
}
