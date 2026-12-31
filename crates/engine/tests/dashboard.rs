//! The web dashboard and the limits of the listener, over real sockets.

mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::Extension;
use serde_json::{Value, json};
use support::*;
use switchboard::api::{Caller, Error, ErrorCode, Program};
use switchboard::config::Auth;
use switchboard::http as front;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

const A: &str = "/dashboard/api/accounts";
const M: &str = "/dashboard/api/machines";

async fn open() -> Served {
    Setup::new(Auth::None).serve().await
}

/// The headers of a post the page itself sends.
fn from_page() -> Vec<(&'static str, &'static str)> {
    vec![("origin", PUBLIC_URL)]
}

#[tokio::test]
async fn the_page_comes_with_its_guards() {
    let served = open().await;
    let page = served.web.get("/dashboard", &[]).await;
    assert_eq!(page.status, 200);
    assert_eq!(page.header("content-type"), "text/html; charset=utf-8");
    assert_eq!(page.header("cache-control"), "no-store");
    assert_eq!(page.header("x-frame-options"), "DENY");
    assert_eq!(page.header("x-content-type-options"), "nosniff");
    assert_eq!(page.header("referrer-policy"), "no-referrer");
    let csp = page.header("content-security-policy");
    assert!(csp.starts_with("default-src 'none'") && csp.contains("form-action 'none'"));
    for piece in [
        "rel=\"apple-touch-icon\"",
        "/dashboard/api/state",
        "executing now",
        "id=\"claudeLogin\"",
        "id=\"machines\"",
        "pendingBlock(s.pending, false, s.name)",
    ] {
        assert!(page.text.contains(piece), "{piece}");
    }
    for gone in ["__LOGIN_", "run_as", "window.confirm"] {
        assert!(!page.text.contains(gone), "{gone}");
    }
}

#[tokio::test]
async fn access_is_checked_on_every_dashboard_path() {
    let served = Setup::new(access_login()).serve().await;
    let stranger = served.jwt("stranger@example.com");
    for path in [
        "/dashboard",
        "/dashboard/api/state",
        "/dashboard/api/sessions/x",
    ] {
        for jwt in [None, Some("garbage"), Some(stranger.as_str())] {
            let headers: Vec<(&str, &str)> = jwt
                .iter()
                .map(|j| ("cf-access-jwt-assertion", *j))
                .collect();
            let reply = served.web.get(path, &headers).await;
            assert_eq!(reply.status, 403, "{path}");
            assert_eq!(reply.header("cache-control"), "no-store");
            if path.contains("/api/") {
                assert_eq!(reply.json(), json!({ "error": "forbidden" }));
            } else {
                assert!(reply.text.contains("Cloudflare Access"));
            }
        }
        let jwt = served.jwt(OWNER);
        let ok = served
            .web
            .get(path, &[("cf-access-jwt-assertion", &jwt)])
            .await;
        assert_eq!(ok.status, 200, "{path}");
    }
}

#[tokio::test]
async fn the_state_has_the_tools_the_grants_and_no_secrets() {
    let served = Setup::new(access_login()).serve().await;
    served.sign_in(OWNER).await;
    let jwt = served.jwt(OWNER);
    let header = [("cf-access-jwt-assertion", jwt.as_str())];
    let reply = served.web.get("/dashboard/api/state", &header).await;
    let state = reply.json();
    assert_eq!(
        state["viewer"],
        json!({ "email": OWNER, "restricted": false })
    );
    assert_eq!(state["version"], switchboard::VERSION);
    assert!(state["uptimeSeconds"].is_u64() && state["now"].is_string());
    assert_eq!(state["mcp"]["instructions"], switchboard::mcp::INSTRUCTIONS);
    let tools = state["mcp"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 8);
    assert!(tools.iter().all(|t| t["inputSchema"]["type"] == "object"));
    assert!(tools.iter().all(|t| t.get("execution").is_none()));
    assert_eq!(state["grants"].as_array().unwrap().len(), 1);
    assert_eq!(state["grants"][0]["clientName"], "Claude");
    assert!(state["grants"][0].get("family").is_none());
    assert_eq!(
        state["config"]["auth"],
        json!({ "login": "cloudflare-access", "team": TEAM, "allowed": 2 })
    );
    assert_eq!(
        state["config"]["notify"],
        json!({ "channels": ["telegram", "ntfy"], "nagAfterMs": 600_000 })
    );
    for secret in ["secret-topic", "99887766", "TELEGRAM_BOT_TOKEN"] {
        assert!(!reply.text.contains(secret), "{secret}");
    }
    let lean = served
        .web
        .get("/dashboard/api/state?tools=0", &header)
        .await;
    assert!(lean.json().get("mcp").is_none());
}

