//! Signing in, as claude.ai and other MCP clients do it, over real sockets.

mod support;
#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::routing::{any, post};
use axum::{Extension, Router};
use serde_json::{Value, json};
use support::*;
use switchboard::api::Caller;
use switchboard::config::{Auth, MachineClient};
use switchboard::http::auth::{self, Options, Outside, SignIn};
use switchboard::http::{self as front};
use switchboard::{api, link, types};
use tokio_util::sync::CancellationToken;

const PRM: &str = "https://switchboard.test/.well-known/oauth-protected-resource/mcp";

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

#[tokio::test]
async fn a_client_with_no_token_finds_its_way_to_a_working_connection() {
    let served = Setup::new(access_login()).serve().await;
    let web = &served.web;

    let unauth = web.mcp(&[], &rpc("tools/list", json!({}))).await;
    assert_eq!(unauth.status, 401);
    assert_eq!(
        unauth.header("www-authenticate"),
        format!("Bearer resource_metadata=\"{PRM}\"")
    );
    assert_eq!(unauth.json(), json!({ "error": "unauthorized" }));
    for path in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
    ] {
        let prm = web.get(path, &[]).await.json();
        assert_eq!(prm["resource"], RESOURCE);
        assert_eq!(prm["authorization_servers"], json!([PUBLIC_URL]));
        assert_eq!(prm["bearer_methods_supported"], json!(["header"]));
        assert_eq!(prm["scopes_supported"], json!(["mcp", "offline_access"]));
    }
    for path in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/openid-configuration",
    ] {
        let server = web.get(path, &[]).await.json();
        assert_eq!(server["issuer"], PUBLIC_URL);
        for (key, at) in [
            ("authorization_endpoint", "authorize"),
            ("token_endpoint", "token"),
            ("registration_endpoint", "register"),
        ] {
            assert_eq!(server[key], format!("{PUBLIC_URL}/{at}"));
        }
        assert_eq!(server["code_challenge_methods_supported"], json!(["S256"]));
        assert_eq!(
            server["token_endpoint_auth_methods_supported"],
            json!(["none"])
        );
        assert_eq!(server["client_id_metadata_document_supported"], true);
    }

    let client = served.register().await;
    let (verifier, challenge) = pkce();
    let jwt = served.jwt(OWNER);
    let page = served.authorize(Some(&jwt), &client, &challenge, &[]).await;
    assert_eq!(page.status, 200);
    assert!(
        page.text
            .contains("Allow Claude to use switchboard on switchboard.test?")
    );
    assert!(page.text.contains(OWNER));
    assert_eq!(page.header("x-frame-options"), "DENY");
    let done = served.decide(Some(&jwt), &page, "allow").await;
    let location = done.location();
    assert!(location.as_str().starts_with(CALLBACK));
    let params: std::collections::HashMap<_, _> = location.query_pairs().collect();
    assert_eq!(params["state"], "xyz");

    let issued = served
        .exchange(&client, &params["code"], &verifier, &[])
        .await;
    assert_eq!(issued.status, 200);
    assert_eq!(issued.header("cache-control"), "no-store");
    let issued = issued.json();
    assert_eq!(issued["token_type"], "Bearer");
    assert_eq!(issued["expires_in"], 3600);
    assert_eq!(
        web.mcp_status(Some(text(&issued["access_token"]))).await,
        200
    );

    let second = served
        .refresh(&client, text(&issued["refresh_token"]))
        .await;
    assert_eq!(second.status, 200);
    let second = second.json();
    assert_ne!(second["refresh_token"], issued["refresh_token"]);
    assert_eq!(
        web.mcp_status(Some(text(&second["access_token"]))).await,
        200
    );
    let grants = auth::list_grants(&served.db).unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].client_name.as_deref(), Some("Claude"));
    assert_eq!(grants[0].email, OWNER);

    let replay = served
        .refresh(&client, text(&issued["refresh_token"]))
        .await;
    assert_eq!(replay.status, 400);
    assert_eq!(replay.json()["error"], "invalid_grant");
    assert_eq!(
        web.mcp_status(Some(text(&second["access_token"]))).await,
        401
    );
    let after = served
        .refresh(&client, text(&second["refresh_token"]))
        .await;
    assert_eq!(after.status, 400);
    assert!(auth::list_grants(&served.db).unwrap().is_empty());
}

