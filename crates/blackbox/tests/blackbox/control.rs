use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::{Duration, Instant};

use blackbox::{
    EXIT_OK, Mcp, Sandbox, Server, ask, events, free_port, front_settings, listening, pair,
    start_machine, status, until,
};
use rustix::process::Signal;
use serde_json::{Map, Value, json};

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test/fixtures/control")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).expect("a fixture")).expect("JSON")
}

/// Every field of `actual` is one the fixture has, of the same type; `null` stands for any of them.
fn shaped(actual: &Value, example: &Value, at: &str) {
    match (actual, example) {
        (Value::Null, _) | (_, Value::Null) => {}
        (Value::Array(actual), Value::Array(items)) => {
            if items.is_empty() {
                return;
            }
            let merged = if items[0].is_object() {
                let fields = items.iter().filter_map(Value::as_object).flatten();
                Value::Object(
                    fields
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect::<Map<_, _>>(),
                )
            } else {
                items[0].clone()
            };
            for (i, item) in actual.iter().enumerate() {
                shaped(item, &merged, &format!("{at}[{i}]"));
            }
        }
        (Value::Object(actual), Value::Object(example)) => {
            for (key, value) in actual {
                let sample = example
                    .get(key)
                    .unwrap_or_else(|| panic!("{at}.{key} is not in the fixture"));
                shaped(value, sample, &format!("{at}.{key}"));
            }
        }
        _ => assert_eq!(
            std::mem::discriminant(actual),
            std::mem::discriminant(example),
            "{at}: {actual} is not like {example}"
        ),
    }
}

fn claude(sandbox: &Sandbox, name: &str, logged_in: bool) -> String {
    sandbox.script(
        &format!("bin/{name}"),
        &format!("echo '{{\"loggedIn\": {logged_in}}}'"),
    )
}

/// An ACP agent that never says hello, so its session stays `starting` until `release`.
struct Silent {
    agents: Value,
    open: String,
}

impl Silent {
    fn new(sandbox: &Sandbox) -> Self {
        let open = sandbox.at("release");
        let command = sandbox.script(
            "bin/silent",
            &format!("while [ ! -f '{open}' ]; do sleep 0.1; done"),
        );
        Self {
            agents: json!({ "silent": { "driver": "acp", "command": [command] } }),
            open,
        }
    }

    fn release(&self) {
        std::fs::write(&self.open, "").expect("released");
    }
}

/// Starts a session without waiting for the answer.
async fn occupy(client: Mcp, args: Value) {
    tokio::spawn(async move {
        let _ = client.try_call("start", args).await;
    });
}

fn working(status: &Value) -> u64 {
    status["counts"]["working"].as_u64().unwrap_or_default()
}

fn nothing() -> Value {
    json!({ "working": 0, "needsYou": 0, "idle": 0 })
}

fn len(value: &Value) -> usize {
    value.as_array().map_or(0, Vec::len)
}

async fn reachable(socket: &Path) {
    until("the machine to answer", 10_000, async || {
        (status(socket).await["machines"][0]["reachable"] == true).then_some(())
    })
    .await;
}

#[tokio::test]
async fn only_its_owner_can_reach_the_socket_and_it_goes_away_with_the_engine() {
    let sandbox = Sandbox::new();
    let server = sandbox.server(json!({})).await;
    listening(&sandbox.socket()).await;
    let mode = std::fs::metadata(sandbox.socket())
        .expect("socket")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    server.stop().await;
    assert!(!sandbox.socket().exists());
}

