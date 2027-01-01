//! `contract.json` is what chat clients see: tools, schemas, instructions and a fresh server's
//! answers. After an intended change, run with `UPDATE_CONTRACT=1` and review the diff.

use blackbox::{Sandbox, Wire};
use serde_json::{Map, Value, json};

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/contract.json");

async fn answer(wire: &mut Wire, name: &str, args: Value) -> Value {
    let result = wire
        .request("tools/call", json!({ "name": name, "arguments": args }))
        .await;
    let mut answer = json!({ "isError": result["isError"] == true });
    if let Some(data) = result.get("structuredContent") {
        answer["data"] = data.clone();
    }
    answer
}

async fn tools(wire: &mut Wire) -> Vec<Value> {
    let listed = wire.request("tools/list", json!({})).await;
    let mut tools = listed["tools"].as_array().cloned().expect("tools");
    tools.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    tools
}

/// 3 and 3.0 are the same JSON number.
fn numbers(value: Value) -> Value {
    match value {
        Value::Number(n) => json!(n.as_f64()),
        Value::Array(all) => all.into_iter().map(numbers).collect(),
        Value::Object(all) => Value::Object(
            all.into_iter()
                .map(|(k, v)| (k, numbers(v)))
                .collect::<Map<_, _>>(),
        ),
        other => other,
    }
}

/// Where two JSON documents part, one line for each place.
fn differences(expected: &Value, actual: &Value, at: &str, into: &mut Vec<String>) {
    match (expected, actual) {
        (Value::Object(e), Value::Object(a)) => {
            let keys = e.keys().chain(a.keys().filter(|k| !e.contains_key(*k)));
            for key in keys {
                let null = Value::String("(absent)".into());
                differences(
                    e.get(key).unwrap_or(&null),
                    a.get(key).unwrap_or(&null),
                    &format!("{at}.{key}"),
                    into,
                );
            }
        }
        (Value::Array(e), Value::Array(a)) if e.len() == a.len() => {
            for (i, (e, a)) in e.iter().zip(a).enumerate() {
                differences(e, a, &format!("{at}[{i}]"), into);
            }
        }
        _ if expected != actual => into.push(format!("{at}: {expected} became {actual}")),
        _ => {}
    }
}

#[tokio::test]
async fn tools_schemas_instructions_and_fresh_answers_match_contract_json() {
    let sandbox = Sandbox::new();
    let server = sandbox
        .server(json!({
            "max_wait": "25s",
            "archive": { "summarizer": { "agent": "claude" } },
            "agents": {
                "claude": {
                    "driver": "claude",
                    "description": "Careful work.",
                    "default": true,
                    "models": [
                        { "id": "large", "label": "Large", "input_price": 3, "output_price": 15, "default": true },
                        { "id": "small", "description": "Cheap." },
                    ],
                },
                "other": { "driver": "acp", "command": ["switchboard-no-such-agent"], "workspace": "second" },
            },
            "workspaces": {
                "first": { "path": sandbox.dir("first"), "description": "Main project", "default": true },
                "second": sandbox.dir("second"),
            },
        }))
        .await;
    let plain = sandbox
        .server(json!({ "state_dir": sandbox.dir("plain-state") }))
        .await;

    let (mut wire, initialized) = Wire::connect(&server.url()).await;
    let listed = tools(&mut wire).await;
    let fresh = json!({
        "agents": answer(&mut wire, "agents", json!({})).await,
        "sessions": answer(&mut wire, "sessions", json!({})).await,
        "history": answer(&mut wire, "history", json!({})).await,
    });
    let (mut other, _) = Wire::connect(&plain.url()).await;
    let without: Vec<Value> = tools(&mut other)
        .await
        .into_iter()
        .map(|t| t["name"].clone())
        .collect();
    let mut errors = Map::new();
    let message = json!({ "session": "nobody", "message": "hi" });
    let request = json!({ "session": "nobody", "request": "r", "answer": "allow" });
    let nobody = json!({ "session": "nobody" });
    for (key, tool, args) in [
        ("wait", "wait", nobody.clone()),
        ("send", "send", message),
        ("respond", "respond", request),
        ("stop", "stop", nobody.clone()),
        ("refresh", "refresh", nobody.clone()),
        ("history", "history", nobody),
        (
            "startUnknownAgent",
            "start",
            json!({ "prompt": "hi", "agent": "nobody" }),
        ),
        (
            "startUnknownWorkspace",
            "start",
            json!({ "prompt": "hi", "workspace": "nowhere" }),
        ),
    ] {
        errors.insert(key.into(), answer(&mut wire, tool, args).await);
    }

    let actual = json!({
        "server": initialized["serverInfo"]["name"],
        "instructions": initialized["instructions"],
        "tools": listed,
        "fresh": fresh,
        "toolsWithoutArchiveOrPeers": without,
        "errors": errors,
    });
    let root = sandbox.root.to_string_lossy();
    let actual: Value =
        serde_json::from_str(&actual.to_string().replace(root.as_ref(), "<root>")).expect("JSON");
    if std::env::var("UPDATE_CONTRACT").as_deref() == Ok("1") {
        let text = serde_json::to_string_pretty(&actual).expect("JSON");
        std::fs::write(FILE, format!("{text}\n")).expect("contract.json written");
    }
    let expected = std::fs::read_to_string(FILE).expect("contract.json");
    let expected: Value = serde_json::from_str(&expected).expect("JSON");
    let mut found = Vec::new();
    differences(&numbers(expected), &numbers(actual), "", &mut found);
    assert!(
        found.is_empty(),
        "the contract moved:\n{}",
        found.join("\n")
    );
}
