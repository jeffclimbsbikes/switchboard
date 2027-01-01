//! The MCP tools as a client sees them, over HTTP and over stdio.

mod support;
#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use support::*;
use switchboard::api::{Caller, Error, ErrorCode};
use switchboard::config::Auth;
use switchboard::mcp::{Handled, Local, Mcp, stdio};
use switchboard::types::*;
use switchboard::{api, link, types};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn server() -> (Arc<StubCore>, Mcp) {
    let stub = stub();
    let mcp = Mcp::new(stub.clone(), Duration::from_secs(25));
    (stub, mcp)
}

async fn ask(mcp: &Mcp, method: &str, params: Value) -> Value {
    match mcp.handle(rpc(method, params), &Caller::owner()).await {
        Handled::Reply(reply) => reply,
        _ => panic!("no reply to {method}"),
    }
}

async fn call(mcp: &Mcp, name: &str, args: Value) -> Value {
    ask(
        mcp,
        "tools/call",
        json!({ "name": name, "arguments": args }),
    )
    .await["result"]
        .clone()
}

fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

fn names(tools: &[Value]) -> Vec<&str> {
    let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    names.sort();
    names
}

#[tokio::test]
async fn tools_and_instructions_are_the_contract() {
    let contract: Value =
        serde_json::from_str(include_str!("../../blackbox/contract.json")).unwrap();
    let (stub, mcp) = server();
    *stub.no_history.lock().unwrap() = false;

    let started = ask(
        &mcp,
        "initialize",
        json!({ "protocolVersion": "2025-06-18" }),
    )
    .await;
    assert_eq!(started["result"]["serverInfo"]["name"], contract["server"]);
    assert_eq!(started["result"]["instructions"], contract["instructions"]);
    assert_eq!(started["result"]["protocolVersion"], "2025-06-18");
    assert!(started["result"]["capabilities"]["tools"].is_object());
    let newer = ask(
        &mcp,
        "initialize",
        json!({ "protocolVersion": "2999-01-01" }),
    )
    .await;
    assert_eq!(newer["result"]["protocolVersion"], "2025-11-25");

    let listed = ask(&mcp, "tools/list", json!({})).await;
    let mut tools = listed["result"]["tools"].as_array().unwrap().clone();
    tools.sort_by_key(|t| t["name"].as_str().unwrap().to_string());
    assert_eq!(Value::Array(tools), contract["tools"]);

    *stub.no_history.lock().unwrap() = true;
    let listed = ask(&mcp, "tools/list", json!({})).await;
    let without: Vec<&str> = contract["toolsWithoutArchiveOrPeers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap())
        .collect();
    assert_eq!(
        names(listed["result"]["tools"].as_array().unwrap()),
        without
    );
    let gone = call(&mcp, "history", json!({})).await;
    assert_eq!(gone["isError"], true);
}

#[tokio::test]
async fn wait_takes_its_ceiling_from_max_wait() {
    let stub = stub();
    let mcp = Mcp::new(stub.clone(), Duration::from_secs(5));
    let wait = mcp
        .tools()
        .into_iter()
        .find(|t| t["name"] == "wait")
        .unwrap();
    assert_eq!(wait["inputSchema"]["properties"]["seconds"]["maximum"], 5);

    let too_long = call(&mcp, "wait", json!({ "session": "otter", "seconds": 30 })).await;
    assert_eq!(too_long["isError"], true);
    assert!(stub.calls().is_empty() && stub.waits.lock().unwrap().is_empty());

    call(&mcp, "wait", json!({ "session": "otter" })).await;
    call(
        &mcp,
        "wait",
        json!({ "session": "otter", "cursor": 3, "seconds": 2 }),
    )
    .await;
    call(&mcp, "start", json!({ "prompt": "go" })).await;
    let waits: Vec<_> = stub
        .waits
        .lock()
        .unwrap()
        .iter()
        .map(|w| (w.cursor, w.max_wait_ms))
        .collect();
    assert_eq!(
        waits,
        [
            (None, Some(5000)),
            (Some(3), Some(2000)),
            (None, Some(5000))
        ]
    );
}

#[tokio::test]
async fn start_reports_progress_and_what_to_do_next() {
    let (stub, mcp) = server();
    let result = call(
        &mcp,
        "start",
        json!({ "prompt": "build a packing list app" }),
    )
    .await;
    assert_eq!(stub.waits.lock().unwrap()[0].max_wait_ms, Some(10_000));
    let data = &result["structuredContent"];
    assert_eq!(data["session"], "heron");
    assert_eq!(data["state"], "working");
    assert_eq!(data["cursor"], 3);
    assert!(
        data["next"]
            .as_str()
            .unwrap()
            .contains("call wait with cursor 3")
    );
    assert!(text(&result).starts_with("“heron” is working (running: Bash: npm test).\n\n{"));
    assert!(data.get("reply").is_none() && data.get("pending").is_none());
}

#[tokio::test]
async fn a_question_is_read_aloud_and_a_finished_turn_gives_its_reply() {
    let (stub, mcp) = server();
    let waited = |state| WaitResult {
        session: "otter".into(),
        state,
        cursor: 4,
        ..waiting_on(state)
    };
    *stub.waited.lock().unwrap() = Some(WaitResult {
        pending: Some(PendingRequest::Question {
            id: "q1".into(),
            questions: vec![Question {
                question: "Just you, or Sam too?".into(),
                header: None,
                options: ["just me", "both"]
                    .map(|label| QuestionOption {
                        label: label.into(),
                        description: None,
                    })
                    .into(),
                multi_select: false,
            }],
        }),
        ..waited(SessionState::Waiting)
    });
    let asked = call(&mcp, "wait", json!({ "session": "otter" })).await;
    assert!(text(&asked).contains("Just you, or Sam too?\n1. just me\n2. both"));
    assert!(
        asked["structuredContent"]["next"]
            .as_str()
            .unwrap()
            .contains("respond")
    );

    *stub.waited.lock().unwrap() = Some(WaitResult {
        reply: Some("Live at packing.example.com".into()),
        ..waited(SessionState::Idle)
    });
    let done = call(
        &mcp,
        "respond",
        json!({ "session": "otter", "request": "q1", "answer": "both" }),
    )
    .await;
    assert_eq!(stub.calls(), ["respond otter q1 both"]);
    assert!(text(&done).contains("finished:\nLive at packing.example.com"));
}

#[tokio::test]
async fn send_passes_files_on_and_says_when_it_queued() {
    let (stub, mcp) = server();
    let files = json!([
        { "data": "aGk=", "name": "a.txt", "media_type": "text/plain" },
        { "url": "https://files.example.com/pic.png" },
    ]);
    call(
        &mcp,
        "start",
        json!({ "prompt": "look", "attachments": files }),
    )
    .await;
    call(
        &mcp,
        "send",
        json!({ "session": "otter", "message": "and this", "attachments": files, "now": true }),
    )
    .await;
    assert_eq!(
        stub.calls(),
        [
            "start look as  with 2 files",
            "send otter and this true with 2 files"
        ]
    );

    *stub.queues.lock().unwrap() = true;
    let queued = call(
        &mcp,
        "send",
        json!({ "session": "otter", "message": "plain" }),
    )
    .await;
    assert_eq!(stub.calls()[2], "send otter plain false");
    assert_eq!(queued["structuredContent"]["delivery"], "queued");
    assert_eq!(queued["structuredContent"]["position"], 2);
    assert!(
        text(&queued)
            .contains("“otter” is still working. The message is queued (number 2 in line)")
    );
}

#[tokio::test]
async fn arguments_that_do_not_fit_are_refused_before_anything_happens() {
    let (stub, mcp) = server();
    *stub.no_history.lock().unwrap() = false;
    let eleven = vec![json!({ "data": "aGk=", "name": "a" }); 11];
    for (name, args) in [
        ("start", json!({ "prompt": "x", "attachments": eleven })),
        ("start", json!({ "prompt": "" })),
        ("start", json!({})),
        ("start", json!({ "prompt": "x", "agent": 3 })),
        (
            "send",
            json!({ "session": "otter", "message": "m", "now": "yes" }),
        ),
        ("wait", json!({ "session": "otter", "cursor": -1 })),
        ("wait", json!({ "session": "otter", "seconds": 1.5 })),
        (
            "respond",
            json!({ "session": "otter", "request": "r", "answer": "" }),
        ),
        ("sessions", json!({ "state": "asleep" })),
        ("stop", json!({ "session": "otter", "mode": "kill" })),
        ("history", json!({ "limit": 99 })),
        ("nonsense", json!({})),
    ] {
        let result = call(&mcp, name, args.clone()).await;
        assert_eq!(result["isError"], true, "{name} {args}");
        assert!(text(&result).starts_with("MCP error -32602"), "{result}");
    }
    assert!(stub.calls().is_empty() && stub.waits.lock().unwrap().is_empty());
}

#[tokio::test]
async fn errors_are_structured_results_that_can_be_said() {
    let (stub, mcp) = server();
    *stub.fails.lock().unwrap() = Some(Error::new(
        ErrorCode::NotFound,
        "There is no session called nobody.",
    ));
    let result = call(
        &mcp,
        "send",
        json!({ "session": "nobody", "message": "hi" }),
    )
    .await;
    assert_eq!(result["isError"], true);
    assert_eq!(text(&result), "There is no session called nobody.");
    assert_eq!(
        result["structuredContent"],
        json!({ "error": "not_found", "message": "There is no session called nobody." })
    );
}

#[tokio::test]
async fn what_was_delivered_is_not_called_a_failure_when_the_machine_goes_away_right_after() {
    let (stub, mcp) = server();
    *stub.wait_fails.lock().unwrap() =
        Some(Error::new(ErrorCode::Unreachable, "mini is not answering."));
    for (tool, args) in [
        ("start", json!({"prompt": "go"})),
        ("send", json!({"session": "otter", "message": "go"})),
        (
            "respond",
            json!({"session": "otter", "request": "q1", "answer": "yes"}),
        ),
    ] {
        let result = call(&mcp, tool, args).await;
        assert_ne!(result["isError"], json!(true), "{tool}: {result}");
        assert!(
            result["structuredContent"]["session"].is_string(),
            "{result}"
        );
        let text = result.to_string();
        assert!(text.contains("mini is not answering."), "{text}");
        assert!(text.contains("do not start or send it again"), "{text}");
    }
    let waited = call(&mcp, "wait", json!({"session": "otter"})).await;
    assert_eq!(waited["isError"], true);
}

#[tokio::test]
async fn agents_describes_models_machines_and_usage() {
    let (stub, mcp) = server();
    let model = |id: &str| ModelInfo {
        id: id.into(),
        ..ModelInfo::default()
    };
    *stub.agents.lock().unwrap() = vec![
        AgentInfo {
            model: Some("opus".into()),
            default: true,
            models: Some(vec![
                ModelInfo {
                    label: Some("Opus".into()),
                    description: Some("hardest work".into()),
                    default: true,
                    ..model("opus")
                },
                ModelInfo {
                    input_price: Some(3.0),
                    output_price: Some(15.0),
                    ranks: Some(ModelRanks {
                        coding: Some(2),
                        value: Some(1),
                        ..ModelRanks::default()
                    }),
                    ..model("sonnet")
                },
                ModelInfo {
                    input_price: Some(0.6),
                    ..model("kimi")
                },
            ]),
            ..agent("claude")
        },
        AgentInfo {
            host: Some("mini".into()),
            unreachable: Some(true),
            description: Some("On the mini".into()),
            ..agent("mini/claude")
        },
    ];
    *stub.usage_hint.lock().unwrap() = Some("Usage: Claude plan: 5-hour 34%".into());
    let result = call(&mcp, "agents", json!({})).await;
    let expected = [
        "Agents:",
        "claude (default) · model opus",
        "  · opus — Opus: hardest work (no published price) (default)",
        "  · sonnet (in/out $3/$15 per M) [#2 coding (WebDev), #1 value in this list]",
        "  · kimi (in $0.6 per M)",
        "mini/claude — On the mini · runs on mini · NOT ANSWERING right now",
        "",
        "Workspaces:",
        "app (default) — The main repo · /srv/app",
        "mini/dev · /home/dev on mini · NOT ANSWERING right now",
        "",
        "Usage: Claude plan: 5-hour 34%",
        "",
        "{",
    ]
    .join("\n");
    assert!(text(&result).starts_with(&expected), "{}", text(&result));
    assert_eq!(
        result["structuredContent"]["agents"][1]["id"],
        "mini/claude"
    );
    assert_eq!(
        result["structuredContent"]["usage"],
        "Usage: Claude plan: 5-hour 34%"
    );
}

#[tokio::test]
async fn sessions_stop_refresh_and_history() {
    let (stub, mcp) = server();
    *stub.no_history.lock().unwrap() = false;
    let listed = call(&mcp, "sessions", json!({})).await;
    assert!(
        text(&listed).starts_with("otter: working · 2 subagents running · claude — packing list")
    );

    let stopped = call(&mcp, "stop", json!({ "session": "otter", "mode": "close" })).await;
    assert_eq!(stopped["structuredContent"]["session"], "otter");
    call(&mcp, "stop", json!({ "session": "otter" })).await;
    let one = call(&mcp, "refresh", json!({ "session": "otter" })).await;
    assert_eq!(one["structuredContent"]["session"], "otter");
    let all = call(&mcp, "refresh", json!({})).await;
    assert!(text(&all).starts_with("Refreshed: otter.\nSkipped mink (working): busy"));
    let found = call(&mcp, "history", json!({ "query": "packing", "limit": 5 })).await;
    assert!(text(&found).starts_with(
        "otter · 2026-01-01 · claude · archived — packing list\n  Built a packing list app.\n  /a/otter.md"
    ));
    let calls = stub.calls();
    assert_eq!(
        calls[..3],
        ["stop otter Close", "stop otter Interrupt", "refresh otter"]
    );
    assert!(calls[3].starts_with("history ") && calls[3].contains("packing"));
}

#[tokio::test]
async fn http_answers_json_rpc_in_json() {
    let served = Setup::new(Auth::None).serve().await;
    let web = &served.web;

    let listed = web.mcp(&[], &rpc("tools/list", json!({}))).await;
    assert_eq!(listed.status, 200);
    assert_eq!(listed.header("content-type"), "application/json");
    let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    let noted = web.mcp(&[], &note).await;
    assert_eq!((noted.status, noted.text.as_str()), (202, ""));
    let batch = json!([rpc("ping", json!({})), note]);
    assert_eq!(
        web.mcp(&[], &batch).await.json(),
        json!([{ "jsonrpc": "2.0", "id": 1, "result": {} }])
    );
    let unknown = web.mcp(&[], &rpc("resources/list", json!({}))).await;
    assert_eq!(unknown.json()["error"]["code"], -32601);

    let accept = ("accept", "application/json, text/event-stream");
    let message = rpc("ping", json!({})).to_string();
    let no_accept = web
        .send(
            "POST",
            "/mcp",
            &[("content-type", "application/json")],
            message.clone(),
        )
        .await;
    assert_eq!(no_accept.status, 406);
    let form = web
        .send(
            "POST",
            "/mcp",
            &[accept, ("content-type", "text/plain")],
            message,
        )
        .await;
    assert_eq!(form.status, 415);
    let broken = web
        .send(
            "POST",
            "/mcp",
            &[accept, ("content-type", "application/json")],
            "{",
        )
        .await;
    assert_eq!(broken.status, 400);
    assert_eq!(broken.json()["error"], "invalid_request");
    let not_rpc = web.mcp(&[], &json!({ "hello": 1 })).await;
    assert_eq!(not_rpc.status, 400);
    assert_eq!(not_rpc.json()["error"]["code"], -32700);
    let version = web
        .mcp(
            &[("mcp-protocol-version", "1999-01-01")],
            &rpc("ping", json!({})),
        )
        .await;
    assert_eq!(version.status, 400);
    for method in ["GET", "DELETE"] {
        let reply = web.send(method, "/mcp", &[], "").await;
        assert_eq!((reply.status, reply.header("allow")), (405, "POST"));
    }
}

#[tokio::test]
async fn stdio_answers_line_by_line_and_drops_cancelled_calls() {
    let (_, mcp) = server();
    let (client, server) = tokio::io::duplex(1 << 16);
    let (read, write) = tokio::io::split(server);
    let local = Local {
        mcp,
        caller: Caller::owner(),
    };
    let serving = tokio::spawn(stdio(Arc::new(local), BufReader::new(read), write));
    let (answers, mut requests) = tokio::io::split(client);
    let mut answers = BufReader::new(answers).lines();
    let mut next = async || -> Value {
        serde_json::from_str(&answers.next_line().await.unwrap().unwrap()).unwrap()
    };

    let line = |v: Value| format!("{v}\n");
    requests
        .write_all(line(rpc("ping", json!({}))).as_bytes())
        .await
        .unwrap();
    assert_eq!(next().await["id"], 1);
    requests.write_all(b"not json\n").await.unwrap();
    assert_eq!(next().await["error"]["code"], -32700);
    let cancel = json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 7 } });
    let both = format!(
        "{}{}{}",
        line(json!({ "jsonrpc": "2.0", "id": 7, "method": "ping" })),
        line(cancel),
        line(json!({ "jsonrpc": "2.0", "id": 8, "method": "ping" })),
    );
    requests.write_all(both.as_bytes()).await.unwrap();
    assert_eq!(next().await["id"], 8);
    let huge = vec![b'x'; 13 * 1024 * 1024];
    let sending = tokio::spawn(async move {
        requests.write_all(&huge).await.unwrap();
        requests.write_all(b"\n").await.unwrap();
        requests
    });
    assert_eq!(
        next().await["error"]["message"],
        "Parse error: message too large"
    );
    let mut requests = sending.await.unwrap();
    requests.shutdown().await.unwrap();
    serving.await.unwrap().unwrap();
}