#[tokio::test]
async fn status_has_the_fixtures_shape_and_counts_nothing_on_a_fresh_engine() {
    let sandbox = Sandbox::new();
    let server = sandbox.server(json!({})).await;
    listening(&sandbox.socket()).await;
    let (code, body) = ask(&sandbox.socket(), "GET", "/v1/status").await;
    assert_eq!(code, 200);
    let example = fixture("status.json");
    shaped(&body, &example, "body");
    // Nobody controls this one, nobody asks to and nothing is wrong, so those are left out.
    let mut expected: Vec<&String> = example
        .as_object()
        .expect("an object")
        .keys()
        .filter(|k| !["upstream", "request", "problems"].contains(&k.as_str()))
        .collect();
    let mut keys: Vec<&String> = body.as_object().expect("an object").keys().collect();
    expected.sort();
    keys.sort();
    assert_eq!(keys, expected);
    assert_eq!(body["api"], 1);
    assert!(body["pid"].is_number());
    assert_eq!(body["service"], false);
    assert_eq!(body["state"], "running");
    assert_eq!(body["dashboardUrl"], format!("{}/dashboard", server.url()));
    assert_eq!(body["counts"], nothing());
    assert_eq!(body["sessions"], json!([]));
    assert_eq!(body["machines"], json!([]));
    let (code, body) = ask(&sandbox.socket(), "GET", "/v1/nothing").await;
    assert_eq!(code, 404);
    assert_eq!(body["error"], "not_found");
    assert!(body["message"].is_string());
}

#[tokio::test]
async fn the_dashboard_link_uses_public_url_when_there_is_one() {
    let sandbox = Sandbox::new();
    sandbox
        .server(json!({
            "public_url": "https://switchboard.example.com/",
            "auth": {
                "login": "cloudflare-access",
                "team": "example",
                "aud": "aud",
                "allow": ["alex@example.com"],
            },
        }))
        .await;
    listening(&sandbox.socket()).await;
    assert_eq!(
        status(&sandbox.socket()).await["dashboardUrl"],
        "https://switchboard.example.com/dashboard"
    );
}

#[tokio::test]
async fn status_says_when_a_machine_stops_answering_and_who_controls_a_machine() {
    let sandbox = Sandbox::new();
    let machine = start_machine(&sandbox, "a", json!({})).await;
    let main = sandbox.server(front_settings()).await;
    pair(&sandbox, &main, &machine).await;
    listening(&sandbox.socket()).await;
    reachable(&sandbox.socket()).await;
    assert_eq!(
        status(&sandbox.socket()).await["machines"],
        json!([{ "name": "a", "reachable": true }])
    );
    let below = status(&machine.socket).await;
    assert_eq!(below["upstream"]["name"], "main");
    shaped(&below, &fixture("status.json"), "body");
    let stream = events(&sandbox.socket());
    machine.server.kill9().await;
    let down = stream
        .next("an event for the lost machine", 20_000, 0, |s| {
            s["machines"][0]["reachable"] == false
        })
        .await;
    assert_eq!(down["machines"][0]["name"], "a");
    assert!(down["machines"][0]["reason"].is_string(), "{down}");
    assert_eq!(len(&down["machines"]), 1);
    shaped(&down, &fixture("status.json"), "body");
}

#[tokio::test]
async fn the_socket_is_served_with_the_web_listener_off() {
    let sandbox = Sandbox::new();
    let machine = start_machine(&sandbox, "a", json!({})).await;
    assert_eq!(status(&machine.socket).await["dashboardUrl"], Value::Null);
}

#[tokio::test]
async fn replaces_the_socket_a_killed_engine_left_behind() {
    let sandbox = Sandbox::new();
    let server = sandbox.server(json!({})).await;
    listening(&sandbox.socket()).await;
    server.kill9().await;
    assert!(sandbox.socket().exists());
    server.start(&sandbox).await;
    listening(&sandbox.socket()).await;
    server.stop().await;
    std::fs::write(sandbox.socket(), "left over").expect("a file in the way");
    server.start(&sandbox).await;
    listening(&sandbox.socket()).await;
}