#[tokio::test]
async fn dev_login_uses_the_configured_email() {
    let served = Setup::new(Auth::Dev {
        email: "Dev@Example.com".into(),
    })
    .serve()
    .await;
    let state = served.web.get("/dashboard/api/state", &[]).await.json();
    assert_eq!(state["viewer"]["email"], "dev@example.com");
}

#[tokio::test]
async fn session_detail_pages_and_reports_what_is_wrong() {
    let served = open().await;
    let get = async |query: &str| {
        served
            .web
            .get(&format!("/dashboard/api/sessions/mini%2Fotter{query}"), &[])
            .await
    };
    assert_eq!(get("?since=2&limit=5").await.json()["lastSeq"], 7);
    assert_eq!(
        served.stub.took(),
        ["detail mini/otter since=Some(2) limit=Some(5)"]
    );
    for bad in ["?since=abc", "?limit=-1", "?since=1&since=2", "?limit="] {
        assert_eq!(get(bad).await.status, 400, "{bad}");
    }
    for (code, status) in [(ErrorCode::NotFound, 404), (ErrorCode::Unreachable, 503)] {
        *served.stub.fails.lock().unwrap() = Some(Error::new(code, "no"));
        let reply = get("").await;
        assert_eq!(
            (reply.status, &reply.json()["message"]),
            (status, &json!("no"))
        );
    }
}

#[tokio::test]
async fn answering_needs_the_page_and_maps_refusals() {
    let served = open().await;
    let path = "/dashboard/api/sessions/otter/respond";
    let good = json!({ "request": "r1", "answer": "allow" });
    let post = async |headers: &[(&str, &str)], body: &Value| {
        served.web.post_json(path, headers, body).await
    };
    let cross = post(&[("sec-fetch-site", "cross-site")], &good).await;
    assert_eq!(cross.status, 403);
    let form = served
        .web
        .send(
            "POST",
            path,
            &[("content-type", "text/plain")],
            good.to_string(),
        )
        .await;
    assert_eq!(form.status, 403);
    assert_eq!(post(&[], &json!({ "request": "r1" })).await.status, 400);
    assert!(served.stub.took().is_empty());

    let ok = post(&[], &good).await;
    assert_eq!(ok.status, 200);
    assert_eq!(ok.json()["session"]["session"], "otter");
    assert_eq!(served.stub.took(), ["respond otter r1 allow by owner"]);
    for (code, status) in [
        (ErrorCode::NotFound, 404),
        (ErrorCode::BadAnswer, 400),
        (ErrorCode::NoPendingRequest, 409),
        (ErrorCode::Unreachable, 503),
    ] {
        *served.stub.fails.lock().unwrap() = Some(Error::new(code, "no"));
        assert_eq!(post(&[], &good).await.status, status);
    }
}

#[tokio::test]
async fn the_default_model_can_be_set_and_reset() {
    let served = open().await;
    let path = "/dashboard/api/agents/mini%2Fclaude/default-model";
    for bad in [json!({}), json!({ "model": 3 }), json!({ "model": "" })] {
        assert_eq!(served.web.post_json(path, &[], &bad).await.status, 400);
    }
    let set = served
        .web
        .post_json(path, &[], &json!({ "model": "small" }))
        .await;
    assert_eq!(set.json()["model"], "small");
    assert_eq!(set.json()["agent"]["id"], "mini/claude");
    served
        .web
        .post_json(path, &[], &json!({ "model": null }))
        .await;
    assert_eq!(
        served.stub.took(),
        [
            "default_model mini/claude Some(\"small\") by owner",
            "default_model mini/claude None by owner",
        ]
    );
    *served.stub.fails.lock().unwrap() = Some(Error::new(ErrorCode::Forbidden, "no"));
    let refused = served
        .web
        .post_json(path, &[], &json!({ "model": "x" }))
        .await;
    assert_eq!(refused.status, 403);
}

