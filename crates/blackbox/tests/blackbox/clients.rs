use std::time::{Duration, Instant};

use blackbox::{Mcp, Sandbox, sign_in};
use serde_json::json;

const CLIENTS: usize = 25;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn twenty_five_signed_in_clients_each_get_their_own_answers() {
    let sandbox = Sandbox::new();
    let server = sandbox.sign_in_server(json!({})).await;
    let access = sign_in(&server.url()).await.access;
    let reference = Mcp::connect(&server.url(), Some(&access)).await;
    let tools = reference.tools().await;
    let agents = reference.call("agents", json!({})).await.data;

    let all: Vec<_> = (0..CLIENTS)
        .map(|i| {
            let (url, access) = (server.url(), access.clone());
            let (tools, agents) = (tools.clone(), agents.clone());
            tokio::spawn(async move {
                let began = Instant::now();
                let client = Mcp::connect(&url, Some(&access)).await;
                let ghost =
                    |j: usize| client.call("wait", json!({ "session": format!("ghost-{i}-{j}") }));
                let (listed, ran, sessions, a, b, c) = tokio::join!(
                    client.tools(),
                    client.call("agents", json!({})),
                    client.call("sessions", json!({})),
                    ghost(0),
                    ghost(1),
                    ghost(2),
                );
                let took = began.elapsed();
                assert_eq!(listed, tools);
                assert_eq!(ran.data, agents);
                assert_eq!(sessions.data, json!({ "sessions": [] }));
                for (j, missing) in [a, b, c].into_iter().enumerate() {
                    assert_eq!(missing.data["error"], "not_found");
                    let message = missing.data["message"].as_str().unwrap_or_default();
                    assert!(message.contains(&format!("ghost-{i}-{j}")), "{message}");
                }
                took
            })
        })
        .collect();
    for one in all {
        assert!(one.await.expect("a client") < Duration::from_secs(10));
    }
}