fn millis(timestamp: &Value) -> u128 {
    // RFC 3339 in UTC, as the engine writes it.
    let text = timestamp.as_str().expect("a timestamp");
    let number = |range: std::ops::Range<usize>| text[range].parse::<i64>().expect("digits");
    let (year, month, day) = (number(0..4), number(5..7), number(8..10));
    let year = if month <= 2 { year - 1 } else { year };
    let era_day = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = year * 365 + year / 4 - year / 100 + year / 400 + era_day - 719_468;
    let seconds = days * 86_400 + number(11..13) * 3_600 + number(14..16) * 60 + number(17..19);
    u128::try_from(seconds).expect("after 1970") * 1_000
}

fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock")
        .as_millis()
}

#[tokio::test]
async fn a_session_being_worked_on_shows_in_status_and_on_the_event_stream() {
    let sandbox = Sandbox::new();
    let silent = Silent::new(&sandbox);
    let server = sandbox.server(json!({ "agents": silent.agents })).await;
    listening(&sandbox.socket()).await;
    let stream = events(&sandbox.socket());
    let first = stream.next("the first event", 1_000, 0, |_| true).await;
    assert!(stream.content_type().contains("text/event-stream"));
    assert_eq!(first["sessions"], json!([]));

    let before = now_millis();
    let args = json!({ "prompt": "tidy the garden shed" });
    occupy(server.client().await, args).await;
    let busy = stream
        .next("an event with the session", 4_000, 0, |s| {
            len(&s["sessions"]) > 0
        })
        .await;
    shaped(&busy, &fixture("status.json"), "body");
    assert_eq!(
        busy["counts"],
        json!({ "working": 1, "needsYou": 0, "idle": 0 })
    );
    assert_eq!(busy["sessions"][0]["title"], "tidy the garden shed");
    assert_eq!(busy["sessions"][0]["agent"], "silent");
    assert_eq!(busy["sessions"][0]["state"], "starting");
    assert!(millis(&busy["sessions"][0]["since"]) + 2_000 >= before);
    silent.release();
    stream
        .next("the session to leave the list", 4_000, 1, |s| {
            len(&s["sessions"]) == 0
        })
        .await;
}

async fn busy(sandbox: &Sandbox, silent: &Silent) -> Server {
    let server = sandbox.server(json!({ "agents": silent.agents })).await;
    listening(&sandbox.socket()).await;
    occupy(server.client().await, json!({ "prompt": "something slow" })).await;
    until("the session", 10_000, async || {
        (working(&status(&sandbox.socket()).await) == 1).then_some(())
    })
    .await;
    server
}

#[tokio::test]
async fn restart_drains_like_sigterm_can_be_asked_twice_and_exits_0() {
    let sandbox = Sandbox::new();
    let silent = Silent::new(&sandbox);
    let server = busy(&sandbox, &silent).await;
    let stream = events(&sandbox.socket());
    for _ in 0..2 {
        assert_eq!(
            ask(&sandbox.socket(), "POST", "/v1/restart").await,
            (202, json!({ "state": "finishing" }))
        );
    }
    stream
        .next("finishing", 4_000, 0, |s| s["state"] == "finishing")
        .await;
    assert_eq!(status(&sandbox.socket()).await["state"], "finishing");
    assert_eq!(server.proc().result(), None);

    silent.release();
    assert_eq!(server.proc().exited().await, EXIT_OK);
    until("the stream to end", 10_000, async || {
        stream.ended().then_some(())
    })
    .await;
    assert!(!sandbox.socket().exists());
}

#[tokio::test]
async fn sigterm_joins_a_restarts_drain_and_only_a_second_signal_cuts_it_short() {
    let sandbox = Sandbox::new();
    let silent = Silent::new(&sandbox);
    let server = busy(&sandbox, &silent).await;
    assert_eq!(ask(&sandbox.socket(), "POST", "/v1/restart").await.0, 202);

    server.proc().signal(Signal::TERM);
    blackbox::sleep(750).await;
    assert_eq!(server.proc().result(), None);
    assert_eq!(status(&sandbox.socket()).await["state"], "finishing");

    server.proc().signal(Signal::TERM);
    assert_eq!(server.proc().exited().await.code, Some(1));
    silent.release();
}

