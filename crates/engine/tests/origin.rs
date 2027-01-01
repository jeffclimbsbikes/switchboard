//! Requests that are not meant for this server: a rebound name, another site's page.

mod support;
#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use support::*;
use switchboard::config::Auth;
use switchboard::{api, link, types};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The status of a request written by hand, so that `Host` is exactly what the test says.
async fn status(served: &Served, method: &str, path: &str, headers: &[(&str, &str)]) -> u16 {
    let body = rpc("ping", serde_json::json!({})).to_string();
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nconnection: close\r\ncontent-type: application/json\r\n\
         accept: application/json, text/event-stream\r\ncontent-length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        request += &format!("{name}: {value}\r\n");
    }
    request += &format!("\r\n{body}");
    let mut stream = TcpStream::connect(served.web.addr).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    answer[9..12].parse().unwrap()
}

#[tokio::test]
async fn a_name_that_resolves_here_but_is_not_ours_gets_nothing() {
    let served = Setup::new(Auth::None).serve().await;
    let port = served.web.addr.port();
    for host in [
        format!("evil.example:{port}"),
        format!("localhost.evil.example:{port}"),
        format!("user@127.0.0.1:{port}"),
        "127.0.0.1".into(),
        format!("127.0.0.1:{}", port.wrapping_add(1)),
        "switchboard.test:8443".into(),
    ] {
        for path in ["/dashboard", "/dashboard/api/state", "/nothing"] {
            let got = status(&served, "GET", path, &[("host", &host)]).await;
            assert_eq!(got, 403, "{host} {path}");
        }
        assert_eq!(
            status(&served, "POST", "/mcp", &[("host", &host)]).await,
            403
        );
    }
    let ours = format!("127.0.0.1:{port}");
    assert_eq!(status(&served, "GET", "/dashboard", &[]).await, 403);
    let twice = [("host", ours.as_str()), ("host", "evil.example")];
    assert!([400, 403].contains(&status(&served, "GET", "/dashboard", &twice).await));
    assert!(served.stub.calls().is_empty());
}

#[tokio::test]
async fn a_local_client_without_an_origin_is_served_by_any_of_our_names() {
    let served = Setup::new(Auth::None).serve().await;
    let port = served.web.addr.port();
    for host in [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("LocalHost:{port}"),
        format!("[::1]:{port}"),
    ] {
        assert_eq!(
            status(&served, "POST", "/mcp", &[("host", &host)]).await,
            200,
            "{host}"
        );
    }
}

#[tokio::test]
async fn another_sites_page_cannot_post() {
    let served = Setup::new(Auth::None).serve().await;
    let host = served.web.addr.to_string();
    let own = format!("http://{host}");
    let respond = "/dashboard/api/sessions/otter/respond";
    for origin in [
        "https://evil.example",
        "null",
        "http://localhost:1",
        "https://claude.ai",
    ] {
        let got = status(
            &served,
            "POST",
            respond,
            &[("host", &host), ("origin", origin)],
        )
        .await;
        assert_eq!(got, 403, "{origin}");
    }
    assert!(served.stub.calls().is_empty());
    let evil = [("host", host.as_str()), ("origin", "https://evil.example")];
    assert_eq!(status(&served, "POST", "/mcp", &evil).await, 403);
    // With nobody signing in, not even the client sites may ask.
    for (origin, expected) in [(own.as_str(), 200), ("https://claude.ai", 403)] {
        let headers = [("host", host.as_str()), ("origin", origin)];
        assert_eq!(
            status(&served, "POST", "/mcp", &headers).await,
            expected,
            "{origin}"
        );
    }
    let both = [
        ("host", host.as_str()),
        ("origin", own.as_str()),
        ("origin", "https://evil.example"),
    ];
    assert_eq!(status(&served, "POST", "/mcp", &both).await, 403);
}

#[tokio::test]
async fn a_tunnel_reaches_us_by_the_public_name() {
    let served = Setup::new(access_login()).serve().await;
    let tunnel = [("host", "switchboard.test"), ("cf-ray", "1")];
    let metadata = "/.well-known/oauth-authorization-server";
    assert_eq!(status(&served, "GET", metadata, &tunnel).await, 200);
    assert_eq!(status(&served, "POST", "/mcp", &tunnel).await, 401);
    let with_port = [("host", "Switchboard.test:443")];
    assert_eq!(status(&served, "GET", metadata, &with_port).await, 200);
    let page = [("host", "switchboard.test"), ("origin", PUBLIC_URL)];
    let jwt = served.jwt(OWNER);
    let signed = [page[0], page[1], ("cf-access-jwt-assertion", jwt.as_str())];
    assert_eq!(status(&served, "GET", "/dashboard", &signed).await, 200);
    for path in ["/authorize", "/token", "/register", "/mcp"] {
        let evil = [
            ("host", "switchboard.test"),
            ("origin", "https://evil.example"),
        ];
        assert_eq!(status(&served, "POST", path, &evil).await, 403, "{path}");
    }
    // Only the consent page itself may send the decision.
    let other = [
        ("host", "switchboard.test"),
        ("origin", "https://claude.ai"),
    ];
    assert_eq!(status(&served, "POST", "/authorize", &other).await, 403);
}

#[tokio::test]
async fn the_client_sites_may_ask_where_people_sign_in() {
    let served = Setup::new(access_login()).serve().await;
    let tunnel = |origin| [("host", "switchboard.test"), ("origin", origin)];
    let claude = tunnel("https://claude.ai");
    assert_eq!(status(&served, "POST", "/mcp", &claude).await, 401);
}

#[tokio::test]
async fn a_body_only_called_json_in_a_parameter_is_not_taken() {
    let served = Setup::new(Auth::None).serve().await;
    for (content_type, expected) in [
        ("text/plain; x=application/json", 415),
        ("application/json-patch+json", 415),
        ("Application/JSON; charset=utf-8", 200),
    ] {
        let headers = [
            ("content-type", content_type),
            ("accept", "application/json, text/event-stream"),
        ];
        let body = rpc("ping", serde_json::json!({})).to_string();
        let reply = served.web.send("POST", "/mcp", &headers, body).await;
        assert_eq!(reply.status, expected, "{content_type}");
    }
}
