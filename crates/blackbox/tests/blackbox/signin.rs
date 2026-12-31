use blackbox::{
    CALLBACK, EMAIL, Mcp, Sandbox, authorize, code_grant, http, mcp_status, pkce, query,
    refresh_grant, register, sign_in,
};
use serde_json::{Value, json};

async fn json_at(url: &str) -> Value {
    let response = http().get(url).send().await.expect("an answer");
    response.json().await.expect("JSON")
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key]
        .as_str()
        .unwrap_or_else(|| panic!("no {key} in {value}"))
}

#[tokio::test]
async fn a_client_with_no_token_finds_its_way_to_a_working_mcp_connection() {
    let sandbox = Sandbox::new();
    let server = sandbox.sign_in_server(json!({})).await;
    let url = server.url();

    let unauth = http()
        .post(format!("{url}/mcp"))
        .send()
        .await
        .expect("answer");
    assert_eq!(unauth.status().as_u16(), 401);
    let challenge = unauth.headers()["www-authenticate"].to_str().expect("text");
    let metadata_url = challenge
        .strip_prefix("Bearer resource_metadata=\"")
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or_else(|| panic!("{challenge}"));
    assert_eq!(
        metadata_url,
        format!("{url}/.well-known/oauth-protected-resource/mcp")
    );
    let resource = json_at(metadata_url).await;
    assert_eq!(resource["resource"], format!("{url}/mcp"));
    assert_eq!(resource["authorization_servers"], json!([url]));

    let issuer = resource["authorization_servers"][0]
        .as_str()
        .expect("issuer");
    let metadata = json_at(&format!("{issuer}/.well-known/oauth-authorization-server")).await;
    for (key, expected) in [
        ("issuer", json!(issuer)),
        (
            "authorization_endpoint",
            json!(format!("{issuer}/authorize")),
        ),
        ("token_endpoint", json!(format!("{issuer}/token"))),
        ("registration_endpoint", json!(format!("{issuer}/register"))),
        ("code_challenge_methods_supported", json!(["S256"])),
        (
            "grant_types_supported",
            json!(["authorization_code", "refresh_token"]),
        ),
        ("token_endpoint_auth_methods_supported", json!(["none"])),
    ] {
        assert_eq!(metadata[key], expected, "{key}");
    }

    let client_id = register(&url).await;
    let pkce = pkce();
    let location = authorize(&url, &client_id, &pkce.challenge, "xyz").await;
    assert_eq!(location.as_str().split('?').next(), Some(CALLBACK));
    assert_eq!(query(&location, "state"), "xyz");

    let code = query(&location, "code");
    let (status, issued) = code_grant(&url, &client_id, &code, &pkce.verifier).await;
    assert_eq!(status, 200);
    assert_eq!(issued["token_type"], "Bearer");
    assert_eq!(issued["expires_in"], 3600);

    let client = Mcp::connect(&url, Some(text(&issued, "access_token"))).await;
    assert_eq!(
        client.call("sessions", json!({})).await.data,
        json!({ "sessions": [] })
    );
}

#[tokio::test]
async fn a_made_up_token_is_refused_and_told_why() {
    let sandbox = Sandbox::new();
    let server = sandbox.sign_in_server(json!({})).await;
    let response = http()
        .post(format!("{}/mcp", server.url()))
        .bearer_auth("made-up")
        .send()
        .await
        .expect("answer");
    assert_eq!(response.status().as_u16(), 401);
    let challenge = response.headers()["www-authenticate"]
        .to_str()
        .expect("text");
    assert!(challenge.contains("error=\"invalid_token\""), "{challenge}");
}

#[tokio::test]
async fn a_malformed_request_is_refused_without_a_stack_trace() {
    let sandbox = Sandbox::new();
    let server = sandbox.sign_in_server(json!({})).await;
    let response = http()
        .post(format!("{}/register", server.url()))
        .header("content-type", "application/json")
        .body("{")
        .send()
        .await
        .expect("answer");
    assert_eq!(response.status().as_u16(), 400);
    let body: Value = response.json().await.expect("JSON");
    assert_eq!(body["error"], "invalid_request");
}