#[tokio::test]
async fn leaves_out_the_sessions_of_a_machine_that_stops_answering() {
    let sandbox = Sandbox::new();
    let silent = Silent::new(&sandbox);
    let machine = start_machine(&sandbox, "a", json!({ "agents": silent.agents })).await;
    let main = sandbox.server(front_settings()).await;
    pair(&sandbox, &main, &machine).await;
    listening(&sandbox.socket()).await;
    let client = main.client().await;
    reachable(&sandbox.socket()).await;
    let args = json!({ "prompt": "far away", "agent": "a/silent", "workspace": "a/ws" });
    occupy(client, args).await;
    let stream = events(&sandbox.socket());
    let there = stream
        .next("the machine's session", 20_000, 0, |s| {
            len(&s["sessions"]) == 1
        })
        .await;
    assert_eq!(there["sessions"][0]["host"], "a");
    assert_eq!(there["sessions"][0]["state"], "starting");
    assert_eq!(working(&there), 1);

    machine.server.kill9().await;
    stream
        .next("it to go", 20_000, 0, |s| {
            s["machines"][0]["reachable"] == false && len(&s["sessions"]) == 0
        })
        .await;
    assert_eq!(status(&sandbox.socket()).await["counts"], nothing());
    silent.release();
}

#[tokio::test]
async fn restart_with_nothing_running_exits_0() {
    let sandbox = Sandbox::new();
    let server = sandbox.server(json!({})).await;
    listening(&sandbox.socket()).await;
    assert_eq!(ask(&sandbox.socket(), "POST", "/v1/restart").await.0, 202);
    assert_eq!(server.proc().exited().await, EXIT_OK);
}

async fn checks(sandbox: &Sandbox) -> Value {
    listening(&sandbox.socket()).await;
    let (code, body) = ask(&sandbox.socket(), "GET", "/v1/checks").await;
    assert_eq!(code, 200);
    shaped(&body, &fixture("checks.json"), "body");
    body
}

fn by_id<'a>(list: &'a Value, id: &str) -> &'a Value {
    list.as_array()
        .and_then(|all| all.iter().find(|a| a["id"] == id))
        .unwrap_or_else(|| panic!("no {id} in {list}"))
}

