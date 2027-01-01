//! The rig itself, setup from nothing, and memory.

use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};

use super::{Lab, Notes, config, until, url};
use crate::lab::{Account, Machine};

/// A relay with a certificate of its own on both sides: what someone in the middle can do.
pub async fn relay(intruder: &Account, port: u16, target: &str) -> Result<()> {
    certificate(intruder, "relay").await?;
    let tls = "cert=\"$HOME/relay.crt\",key=\"$HOME/relay.key\",verify=0";
    intruder
        .ok(&format!(
            "nohup socat -d -d OPENSSL-LISTEN:{port},reuseaddr,fork,{tls} OPENSSL:{target},{tls} \
             >\"$HOME/relay.log\" 2>&1 </dev/null &"
        ))
        .await?;
    until("the relay to listen", Duration::from_secs(5), async || {
        Ok((intruder
            .sh("grep -q listening \"$HOME/relay.log\"")
            .await?
            .code
            == 0)
            .then_some(()))
    })
    .await
}

pub async fn certificate(account: &Account, name: &str) -> Result<()> {
    account
        .ok(&format!(
            "openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 1 \
             -subj /CN={name} -keyout \"$HOME/{name}.key\" -out \"$HOME/{name}.crt\" 2>/dev/null"
        ))
        .await
        .map(drop)
}

async fn reaches(from: &Account) -> Result<bool> {
    let out = from
        .sh("socat -T2 - TCP:workstation:7000,connect-timeout=2 </dev/null")
        .await?;
    Ok(out.stdout.trim() == "hello")
}

pub async fn rig(lab: Lab) -> Result<Notes> {
    let home = lab.machine("homeserver").await?;
    let station = lab.machine("workstation").await?;
    let alex = lab.account(&home, "alex");
    let sam = lab.account(&home, "sam");
    alex.ok("echo mine >\"$HOME/private\" && chmod 600 \"$HOME/private\"")
        .await?;
    ensure!(
        sam.sh("cat /home/alex/private").await?.code != 0,
        "sam read alex's file"
    );
    ensure!(
        alex.ok("id -u").await? != sam.ok("id -u").await?,
        "one account, not two"
    );

    let far = lab.account(&station, "alex");
    far.ok("nohup socat TCP-LISTEN:7000,reuseaddr,fork SYSTEM:'echo hello' >/dev/null 2>&1 </dev/null &")
        .await?;
    until(
        "workstation to answer by name",
        Duration::from_secs(5),
        async || Ok(reaches(&alex).await?.then_some(())),
    )
    .await?;
    station.pause().await?;
    let paused = reaches(&alex).await;
    station.unpause().await?;
    ensure!(!paused?, "a paused machine still answered");
    ensure!(reaches(&alex).await?, "no answer after unpause");
    station.disconnect().await?;
    ensure!(
        !reaches(&alex).await?,
        "a disconnected machine still answered"
    );
    station.connect().await?;
    until(
        "the network to be back",
        Duration::from_secs(10),
        async || Ok(reaches(&alex).await?.then_some(())),
    )
    .await?;

    let intruder = lab.on("intruder", "alex").await?;
    certificate(&far, "server").await?;
    far.ok(
        "nohup openssl s_server -accept 7443 -cert \"$HOME/server.crt\" -key \"$HOME/server.key\" \
            -verify 1 -www >\"$HOME/s_server.log\" 2>&1 </dev/null &",
    )
    .await?;
    relay(&intruder, 9443, "workstation:7443").await?;
    let seen = until("a TLS answer through the relay", Duration::from_secs(8), async || {
        let out = alex
            .sh("(printf 'GET / HTTP/1.0\\r\\n\\r\\n'; sleep 1) | openssl s_client -quiet -connect intruder:9443 2>&1")
            .await?;
        Ok(out.stdout.contains("HTTP/1.0 200").then_some(out.stdout))
    })
    .await?;
    ensure!(
        seen.contains("CN=relay") || seen.contains("CN = relay"),
        "the two ends did not see the relay's certificate: {seen}"
    );

    let mut notes = vec!["two accounts, names, pause, disconnect and the relay behave".to_owned()];
    if lab.mac.is_some() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let accept = tokio::time::timeout(Duration::from_secs(10), listener.accept());
        let script =
            format!("socat -T2 - TCP:host.docker.internal:{port},connect-timeout=3 </dev/null");
        let (accepted, _) = tokio::join!(accept, alex.sh(&script));
        accepted.context(
            "a container cannot reach the Mac's loopback through host.docker.internal",
        )??;
        notes.push("containers reach the Mac through host.docker.internal".into());
    }
    Ok(notes)
}