#[tokio::test]
async fn a_code_is_spent_once_and_only_with_its_proof() {
    let served = Setup::new(access_login()).serve().await;
    let client = served.register().await;
    let other = served.register().await;
    let (verifier, challenge) = pkce();
    let code = || served.code(OWNER, &client, &challenge, CALLBACK);
    let refused = |reply: Reply| {
        assert_eq!(reply.status, 400, "{reply:?}");
        reply.json()["error"].as_str().unwrap().to_string()
    };

    let first = code().await;
    let wrong = served.exchange(&client, &first, &pkce().0, &[]).await;
    assert_eq!(refused(wrong), "invalid_grant");
    let burned = served.exchange(&client, &first, &verifier, &[]).await;
    assert_eq!(refused(burned), "invalid_grant");

    let second = code().await;
    let ok = served
        .exchange(&client, &second, &verifier, &[])
        .await
        .json();
    let access = text(&ok["access_token"]).to_string();
    assert_eq!(served.web.mcp_status(Some(&access)).await, 200);
    let again = served.exchange(&client, &second, &verifier, &[]).await;
    assert_eq!(refused(again), "invalid_grant");
    assert_eq!(served.web.mcp_status(Some(&access)).await, 401);

    let third = code().await;
    let elsewhere = served
        .exchange(
            &client,
            &third,
            &verifier,
            &[("redirect_uri", "http://localhost/callback")],
        )
        .await;
    assert_eq!(refused(elsewhere), "invalid_grant");
    let fourth = code().await;
    let resource = served
        .exchange(
            &client,
            &fourth,
            &verifier,
            &[("resource", "https://elsewhere.test/mcp")],
        )
        .await;
    assert_eq!(refused(resource), "invalid_target");
    let fifth = code().await;
    let thief = served.exchange(&other, &fifth, &verifier, &[]).await;
    assert_eq!(refused(thief), "invalid_grant");
    let sixth = code().await;
    served.later(61_000);
    let late = served.exchange(&client, &sixth, &verifier, &[]).await;
    assert_eq!(refused(late), "invalid_grant");
}

#[tokio::test]
async fn token_requests_get_the_errors_of_the_standard_and_json_is_accepted() {
    let served = Setup::new(access_login()).serve().await;
    let client = served.register().await;
    let ask = async |fields: &[(&str, &str)]| {
        let reply = served.web.post_form("/token", &[], fields).await;
        reply.json()["error"].as_str().unwrap().to_string()
    };
    assert_eq!(ask(&[]).await, "invalid_request");
    assert_eq!(
        ask(&[("grant_type", "client_credentials"), ("client_id", &client)]).await,
        "unsupported_grant_type"
    );
    let unknown = served.refresh("nobody", "x").await;
    assert_eq!(
        (unknown.status, text(&unknown.json()["error"])),
        (401, "invalid_client")
    );
    assert_eq!(
        ask(&[("grant_type", "refresh_token"), ("client_id", &client)]).await,
        "invalid_request"
    );
    let bogus = served.refresh(&client, "bogus").await;
    assert_eq!(bogus.json()["error"], "invalid_grant");

    let (verifier, challenge) = pkce();
    let code = served.code(OWNER, &client, &challenge, CALLBACK).await;
    let body = json!({
        "grant_type": "authorization_code", "client_id": client, "code": code,
        "code_verifier": verifier, "redirect_uri": CALLBACK,
    });
    assert_eq!(served.web.post_json("/token", &[], &body).await.status, 200);

    let broken = served
        .web
        .send(
            "POST",
            "/register",
            &[("content-type", "application/json")],
            "{",
        )
        .await;
    assert_eq!(
        (broken.status, text(&broken.json()["error"])),
        (400, "invalid_request")
    );
    let big = served
        .web
        .send("POST", "/token", &[], "x".repeat(40_000))
        .await;
    assert_eq!(big.status, 413);
}

