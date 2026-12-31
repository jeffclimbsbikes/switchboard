use blackbox::{Sandbox, free_port};
use serde_json::{Value, json};

const COMMANDS: [&str; 9] = [
    "serve", "stdio", "check", "setup", "add", "control", "machines", "grants", "archive",
];

fn installed() -> Value {
    json!({ "claude": { "driver": "claude", "executable": "/bin/sh" } })
}

fn line(text: &str, starts: &str, ends: &str) -> bool {
    text.lines()
        .any(|l| l.find(starts).is_some_and(|at| l[at..].contains(ends)))
}

#[tokio::test]
async fn help_prints_usage_and_succeeds() {
    let sandbox = Sandbox::new();
    for args in [&["--help"][..], &["-h"], &[]] {
        let out = sandbox.cli(args).await;
        assert_eq!(out.code, Some(0), "{args:?}");
        for command in COMMANDS {
            assert!(out.stdout.contains(command), "{args:?} lacks {command}");
        }
    }
}

#[tokio::test]
async fn an_unknown_command_exits_2_with_usage() {
    let sandbox = Sandbox::new();
    let config = sandbox.write_config(&sandbox.settings(free_port(), json!({})));
    let out = sandbox.cli(&["frobnicate", "--config", &config]).await;
    assert_eq!(out.code, Some(2));
    assert!(out.stderr.contains("usage: switchboard"), "{}", out.stderr);
}

#[tokio::test]
async fn an_unknown_option_fails_and_names_it() {
    let sandbox = Sandbox::new();
    let out = sandbox.cli(&["check", "--frobnicate"]).await;
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.contains("--frobnicate"), "{}", out.stderr);
}

#[tokio::test]
async fn a_missing_config_is_named() {
    let sandbox = Sandbox::new();
    let nowhere = sandbox.at("nowhere.toml");
    for command in ["serve", "check", "grants"] {
        let out = sandbox.cli(&[command, "--config", &nowhere]).await;
        assert_eq!(out.code, Some(1), "{command}");
        assert!(out.stderr.contains(&nowhere), "{command}: {}", out.stderr);
    }
}

#[tokio::test]
async fn a_config_that_is_not_toml_fails() {
    let sandbox = Sandbox::new();
    let config = sandbox.file("bad.toml", "listen = [");
    let out = sandbox.cli(&["serve", "--config", &config]).await;
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.to_uppercase().contains("TOML"), "{}", out.stderr);
}

#[tokio::test]
async fn an_invalid_config_names_every_bad_setting() {
    let sandbox = Sandbox::new();
    let settings = sandbox.settings(1, json!({ "max_wait": "soon", "agents": {} }));
    let config = sandbox.write_config(&settings);
    let out = sandbox.cli(&["serve", "--config", &config]).await;
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.contains("max_wait"), "{}", out.stderr);
    assert!(out.stderr.contains("agents"), "{}", out.stderr);
}

#[tokio::test]
async fn refuses_to_serve_without_sign_in_on_a_public_address() {
    let sandbox = Sandbox::new();
    let port = free_port();
    let settings = sandbox.settings(port, json!({ "listen": format!("0.0.0.0:{port}") }));
    let config = sandbox.write_config(&settings);
    let out = sandbox.cli(&["serve", "--config", &config]).await;
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.contains("loopback"), "{}", out.stderr);
}

#[tokio::test]
async fn finds_its_config_through_the_variable_and_in_home() {
    let sandbox = Sandbox::new();
    let settings = sandbox.settings(free_port(), json!({ "agents": installed() }));
    let config = sandbox.write_config(&settings);
    let found = sandbox
        .cli_with(&["check"], &[("SWITCHBOARD_CONFIG", &config)])
        .await;
    assert_eq!(found.code, Some(0), "{found:?}");
    sandbox.dir("home/.config/switchboard");
    sandbox.file("home/.config/switchboard/config.toml", "nonsense = [");
    let out = sandbox.cli(&["check"]).await;
    assert_eq!(out.code, Some(1));
    assert!(out.stderr.to_uppercase().contains("TOML"), "{}", out.stderr);
}

