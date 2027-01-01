//! The life of a connection: paused, cut and killed in the middle of a turn. Also the Mac and a real model.

use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};

use super::{Lab, Notes, config, hasty, link, pair, until, url};
use crate::lab::{Account, Machine, Mcp};

struct Pair {
    main: Account,
    far: Account,
    station: Machine,
    mcp: Mcp,
}

async fn paired(lab: &Lab) -> Result<Pair> {
    let main = lab.on("homeserver", "alex").await?;
    let station = lab.machine("workstation").await?;
    let far = lab.account(&station, "alex");
    main.configure(&hasty(config(8787, "", &link("homeserver", 8788))))
        .await?;
    far.configure(&hasty(config(8787, "", &link("workstation", 8788))))
        .await?;
    tokio::try_join!(main.start(), far.start())?;
    pair(&main, &far, "workstation:8788").await?;
    let mcp = main.mcp(&url(8787), None).await?;
    Ok(Pair {
        main,
        far,
        station,
        mcp,
    })
}

/// A turn on the machine that takes `ms`, with a word to find it by.
async fn slow(mcp: &mut Mcp, ms: u32, mark: &str) -> Result<String> {
    slow_on(mcp, "workstation/claude", ms, mark).await
}

pub async fn slow_on(mcp: &mut Mcp, agent: &str, ms: u32, mark: &str) -> Result<String> {
    let started = mcp
        .call(
            "start",
            json!({ "agent": agent, "prompt": format!("slow {ms} {mark}") }),
        )
        .await?;
    // A fault put into a turn that already ended would prove nothing.
    ensure!(
        started["state"] == "working",
        "the turn is not running: {started}"
    );
    Ok(started["session"]
        .as_str()
        .context("no session name")?
        .to_owned())
}

pub async fn row(mcp: &mut Mcp, session: &str) -> Result<Value> {
    let rows = mcp.rows().await?;
    let found: Vec<&Value> = rows
        .iter()
        .filter(|r| r["session"].as_str().is_some_and(|s| s.ends_with(session)))
        .collect();
    ensure!(
        found.len() == 1,
        "{session} is listed {} times: {rows:?}",
        found.len()
    );
    Ok(found[0].clone())
}

pub async fn unreachable(mcp: &mut Mcp, session: &str, want: bool, limit: Duration) -> Result<()> {
    let what = if want {
        "unreachable"
    } else {
        "reachable again"
    };
    until(&format!("{session} to be {what}"), limit, async || {
        Ok(((row(mcp, session).await?["unreachable"] == true) == want).then_some(()))
    })
    .await
}

/// A session name as one part of a path.
pub fn segment(session: &str) -> String {
    session.replace('/', "%2F")
}

/// The session's log as this engine tells it has the prompt once and `results` finished turns of it.
pub async fn exactly_once(
    account: &Account,
    session: &str,
    mark: &str,
    results: usize,
) -> Result<()> {
    until(
        &format!("{} to have the whole log of {session}", account.label),
        Duration::from_secs(20),
        async || {
            let detail = account
                .control(&format!("/v1/sessions/{}?limit=1000", segment(session)))
                .await?;
            let events = detail["events"]
                .as_array()
                .with_context(|| format!("no events: {detail}"))?;
            let prompts = events
                .iter()
                .filter(|e| e["event"]["type"] == "prompt" && e.to_string().contains(mark))
                .count();
            let slept = events
                .iter()
                .filter(|e| e["event"]["type"] == "text" && e["event"]["text"] == "slept")
                .count();
            ensure!(prompts <= 1 && slept <= results, "twice: {events:?}");
            Ok((prompts == 1 && slept == results).then_some(()))
        },
    )
    .await
}