#[tokio::test]
async fn tokens_expire_and_cannot_move_between_clients() {
    let served = Setup::new(access_login()).serve().await;
    let (client, access, refresh) = served.sign_in(OWNER).await;
    let other = served.register().await;
    assert_eq!(served.refresh(&other, &refresh).await.status, 400);

    served.later(3_600_001);
    let expired = served
        .web
        .mcp(
            &[("authorization", &format!("Bearer {access}"))],
            &rpc("tools/list", json!({})),
        )
        .await;
    assert_eq!(expired.status, 401);
    assert!(expired.header("www-authenticate").contains(PRM));
    let next = served.refresh(&client, &refresh).await;
    assert_eq!(next.status, 200);
    let next = next.json();
    assert_eq!(
        served
            .web
            .mcp_status(Some(text(&next["access_token"])))
            .await,
        200
    );
    served.later(31 * 86_400_000);
    let dead = served.refresh(&client, text(&next["refresh_token"])).await;
    assert_eq!(dead.status, 400);
}

#[tokio::test]
async fn a_made_up_token_is_refused_and_told_why() {
    let served = Setup::new(access_login()).serve().await;
    for header in ["Bearer made-up", "Basic abc", "Bearer two words"] {
        let reply = served
            .web
            .mcp(&[("authorization", header)], &rpc("ping", json!({})))
            .await;
        assert_eq!(reply.status, 401, "{header}");
        assert!(
            reply
                .header("www-authenticate")
                .contains("error=\"invalid_token\"")
        );
    }
}

#[tokio::test]
async fn signing_out_everyone_or_one_person() {
    let served = Setup::new(access_login()).serve().await;
    let (owner_client, owner, owner_refresh) = served.sign_in(OWNER).await;
    let (_, other, _) = served.sign_in("other@example.com").await;

    assert_eq!(
        auth::revoke_email(&served.db, "Other@example.com").unwrap(),
        2
    );
    assert_eq!(served.web.mcp_status(Some(&other)).await, 401);
    assert_eq!(served.web.mcp_status(Some(&owner)).await, 200);
    assert_eq!(auth::revoke_all(&served.db).unwrap(), 2);
    assert_eq!(served.web.mcp_status(Some(&owner)).await, 401);
    assert_eq!(
        served.refresh(&owner_client, &owner_refresh).await.status,
        400
    );
}

/// The tables and the hashing of 0.1.0: hashes here were made outside this program.
#[tokio::test]
async fn a_token_issued_by_the_old_engine_still_works() {
    let setup = Setup::new(access_login());
    setup
        .db
        .lock()
        .execute_batch(
            "CREATE TABLE oauth_tokens (
               hash TEXT PRIMARY KEY, kind TEXT NOT NULL, family TEXT NOT NULL, client_id TEXT NOT NULL,
               email TEXT NOT NULL, resource TEXT NOT NULL, scope TEXT NOT NULL,
               used INTEGER NOT NULL DEFAULT 0, revoked INTEGER NOT NULL DEFAULT 0,
               created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL);
             INSERT INTO oauth_tokens VALUES
               ('087bf36ab52d0876a811e5c2d2031f659baf7352e91d9a199e30cf571d8284fd', 'access', 'f', 'c',
                'owner@example.com', 'https://switchboard.test/mcp', 'mcp', 0, 0, 0, 99999999999999);",
        )
        .unwrap();
    let served = setup.serve().await;
    assert_eq!(served.web.mcp_status(Some("a-token-from-0.1.0")).await, 200);
}

#[tokio::test]
async fn access_tokens_are_checked_in_every_part() {
    let served = Setup::new(access_login()).serve().await;
    let client = served.register().await;
    let (_, challenge) = pkce();
    let status =
        async |jwt: Option<&str>| served.authorize(jwt, &client, &challenge, &[]).await.status;
    assert_eq!(status(None).await, 403);
    assert_eq!(status(Some("garbage")).await, 403);
    assert_eq!(status(Some(&served.jwt("OTHER@example.com"))).await, 200);
    assert_eq!(status(Some(&served.jwt("stranger@example.com"))).await, 403);

    let now = served.now_ms() / 1000;
    let good = served.cloudflare.claims(OWNER, served.now_ms());
    let changed = |change: &dyn Fn(&mut Claims)| {
        let mut token = good.clone();
        change(&mut token);
        served.cloudflare.sign(&token)
    };
    for jwt in [
        changed(&|t| t.claims["exp"] = json!(now - 1)),
        changed(&|t| {
            t.claims.as_object_mut().unwrap().remove("exp");
        }),
        changed(&|t| t.claims["nbf"] = json!(now + 600)),
        changed(&|t| t.claims["aud"] = json!(["someone-else"])),
        changed(&|t| t.claims["iss"] = json!("https://evil.cloudflareaccess.com")),
        changed(&|t| t.header["alg"] = json!("HS256")),
        changed(&|t| t.header["alg"] = json!("none")),
        changed(&|t| t.signed_by_another = true),
    ] {
        let reply = served.authorize(Some(&jwt), &client, &challenge, &[]).await;
        assert_eq!(reply.status, 403);
        assert!(reply.text.contains("Cloudflare Access"));
    }
    let unsigned = good.clone();
    let jwt = served.cloudflare.sign(&unsigned);
    let cut = &jwt[..=jwt.rfind('.').unwrap()];
    assert_eq!(status(Some(cut)).await, 403);
}