#[tokio::test]
async fn check_passes_when_the_executable_and_workspace_exist() {
    let sandbox = Sandbox::new();
    let settings = sandbox.settings(free_port(), json!({ "agents": installed() }));
    let config = sandbox.write_config(&settings);
    let out = sandbox.cli(&["check", "--config", &config]).await;
    assert_eq!(out.code, Some(0), "{out:?}");
    assert!(line(&out.stdout, "agent claude: ", "✓"), "{}", out.stdout);
    assert!(line(&out.stdout, "workspace ws: ", "✓"), "{}", out.stdout);
}

#[tokio::test]
async fn check_fails_and_says_which_executable_is_missing() {
    let sandbox = Sandbox::new();
    let mut agents = installed();
    agents["other"] = json!({ "driver": "acp", "command": ["switchboard-no-such-agent", "acp"] });
    let settings = sandbox.settings(free_port(), json!({ "agents": agents }));
    let config = sandbox.write_config(&settings);
    let out = sandbox.cli(&["check", "--config", &config]).await;
    assert_eq!(out.code, Some(1));
    assert!(
        line(&out.stdout, "agent other: ", "switchboard-no-such-agent ✗"),
        "{}",
        out.stdout
    );
    assert!(line(&out.stdout, "agent claude: ", "✓"), "{}", out.stdout);
}

#[tokio::test]
async fn check_fails_and_says_which_workspace_is_missing() {
    let sandbox = Sandbox::new();
    let over = json!({ "agents": installed(), "workspaces": { "gone": sandbox.at("gone") } });
    let config = sandbox.write_config(&sandbox.settings(free_port(), over));
    let out = sandbox.cli(&["check", "--config", &config]).await;
    assert_eq!(out.code, Some(1));
    assert!(line(&out.stdout, "workspace gone: ", "✗"), "{}", out.stdout);
}

#[tokio::test]
async fn grants_on_a_fresh_install_lists_nothing_and_revokes_nothing() {
    let sandbox = Sandbox::new();
    let config = sandbox.write_config(&sandbox.settings(free_port(), json!({})));
    let list = sandbox.cli(&["grants", "--config", &config]).await;
    assert_eq!(
        (list.code, list.stdout.as_str()),
        (Some(0), "no active grants\n")
    );
    let revoke = sandbox
        .cli(&["grants", "--revoke", "--config", &config])
        .await;
    assert_eq!(
        (revoke.code, revoke.stdout.as_str()),
        (Some(0), "revoked 0 token(s)\n")
    );
}

#[tokio::test]
async fn a_config_with_a_removed_setting_is_refused() {
    let sandbox = Sandbox::new();
    let claude = |extra: &str, value: &str| json!({ "agents": { "claude": { "driver": "claude", extra: value } } });
    let cases = [
        ("run_as", claude("run_as", "nobody")),
        ("host", claude("host", "build-box")),
        (
            "host",
            json!({ "workspaces": { "ws": { "path": "/srv/code", "host": "build-box" } } }),
        ),
        (
            "users",
            json!({ "users": { "sam@example.com": { "agents": ["claude"] } } }),
        ),
        (
            "peers",
            json!({ "peers": [{ "id": "a", "url": "https://127.0.0.1:1", "ca": "ca", "cert": "cert", "key": "key" }] }),
        ),
        (
            "peer_server",
            json!({ "peer_server": { "listen": "127.0.0.1:1", "client_ca": "ca", "cert": "c", "key": "k" } }),
        ),
        (
            "user",
            json!({ "machine_clients": { "bot": {
                "token_file": "/tmp/token", "agents": ["claude"], "workspaces": ["ws"], "user": "sam@example.com",
            } } }),
        ),
    ];
    for (name, over) in cases {
        let config = sandbox.write_config(&sandbox.settings(free_port(), over));
        for command in ["serve", "check"] {
            let out = sandbox.cli(&[command, "--config", &config]).await;
            assert_eq!(out.code, Some(1), "{command} with {name}");
            assert!(out.stderr.contains(name), "{command}: {}", out.stderr);
        }
    }
}
