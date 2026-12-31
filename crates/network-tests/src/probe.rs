//! Runs inside a machine: a real MCP client, and the sign-in an MCP client does.
//! One JSON object per line on stdin and stdout.

use std::collections::HashMap;
use std::io::Read as _;

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use clap::Subcommand;
use rmcp::ServiceExt as _;
use rmcp::model::CallToolRequestParams;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncBufReadExt as _, BufReader};

const CALLBACK: &str = "https://claude.ai/api/mcp/auth_callback";

#[derive(Subcommand)]
pub enum Probe {
    /// Connect to `<url>` and call one tool per line `{"tool", "args"}`.
    Mcp {
        url: String,
        /// Random, so it may start with a dash.
        #[arg(allow_hyphen_values = true)]
        token: Option<String>,
    },
    /// Sign in to the server at `<base>` and print the tokens, or why it refused.
    Oauth {
        base: String,
        /// The assertion Cloudflare Access would add to the browser's requests.
        assertion: Option<String>,
    },
}

pub async fn run(probe: Probe) -> Result<()> {
    match probe {
        Probe::Mcp { url, token } => mcp(url, token).await,
        Probe::Oauth { base, assertion } => {
            println!("{}", oauth(&base, assertion.as_deref()).await?);
            Ok(())
        }
    }
}

async fn mcp(url: String, token: Option<String>) -> Result<()> {
    let mut config = StreamableHttpClientTransportConfig::with_uri(url);
    if let Some(token) = token {
        config = config.auth_header(token);
    }
    let client = ().serve(StreamableHttpClientTransport::from_config(config)).await?;
    println!("{}", json!({ "ready": true }));
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let request: Value = serde_json::from_str(&line)?;
        let tool = request["tool"].as_str().context("no tool")?.to_owned();
        let mut params = CallToolRequestParams::new(tool);
        if let Some(args) = request["args"].as_object() {
            params = params.with_arguments(args.clone());
        }
        let answer = match client.call_tool(params).await {
            Ok(result) => serde_json::to_value(result)?,
            Err(error) => json!({ "failed": error.to_string() }),
        };
        println!("{answer}");
    }
    client.cancel().await?;
    Ok(())
}

fn secret() -> Result<String> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn hidden(html: &str, name: &str) -> Option<String> {
    let after = html.split(&format!("name=\"{name}\" value=\"")).nth(1)?;
    Some(after.split('"').next()?.to_owned())
}

/// Follows the server's own metadata, as a client that has only the address does.
async fn oauth(base: &str, assertion: Option<&str>) -> Result<Value> {
    // Only the pages a person's browser opens go through Cloudflare Access.
    let browser = |request: reqwest::RequestBuilder| match assertion {
        Some(jwt) => request.header("cf-access-jwt-assertion", jwt),
        None => request,
    };
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let refused = |step: &str, status: u16, body: String| json!({ "refused": step, "status": status, "body": body });
    let first = http.post(format!("{base}/mcp")).send().await?;
    if first.status() != 401 {
        bail!("/mcp without a token answered {}", first.status());
    }
    let challenge = first
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .context("no WWW-Authenticate")?;
    let metadata = challenge
        .split("resource_metadata=\"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .ok_or_else(|| anyhow!("no resource_metadata in {challenge}"))?;
    let resource: Value = http.get(metadata).send().await?.json().await?;
    let issuer = resource["authorization_servers"][0]
        .as_str()
        .context("no authorization server")?;
    let server: Value = http
        .get(format!("{issuer}/.well-known/oauth-authorization-server"))
        .send()
        .await?
        .json()
        .await?;
    let endpoint = |key: &str| {
        server[key]
            .as_str()
            .map(str::to_owned)
            .with_context(|| format!("no {key}"))
    };

    let registered = http
        .post(endpoint("registration_endpoint")?)
        .json(&json!({ "client_name": "Claude", "redirect_uris": [CALLBACK], "token_endpoint_auth_method": "none" }))
        .send()
        .await?;
    let status = registered.status().as_u16();
    if status != 201 {
        return Ok(refused("register", status, registered.text().await?));
    }
    let client_id = registered.json::<Value>().await?["client_id"]
        .as_str()
        .context("no client_id")?
        .to_owned();

    let verifier = secret()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let resource_url = format!("{base}/mcp");
    let page = browser(http.get(endpoint("authorization_endpoint")?))
        .query(&[
            ("response_type", "code"),
            ("client_id", &client_id),
            ("redirect_uri", CALLBACK),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
            ("state", "st"),
            ("scope", "mcp offline_access"),
            ("resource", &resource_url),
        ])
        .send()
        .await?;
    let status = page.status().as_u16();
    let html = page.text().await?;
    let (Some(pending), Some(csrf)) = (hidden(&html, "pending"), hidden(&html, "csrf")) else {
        return Ok(refused("authorize", status, html));
    };
    let form = HashMap::from([
        ("pending", pending.as_str()),
        ("csrf", csrf.as_str()),
        ("decision", "allow"),
    ]);
    let consent = browser(http.post(endpoint("authorization_endpoint")?))
        .form(&form)
        .send()
        .await?;
    let status = consent.status().as_u16();
    let code = consent
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .and_then(|l| reqwest::Url::parse(l).ok())
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "code")
                .map(|(_, v)| v.into_owned())
        });
    let Some(code) = code else {
        return Ok(refused("consent", status, consent.text().await?));
    };
    let form = HashMap::from([
        ("grant_type", "authorization_code"),
        ("client_id", client_id.as_str()),
        ("code", code.as_str()),
        ("code_verifier", verifier.as_str()),
        ("redirect_uri", CALLBACK),
    ]);
    let issued = http
        .post(endpoint("token_endpoint")?)
        .form(&form)
        .send()
        .await?;
    let status = issued.status().as_u16();
    if status != 200 {
        return Ok(refused("token", status, issued.text().await?));
    }
    let mut tokens: Value = issued.json().await?;
    tokens["client_id"] = json!(client_id);
    Ok(tokens)
}
