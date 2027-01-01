//! The sign-in an MCP client does.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

pub const CALLBACK: &str = "https://claude.ai/api/mcp/auth_callback";

/// Never follows a redirect: the tests read where one points.
pub fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .expect("an HTTP client")
}

pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

pub fn pkce() -> Pkce {
    let verifier = URL_SAFE_NO_PAD.encode(crate::random(32));
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    Pkce {
        verifier,
        challenge,
    }
}

/// The client id, or the status and body of the refusal.
pub async fn try_register(url: &str) -> anyhow::Result<String> {
    let response = http()
        .post(format!("{url}/register"))
        .json(&json!({
            "client_name": "Claude",
            "redirect_uris": [CALLBACK],
            "token_endpoint_auth_method": "none",
        }))
        .send()
        .await?;
    let status = response.status().as_u16();
    if status != 201 {
        anyhow::bail!("register: {status} {}", response.text().await?);
    }
    let body: Value = response.json().await?;
    Ok(body["client_id"].as_str().unwrap_or_default().to_owned())
}

pub async fn register(url: &str) -> String {
    try_register(url).await.expect("registered")
}

fn hidden(html: &str, name: &str) -> String {
    html.split(&format!("name=\"{name}\" value=\""))
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_else(|| panic!("no consent form: {html}"))
        .to_owned()
}

/// Says yes on the consent page and returns where the browser is sent.
pub async fn authorize(url: &str, client_id: &str, challenge: &str, state: &str) -> reqwest::Url {
    let resource = format!("{url}/mcp");
    let page = http()
        .get(format!("{url}/authorize"))
        .query(&[
            ("response_type", "code"),
            ("client_id", client_id),
            ("redirect_uri", CALLBACK),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
            ("state", state),
            ("scope", "mcp offline_access"),
            ("resource", &resource),
        ])
        .send()
        .await
        .expect("the consent page")
        .text()
        .await
        .expect("its text");
    let (pending, csrf) = (hidden(&page, "pending"), hidden(&page, "csrf"));
    let response = http()
        .post(format!("{url}/authorize"))
        .form(&[
            ("pending", pending.as_str()),
            ("csrf", csrf.as_str()),
            ("decision", "allow"),
        ])
        .send()
        .await
        .expect("an answer to the consent");
    assert_eq!(response.status().as_u16(), 302, "consent");
    let location = response.headers()["location"].to_str().expect("a location");
    reqwest::Url::parse(location).expect("a URL")
}

pub fn query(url: &reqwest::Url, name: &str) -> String {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

pub async fn token(url: &str, params: &[(&str, &str)]) -> (u16, Value) {
    let response = http()
        .post(format!("{url}/token"))
        .form(params)
        .send()
        .await
        .expect("the token endpoint");
    let status = response.status().as_u16();
    (status, response.json().await.expect("JSON"))
}

pub async fn code_grant(url: &str, client_id: &str, code: &str, verifier: &str) -> (u16, Value) {
    token(
        url,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", CALLBACK),
        ],
    )
    .await
}

pub async fn refresh_grant(url: &str, client_id: &str, refresh: &str) -> (u16, Value) {
    token(
        url,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("refresh_token", refresh),
        ],
    )
    .await
}

pub struct SignedIn {
    pub client_id: String,
    pub access: String,
    pub refresh: String,
}

pub async fn sign_in(url: &str) -> SignedIn {
    let client_id = register(url).await;
    let pkce = pkce();
    let location = authorize(url, &client_id, &pkce.challenge, "st").await;
    let (status, body) =
        code_grant(url, &client_id, &query(&location, "code"), &pkce.verifier).await;
    assert_eq!(status, 200, "token: {body}");
    SignedIn {
        client_id,
        access: body["access_token"].as_str().expect("access").to_owned(),
        refresh: body["refresh_token"].as_str().expect("refresh").to_owned(),
    }
}

/// The status of a `tools/list` with this token.
pub async fn mcp_status(url: &str, access: Option<&str>) -> Result<u16, reqwest::Error> {
    let mut request = http()
        .post(format!("{url}/mcp"))
        .header("accept", "application/json, text/event-stream")
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }));
    if let Some(access) = access {
        request = request.bearer_auth(access);
    }
    Ok(request.send().await?.status().as_u16())
}
