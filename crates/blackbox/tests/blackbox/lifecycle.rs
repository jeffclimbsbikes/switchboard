use std::time::{Duration, Instant};

use blackbox::{EMAIL, EXIT_OK, Mcp, Sandbox, free_port, http, mcp_status, sign_in};
use rustix::process::Signal;
use serde_json::json;

#[tokio::test]
async fn sigterm_and_sigint_stop_an_idle_server_with_exit_0() {
    for signal in [Signal::TERM, Signal::INT] {
        let sandbox = Sandbox::new();
        let server = sandbox.server(json!({})).await;
        server.client().await.call("sessions", json!({})).await;
        let began = Instant::now();
        assert_eq!(server.stop_with(signal).await, EXIT_OK, "{signal:?}");
        assert!(began.elapsed() < Duration::from_secs(3), "{signal:?}");
        let url = format!("{}/mcp", server.url());
        assert!(http().get(url).send().await.is_err());
    }
}

#[tokio::test]
async fn a_port_already_in_use_makes_serve_fail_and_say_so() {
    let sandbox = Sandbox::new();
    let first = sandbox.server(json!({})).await;
    let over = json!({ "state_dir": sandbox.dir("second-state") });
    let config = sandbox.write_config(&sandbox.settings(first.port, over));
    let second = sandbox.spawn(&["serve", "--config", &config]);
    let exit = second.exited().await;
    assert_ne!(exit.code, Some(0));
    let said = second.stderr();
    assert!(
        said.contains("Address already in use") || said.contains("EADDRINUSE"),
        "{said}"
    );
    assert!(!second.output().contains("listening on"));
}

#[tokio::test]
async fn a_second_server_on_the_same_state_refuses_and_a_killed_one_leaves_no_lock() {
    let sandbox = Sandbox::new();
    let first = sandbox.server(json!({})).await;
    let config = sandbox.write_config(&sandbox.settings(free_port(), json!({})));
    let second = sandbox.cli(&["serve", "--config", &config]).await;
    assert_eq!(second.code, Some(4));
    assert!(
        second.stderr.contains("already running"),
        "{}",
        second.stderr
    );
    let answer = first.client().await.call("sessions", json!({})).await;
    assert!(!answer.is_error);
    first.kill9().await;
    first.start(&sandbox).await;
}

#[tokio::test]
async fn ten_restarts_on_the_same_state_keep_the_sign_in() {
    let sandbox = Sandbox::new();
    let server = sandbox.sign_in_server(json!({})).await;
    let access = sign_in(&server.url()).await.access;
    for i in 0..10 {
        server
            .stop_with(if i % 2 == 1 {
                Signal::KILL
            } else {
                Signal::TERM
            })
            .await;
        server.start(&sandbox).await;
        let status = mcp_status(&server.url(), Some(&access)).await;
        assert_eq!(status.ok(), Some(200), "restart {i}");
    }
}

#[tokio::test]
async fn kill_9_at_several_points_of_startup_leaves_state_the_next_start_can_use() {
    let sandbox = Sandbox::new();
    let port = free_port();
    let over = json!({
        "public_url": format!("http://127.0.0.1:{port}"),
        "auth": { "login": "dev", "email": EMAIL },
    });
    let config = sandbox.write_config(&sandbox.settings(port, over));
    for delay in [0, 2, 5, 10, 20, 40, 80, 120, 200, 300] {
        let proc = sandbox.spawn(&["serve", "--config", &config]);
        blackbox::sleep(delay).await;
        proc.signal(Signal::KILL);
        proc.exited().await;
    }
    let server = sandbox.sign_in_server(json!({})).await;
    let access = sign_in(&server.url()).await.access;
    let client = Mcp::connect(&server.url(), Some(&access)).await;
    assert_eq!(
        client.call("sessions", json!({})).await.data,
        json!({ "sessions": [] })
    );
}