pub async fn setup(lab: Lab) -> Result<Notes> {
    let alex = lab.on("homeserver", "alex").await?;
    alex.write(
        "$HOME/.local/bin/claude",
        "#!/bin/sh\necho '{\"loggedIn\": true}'\n",
    )
    .await?;
    alex.ok("chmod +x \"$HOME/.local/bin/claude\" && mkdir -p \"$HOME/ws\"")
        .await?;
    let paths = async || -> Result<Value> {
        let out = alex.cli("paths --json").await?;
        serde_json::from_str(&out.stdout)
            .with_context(|| format!("`paths --json` exited {}: {}", out.code, out.all()))
    };
    ensure!(
        paths().await?["configExists"] == false,
        "a config before setup"
    );

    let bare = alex.cli("setup </dev/null").await?;
    ensure!(
        bare.code != 0 && bare.all().contains("--folder"),
        "setup with nothing said exited {}: {}",
        bare.code,
        bare.all()
    );
    ensure!(
        paths().await?["configExists"] == false,
        "a refused setup wrote a config"
    );

    let answers =
        "--folder \"$HOME/ws\" --agent claude --owner alex@example.com --no-control --yes";
    let setup = alex.cli(&format!("setup {answers} </dev/null")).await?;
    ensure!(
        setup.code == 0,
        "setup exited {}: {}",
        setup.code,
        setup.all()
    );
    let config = paths().await?["config"]
        .as_str()
        .context("no config path")?
        .to_owned();
    let before = alex.ok(&format!("cat '{config}'")).await?;
    ensure!(
        before.contains("[agents.claude]") && before.contains("/home/alex/ws"),
        "setup wrote {before}"
    );
    let again = alex.cli(&format!("setup {answers} </dev/null")).await?;
    ensure!(
        again.code == 0,
        "setup again exited {}: {}",
        again.code,
        again.all()
    );
    ensure!(
        alex.ok(&format!("cat '{config}'")).await? == before,
        "setup changed a config that was already right"
    );
    let init = alex.cli("init --workspace \"$HOME/ws\"").await?;
    ensure!(init.code == 1, "init over a config exited {}", init.code);

    alex.start().await?;
    let check = alex.cli("check").await?;
    ensure!(
        check.code == 0,
        "check exited {}: {}",
        check.code,
        check.all()
    );
    let status: Value = serde_json::from_str(&alex.ok("switchboard status --json").await?)?;
    ensure!(
        status["api"] == 1 && status["state"] == "running",
        "status: {status}"
    );
    ensure!(
        status["machines"] == json!([]) && status.get("upstream").is_none(),
        "status of a lone engine: {status}"
    );
    // Nobody signs in to this one, so setup leaves the web listener off; the control socket is the way in.
    let dashboard = alex.control("/v1/dashboard").await?;
    ensure!(
        dashboard["agents"][0]["id"] == "claude",
        "dashboard: {dashboard}"
    );
    ensure!(
        alex.sh("curl -s -m 3 http://127.0.0.1:8787/mcp")
            .await?
            .code
            != 0,
        "setup opened a port that asks for no sign-in"
    );
    alex.stop().await?;
    let stopped = alex.cli("status").await?;
    ensure!(
        stopped.code == 3,
        "status with no engine exited {}",
        stopped.code
    );
    Ok(vec![
        "init, setup, serve, check and status without a terminal".into(),
    ])
}

pub async fn rss(account: &Account) -> Result<u64> {
    let pid = account.pid().await?;
    let line = account
        .ok(&format!("grep VmRSS /proc/{pid}/status"))
        .await?;
    line.split_whitespace()
        .nth(1)
        .and_then(|n| n.parse().ok())
        .with_context(|| format!("no size in {line}"))
}

pub const LIMIT_KB: u64 = 30 * 1024;

pub async fn memory(lab: Lab) -> Result<Notes> {
    let machine: Machine = lab.machine("homeserver").await?;
    let alex = lab.account(&machine, "alex");
    alex.configure(&config(8787, "", "")).await?;
    alex.start().await?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let fresh = rss(&alex).await?;
    let mut mcp = alex.mcp(&url(8787), None).await?;
    for n in 0..50 {
        let name = mcp.start(json!({ "prompt": format!("reply {n}") })).await?;
        mcp.wait_for(&name, "idle", Duration::from_secs(10)).await?;
        mcp.call("stop", json!({ "session": name, "mode": "close" }))
            .await?;
    }
    drop(mcp);
    tokio::time::sleep(Duration::from_secs(5)).await;
    let after = rss(&alex).await?;
    let report = format!(
        "idle RSS {:.1} MB after start, {:.1} MB after 50 sessions ended (limit 30 MB)",
        fresh as f64 / 1024.0,
        after as f64 / 1024.0
    );
    if fresh >= LIMIT_KB || after >= LIMIT_KB {
        bail!("{report}");
    }
    Ok(vec![report])
}