#[tokio::test]
async fn signing_keys_are_cached_and_refetched_at_most_once_a_minute() {
    let served = Setup::new(access_login()).serve().await;
    let fetched = || *served.cloudflare.fetched.lock().unwrap();
    let visit = async || {
        let jwt = served.jwt(OWNER);
        served
            .web
            .get("/dashboard", &[("cf-access-jwt-assertion", &jwt)])
            .await
            .status
    };
    for _ in 0..3 {
        assert_eq!(visit().await, 200);
    }
    assert_eq!(fetched(), 1);

    *served.cloudflare.kid.lock().unwrap() = "k2".into();
    assert_eq!(visit().await, 403);
    assert_eq!(fetched(), 1);
    served.later(61_000);
    assert_eq!(visit().await, 200);
    assert_eq!(fetched(), 2);
}

#[tokio::test]
async fn only_the_person_who_asked_can_decide_and_only_once() {
    let served = Setup::new(access_login()).serve().await;
    let client = served.register().await;
    let (_, challenge) = pkce();
    let jwt = served.jwt(OWNER);
    let page = served.authorize(Some(&jwt), &client, &challenge, &[]).await;
    assert_eq!(served.decide(None, &page, "allow").await.status, 403);
    let other = served.jwt("other@example.com");
    assert_eq!(
        served.decide(Some(&other), &page, "allow").await.status,
        403
    );
    let pending = field(&page.text, "pending");
    let forged = served
        .web
        .post_form(
            "/authorize",
            &[("cf-access-jwt-assertion", &jwt)],
            &[
                ("pending", &pending),
                ("csrf", "nope"),
                ("decision", "allow"),
            ],
        )
        .await;
    assert_eq!(forged.status, 400);
    assert_eq!(served.decide(Some(&jwt), &page, "allow").await.status, 302);
    assert_eq!(served.decide(Some(&jwt), &page, "allow").await.status, 400);

    let page = served.authorize(Some(&jwt), &client, &challenge, &[]).await;
    let denied = served.decide(Some(&jwt), &page, "deny").await.location();
    let params: std::collections::HashMap<_, _> = denied.query_pairs().collect();
    assert_eq!(params["error"], "access_denied");
    assert_eq!(params["state"], "xyz");
    assert!(!params.contains_key("code"));
}

#[tokio::test]
async fn an_authorization_request_is_checked() {
    let served = Setup::new(access_login()).serve().await;
    let client = served.register().await;
    let (_, challenge) = pkce();
    let jwt = served.jwt(OWNER);
    let ask = async |over: &[(&str, &str)]| {
        served
            .authorize(Some(&jwt), &client, &challenge, over)
            .await
    };
    for uri in [
        "https://claude.com/api/mcp/auth_callback",
        "https://evil.example.com/cb",
    ] {
        assert_eq!(ask(&[("redirect_uri", uri)]).await.status, 400);
    }
    let error = |reply: Reply| {
        assert_eq!(reply.status, 302, "{reply:?}");
        let location = reply.location();
        location
            .query_pairs()
            .find(|(k, _)| k == "error")
            .map(|(_, v)| v.into_owned())
            .unwrap()
    };
    let wrong = ask(&[("resource", "https://elsewhere.test/mcp")]).await;
    assert_eq!(error(wrong), "invalid_target");
    assert_eq!(
        error(ask(&[("code_challenge", "short")]).await),
        "invalid_request"
    );
    assert_eq!(
        error(ask(&[("code_challenge_method", "plain")]).await),
        "invalid_request"
    );
    assert_eq!(
        error(ask(&[("response_type", "token")]).await),
        "unsupported_response_type"
    );
    let slash = ask(&[("resource", "https://SWITCHBOARD.test/mcp/")]).await;
    assert_eq!(slash.status, 200);

    let refused = served
        .web
        .post_json(
            "/register",
            &[],
            &json!({ "redirect_uris": ["https://evil.example.com/cb"] }),
        )
        .await;
    assert_eq!(refused.json()["error"], "invalid_redirect_uri");
    let confidential = served
        .web
        .post_json(
            "/register",
            &[],
            &json!({ "redirect_uris": [CALLBACK], "token_endpoint_auth_method": "client_secret_basic" }),
        )
        .await;
    assert_eq!(confidential.json()["error"], "invalid_client_metadata");
}

