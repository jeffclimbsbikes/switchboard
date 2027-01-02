//! Pairing as it is printed, cut short, and a machine that is somewhere else afterwards.

use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use serde_json::Value;

use super::{Lab, Notes, config, link, open_code, pair, pair_with, until, upstream};
use crate::lab::Account;

const LIMIT: Duration = Duration::from_secs(60);

/// Leaves `add` running, with what it says in a file.
async fn begin_adding(main: &Account, machine: &Account, address: &str) -> Result<()> {
    let code = open_code(machine).await?;
    main.ok(&format!(
        "(echo {code} | switchboard add {address}; echo \"exit $?\") >\"$HOME/add.log\" 2>&1 &"
    ))
    .await?;
    until("the request to show", LIMIT, async || {
        let asked = upstream(machine).await?["request"].is_object();
        Ok(asked.then_some(()))
    })
    .await
}

async fn added(main: &Account) -> Result<String> {
    until("`add` to end", LIMIT, async || {
        let said = main.ok("cat \"$HOME/add.log\"").await?;
        Ok(said.contains("exit ").then_some(said))
    })
    .await
}

/// The one machine of `main`.
async fn machine(main: &Account) -> Result<Value> {
    let listed: Value = serde_json::from_str(&main.ok("switchboard machines --json").await?)?;
    let all = listed.as_array().context("no list")?;
    ensure!(all.len() == 1, "not one machine: {listed}");
    Ok(all[0].clone())
}

async fn answers(main: &Account) -> Result<()> {
    until("the machine to answer", LIMIT, async || {
        Ok((machine(main).await?["reachable"] == true).then_some(()))
    })
    .await
}

/// What `control open` shows: the code and every address, the first one first.
async fn opened(machine: &Account) -> Result<(String, Vec<String>)> {
    let out = machine.ok("switchboard control open --json").await?;
    let shown: Value = serde_json::from_str(&out)?;
    let also = shown["also"].as_array().cloned().unwrap_or_default();
    let all = std::iter::once(shown["address"].clone()).chain(also);
    let all = all.filter_map(|a| a.as_str().map(str::to_owned)).collect();
    Ok((shown["code"].as_str().context("no code")?.to_owned(), all))
}

async fn two(lab: &Lab) -> Result<(Account, Account)> {
    let main = lab.on("homeserver", "alex").await?;
    let far = lab.on("workstation", "alex").await?;
    main.configure(&config(8787, "", &link("homeserver", 8788)))
        .await?;
    far.configure(&config(8787, "", &link("workstation", 8788)))
        .await?;
    tokio::try_join!(main.start(), far.start())?;
    Ok((main, far))
}

pub async fn cut(lab: Lab) -> Result<Notes> {
    let (main, far) = two(&lab).await?;
    // A connection that ends at once, as when a router or a VPN starts again.
    let relay = "socat TCP-LISTEN:9000,reuseaddr,fork TCP:workstation:8788";
    let start = format!("nohup {relay} >/dev/null 2>&1 </dev/null & sleep 0.5");
    main.ok(&start).await?;
    begin_adding(&main, &far, "127.0.0.1:9000").await?;
    main.ok("pkill -KILL socat").await?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    far.ok("switchboard control allow").await?;
    main.ok(&start).await?;
    let said = added(&main).await?;
    ensure!(said.contains("exit 0"), "after a broken connection: {said}");
    answers(&main).await?;
    main.ok("switchboard machines remove workstation").await?;

    // One that only goes silent.
    let station = lab.machine("workstation").await?;
    begin_adding(&main, &far, "workstation:8788").await?;
    station.disconnect().await?;
    let allowed = async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        far.ok("switchboard control allow").await
    }
    .await;
    station.connect().await?;
    allowed?;
    let said = added(&main).await?;
    ensure!(said.contains("exit 0"), "after a silent network: {said}");
    answers(&main).await?;
    Ok(vec![
        "a yes given while the connection is gone arrives once it is back".into(),
    ])
}

pub async fn kill(lab: Lab) -> Result<Notes> {
    let (main, far) = two(&lab).await?;
    begin_adding(&main, &far, "workstation").await?;
    far.kill9().await?;
    far.start().await?;
    let state = upstream(&far).await?;
    ensure!(
        state["request"].is_null() && state["upstream"].is_null(),
        "the machine is not clean after a restart: {state}"
    );
    open_code(&far).await?;
    let said = added(&main).await?;
    ensure!(
        said.contains("exit 1") && said.contains("switchboard control open"),
        "the main one is not told how to go on: {said}"
    );
    pair(&main, &far, "workstation").await?;
    answers(&main).await?;
    main.ok("switchboard machines remove workstation").await?;

    begin_adding(&main, &far, "workstation").await?;
    main.kill9().await?;
    far.ok("switchboard control allow").await?;
    main.start().await?;
    let listed = main.ok("switchboard machines --json").await?;
    ensure!(listed.trim() == "[]", "the main one kept half: {listed}");
    let state = upstream(&far).await?;
    ensure!(
        state["upstream"]["connected"] == false && state["upstream"]["reason"].is_string(),
        "the machine does not say that nothing came of it: {state}"
    );
    pair(&main, &far, "workstation").await?;
    answers(&main).await?;
    Ok(vec![
        "either side killed while pairing: both clean, and the next try works".into(),
    ])
}

