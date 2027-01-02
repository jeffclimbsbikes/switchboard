//! `switchboard stdio` against the engine that is already running, over its control socket.

mod support;
#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use support::*;
use switchboard::config::{Auth, Config};
use switchboard::control::{self, mcp::Running};
use switchboard::mcp::stdio;
use switchboard::{api, link, types};
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};
use tokio::sync::oneshot;

struct State {
    dir: tempfile::TempDir,
    config: Arc<Config>,
    core: Arc<StubCore>,
}

fn state() -> State {
    // Short, so the socket path fits what the system allows.
    let dir = tempfile::Builder::new()
        .prefix("sb")
        .tempdir_in("/tmp")
        .unwrap();
    let mut config = config(Auth::None);
    config.state_dir = dir.path().join("state");
    State {
        dir,
        config: Arc::new(config),
        core: stub(),
    }
}

/// An engine's control socket on a runtime of its own, so that stopping it cuts every connection, as the
/// end of the process does.
struct Engine {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Engine {
    async fn start(state: &State) -> Self {
        let (ready, opened) = oneshot::channel();
        let (stop, stopped) = oneshot::channel();
        let options = control::Options {
            config: state.config.clone(),
            config_path: state.dir.path().join("config.toml"),
            core: state.core.clone(),
            links: fleet(),
            problems: Box::new(Vec::new),
            service: false,
            restart: Box::new(|| {}),
        };
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async {
                let _control = control::open(options).await.unwrap();
                ready.send(()).unwrap();
                let _ = stopped.await;
            });
        });
        opened.await.unwrap();
        Self {
            stop: Some(stop),
            thread: Some(thread),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.stop.take().map(|stop| stop.send(()));
        let _ = self.thread.take().map(std::thread::JoinHandle::join);
    }
}

struct Client {
    requests: WriteHalf<DuplexStream>,
    answers: Lines<BufReader<ReadHalf<DuplexStream>>>,
}

impl Client {
    async fn connect(state: &State) -> Self {
        let running = Running::find(&state.config).await.expect("an engine");
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(theirs);
        tokio::spawn(stdio(Arc::new(running), BufReader::new(read), write));
        let (answers, requests) = tokio::io::split(ours);
        Self {
            requests,
            answers: BufReader::new(answers).lines(),
        }
    }

    async fn send(&mut self, message: Value) {
        let line = format!("{message}\n");
        self.requests.write_all(line.as_bytes()).await.unwrap();
    }

    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(20), self.answers.next_line())
            .await
            .expect("an answer");
        serde_json::from_str(&line.unwrap().unwrap()).unwrap()
    }

    async fn call(&mut self, id: u64, tool: &str, args: Value) -> Value {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": { "name": tool, "arguments": args } }))
            .await;
        self.next().await
    }
}

#[tokio::test]
async fn two_clients_share_the_running_engine() {
    let state = state();
    let _engine = Engine::start(&state).await;
    let mut one = Client::connect(&state).await;
    let mut two = Client::connect(&state).await;

    // One client's long wait holds up neither its own other calls nor the other client.
    *state.core.hangs.lock().unwrap() = true;
    one.send(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "wait", "arguments": { "session": "otter" } } }))
        .await;
    one.send(rpc("tools/list", json!({}))).await;
    assert!(one.next().await["result"]["tools"].is_array());
    let sent = two.call(2, "stop", json!({ "session": "otter" })).await;
    assert_eq!(sent["id"], 2);
    assert_eq!(sent["result"]["structuredContent"]["session"], "otter");
    assert_eq!(state.core.calls(), ["stop otter Interrupt"]);

    two.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .await;
    two.send(json!({ "hello": 1 })).await;
    assert_eq!(two.next().await["error"]["code"], -32700);
}

#[tokio::test]
async fn a_restart_cuts_a_call_off_with_an_error_and_the_next_one_connects_again() {
    let state = state();
    let engine = Engine::start(&state).await;
    let mut client = Client::connect(&state).await;
    *state.core.hangs.lock().unwrap() = true;
    client
        .send(json!({ "jsonrpc": "2.0", "id": "w", "method": "tools/call",
            "params": { "name": "wait", "arguments": { "session": "otter" } } }))
        .await;
    while state.core.waits.lock().unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    drop(engine);
    let cut = client.next().await;
    assert_eq!(
        (&cut["id"], &cut["error"]["code"]),
        (&json!("w"), &json!(-32603))
    );

    let down = client.call(2, "sessions", json!({})).await;
    assert_eq!(down["id"], 2);
    assert!(
        down["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not running")
    );
    let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    client.send(note.clone()).await;
    client.send(json!([rpc("ping", json!({})), note])).await;
    let batch = client.next().await;
    assert_eq!(batch.as_array().unwrap().len(), 1);
    assert_eq!(batch[0]["error"]["code"], -32603);

    let _engine = Engine::start(&state).await;
    let back = client.call(3, "sessions", json!({})).await;
    assert_eq!(back["id"], 3);
    assert!(back["result"]["structuredContent"].is_object(), "{back}");
}

#[tokio::test]
async fn with_no_engine_there_is_nothing_to_use() {
    let state = state();
    assert!(Running::find(&state.config).await.is_none());
    drop(Engine::start(&state).await);
    std::fs::create_dir_all(&state.config.state_dir).unwrap();
    std::fs::write(state.config.control_socket(), "left over").unwrap();
    assert!(Running::find(&state.config).await.is_none());
}

#[tokio::test]
async fn the_command_serves_through_the_running_engine() {
    let state = state();
    let _engine = Engine::start(&state).await;
    let config = state.dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "state_dir = \"{}\"\n[agents.claude]\ndriver = \"fake\"\n[workspaces]\napp = \"/tmp\"\n",
            state.config.state_dir.display()
        ),
    )
    .unwrap();
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_switchboard"))
        .arg("--config")
        .arg(&config)
        .arg("stdio")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = command.stdin.take().unwrap();
    let request = rpc("tools/call", json!({ "name": "sessions", "arguments": {} }));
    input
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    drop(input);
    let output = tokio::time::timeout(Duration::from_secs(20), command.wait_with_output())
        .await
        .expect("stdio ends with its input")
        .unwrap();
    assert!(output.status.success());
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    let listed = &answer["result"]["structuredContent"]["sessions"][0];
    assert_eq!(listed["session"], "otter", "{answer}");
}