const DOCUMENT_ID: &str = "https://claude.ai/oauth/claude-code-client-metadata";

fn document(over: Value) -> String {
    let mut document = json!({
        "client_id": DOCUMENT_ID,
        "client_name": "Claude Code",
        "redirect_uris": ["http://localhost/callback", "http://127.0.0.1/callback"],
        "token_endpoint_auth_method": "none",
    });
    for (key, value) in over.as_object().unwrap() {
        document[key] = value.clone();
    }
    document.to_string()
}

async fn with_documents(documents: Arc<Documents>) -> (Served, Arc<Documents>) {
    let mut setup = Setup::new(access_login());
    setup.documents = documents.clone();
    (setup.serve().await, documents)
}

#[tokio::test]
async fn a_client_described_at_a_url_is_fetched_once_and_may_use_any_loopback_port() {
    let (served, documents) = with_documents(Documents::new(document(json!({})))).await;
    let (verifier, challenge) = pkce();
    let redirect = "http://localhost:54321/callback";
    let code = served.code(OWNER, DOCUMENT_ID, &challenge, redirect).await;
    let reply = served
        .exchange(DOCUMENT_ID, &code, &verifier, &[("redirect_uri", redirect)])
        .await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(*documents.asked.lock().unwrap(), [DOCUMENT_ID]);
}