#[tokio::test]
async fn checks_report_what_is_really_on_disk() {
    let sandbox = Sandbox::new();
    let signed_in = claude(&sandbox, "claude-in", true);
    let signed_out = claude(&sandbox, "claude-out", false);
    let stale = sandbox.script(
        "bin/claude-stale",
        r#"echo '{"loggedIn": false, "storedClaudeAiLogin": true}'"#,
    );
    let locked = sandbox.dir("locked");
    let on_path = sandbox.script("path/claude", r#"echo '{"loggedIn": true}'"#);
    sandbox.prepend_path(Path::new(&sandbox.at("path")));
    sandbox.dir("locked/inside");
    let server = sandbox
        .server(json!({
            "agents": {
                "in": { "driver": "claude", "executable": signed_in },
                "out": { "driver": "claude", "executable": signed_out },
                "stale": { "driver": "claude", "executable": stale },
                "gone": { "driver": "claude", "executable": sandbox.at("no-claude") },
                "bundled": { "driver": "claude" },
                "acp": { "driver": "acp", "command": ["sh", "acp"] },
                "missing": { "driver": "acp", "command": ["switchboard-no-such-agent"] },
            },
            "workspaces": {
                "here": sandbox.dir("here"),
                "old": sandbox.at("old"),
                "file": sandbox.file("plain", ""),
                "locked": sandbox.at("locked/inside"),
            },
        }))
        .await;
    let mode = |mode| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(mode));
    mode(0o000).expect("locked");
    let body = checks(&sandbox).await;
    mode(0o700).expect("unlocked, so that it can be removed");
    assert_eq!(body["config"]["path"], server.config);
    let warnings = &body["config"]["warnings"];
    // This server has its web port on and no sign-in.
    assert_eq!(len(warnings), 2, "{warnings}");
    assert!(
        warnings[0]
            .as_str()
            .is_some_and(|w| w.contains("is open without sign-in")),
        "{warnings}"
    );
    assert!(
        warnings[1]
            .as_str()
            .is_some_and(|w| w.starts_with("agent gone: Claude Code was not found")),
        "{warnings}"
    );
    let agent = |id| by_id(&body["agents"], id);
    assert_eq!(agent("in")["driver"], "claude");
    assert_eq!(agent("in")["executable"], signed_in);
    assert_eq!(agent("in")["signedIn"], true);
    assert_eq!(agent("out")["executable"], signed_out);
    assert_eq!(agent("out")["signedIn"], false);
    assert_eq!(agent("stale")["executable"], stale);
    assert_eq!(agent("stale")["signedIn"], Value::Null);
    assert_eq!(agent("gone")["executable"], Value::Null);
    assert_eq!(agent("gone")["signedIn"], Value::Null);
    assert_eq!(agent("bundled")["executable"], on_path);
    assert_eq!(agent("bundled")["signedIn"], true);
    let sh = agent("acp")["executable"].as_str().expect("sh");
    assert!(sh.starts_with('/') && sh.ends_with("sh"), "{sh}");
    assert_eq!(agent("acp")["signedIn"], Value::Null);
    assert_eq!(agent("missing")["executable"], Value::Null);
    assert_eq!(agent("missing")["signedIn"], Value::Null);
    let state = |id| &by_id(&body["workspaces"], id)["state"];
    assert_eq!(state("here"), "ok");
    assert_eq!(state("old"), "missing");
    assert_eq!(state("file"), "missing");
    assert_eq!(state("locked"), "unreadable");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn full_disk_access_is_whether_the_privacy_database_opens() {
    let sandbox = Sandbox::new();
    sandbox.server(json!({})).await;
    assert_eq!(checks(&sandbox).await["fullDiskAccess"], Value::Null);
    sandbox.dir("home/Library/Application Support/com.apple.TCC");
    let file = sandbox.file("home/Library/Application Support/com.apple.TCC/TCC.db", "");
    assert_eq!(checks(&sandbox).await["fullDiskAccess"], "granted");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).expect("locked");
    assert_eq!(checks(&sandbox).await["fullDiskAccess"], "missing");
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn full_disk_access_does_not_apply_off_macos() {
    let sandbox = Sandbox::new();
    sandbox.server(json!({})).await;
    assert_eq!(checks(&sandbox).await["fullDiskAccess"], Value::Null);
}

/// `serve` as launchd starts it: a bare `PATH`, and `shell` as the login shell.
async fn serve_as_service(sandbox: &Sandbox, shell: &str) -> blackbox::Proc {
    let agents = json!({ "tool": { "driver": "acp", "command": ["mytool"] } });
    let settings = sandbox.settings(free_port(), json!({ "agents": agents }));
    let config = sandbox.write_config(&settings);
    let proc = sandbox.spawn_with(
        &["serve", "--config", &config],
        &[
            ("PATH", "/usr/bin:/bin"),
            ("SHELL", shell),
            ("SWITCHBOARD_SERVICE", "1"),
        ],
        None,
    );
    // Past the 30 s a service gives its login shell.
    until("the server", 60_000, async || {
        sandbox.socket().exists().then_some(())
    })
    .await;
    proc
}

#[tokio::test]
async fn a_service_takes_path_from_the_login_shell_whatever_else_the_shell_prints() {
    let sandbox = Sandbox::new();
    let tool = sandbox.script("custom/mytool", "exit 0");
    let shell = sandbox.script(
        "bin/noisy",
        &format!(
            "echo 'welcome back!'\nsleep 60 &\nPATH='{}':$PATH; export PATH\neval \"$2\"\necho bye",
            sandbox.at("custom")
        ),
    );
    serve_as_service(&sandbox, &shell).await;
    assert_eq!(checks(&sandbox).await["agents"][0]["executable"], tool);
    assert_eq!(status(&sandbox.socket()).await["service"], true);
}

#[tokio::test]
async fn agents_are_not_told_that_a_service_manager_runs_the_engine() {
    let sandbox = Sandbox::new();
    let dump = |name: &str| {
        let file = sandbox.at(&format!("{name}.env"));
        sandbox.script(
            &format!("bin/{name}"),
            &format!("env > '{file}.tmp'\nmv '{file}.tmp' '{file}'\nsleep 1"),
        )
    };
    let port = free_port();
    let agents = json!({
        "claude": { "driver": "claude", "executable": dump("claude") },
        "acp": { "driver": "acp", "command": [dump("acp")] },
    });
    let config = sandbox.write_config(&sandbox.settings(port, json!({ "agents": agents })));
    let quiet = sandbox.script("bin/quiet", "eval \"$2\"");
    sandbox.spawn_with(
        &["serve", "--config", &config],
        &[("SHELL", &quiet), ("SWITCHBOARD_SERVICE", "1")],
        None,
    );
    listening(&sandbox.socket()).await;
    let url = format!("http://127.0.0.1:{port}");
    for agent in ["claude", "acp"] {
        let client = Mcp::connect(&url, None).await;
        occupy(client, json!({ "prompt": "hi", "agent": agent })).await;
        let file = sandbox.at(&format!("{agent}.env"));
        let env = until(&format!("the {agent} agent to start"), 20_000, async || {
            std::fs::read_to_string(&file).ok()
        })
        .await;
        assert!(env.contains("SWITCHBOARD_SESSION="), "{env}");
        assert!(!env.contains("SWITCHBOARD_SERVICE"), "{env}");
    }
}

#[tokio::test]
async fn a_service_gives_up_on_a_shell_that_hangs_and_looks_in_the_usual_places() {
    let sandbox = Sandbox::new();
    let tool = sandbox.script("home/.local/bin/mytool", "exit 0");
    let pid = sandbox.at("shell-child");
    let shell = sandbox.script(
        "bin/hanging",
        &format!("sleep 60 &\necho $! > '{pid}'\nwait"),
    );
    let began = Instant::now();
    let proc = serve_as_service(&sandbox, &shell).await;
    let waited = began.elapsed();
    assert!(
        (Duration::from_secs(25)..Duration::from_secs(55)).contains(&waited),
        "{waited:?}"
    );
    assert_eq!(checks(&sandbox).await["agents"][0]["executable"], tool);
    // On a Mac a service's output goes to a log file.
    let log = sandbox.at("home/Library/Logs/Switchboard/engine.log");
    let said = std::fs::read_to_string(log).unwrap_or_else(|_| proc.stderr());
    assert!(said.contains("login shell"), "{said}");
    let child = std::fs::read_to_string(pid).expect("a pid");
    let child =
        rustix::process::Pid::from_raw(child.trim().parse().expect("a number")).expect("a pid");
    until("the shell's own child to be killed", 10_000, async || {
        rustix::process::test_kill_process(child)
            .is_err()
            .then_some(())
    })
    .await;
}

const BARE: [(&str, &str); 2] = [("PATH", "/usr/bin:/bin"), ("SHELL", "/bin/sh")];

#[tokio::test]
async fn paths_answers_without_a_config_or_an_engine() {
    let sandbox = Sandbox::new();
    let out = sandbox.cli(&["paths", "--json"]).await;
    assert_eq!(out.code, Some(0));
    let home = sandbox.at("home");
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).expect("JSON"),
        json!({
            "config": format!("{home}/.config/switchboard/config.toml"),
            "configExists": false,
            "stateDir": format!("{home}/.local/state/switchboard"),
            "socket": format!("{home}/.local/state/switchboard/control.sock"),
        })
    );
}

