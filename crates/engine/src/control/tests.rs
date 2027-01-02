use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};

use super::*;
use crate::config::Config;
use crate::link::{ControlRequest, Sibling, Upstream};
use crate::testing::{StubCore, StubLinks, machine, row, script};
use crate::types::{PendingRequest, Question, SessionState};

struct Rig {
    dir: tempfile::TempDir,
    core: Arc<StubCore>,
    links: Arc<StubLinks>,
    restarts: Arc<AtomicUsize>,
    config: Arc<Config>,
}

impl Rig {
    fn new(extra: &str) -> Self {
        // Short, so the socket path fits what the system allows.
        let dir = tempfile::Builder::new()
            .prefix("sb")
            .tempdir_in("/tmp")
            .unwrap();
        let text = format!(
            "state_dir = \"{}\"\n{extra}\n[agents.claude]\ndriver = \"fake\"\n[workspaces]\napp = \"{}\"\n",
            dir.path().join("state").display(),
            dir.path().display()
        );
        Self {
            config: Arc::new(crate::config::parse::parse(&text).unwrap()),
            dir,
            core: Arc::default(),
            links: Arc::default(),
            restarts: Arc::default(),
        }
    }

    async fn open(&self) -> Control {
        let restarts = self.restarts.clone();
        open(Options {
            config: self.config.clone(),
            config_path: self.dir.path().join("config.toml"),
            core: self.core.clone(),
            links: self.links.clone(),
            problems: Box::new(Vec::new),
            service: false,
            restart: Box::new(move || {
                restarts.fetch_add(1, Ordering::SeqCst);
            }),
        })
        .await
        .unwrap()
    }

    async fn ask(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let reply = client::request(
            &self.config.control_socket(),
            method,
            path,
            body,
            Duration::from_secs(20),
        )
        .await
        .unwrap()
        .expect("running");
        let body = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
        (reply.status, body)
    }

    async fn status(&self) -> Value {
        self.ask("GET", "/v1/status", None).await.1
    }

    async fn events(&self) -> Events {
        let stream = tokio::net::UnixStream::connect(self.config.control_socket())
            .await
            .unwrap();
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(connection);
        let request = http::Request::get("/v1/events")
            .header("host", "switchboard")
            .body(http_body_util::Empty::<bytes::Bytes>::new())
            .unwrap();
        let response = sender.send_request(request).await.unwrap();
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        Events {
            body: response.into_body(),
            buffer: String::new(),
            _sender: sender,
        }
    }
}

struct Events {
    body: hyper::body::Incoming,
    buffer: String,
    _sender: hyper::client::conn::http1::SendRequest<http_body_util::Empty<bytes::Bytes>>,
}