pub async fn pause(lab: Lab) -> Result<Notes> {
    let mut p = paired(&lab).await?;
    let session = slow(&mut p.mcp, 8000, "mark-pause").await?;
    p.station.pause().await?;
    let during = async {
        unreachable(&mut p.mcp, &session, true, Duration::from_secs(60)).await?;
        let refusal = p
            .mcp
            .refusal(
                "start",
                json!({ "agent": "workstation/claude", "prompt": "reply no" }),
            )
            .await?;
        ensure!(
            refusal.contains("unreachable"),
            "start on a paused machine: {refusal}"
        );
        Ok(())
    }
    .await;
    p.station.unpause().await?;
    during?;
    unreachable(&mut p.mcp, &session, false, Duration::from_secs(90)).await?;
    p.mcp
        .wait_for(&session, "idle", Duration::from_secs(30))
        .await?;
    exactly_once(&p.far, &session, "mark-pause", 1).await?;
    exactly_once(&p.main, &session, "mark-pause", 1).await?;
    Ok(vec![
        "paused machine shows unreachable and comes back; nothing twice".into(),
    ])
}

pub async fn cut(lab: Lab) -> Result<Notes> {
    let mut p = paired(&lab).await?;
    let session = slow(&mut p.mcp, 8000, "mark-cut").await?;
    p.station.disconnect().await?;
    // The turn ends while nobody upstream can hear it.
    let during = unreachable(&mut p.mcp, &session, true, Duration::from_secs(60)).await;
    p.station.connect().await?;
    during?;
    unreachable(&mut p.mcp, &session, false, Duration::from_secs(90)).await?;
    p.mcp
        .wait_for(&session, "idle", Duration::from_secs(30))
        .await?;
    exactly_once(&p.main, &session, "mark-cut", 1).await?;
    Ok(vec!["a turn that ended while cut off arrives once".into()])
}

pub async fn kill(lab: Lab) -> Result<Notes> {
    let mut p = paired(&lab).await?;
    let limit = Duration::from_secs(40);

    let first = slow(&mut p.mcp, 8000, "mark-machine").await?;
    p.far.kill9().await?;
    unreachable(&mut p.mcp, &first, true, limit).await?;
    p.far.start().await?;
    unreachable(&mut p.mcp, &first, false, limit).await?;
    p.mcp.wait_for(&first, "idle", limit).await?;
    let detail = p
        .main
        .control(&format!("/v1/sessions/{first}?limit=1000"))
        .await?;
    let prompts = detail["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| {
            e["event"]["type"] == "prompt" && e["event"]["text"] == "slow 8000 mark-machine"
        })
        .count();
    ensure!(
        prompts == 1,
        "the cut-off prompt is there {prompts} times: {detail}"
    );
    ensure!(
        detail
            .to_string()
            .contains("Switchboard restarted while you were working"),
        "the kill did not cut the turn: {detail}"
    );

    let second = slow(&mut p.mcp, 8000, "mark-main").await?;
    p.main.kill9().await?;
    exactly_once(&p.far, &second, "mark-main", 1).await?;
    p.main.start().await?;
    p.mcp = p.main.mcp(&url(8787), None).await?;
    p.mcp.wait_for(&second, "idle", limit).await?;
    exactly_once(&p.main, &second, "mark-main", 1).await?;

    p.main.kill9().await?;
    p.far.kill9().await?;
    p.main.start().await?;
    p.mcp = p.main.mcp(&url(8787), None).await?;
    unreachable(&mut p.mcp, &second, true, limit).await?;
    p.far.start().await?;
    unreachable(&mut p.mcp, &second, false, limit).await?;
    row(&mut p.mcp, &first).await?;
    ensure!(
        p.mcp.rows().await?.len() == 2,
        "sessions were lost or doubled"
    );
    exactly_once(&p.main, &second, "mark-main", 1).await?;
    Ok(vec![
        "kill -9 of either engine, restarted in either order: nothing lost or twice".into(),
    ])
}