#[tokio::test]
async fn paths_follows_the_configs_state_dir_also_in_a_config_that_would_not_serve() {
    let sandbox = Sandbox::new();
    sandbox.file("partial.toml", "state_dir = \"~/elsewhere\"");
    let out = sandbox
        .cli(&["paths", "--json", "--config", "partial.toml"])
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&out.stdout).expect("JSON"),
        json!({
            "config": sandbox.at("partial.toml"),
            "configExists": true,
            "stateDir": sandbox.at("home/elsewhere"),
            "socket": sandbox.at("home/elsewhere/control.sock"),
        })
    );
}

#[tokio::test]
async fn a_typo_in_the_config_does_not_hide_the_running_engine() {
    let sandbox = Sandbox::new();
    let config = sandbox.write_config(&sandbox.settings(free_port(), json!({})));
    sandbox.spawn(&["serve", "--config", &config]);
    listening(&sandbox.socket()).await;
    let written = std::fs::read_to_string(&config).expect("config");
    std::fs::write(
        &config,
        format!("{written}\n[agents.new]\ndriver = \"claude\n"),
    )
    .expect("broken");
    let paths = sandbox.cli(&["paths", "--json", "--config", &config]).await;
    assert_eq!(paths.code, Some(0));
    let paths: Value = serde_json::from_str(&paths.stdout).expect("JSON");
    assert_eq!(paths["socket"], sandbox.socket().to_string_lossy().as_ref());
    let status = sandbox.cli(&["status", "--config", &config]).await;
    assert_eq!(status.code, Some(0), "{status:?}");
}