#[tokio::test]
async fn a_bad_client_document_is_refused() {
    let redirected = Arc::new(Documents {
        status: 302,
        location: Some("https://other.example.com/doc"),
        body: String::new(),
        asked: Default::default(),
    });
    for documents in [
        Documents::new(document(
            json!({ "client_id": "https://evil.example.com/x" }),
        )),
        Documents::new(document(json!({ "pad": "x".repeat(70_000) }))),
        Documents::new("not json"),
        redirected,
        Documents::new(document(json!({ "redirect_uris": [CALLBACK] }))),
    ] {
        let (served, documents) = with_documents(documents).await;
        let jwt = served.jwt(OWNER);
        let reply = served
            .authorize(
                Some(&jwt),
                DOCUMENT_ID,
                &pkce().1,
                &[("redirect_uri", "http://localhost:1/callback")],
            )
            .await;
        assert_eq!(reply.status, 400, "{reply:?}");
        assert_eq!(documents.asked.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_stranger_cannot_make_the_token_endpoint_fetch() {
    let (served, documents) = with_documents(Documents::new(document(json!({})))).await;
    let reply = served.refresh(DOCUMENT_ID, "x").await;
    assert_eq!(reply.json()["error"], "invalid_grant");
    assert!(documents.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unused_registrations_are_dropped() {
    let served = Setup::new(access_login()).serve().await;
    let old = served.register().await;
    served.later(2 * 86_400_000);
    served.register().await;
    let count: i64 = served
        .db
        .lock()
        .query_row("SELECT COUNT(*) FROM oauth_clients", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(served.refresh(&old, "x").await.status, 401);
}

#[tokio::test]
async fn login_modes_that_would_leave_the_door_open_are_refused() {
    let refused = |config| {
        let mut setup = Setup::new(Auth::None);
        setup.config = config;
        let deps = setup.deps(
            &Default::default(),
            &Default::default(),
            &Default::default(),
        );
        front::app(deps).map(|_| ()).unwrap_err().to_string()
    };
    for auth in [
        Auth::None,
        Auth::Dev {
            email: OWNER.into(),
        },
    ] {
        for listen in ["0.0.0.0:8787", "[::]:8787"] {
            let mut config = config(auth.clone());
            config.listen = listen.parse().unwrap();
            assert!(refused(config).contains("loopback"));
        }
    }
    let mut no_url = config(access_login());
    no_url.public_url = None;
    assert!(refused(no_url).contains("public_url"));
}

#[tokio::test]
async fn without_sign_in_there_are_no_oauth_routes_and_dev_shows_consent() {
    let served = Setup::new(Auth::None).serve().await;
    assert_eq!(served.web.mcp_status(None).await, 200);
    let metadata = served
        .web
        .get("/.well-known/oauth-authorization-server", &[])
        .await;
    assert_eq!(metadata.status, 404);
    assert_eq!(served.web.send("POST", "/token", &[], "").await.status, 404);

    let served = Setup::new(Auth::Dev {
        email: "Dev@Example.com".into(),
    })
    .serve()
    .await;
    let client = served.register().await;
    let (verifier, challenge) = pkce();
    let page = served.authorize(None, &client, &challenge, &[]).await;
    assert!(page.text.contains("dev@example.com"));
    let done = served.decide(None, &page, "allow").await.location();
    let code = done
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();
    let tokens = served.exchange(&client, &code, &verifier, &[]).await.json();
    assert_eq!(
        served
            .web
            .mcp_status(Some(text(&tokens["access_token"])))
            .await,
        200
    );
}

#[tokio::test]
async fn a_machine_client_signs_in_with_the_token_in_its_file_from_this_computer_only() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("token");
    let token = "m".repeat(48);
    std::fs::write(&file, format!("{token}\n")).unwrap();
    mode(&file, 0o600);
    let mut setup = Setup::new(access_login());
    setup.config.machine_clients.insert(
        "ops".into(),
        MachineClient {
            token_file: file.clone(),
            agents: vec!["claude".into()],
            workspaces: vec!["app".into()],
        },
    );
    let served = setup.serve().await;
    let bearer = format!("Bearer {token}");
    let start = rpc(
        "tools/call",
        json!({ "name": "start", "arguments": { "prompt": "go" } }),
    );

    let reply = served.web.mcp(&[("authorization", &bearer)], &start).await;
    assert_eq!(reply.status, 200);
    assert_eq!(served.stub.calls(), ["start go as program:ops"]);
    for header in ["cf-ray", "cf-connecting-ip"] {
        let tunnelled = served
            .web
            .mcp(&[("authorization", &bearer), (header, "1.2.3.4")], &start)
            .await;
        assert_eq!(tunnelled.status, 401, "{header}");
    }
    assert_eq!(served.web.mcp_status(Some(&"x".repeat(48))).await, 401);
    std::fs::write(&file, "short\n").unwrap();
    assert_eq!(served.web.mcp_status(Some("short")).await, 401);
    std::fs::remove_file(&file).unwrap();
    assert_eq!(served.web.mcp_status(Some(&token)).await, 401);
    assert_eq!(served.stub.calls().len(), 1);
}

/// What the front door does: sign people in with its own list and hand on who it is.
#[tokio::test]
async fn the_sign_in_layer_names_the_person_for_a_forwarder() {
    let cloudflare = Cloudflare::new();
    let db = switchboard::db::Db::in_memory().unwrap();
    let people = Arc::new(std::sync::Mutex::new(vec![OWNER.to_string()]));
    let listed = people.clone();
    let now = jiff::Timestamp::now().as_millisecond();
    let clock = Arc::new(std::sync::atomic::AtomicI64::new(now));
    let at = clock.clone();
    let sign_in = SignIn::new(Options {
        db,
        public_url: Some(PUBLIC_URL.into()),
        login: access_login(),
        allowed: Arc::new(move |e| listed.lock().unwrap().iter().any(|p| p == e)),
        machine_clients: Default::default(),
        outside: Outside {
            keys: cloudflare.clone(),
            clients: Documents::new("{}"),
            clock: Arc::new(move || at.load(Ordering::Relaxed)),
        },
    })
    .unwrap();
    let who = |Extension(caller): Extension<Caller>| async move { caller.email.unwrap() };
    let router = Router::new()
        .route("/mcp", post(who))
        .route("/dashboard/{*rest}", any(who));
    let stop = CancellationToken::new();
    let web = Web::new(listen(sign_in.protect(router), stop.clone()).await);

    let jwt = cloudflare.sign(&cloudflare.claims(OWNER, now));
    let header = [("cf-access-jwt-assertion", jwt.as_str())];
    let reply = web.get("/dashboard/api/state", &header).await;
    assert_eq!((reply.status, reply.text.as_str()), (200, OWNER));
    let denied = web.get("/dashboard/api/state", &[]).await;
    assert_eq!(
        (denied.status, denied.json()),
        (403, json!({ "error": "forbidden" }))
    );
    assert_eq!(web.send("GET", "/mcp", &[], "").await.status, 405);

    people.lock().unwrap().clear();
    assert_eq!(web.get("/dashboard/api/state", &header).await.status, 403);
    stop.cancel();
}

#[tokio::test]
async fn many_clients_at_once_each_get_their_own_answers() {
    let served = Setup::new(access_login()).serve().await;
    let (_, access, _) = served.sign_in(OWNER).await;
    let bearer = format!("Bearer {access}");
    let calls = (0..25).map(|i| {
        let (web, bearer) = (served.web.clone(), bearer.clone());
        tokio::spawn(async move {
            let message =
                json!({ "jsonrpc": "2.0", "id": i, "method": "tools/list", "params": {} });
            let reply = web.mcp(&[("authorization", &bearer)], &message).await;
            assert_eq!(reply.json()["id"], i);
        })
    });
    for call in calls.collect::<Vec<_>>() {
        call.await.unwrap();
    }
}

#[tokio::test]
async fn a_stranger_filling_the_registrations_does_not_lock_out_a_new_client() {
    let served = Setup::new(access_login()).serve().await;
    let (granted, _, _) = served.sign_in(OWNER).await;
    served
        .db
        .lock()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 999)
             INSERT INTO oauth_clients
             SELECT 'junk' || i, '', '[]', 9999999999999 + i FROM n;",
        )
        .unwrap();
    let new = served.register().await;
    let has = |id: &str| -> bool {
        served
            .db
            .lock()
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM oauth_clients WHERE client_id = ?1)",
                [id],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert!(has(&new) && has(&granted));
    assert!(!has("junk1") && has("junk2"));
}

#[tokio::test]
async fn one_address_can_only_register_so_often() {
    let served = Setup::new(access_login()).serve().await;
    let body = json!({ "redirect_uris": [CALLBACK] });
    let from = async |address: &str| {
        served
            .web
            .post_json("/register", &[("cf-connecting-ip", address)], &body)
            .await
            .status
    };
    for _ in 0..30 {
        assert_eq!(from("203.0.113.7").await, 201);
    }
    assert_eq!(from("203.0.113.7").await, 429);
    assert_eq!(from("203.0.113.8").await, 201);
    for i in 0..30 {
        assert_eq!(from(&format!("2001:db8:1:2::{i}")).await, 201);
    }
    assert_eq!(from("2001:db8:1:2::ffff").await, 429);
    served.later(3_600_000);
    assert_eq!(from("203.0.113.7").await, 201);
}

fn mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[tokio::test]
async fn a_token_file_others_can_read_signs_nobody_in() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("token");
    let token = "m".repeat(48);
    std::fs::write(&file, &token).unwrap();
    let mut setup = Setup::new(access_login());
    setup.config.machine_clients.insert(
        "ops".into(),
        MachineClient {
            token_file: file.clone(),
            agents: vec!["claude".into()],
            workspaces: vec!["app".into()],
        },
    );
    let served = setup.serve().await;
    for (bits, status) in [(0o644, 401), (0o620, 401), (0o600, 200)] {
        mode(&file, bits);
        assert_eq!(
            served.web.mcp_status(Some(&token)).await,
            status,
            "{bits:o}"
        );
    }
}

#[tokio::test]
async fn an_email_taken_off_the_list_does_not_get_its_tokens_back() {
    let allow = |emails: &[&str]| match access_login() {
        Auth::CloudflareAccess { team, aud, .. } => Auth::CloudflareAccess {
            team,
            aud,
            allow: emails.iter().map(|e| e.to_string()).collect(),
        },
        other => other,
    };
    let other = "other@example.com";
    let first = Setup::new(allow(&[OWNER, other])).serve().await;
    let (_, owner_token, _) = first.sign_in(OWNER).await;
    let (_, other_token, _) = first.sign_in(other).await;
    let db = first.db.clone();
    let start = async |auth: Auth| {
        let mut setup = Setup::new(auth);
        setup.db = db.clone();
        setup.serve().await
    };
    let without = start(allow(&[OWNER])).await;
    assert_eq!(without.web.mcp_status(Some(&owner_token)).await, 200);
    assert_eq!(auth::list_grants(&db).unwrap().len(), 1);
    let back = start(allow(&[OWNER, other])).await;
    assert_eq!(back.web.mcp_status(Some(&other_token)).await, 401);
    assert_eq!(back.web.mcp_status(Some(&owner_token)).await, 200);
}

#[tokio::test]
async fn an_email_is_not_matched_by_a_look_alike_letter() {
    let auth = match access_login() {
        Auth::CloudflareAccess { team, aud, .. } => Auth::CloudflareAccess {
            team,
            aud,
            allow: vec!["kim@example.com".into()],
        },
        other => other,
    };
    let served = Setup::new(auth).serve().await;
    // U+212A, the Kelvin sign, which is `k` to `to_lowercase`.
    let jwt = served.jwt("\u{212a}im@example.com");
    let header = [("cf-access-jwt-assertion", jwt.as_str())];
    assert_eq!(served.web.get("/dashboard", &header).await.status, 403);
    let jwt = served.jwt("Kim@Example.com");
    let header = [("cf-access-jwt-assertion", jwt.as_str())];
    assert_eq!(served.web.get("/dashboard", &header).await.status, 200);
}

#[tokio::test]
async fn slow_strangers_cannot_hold_more_than_a_few_requests_open() {
    let served = Setup::new(access_login()).serve().await;
    let (_, access, _) = served.sign_in(OWNER).await;
    let head = format!(
        "POST /token HTTP/1.1\r\nhost: {}\r\ncontent-type: application/x-www-form-urlencoded\r\n\
         content-length: 100\r\n\r\ngrant_type=",
        served.web.addr
    );
    let mut held = Vec::new();
    for _ in 0..32 {
        let mut stream = tokio::net::TcpStream::connect(served.web.addr)
            .await
            .unwrap();
        tokio::io::AsyncWriteExt::write_all(&mut stream, head.as_bytes())
            .await
            .unwrap();
        held.push(stream);
    }
    // Until all of them have arrived, a request still gets its ordinary answer.
    let form = [("content-type", "application/x-www-form-urlencoded")];
    let full = async {
        loop {
            let reply = served
                .web
                .send("POST", "/token", &form, "grant_type=x")
                .await;
            if reply.status == 503 {
                break reply;
            }
            tokio::task::yield_now().await;
        }
    };
    let reply = tokio::time::timeout(std::time::Duration::from_secs(5), full)
        .await
        .expect("never full");
    assert_eq!(reply.json()["error"], "temporarily_unavailable");
    let registration = served
        .web
        .post_json("/register", &[], &json!({ "redirect_uris": [CALLBACK] }))
        .await;
    assert_eq!(registration.status, 503);
    assert_eq!(served.web.mcp_status(Some(&access)).await, 200);
    drop(held);
    let free = async {
        while served
            .web
            .send("POST", "/token", &form, "grant_type=x")
            .await
            .status
            == 503
        {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), free)
        .await
        .expect("still full");
}

#[tokio::test]
async fn the_consent_page_says_what_allowing_does_and_who_is_asking() {
    let published = DOCUMENT_ID;
    let local = "http://localhost:5555/cb";
    let documents = Documents::new(document(json!({
        "client_name": "Safe\u{202e}txt.\u{0007}exe\u{200b}",
        "redirect_uris": [local],
    })));
    let (served, _) = with_documents(documents).await;
    let (_, challenge) = pkce();
    let jwt = served.jwt(OWNER);
    let page = served
        .authorize(
            Some(&jwt),
            published,
            &challenge,
            &[("redirect_uri", local)],
        )
        .await;
    assert_eq!(page.status, 200, "{page:?}");
    for said in [
        "Allow Safetxt.exe to use switchboard",
        "this program can run agents as you on the computer that runs switchboard.",
        "Described by <code>claude.ai</code>",
        "<code>localhost:5555</code>, a program on the computer you are using now.",
    ] {
        assert!(page.text.contains(said), "{said}: {}", page.text);
    }
    for hidden in ['\u{202e}', '\u{200b}', '\u{0007}'] {
        assert!(!page.text.contains(hidden), "{hidden:?}");
    }
    let client = served.register().await;
    let page = served.authorize(Some(&jwt), &client, &challenge, &[]).await;
    assert!(page.text.contains("run agents as you"));
    assert!(
        !page.text.contains("computer you are using"),
        "{}",
        page.text
    );
    assert!(!page.text.contains("Described by"));
}