#[tokio::test]
async fn history_is_empty_without_an_archive_and_searches_with_one() {
    let served = open().await;
    let get = async |query: &str| {
        served
            .web
            .get(&format!("/dashboard/api/history{query}"), &[])
            .await
    };
    assert_eq!(get("?q=x").await.json(), json!({ "entries": [] }));
    served.stub.history.store(true, Ordering::Relaxed);
    assert_eq!(
        get("?q=packing&limit=3").await.json()["entries"][0]["session"],
        "otter"
    );
    assert_eq!(
        served.stub.took(),
        ["history Some(\"packing\") None Some(3)"]
    );
    assert_eq!(get("?limit=x").await.status, 400);
    assert_eq!(get("?q=a&q=b").await.status, 400);
    *served.stub.fails.lock().unwrap() = Some(Error::new(ErrorCode::NotFound, "gone"));
    assert_eq!(get("?session=ghost").await.status, 404);
}

#[tokio::test]
async fn claude_logins_can_be_listed_started_and_finished() {
    let served = open().await;
    let list = served.web.get(A, &[]).await.json();
    assert_eq!(list[0]["account"], "self");
    assert_eq!(list[0]["status"], "logged_out");
    assert_eq!(
        (&list[1]["account"], &list[1]["status"]),
        (&json!("mini/self"), &json!("unknown"))
    );

    let start = served
        .web
        .post_json(&format!("{A}/mini%2Fself/login"), &from_page(), &json!({}))
        .await;
    assert_eq!(start.json()["loginId"], "l1");
    let submit = async |body: &str| {
        let mut headers = vec![("content-type", "application/json")];
        headers.extend(from_page());
        let path = format!("{A}/self/login/l1");
        served
            .web
            .send("POST", &path, &headers, body.to_string())
            .await
    };
    let done = submit(r#"{"code":"good#abc"}"#).await;
    assert_eq!(
        (done.status, &done.json()["account"]["account"]),
        (200, &json!("self"))
    );
    assert!(!done.text.contains("good#abc"));
    let wrong = submit(r#"{"code":"wrong"}"#).await;
    assert_eq!((wrong.status, &wrong.json()["ok"]), (422, &json!(false)));
    assert_eq!(submit(r#"{"code":"stale"}"#).await.status, 409);
    assert_eq!(submit(r#"{"code":"bad shape"}"#).await.status, 400);
    assert_eq!(submit(r#"{"code":5}"#).await.status, 400);
    assert_eq!(submit("{nope").await.status, 400);
    let nobody = served
        .web
        .post_json(&format!("{A}/nobody/login"), &from_page(), &json!({}))
        .await;
    assert_eq!(nobody.status, 404);
    assert_eq!(
        served.logins.submitted.lock().unwrap()[0],
        "start mini/self"
    );
}

#[tokio::test]
async fn only_the_page_can_start_a_login_or_change_machines() {
    let served = open().await;
    let host = served.web.addr.to_string();
    let own = format!("http://{host}");
    let cases: [&[(&str, &str)]; 3] = [
        &[],
        &[("origin", "https://evil.example.com")],
        &[("origin", PUBLIC_URL), ("sec-fetch-site", "cross-site")],
    ];
    let posts = [
        format!("{A}/self/login"),
        format!("{A}/self/login/l1"),
        M.to_string(),
        format!("{M}/mini/remove"),
    ];
    let body = json!({ "address": "a", "code": "c" });
    for path in &posts {
        for headers in cases {
            let reply = served.web.post_json(path, headers, &body).await;
            assert_eq!(reply.status, 403, "{path} {headers:?}");
        }
        let form = served
            .web
            .post_form(path, &from_page(), &[("code", "c")])
            .await;
        assert_eq!(form.status, 415, "{path}");
    }
    assert!(served.logins.submitted.lock().unwrap().is_empty());
    assert!(served.fleet.calls.lock().unwrap().is_empty());
    let same_host = served
        .web
        .post_json(&format!("{A}/self/login"), &[("origin", &own)], &json!({}))
        .await;
    assert_eq!(same_host.status, 200);
}

#[tokio::test]
async fn machines_are_listed_added_and_removed() {
    let served = open().await;
    assert_eq!(
        served.web.get(M, &[]).await.json()[0]["agents"][0],
        "mini/claude"
    );
    let add = async |code: &str| {
        let body = json!({ "address": "mini.example.com", "code": code });
        served.web.post_json(M, &from_page(), &body).await
    };
    assert_eq!(add("").await.status, 400);
    let wrong = add("wrong").await;
    assert_eq!(
        (wrong.status, &wrong.json()["message"]),
        (400, &json!("The code is not right."))
    );
    let waiting = add("ABCD-EFGH-JKLM").await.json();
    assert_eq!(waiting["state"], "waiting_for_approval");
    let done = served
        .web
        .get("/dashboard/api/pairing/p1", &[])
        .await
        .json();
    assert_eq!(done["state"], "connected");
    assert_eq!(
        served
            .web
            .get("/dashboard/api/pairing/no", &[])
            .await
            .status,
        404
    );
    let removed = served
        .web
        .post_json(&format!("{M}/mini/remove"), &from_page(), &json!({}))
        .await;
    assert_eq!(removed.status, 200);
    assert_eq!(
        served.fleet.calls.lock().unwrap().last().unwrap(),
        "remove mini"
    );
}

/// `pages` alone, as behind the front door: whoever put the caller there is believed.
#[tokio::test]
async fn a_program_sees_its_own_accounts_and_no_machines() {
    let setup = Setup::new(Auth::None);
    let (stub, logins, fleet) = Default::default();
    let caller = Caller {
        email: None,
        program: Some(Arc::new(Program {
            name: "ops".into(),
            agents: vec!["claude".into()],
            workspaces: Vec::new(),
        })),
    };
    let router = front::pages(setup.deps(&stub, &logins, &fleet)).layer(Extension(caller));
    let stop = CancellationToken::new();
    let web = Web::new(listen(router, stop.clone()).await);
    let list = web.get(A, &[]).await.json();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(web.get(M, &[]).await.status, 403);
    let state = web.get("/dashboard/api/state?tools=0", &[]).await.json();
    assert_eq!(state["viewer"]["restricted"], true);
    assert_eq!(state["grants"], json!([]));
    let other = web
        .post_json(&format!("{A}/mini%2Fself/login"), &from_page(), &json!({}))
        .await;
    assert_eq!(other.status, 404);
    stop.cancel();
}

/// Writes `request` and reads until the server closes or has answered.
async fn raw(served: &Served, request: &[u8]) -> String {
    let mut stream = TcpStream::connect(served.web.addr).await.unwrap();
    let _ = stream.write_all(request).await;
    let mut answer = vec![0; 2048];
    let n = stream.read(&mut answer).await.unwrap_or(0);
    String::from_utf8_lossy(&answer[..n]).into_owned()
}

#[tokio::test]
async fn oversized_requests_are_refused() {
    let served = open().await;
    let long = format!(
        "GET /dashboard HTTP/1.1\r\nhost: x\r\nx-big: {}\r\n\r\n",
        "a".repeat(60_000)
    );
    let answer = raw(&served, long.as_bytes()).await;
    assert!(
        answer.is_empty() || answer.starts_with("HTTP/1.1 431"),
        "{answer}"
    );
    let many: String = (0..150).map(|i| format!("x-{i}: 1\r\n")).collect();
    let answer = raw(
        &served,
        format!("GET /dashboard HTTP/1.1\r\n{many}\r\n").as_bytes(),
    )
    .await;
    assert!(answer.starts_with("HTTP/1.1 431"), "{answer}");

    // Refused from the declared length or as it arrives, without waiting for all of it.
    let head = "POST /mcp HTTP/1.1\r\nhost: x\r\ncontent-type: application/json\r\naccept: application/json, text/event-stream\r\ncontent-length: 20000000\r\n\r\n";
    let mut request = head.as_bytes().to_vec();
    request.extend(vec![b' '; 13 * 1024 * 1024]);
    let answer = raw(&served, &request).await;
    assert!(
        answer.is_empty() || answer.starts_with("HTTP/1.1 413"),
        "{answer}"
    );
    let big = served
        .web
        .send(
            "POST",
            "/dashboard/api/sessions/otter/respond",
            &[("content-type", "application/json")],
            "x".repeat(20_000),
        )
        .await;
    assert_eq!(big.status, 413);
    assert_eq!(served.web.get("/dashboard", &[]).await.status, 200);
}

#[tokio::test]
async fn slow_peers_do_not_hold_up_others_and_stop_closes_idle_connections() {
    let setup = Setup::new(Auth::None);
    let deps = setup.deps(
        &Default::default(),
        &Default::default(),
        &Default::default(),
    );
    let stop = CancellationToken::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serving = tokio::spawn(front::serve(
        listener,
        front::app(deps).unwrap(),
        stop.clone(),
    ));
    let mut slow = Vec::new();
    for _ in 0..50 {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /dashboard HTTP/1.1\r\nhos")
            .await
            .unwrap();
        slow.push(stream);
    }
    let web = Web::new(addr);
    assert_eq!(web.get("/dashboard", &[]).await.status, 200);
    stop.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(10), serving)
        .await
        .expect("serve did not stop")
        .unwrap();
}