#[tokio::test]
async fn status_exits_3_when_no_engine_is_running_and_reports_one_that_is() {
    let sandbox = Sandbox::new();
    let config = sandbox.write_config(&sandbox.settings(free_port(), json!({})));
    let none = sandbox.cli(&["status", "--config", &config]).await;
    assert_eq!(none.code, Some(3));
    assert!(none.stderr.contains("not running"), "{}", none.stderr);

    let server = sandbox.server(json!({})).await;
    listening(&sandbox.socket()).await;
    let shown = sandbox
        .cli(&["status", "--json", "--config", &server.config])
        .await;
    assert_eq!(shown.code, Some(0));
    assert_eq!(
        serde_json::from_str::<Value>(&shown.stdout).expect("JSON"),
        status(&sandbox.socket()).await
    );
    let text = sandbox.cli(&["status", "--config", &server.config]).await;
    assert!(text.stdout.contains("running"), "{}", text.stdout);
    assert!(text.stdout.contains("0 working"), "{}", text.stdout);

    server.kill9().await;
    let after = sandbox.cli(&["status", "--config", &server.config]).await;
    assert_eq!(after.code, Some(3));
}

#[tokio::test]
async fn init_writes_a_config_that_check_and_serve_accept_once() {
    let sandbox = Sandbox::new();
    // A home short enough for the default state directory's socket, which the sandbox's own is not on macOS.
    let home = tempfile::Builder::new()
        .prefix("sbh-")
        .tempdir_in("/tmp")
        .expect("a home");
    let home = home.path().to_string_lossy().into_owned();
    let agent = sandbox.script("installed/claude", "echo '{\"loggedIn\": true}'");
    let opencode = sandbox.script("installed/opencode", "exit 0");
    let path = format!("{}:/usr/bin:/bin", sandbox.at("installed"));
    let env = [
        ("HOME", home.as_str()),
        ("PATH", path.as_str()),
        ("SHELL", "/bin/sh"),
    ];
    let ws = sandbox.dir("My Project");
    let other = sandbox.dir("notes");
    let args = ["init", "--workspace", &ws, "--workspace", &other, "--json"];
    let made = sandbox.cli_with(&args, &env).await;
    assert_eq!(made.code, Some(0), "{made:?}");
    let body: Value = serde_json::from_str(&made.stdout).expect("JSON");
    shaped(&body, &fixture("init.json"), "body");
    let config = format!("{home}/.config/switchboard/config.toml");
    assert_eq!(
        body,
        json!({
            "config": config,
            "agents": [
                { "id": "claude", "driver": "claude", "executable": agent },
                { "id": "opencode", "driver": "acp", "executable": opencode },
            ],
            "workspaces": [
                { "id": "My-Project", "path": ws },
                { "id": "notes", "path": other },
            ],
        })
    );
    let written = std::fs::read_to_string(&config).expect("config");
    assert!(written.contains("listen = \"127.0.0.1:8787\""), "{written}");
    assert_eq!(sandbox.cli_with(&["check"], &env).await.code, Some(0));

    let again = sandbox
        .cli_with(&["init", "--workspace", &other], &env)
        .await;
    assert_eq!((again.code, again.stdout.as_str()), (Some(1), ""));
    assert!(again.stderr.contains("already exists"), "{}", again.stderr);
    assert_eq!(std::fs::read_to_string(&config).expect("config"), written);

    std::fs::write(&config, written.replace("8787", &free_port().to_string())).expect("config");
    sandbox.spawn_with(&["serve"], &env, None);
    let socket = Path::new(&home).join(".local/state/switchboard/control.sock");
    listening(&socket).await;
    assert_eq!(status(&socket).await["state"], "running");
}