impl Events {
    /// The next event's name and data; `None` once the stream ended.
    async fn next(&mut self) -> Option<(String, Value)> {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..end + 2).collect();
                let field = |name: &str| {
                    block
                        .lines()
                        .find_map(|l| l.strip_prefix(name))
                        .map(str::trim)
                };
                if let (Some(event), Some(data)) = (field("event:"), field("data:")) {
                    return Some((event.to_owned(), serde_json::from_str(data).unwrap()));
                }
                continue;
            }
            let frame = tokio::time::timeout(Duration::from_secs(20), self.body.frame())
                .await
                .expect("an event in time")?
                .ok()?;
            if let Ok(data) = frame.into_data() {
                self.buffer.push_str(&String::from_utf8_lossy(&data));
            }
        }
    }
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn only_its_owner_can_reach_it_and_it_goes_away_with_the_engine() {
    let rig = Rig::new("");
    let socket = rig.config.control_socket();
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    std::fs::write(&socket, "left over").unwrap();
    let control = rig.open().await;
    assert_eq!(mode(&socket), 0o600);
    assert_eq!(mode(socket.parent().unwrap()), 0o700);
    control.close().await;
    assert!(!socket.exists());
    assert!(
        client::request(&socket, "GET", "/v1/status", None, Duration::from_secs(5))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_socket_path_that_would_be_cut_short_is_refused() {
    let mut rig = Rig::new("");
    let mut config = (*rig.config).clone();
    config.state_dir = rig.dir.path().join("x".repeat(100));
    rig.config = Arc::new(config);
    let result = open(Options {
        config: rig.config.clone(),
        config_path: "c".into(),
        core: rig.core.clone(),
        links: rig.links.clone(),
        problems: Box::new(Vec::new),
        service: false,
        restart: Box::new(|| {}),
    })
    .await;
    let error = result.err().unwrap().to_string();
    assert!(
        error.contains("longer than a socket path may be"),
        "{error}"
    );
}

#[tokio::test]
async fn status_lists_what_needs_you_first_and_counts_every_session() {
    let rig = Rig::new("[http]\nenabled = true");
    let _control = rig.open().await;
    let mut asking = row("asking", SessionState::Waiting, "2026-01-05T09:03:00.000Z");
    asking.pending = Some(PendingRequest::Question {
        id: "q".into(),
        questions: vec![Question {
            question: "Which\n  database?".into(),
            header: None,
            options: Vec::new(),
            multi_select: false,
        }],
    });
    let mut approving = row(
        "approving",
        SessionState::Waiting,
        "2026-01-05T09:05:00.000Z",
    );
    approving.pending = Some(PendingRequest::Approval {
        id: "a".into(),
        tool: "Bash".into(),
        summary: "x".repeat(300),
        input: None,
        options: Vec::new(),
    });
    let mut away = row("away", SessionState::Working, "2026-01-05T09:00:00.000Z");
    away.host = Some("attic".into());
    let mut near = row("near", SessionState::Starting, "2026-01-05T09:04:00.000Z");
    near.host = Some("mini".into());
    rig.core.set_rows(vec![
        row("done", SessionState::Idle, "2026-01-05T09:01:00.000Z"),
        near,
        approving,
        away,
        row("older", SessionState::Working, "2026-01-05T09:02:00.000Z"),
        asking,
        row("parked", SessionState::Parked, "2026-01-05T09:00:00.000Z"),
    ]);
    *rig.links.machines.lock().unwrap() = vec![machine("mini", true), machine("attic", false)];

    let status = rig.status().await;
    assert_eq!(
        status["counts"],
        json!({"working": 2, "needsYou": 2, "idle": 1})
    );
    let names: Vec<&str> = status["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["asking", "approving", "older", "near"]);
    assert_eq!(status["sessions"][0]["question"], "Which database?");
    let long = status["sessions"][1]["question"].as_str().unwrap();
    assert_eq!(long.chars().count(), 200);
    assert!(long.ends_with('…'));
    assert!(status["sessions"][2].get("question").is_none());
    assert_eq!(status["sessions"][3]["host"], "mini");
    assert_eq!(
        status["machines"],
        json!([
            {"name": "mini", "reachable": true},
            {"name": "attic", "reachable": false, "reason": "connection refused"},
        ])
    );
    assert!(status.get("upstream").is_none() && status.get("request").is_none());
    assert_eq!(status["api"], 1);
    assert_eq!(status["service"], false);
    assert_eq!(status["state"], "running");
    assert_eq!(status["dashboardUrl"], "http://127.0.0.1:8787/dashboard");
    assert!(status["startedAt"].as_str().unwrap().ends_with('Z'));
}

#[tokio::test]
async fn status_says_who_controls_this_machine_and_who_is_asking() {
    let rig = Rig::new("public_url = \"http://localhost:9999/\"\n[http]\nenabled = true");
    let _control = rig.open().await;
    {
        let mut state = rig.links.upstream.lock().unwrap();
        state.upstream = Some(Upstream {
            name: "laptop".into(),
            owner: Some("alex@example.com".into()),
            account: "alex".into(),
            since: "2026-01-05T09:00:00.000Z".into(),
            connected: true,
            others: Some(vec![Sibling {
                name: "attic".into(),
                online: false,
            }]),
            reason: None,
            above: None,
        });
        state.request = Some(ControlRequest {
            id: "r1".into(),
            name: "office".into(),
            owner: None,
            account: "sam".into(),
            from: "192.0.2.7".into(),
            above: Vec::new(),
            partial: false,
        });
    }
    let status = rig.status().await;
    assert_eq!(
        status["upstream"],
        json!({
            "name": "laptop",
            "owner": "alex@example.com",
            "connected": true,
            "others": [{"name": "attic", "online": false}],
        })
    );
    assert_eq!(status["request"]["id"], "r1");
    assert_eq!(status["dashboardUrl"], "http://localhost:9999/dashboard");
}

#[tokio::test]
async fn without_the_web_listener_there_is_no_dashboard_to_open() {
    let rig = Rig::new("[http]\nenabled = false");
    let _control = rig.open().await;
    assert_eq!(rig.status().await["dashboardUrl"], Value::Null);
}

#[tokio::test]
async fn events_carry_the_status_at_once_after_changes_and_at_the_end() {
    let rig = Rig::new("");
    let control = rig.open().await;
    let mut events = rig.events().await;
    let (name, first) = events.next().await.unwrap();
    assert_eq!(
        (name.as_str(), first["sessions"].clone()),
        ("status", json!([]))
    );

    rig.core.set_rows(vec![row(
        "heron",
        SessionState::Working,
        "2026-01-05T09:00:00.000Z",
    )]);
    let change = crate::api::SessionChange {
        name: "heron".into(),
        state: SessionState::Working,
        updated_at: "2026-01-05T09:00:00.000Z".into(),
        owner: None,
        attention: None,
    };
    rig.core.changes.send(change).unwrap();
    let (name, data) = events.next().await.unwrap();
    assert_eq!(name, "session");
    assert_eq!(
        data,
        json!({"name": "heron", "state": "working", "updatedAt": "2026-01-05T09:00:00.000Z"})
    );
    let (name, data) = events.next().await.unwrap();
    assert_eq!(name, "status");
    assert_eq!(data["counts"]["working"], 1);

    *rig.core.draining.lock().unwrap() = true;
    control.publish();
    let (_, data) = events.next().await.unwrap();
    assert_eq!(data["state"], "finishing");

    rig.core.set_rows(Vec::new());
    let closing = tokio::spawn(control.close());
    let (_, last) = events.next().await.unwrap();
    assert_eq!(last["counts"]["working"], 0);
    assert!(events.next().await.is_none());
    closing.await.unwrap();
}

#[tokio::test]
async fn a_burst_of_changes_sends_at_most_four_statuses_a_second() {
    let rig = Rig::new("");
    let _control = rig.open().await;
    let mut events = rig.events().await;
    events.next().await.unwrap();
    let began = tokio::time::Instant::now();
    let mut statuses = 0;
    for i in 0..3 {
        let name = format!("s{i}");
        rig.core.set_rows(vec![row(
            &name,
            SessionState::Working,
            "2026-01-05T09:00:00.000Z",
        )]);
        rig.core
            .changes
            .send(crate::api::SessionChange {
                name: name.clone(),
                state: SessionState::Working,
                updated_at: String::new(),
                owner: None,
                attention: None,
            })
            .unwrap();
        loop {
            let (event, data) = events.next().await.unwrap();
            if event == "status" {
                statuses += 1;
                assert_eq!(data["sessions"][0]["name"], name.as_str());
                break;
            }
        }
    }
    assert_eq!(statuses, 3);
    assert!(
        began.elapsed() >= Duration::from_millis(700),
        "{:?}",
        began.elapsed()
    );
}

#[tokio::test]
async fn a_change_nothing_announces_shows_by_itself() {
    let rig = Rig::new("");
    let _control = rig.open().await;
    let mut events = rig.events().await;
    events.next().await.unwrap();
    *rig.links.machines.lock().unwrap() = vec![machine("attic", false)];
    let (_, data) = events.next().await.unwrap();
    assert_eq!(data["machines"][0]["name"], "attic");
}

#[tokio::test]
async fn a_reader_that_stops_reading_does_not_hold_up_others_or_the_end() {
    let rig = Rig::new("");
    let control = rig.open().await;
    let _stalled = rig.events().await;
    for i in 0..2000 {
        rig.core.set_rows(vec![row(
            &format!("s{i}"),
            SessionState::Working,
            "2026-01-05T09:00:00.000Z",
        )]);
        control.publish();
    }
    assert_eq!(rig.status().await["counts"]["working"], 1);
    tokio::time::timeout(Duration::from_secs(5), control.close())
        .await
        .unwrap();
}

#[tokio::test]
async fn restart_answers_finishing_each_time_it_is_asked() {
    let rig = Rig::new("");
    let _control = rig.open().await;
    for _ in 0..2 {
        let answer = rig.ask("POST", "/v1/restart", None).await;
        assert_eq!(answer, (202, json!({"state": "finishing"})));
    }
    assert_eq!(rig.restarts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn an_unknown_request_gets_the_error_shape() {
    let rig = Rig::new("");
    let _control = rig.open().await;
    for (method, path) in [("GET", "/v1/nothing"), ("DELETE", "/v1/status")] {
        let (status, body) = rig.ask(method, path, None).await;
        assert_eq!(status, 404);
        assert_eq!(body["error"], "not_found");
        assert_eq!(
            body["message"],
            format!("There is no {method} {path} here.")
        );
    }
}

#[tokio::test]
async fn the_dashboard_requests_reach_the_core_as_the_owner() {
    let rig = Rig::new("owner = \"alex@example.com\"");
    let _control = rig.open().await;
    let (status, body) = rig.ask("GET", "/v1/dashboard", None).await;
    assert_eq!(status, 200);
    assert_eq!(body["sessions"], json!([]));

    let (status, body) = rig
        .ask("POST", "/v1/sessions", Some(json!({"prompt": "tidy up"})))
        .await;
    assert_eq!((status, body["session"].as_str()), (200, Some("heron")));
    let remote = "/v1/sessions/mini%2Fheron";
    let (_, sent) = rig
        .ask(
            "POST",
            &format!("{remote}/send"),
            Some(json!({"message": "go", "now": true})),
        )
        .await;
    assert_eq!(sent["delivery"], "sent");
    rig.ask(
        "POST",
        &format!("{remote}/respond"),
        Some(json!({"requestId": "r1", "answer": "yes"})),
    )
    .await;
    rig.ask(
        "POST",
        &format!("{remote}/stop"),
        Some(json!({"mode": "clear_queue"})),
    )
    .await;
    rig.ask("GET", "/v1/history?query=log+in&limit=3", None)
        .await;
    let (status, _) = rig
        .ask("GET", &format!("{remote}?since=4&limit=2"), None)
        .await;
    assert_eq!(status, 404);
    assert_eq!(
        rig.core.calls(),
        [
            "start tidy up as alex@example.com",
            "send mini/heron go true",
            "respond mini/heron r1 yes",
            "stop mini/heron ClearQueue",
            "history HistoryQuery { query: Some(\"log in\"), session: None, limit: Some(3) }",
            "detail mini/heron Some(4) Some(2)",
        ]
    );
}

#[tokio::test]
async fn what_the_core_refuses_and_what_cannot_be_read_are_errors_with_a_sentence() {
    let rig = Rig::new("");
    let _control = rig.open().await;
    let stop = Some(json!({"mode": "close"}));
    let (status, body) = rig.ask("POST", "/v1/sessions/missing/stop", stop).await;
    assert_eq!(status, 404);
    assert_eq!(
        body,
        json!({"error": "not_found", "message": "no session \"missing\""})
    );
    let gone = Some(json!({"requestId": "gone", "answer": "y"}));
    let (status, body) = rig.ask("POST", "/v1/sessions/heron/respond", gone).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (409, Some("no_pending_request"))
    );
    for (path, body) in [
        ("/v1/sessions", json!({})),
        ("/v1/sessions/heron/stop", json!({"mode": "explode"})),
        ("/v1/sessions/heron/send", json!("just a string")),
        ("/v1/machines", json!({"address": 4})),
    ] {
        let (status, body) = rig.ask("POST", path, Some(body)).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (400, Some("bad_input")),
            "{path}"
        );
    }
    let (status, _) = rig.ask("GET", "/v1/sessions/heron?since=x", None).await;
    assert_eq!(status, 400);
    assert!(rig.core.calls().is_empty());
}

#[tokio::test]
async fn the_command_line_reads_which_error_it_was() {
    let rig = Rig::new("");
    let _control = rig.open().await;
    let add = async |code: &str| {
        client::request(
            &rig.config.control_socket(),
            "POST",
            "/v1/machines",
            Some(json!({"address": "mini.local", "code": code})),
            Duration::from_secs(20),
        )
        .await
        .unwrap()
        .expect("running")
    };
    let taken = add("TAKEN-NAME").await;
    assert_eq!(taken.code().as_deref(), Some("name_taken"));
    assert_eq!(add("GOOD-CODE").await.code(), None);
}

#[tokio::test]
async fn the_machine_requests_reach_the_links() {
    let rig = Rig::new("");
    let _control = rig.open().await;
    *rig.links.machines.lock().unwrap() = vec![machine("mini", true)];
    let (_, machines) = rig.ask("GET", "/v1/machines", None).await;
    assert_eq!(machines[0]["agents"], json!(["mini/claude"]));
    let add = json!({"address": "mini.local", "code": "GOOD-CODE"});
    let (_, added) = rig.ask("POST", "/v1/machines", Some(add)).await;
    assert_eq!(
        added,
        json!({"state": "waiting_for_approval", "id": "p1", "name": "mini"})
    );
    let (_, added) = rig.ask("GET", "/v1/machines/added/p1", None).await;
    assert_eq!(added["state"], "connected");
    assert_eq!(
        rig.ask("DELETE", "/v1/machines/mini", None).await,
        (204, Value::Null)
    );
    assert_eq!(rig.ask("DELETE", "/v1/machines/mini", None).await.0, 404);

    let (_, invitation) = rig.ask("POST", "/v1/upstream/invitation", None).await;
    assert_eq!(invitation["code"], "ABCD-EFGH-JKMN");
    let (_, state) = rig.ask("GET", "/v1/upstream", None).await;
    assert_eq!(state["invitation"], invitation);
    assert_eq!(
        rig.ask("DELETE", "/v1/upstream/invitation", None).await.0,
        204
    );
    let verdict = json!({"id": "r1", "allow": false});
    let (status, state) = rig.ask("POST", "/v1/upstream/answer", Some(verdict)).await;
    assert_eq!((status, state), (200, json!({})));
    assert_eq!(rig.ask("DELETE", "/v1/upstream", None).await.0, 204);
    assert_eq!(
        rig.links.calls(),
        ["add mini.local GOOD-CODE", "added p1", "answer r1 false"]
    );
}

#[tokio::test]
async fn checks_report_what_is_really_on_disk() {
    let rig = Rig::new("");
    let dir = rig.dir.path();
    let signed_in = script(dir, "claude-in", "echo '{\"loggedIn\": true}'");
    let signed_out = script(dir, "claude-out", "echo '{\"loggedIn\": false}'");
    let stale = script(
        dir,
        "claude-stale",
        "echo '{\"loggedIn\": false, \"storedClaudeAiLogin\": true}'",
    );
    let noise = script(dir, "claude-noise", "head -c 1000000 /dev/zero");
    std::fs::write(dir.join("plain"), "").unwrap();
    std::fs::create_dir_all(dir.join("locked/inside")).unwrap();
    let agent = |id: &str, path: &Path| {
        format!(
            "[agents.{id}]\ndriver = \"claude\"\nexecutable = \"{}\"\n",
            path.display()
        )
    };
    let text = format!(
        "{}{}{}{}{}[agents.acp]\ndriver = \"acp\"\ncommand = [\"sh\"]\n[agents.missing]\ndriver = \"acp\"\ncommand = [\"switchboard-no-such-agent\"]\n[workspaces]\nhere = \"{dir}\"\nold = \"{dir}/old\"\nfile = \"{dir}/plain\"\nlocked = \"{dir}/locked/inside\"\n",
        agent("in", &signed_in),
        agent("out", &signed_out),
        agent("stale", &stale),
        agent("noise", &noise),
        agent("gone", &dir.join("no-claude")),
        dir = dir.display(),
    );
    let config = crate::config::parse::parse(&text).unwrap();
    std::fs::set_permissions(dir.join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let found = checks::run(&config, Path::new("/c.toml")).await;
    std::fs::set_permissions(dir.join("locked"), std::fs::Permissions::from_mode(0o700)).unwrap();

    let body = serde_json::to_value(&found).unwrap();
    let signed: Vec<(&str, &Value)> = body["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (a["id"].as_str().unwrap(), &a["signedIn"]))
        .collect();
    assert_eq!(
        signed,
        [
            ("in", &json!(true)),
            ("out", &json!(false)),
            ("stale", &Value::Null),
            ("noise", &Value::Null),
            ("gone", &Value::Null),
            ("acp", &Value::Null),
            ("missing", &Value::Null),
        ]
    );
    assert_eq!(body["agents"][4]["executable"], Value::Null);
    assert!(
        body["agents"][5]["executable"]
            .as_str()
            .unwrap()
            .ends_with("/sh")
    );
    let states: Vec<&Value> = body["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| &w["state"])
        .collect();
    assert_eq!(states, ["ok", "missing", "missing", "unreadable"]);
    assert_eq!(body["config"]["path"], "/c.toml");
    let warnings = body["config"]["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].as_str().unwrap().starts_with("agent gone:"));
}

#[tokio::test]
async fn check_names_the_files_that_others_can_get_at() {
    let dir = tempfile::tempdir().unwrap();
    let (file, token) = (dir.path().join("config.toml"), dir.path().join("token"));
    for (path, mode) in [(&file, 0o666), (&token, 0o644)] {
        std::fs::write(path, "").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    let text = format!(
        "[agents.claude]\ndriver = \"claude\"\n[workspaces]\nhere = \"{}\"\n[machine_clients.ops]\ntoken_file = \"{}\"\nagents = [\"claude\"]\nworkspaces = [\"here\"]\n",
        dir.path().display(),
        token.display()
    );
    let config = crate::config::parse::parse(&text).unwrap();
    let found = checks::run(&config, &file).await;
    let warned = found.config.warnings.join("\n");
    assert!(
        warned.contains(&format!("chmod go-w {}", file.display())),
        "{warned}"
    );
    assert!(
        warned.contains(&format!("chmod 600 {}", token.display())),
        "{warned}"
    );
}

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test/fixtures/control")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Read into the type and written again, nothing may be lost, added or renamed.
#[track_caller]
fn round_trips<T: serde::de::DeserializeOwned + serde::Serialize>(name: &str) {
    let example = fixture(name);
    let typed: T =
        serde_json::from_value(example.clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(serde_json::to_value(typed).unwrap(), example, "{name}");
}

#[test]
fn the_fixtures_are_what_is_written() {
    round_trips::<status::Status>("status.json");
    round_trips::<checks::Checks>("checks.json");
    round_trips::<init::Initialized>("init.json");
    round_trips::<paths::Paths>("paths.json");
    round_trips::<crate::types::DashboardSnapshot>("dashboard.json");
    round_trips::<crate::types::SessionDetail>("session.json");
    round_trips::<Vec<crate::link::Machine>>("machines.json");
    round_trips::<crate::link::UpstreamState>("upstream.json");
}
