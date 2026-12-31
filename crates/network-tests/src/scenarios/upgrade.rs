//! A state directory written by the released 0.1.0 (`test/network/fixtures/`), opened by this engine.

use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};

use super::{Lab, Notes, config, url};
use crate::lab::Account;

const STATE: &str = include_str!("../../../../test/network/fixtures/state-0.1.0.sql");
const EXPECTED: &str = include_str!("../../../../test/network/fixtures/state-0.1.0.json");

fn settings() -> String {
    config(
        8787,
        "public_url = \"http://127.0.0.1:8787\"",
        "[auth]\nlogin = \"dev\"\nemail = \"alex@example.com\"\n",
    )
}

/// Trades the refresh token for an access token, as a client that was signed in before would.
async fn refresh(account: &Account, client: &str, token: &str) -> Result<Value> {
    let answer = account
        .ok(&format!(
            "curl -s -m 10 http://127.0.0.1:8787/token -d grant_type=refresh_token \
             -d client_id={client} -d refresh_token={token}"
        ))
        .await?;
    Ok(serde_json::from_str(&answer)?)
}

/// Each session's name, title and state as `sessions` lists them.
async fn listed(account: &Account, access: &str) -> Result<Vec<Value>> {
    let mut mcp = account.mcp(&url(8787), Some(access)).await?;
    let mut rows: Vec<Value> = mcp
        .rows()
        .await?
        .into_iter()
        .map(|r| json!({ "session": r["session"], "title": r["title"], "state": r["state"] }))
        .collect();
    rows.sort_by_key(|r| r["session"].to_string());
    Ok(rows)
}

fn spoken(kind: &Value, text: &Value) -> Option<String> {
    let text = text.as_str()?;
    ((kind == "prompt" || kind == "text") && !text.starts_with("Switchboard restarted"))
        .then(|| text.to_owned())
}

/// The prompts and replies of a session.
async fn said(account: &Account, session: &str) -> Result<Vec<String>> {
    let detail = account
        .control(&format!("/v1/sessions/{session}?limit=1000"))
        .await?;
    let events = detail["events"]
        .as_array()
        .with_context(|| format!("no events for {session}: {detail}"))?;
    Ok(events
        .iter()
        .filter_map(|e| spoken(&e["event"]["type"], &e["event"]["text"]))
        .collect())
}

pub async fn upgrade(lab: Lab) -> Result<Notes> {
    let alex = lab.on("homeserver", "alex").await?;
    let expected: Value = serde_json::from_str(EXPECTED)?;
    alex.configure(&settings()).await?;
    alex.ok("mkdir -m 700 \"$HOME/state\"").await?;
    let out = alex
        .feed("sqlite3 \"$HOME/state/switchboard.db\"", STATE)
        .await?;
    ensure!(out.code == 0, "loading the fixture: {}", out.stderr);
    // The fixture's sign-in must not have run out by the day the test runs.
    alex.ok("sqlite3 \"$HOME/state/switchboard.db\" \"UPDATE oauth_tokens SET expires_at = (strftime('%s','now') + 86400) * 1000\"")
        .await?;
    alex.start().await?;
    let tokens = refresh(
        &alex,
        expected["client_id"].as_str().context("no client")?,
        expected["refresh_token"].as_str().context("no token")?,
    )
    .await?;
    let access = tokens["access_token"]
        .as_str()
        .with_context(|| format!("the old sign-in no longer works: {tokens}"))?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut now = listed(&alex, access).await?;
    for row in &mut now {
        let name = row["session"].as_str().context("no name")?.to_owned();
        row["said"] = json!(said(&alex, &name).await?);
    }
    ensure!(
        json!(now) == expected["sessions"],
        "not what 0.1.0 itself shows after a restart:\n{}\nexpected:\n{}",
        json!(now),
        expected["sessions"]
    );
    Ok(vec![format!(
        "{} sessions, their log and the sign-in survived",
        now.len()
    )])
}