pub async fn mac(lab: Lab) -> Result<Notes> {
    let bin = lab.mac.clone().context("no Mac binaries")?;
    let dir = String::from_utf8(
        tokio::process::Command::new("mktemp")
            .args(["-d", "/tmp/sbnet.XXXXXX"])
            .output()
            .await?
            .stdout,
    )?;
    let home = std::path::PathBuf::from(dir.trim());
    ensure!(home.is_absolute(), "mktemp gave {dir}");
    let mini = lab.account(&Machine::mac(home.clone(), bin), "mac");
    let mut result = mac_joins(&lab, &mini).await;
    if let Err(error) = result {
        // Its log goes away with its home, so it travels with the error.
        result = Err(anyhow::anyhow!(
            "{error:#}\nserve.log of mini:\n{}",
            mini.log().await
        ));
    }
    if mini.alive().await.unwrap_or(false) {
        let _ = mini.kill9().await;
    }
    std::fs::remove_dir_all(&home)?;
    result
}

async fn mac_joins(lab: &Lab, mini: &Account) -> Result<Notes> {
    let main = lab.on("homeserver", "alex").await?;
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    main.configure(&config(8787, "", &link("homeserver", 8788)))
        .await?;
    mini.configure(&config(
        8787,
        "",
        &format!(
            "[http]\nenabled = false\n\n[link]\nname = \"mini\"\nlisten = \"127.0.0.1:{port}\"\n"
        ),
    ))
    .await?;
    tokio::try_join!(main.start(), mini.start())?;
    pair(&main, mini, &format!("host.docker.internal:{port}")).await?;
    let mut mcp = main.mcp(&url(8787), None).await?;
    let session = mcp
        .start(json!({ "agent": "mini/claude", "prompt": "reply from-the-mac" }))
        .await?;
    mcp.wait_for(&session, "idle", Duration::from_secs(20))
        .await?;
    mini.kill9().await?;
    unreachable(&mut mcp, &session, true, Duration::from_secs(60)).await?;
    mini.start().await?;
    unreachable(&mut mcp, &session, false, Duration::from_secs(90)).await?;
    Ok(vec![
        "this Mac joined as mini and came back after kill -9".into(),
    ])
}

pub async fn model(lab: Lab) -> Result<Notes> {
    let url_of_model = std::env::var("BLACKBOX_MODEL_URL").unwrap_or_default();
    let name = std::env::var("BLACKBOX_MODEL").unwrap_or_default();
    if url_of_model.is_empty() || name.is_empty() {
        bail!("set BLACKBOX_MODEL_URL and BLACKBOX_MODEL");
    }
    let main = lab.on("homeserver", "alex").await?;
    let far = lab.on("workstation", "alex").await?;
    main.configure(&config(8787, "", &link("homeserver", 8788)))
        .await?;
    far.configure(&config(8787, "", &link("workstation", 8788)).replace(
        "driver = \"fake\"",
        "driver = \"claude\"\npermission_mode = \"bypassPermissions\"",
    ))
    .await?;
    let mut env = format!("ANTHROPIC_BASE_URL='{url_of_model}' ANTHROPIC_AUTH_TOKEN=rig");
    for key in [
        "SMALL_FAST",
        "DEFAULT_HAIKU",
        "DEFAULT_SONNET",
        "DEFAULT_OPUS",
    ] {
        env.push_str(&format!(" ANTHROPIC_{key}_MODEL='{name}'"));
    }
    env.push_str(" CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 CLAUDE_CODE_MAX_OUTPUT_TOKENS=4096 MAX_THINKING_TOKENS=0");
    tokio::try_join!(main.start(), far.start_with(&env))?;
    pair(&main, &far, "workstation:8788").await?;
    let mut mcp = main.mcp(&url(8787), None).await?;
    let session = mcp
        .start(json!({ "agent": "workstation/claude",
                       "prompt": "Create the file proof.txt in the current directory with the single word switchboard." }))
        .await?;
    mcp.wait_for(&session, "idle", Duration::from_secs(150))
        .await?;
    let proof = far.ok("cat \"$HOME/ws/proof.txt\"").await?;
    ensure!(proof.trim() == "switchboard", "proof.txt holds {proof:?}");
    Ok(vec![format!(
        "{name} did real work on workstation, asked from homeserver"
    )])
}