async fn init_agents(sandbox: &Sandbox, env: &[(&str, &str)]) -> Value {
    let ws = sandbox.dir("ws");
    let out = sandbox
        .cli_with(&["init", "--workspace", &ws, "--json"], env)
        .await;
    let body: Value = serde_json::from_str(&out.stdout).expect("JSON");
    body["agents"].clone()
}

#[tokio::test]
async fn init_finds_agents_in_the_usual_places_a_bare_path_misses() {
    let sandbox = Sandbox::new();
    let agent = sandbox.script("home/.local/bin/claude", "exit 0");
    assert_eq!(
        init_agents(&sandbox, &BARE).await,
        json!([{ "id": "claude", "driver": "claude", "executable": agent }])
    );
}

#[tokio::test]
async fn init_asks_the_login_shell_where_the_agents_are_however_it_was_started() {
    let sandbox = Sandbox::new();
    let agent = sandbox.script("nvm/claude", "exit 0");
    let shell = sandbox.script(
        "bin/login",
        &format!(
            "PATH='{}':$PATH; export PATH\neval \"$2\"",
            sandbox.at("nvm")
        ),
    );
    assert_eq!(
        init_agents(&sandbox, &[BARE[0], ("SHELL", &shell)]).await,
        json!([{ "id": "claude", "driver": "claude", "executable": agent }])
    );
}

/// One sentence on one line: what the Mac app shows as it is.
fn sentence(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_uppercase() || c == '/')
        && text.ends_with(".\n")
        && text.lines().count() == 1
}

#[tokio::test]
async fn init_writes_nothing_without_an_agent_or_with_a_workspace_that_is_not_there() {
    let sandbox = Sandbox::new();
    let config = sandbox.at("new.toml");
    let ws = sandbox.dir("ws");
    let args = ["init", "--config", &config, "--workspace", &ws, "--json"];
    let none = sandbox.cli_with(&args, &BARE).await;
    assert_eq!((none.code, none.stdout.as_str()), (Some(1), ""));
    assert!(sentence(&none.stderr), "{}", none.stderr);
    assert!(
        none.stderr.contains("Nothing was written"),
        "{}",
        none.stderr
    );

    sandbox.script("home/.local/bin/claude", "exit 0");
    let missing = sandbox.at("gone");
    let args = ["init", "--config", &config, "--workspace", &missing];
    let gone = sandbox.cli_with(&args, &BARE).await;
    assert_eq!((gone.code, gone.stdout.as_str()), (Some(1), ""));
    assert!(sentence(&gone.stderr), "{}", gone.stderr);
    assert!(gone.stderr.contains(&missing), "{}", gone.stderr);
    assert!(!Path::new(&config).exists());
}