pub async fn moved(lab: Lab) -> Result<Notes> {
    let (main, far) = two(&lab).await?;
    let other = lab.on("studio", "alex").await?;
    other
        .configure(&config(8787, "", &link("studio", 8788)))
        .await?;
    other.start().await?;
    let (code, shown) = opened(&far).await?;
    let old = shown[0].clone();
    pair_with(&main, &far, &old, &code).await?;
    answers(&main).await?;

    let (network, _) = old.rsplit_once('.').context("not an IPv4 address")?;
    let new = format!("{network}.12");
    let (station, studio) = (
        lab.machine("workstation").await?,
        lab.machine("studio").await?,
    );
    station.disconnect().await?;
    studio.disconnect().await?;
    station.connect_as(&new).await?;
    studio.connect_as(&old).await?;
    open_code(&other).await?;
    until("the main one to see another key", LIMIT, async || {
        let reason = machine(&main).await?["reason"].to_string();
        Ok(reason.contains("key has changed").then_some(()))
    })
    .await?;
    let refused = main.feed(&format!("switchboard add {old}"), "").await?;
    ensure!(
        refused.code == 1 && refused.stderr.contains("No code was given"),
        "another machine at the old address: {}",
        refused.all()
    );
    ensure!(
        upstream(&other).await?["request"].is_null(),
        "studio was asked for nothing"
    );
    let again = main.feed(&format!("switchboard add {new}"), "").await?;
    ensure!(again.code == 0, "the new address: {}", again.all());
    answers(&main).await?;
    let now = machine(&main).await?;
    ensure!(
        now["name"] == "workstation" && now["address"] == new.as_str(),
        "it is not at its new address: {now}"
    );
    Ok(vec![format!(
        "{old} became {new}: found again by its key, without a code"
    )])
}

pub async fn found(lab: Lab) -> Result<Notes> {
    let (home, station) = (
        lab.machine("homeserver").await?,
        lab.machine("workstation").await?,
    );
    let addresses = station.addresses().await?;
    let real = &addresses.first().context("no address")?.1;
    let mut shown_to = Vec::new();
    for (user, port) in [("alex", 8787), ("sam", 8790)] {
        let (main, far) = (lab.account(&home, user), lab.account(&station, user));
        // Nothing about the link in either config.
        main.configure(&config(port, "", "")).await?;
        far.configure(&config(port, "", "")).await?;
        tokio::try_join!(main.start(), far.start())?;
        let (code, shown) = opened(&far).await?;
        ensure!(
            shown.len() == 1 && shown[0].starts_with(real.as_str()),
            "{user}: {shown:?} is not where the machine is, {real}"
        );
        pair_with(&main, &far, &shown[0], &code).await?;
        answers(&main).await?;
        shown_to.push(shown[0].clone());
    }
    ensure!(
        shown_to[0] == *real && shown_to[1].starts_with(&format!("{real}:")),
        "the ports: {shown_to:?}"
    );
    let sam = lab.account(&station, "sam");
    sam.kill9().await?;
    sam.start().await?;
    answers(&lab.account(&home, "sam")).await?;

    // With a service for `.local` names the name comes first, and works as printed.
    for machine in [&home, &station] {
        let root = machine.account("root");
        root.ok("sed -i 's/.*enable-dbus=.*/enable-dbus=no/' /etc/avahi/avahi-daemon.conf && avahi-daemon -D --no-chroot")
            .await?;
    }
    let (main, far) = (lab.account(&home, "alex"), lab.account(&station, "alex"));
    main.ok("switchboard machines remove workstation").await?;
    let (code, shown) = until("the name to be served", LIMIT, async || {
        let (code, shown) = opened(&far).await?;
        Ok(shown[0].ends_with(".local").then_some((code, shown)))
    })
    .await?;
    ensure!(
        shown == ["workstation.local", real.as_str()],
        "with a name service: {shown:?}"
    );
    pair_with(&main, &far, &shown[0], &code).await?;
    answers(&main).await?;
    Ok(vec![format!(
        "as printed, without any setting: {}, {} and {}",
        shown_to[0], shown_to[1], shown[0]
    )])
}
