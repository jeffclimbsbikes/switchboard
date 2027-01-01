//! Two or more switchboards on this computer, paired the way a person does it.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::{Proc, Sandbox, Server, free_port, merged, until};

/// The settings of the switchboard that controls others.
pub fn front_settings() -> Value {
    json!({ "link": { "name": "main", "listen": format!("127.0.0.1:{}", free_port()) } })
}

pub struct Machine {
    pub port: u16,
    pub server: Server,
    pub socket: PathBuf,
}

/// A second switchboard with its own state, listening for a main one.
pub async fn start_machine(sandbox: &Sandbox, name: &str, over: Value) -> Machine {
    let port = free_port();
    let state = sandbox.dir(&format!("{name}-state"));
    let settings = json!({
        "state_dir": state,
        "http": { "enabled": false },
        "link": { "name": name, "listen": format!("127.0.0.1:{port}") },
        "agents": { "claude": { "driver": "claude", "description": format!("runs on {name}") } },
        "workspaces": { "ws": sandbox.dir(&format!("{name}-ws")) },
    });
    let server = sandbox.server(merged(settings, over)).await;
    Machine {
        port,
        server,
        socket: PathBuf::from(state).join("control.sock"),
    }
}

fn is_code(word: &str) -> bool {
    word.len() == 14
        && word.bytes().enumerate().all(|(i, b)| match i {
            4 | 9 => b == b'-',
            _ => b.is_ascii_digit() || b.is_ascii_uppercase(),
        })
}

pub async fn open_code(sandbox: &Sandbox, machine: &Machine) -> String {
    let out = sandbox
        .cli(&["control", "open", "--config", &machine.server.config])
        .await;
    out.stdout
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_ascii_alphanumeric()))
        .find(|word| is_code(word))
        .unwrap_or_else(|| panic!("control open showed no code: {out:?}"))
        .to_owned()
}

pub fn add(sandbox: &Sandbox, main: &Server, machine: &Machine, code: &str) -> Proc {
    let address = format!("127.0.0.1:{}", machine.port);
    sandbox.spawn_with(
        &["add", &address, "--config", &main.config],
        &[],
        Some(&format!("{code}\n")),
    )
}

/// Pairs through the command line, as a person at two terminals would.
pub async fn pair(sandbox: &Sandbox, main: &Server, machine: &Machine) {
    let code = open_code(sandbox, machine).await;
    let adding = add(sandbox, main, machine, &code);
    until("the request to show on the machine", 10_000, async || {
        if adding.result().is_some() {
            panic!("add ended early:\n{}", adding.output());
        }
        let out = sandbox
            .cli(&["control", "--json", "--config", &machine.server.config])
            .await;
        let shown: Value = serde_json::from_str(&out.stdout).expect("JSON");
        shown.get("request").filter(|r| !r.is_null()).map(drop)
    })
    .await;
    let allowed = sandbox
        .cli(&["control", "allow", "--config", &machine.server.config])
        .await;
    assert_eq!(allowed.code, Some(0), "control allow: {}", allowed.stderr);
    let exit = adding.exited().await;
    assert_eq!(exit.code, Some(0), "add:\n{}", adding.output());
}