#[tokio::test]
async fn the_wrong_pkce_verifier_gets_no_token() {
    let sandbox = Sandbox::new();
    let server = sandbox.sign_in_server(json!({})).await;
    let url = server.url();
    let client_id = register(&url).await;
    let location = authorize(&url, &client_id, &pkce().challenge, "st").await;
    let code = query(&location, "code");
    let (status, body) = code_grant(&url, &client_id, &code, &pkce().verifier).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"], "invalid_grant");
    assert_eq!(body["access_token"], Value::Null);
}

#[tokio::test]
async fn a_code_used_twice_fails_and_takes_the_first_tokens_with_it() {
    let sandbox = Sandbox::new();
    let server = sandbox.sign_in_server(json!({})).await;
    let url = server.url();
    let client_id = register(&url).await;
    let pkce = pkce();
    let location = authorize(&url, &client_id, &pkce.challenge, "st").await;
    let code = query(&location, "code");
    let (_, first) = code_grant(&url, &client_id, &code, &pkce.verifier).await;
    let access = text(&first, "access_token");
    assert_eq!(mcp_status(&url, Some(access)).await.ok(), Some(200));
    let (status, second) = code_grant(&url, &client_id, &code, &pkce.verifier).await;
    assert_eq!(status, 400);
    assert_eq!(second["error"], "invalid_grant");
    assert_eq!(mcp_status(&url, Some(access)).await.ok(), Some(401));
}

#[tokio::test]
async fn refresh_rotates_the_tokens_and_replaying_an_old_one_ends_the_grant() {
    let sandbox = Sandbox::new();
    let server = sandbox.sign_in_server(json!({})).await;
    let url = server.url();
    let signed_in = sign_in(&url).await;
    let (status, next) = refresh_grant(&url, &signed_in.client_id, &signed_in.refresh).await;
    assert_eq!(status, 200);
    assert_ne!(text(&next, "refresh_token"), signed_in.refresh);
    let access = text(&next, "access_token");
    assert_eq!(mcp_status(&url, Some(access)).await.ok(), Some(200));

    let (status, replay) = refresh_grant(&url, &signed_in.client_id, &signed_in.refresh).await;
    assert_eq!(status, 400);
    assert_eq!(replay["error"], "invalid_grant");
    assert_eq!(mcp_status(&url, Some(access)).await.ok(), Some(401));
    let newest = text(&next, "refresh_token");
    let (status, _) = refresh_grant(&url, &signed_in.client_id, newest).await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn a_sign_in_survives_kill_9_and_a_restart() {
    let sandbox = Sandbox::new();
    let server = sandbox.sign_in_server(json!({})).await;
    let url = server.url();
    let signed_in = sign_in(&url).await;
    server.kill9().await;
    server.start(&sandbox).await;
    let status = mcp_status(&url, Some(&signed_in.access)).await;
    assert_eq!(status.ok(), Some(200));
    let (status, _) = refresh_grant(&url, &signed_in.client_id, &signed_in.refresh).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn grants_lists_who_is_connected_and_revoke_signs_everyone_out_of_the_running_server() {
    let sandbox = Sandbox::new();
    let server = sandbox.sign_in_server(json!({})).await;
    let url = server.url();
    let people = [sign_in(&url).await, sign_in(&url).await];

    let list = sandbox.cli(&["grants", "--config", &server.config]).await;
    assert_eq!(list.code, Some(0));
    let grants: Vec<Value> = list
        .stdout
        .trim()
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON"))
        .collect();
    let mut listed: Vec<&str> = grants.iter().map(|g| text(g, "clientId")).collect();
    let mut expected: Vec<&str> = people.iter().map(|p| p.client_id.as_str()).collect();
    listed.sort_unstable();
    expected.sort_unstable();
    assert_eq!(listed, expected);
    assert!(grants.iter().all(|g| g["email"] == EMAIL));

    let revoke = sandbox
        .cli(&["grants", "--revoke", "--config", &server.config])
        .await;
    assert_eq!(
        (revoke.code, revoke.stdout.as_str()),
        (Some(0), "revoked 4 token(s)\n")
    );
    for person in &people {
        let status = mcp_status(&url, Some(&person.access)).await;
        assert_eq!(status.ok(), Some(401));
        let (status, _) = refresh_grant(&url, &person.client_id, &person.refresh).await;
        assert_eq!(status, 400);
    }
    let after = sandbox.cli(&["grants", "--config", &server.config]).await;
    assert_eq!(after.stdout, "no active grants\n");
}
