//! One module per promise. Every scenario has machines and a network of its own, so all run at once.

mod basics;
mod chain;
mod life;
mod people;
mod repair;
mod upgrade;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use clap::Args;

use crate::lab::{Account, Machine, TICK};

#[derive(Args, Clone)]
pub struct Options {
    /// The compose project the machines belong to.
    #[arg(long)]
    project: String,
    /// Only these scenarios.
    #[arg(long, value_delimiter = ',')]
    only: Vec<String>,
    /// Directory with a native `switchboard` and `sb-net`: this Mac joins as the machine `mini`.
    #[arg(long)]
    mac: Option<PathBuf>,
    /// Run one conversation with a real model, set by BLACKBOX_MODEL_URL and BLACKBOX_MODEL.
    #[arg(long)]
    model: bool,
}

/// What a scenario works with. Accounts it touched are kept so their logs can be shown.
#[derive(Clone)]
pub struct Lab {
    project: String,
    scenario: &'static str,
    mac: Option<PathBuf>,
    used: Arc<Mutex<Vec<Account>>>,
}

impl Lab {
    pub async fn machine(&self, name: &str) -> Result<Machine> {
        Machine::find(&self.project, self.scenario, name).await
    }

    pub fn account(&self, machine: &Machine, user: &str) -> Account {
        let account = machine.account(user);
        if let Ok(mut used) = self.used.lock() {
            used.push(account.clone());
        }
        account
    }

    pub async fn on(&self, machine: &str, user: &str) -> Result<Account> {
        Ok(self.account(&self.machine(machine).await?, user))
    }
}

type Notes = Vec<String>;
type Scenario = fn(Lab) -> Pin<Box<dyn Future<Output = Result<Notes>>>>;

macro_rules! scenario {
    ($name:literal, $f:path) => {
        ($name, (|lab| Box::pin($f(lab))) as Scenario)
    };
}

fn all(options: &Options) -> Vec<(&'static str, Scenario)> {
    let mut list = vec![
        scenario!("rig", basics::rig),
        scenario!("setup", basics::setup),
        scenario!("memory", basics::memory),
        scenario!("pairing", people::pairing),
        scenario!("found", repair::found),
        scenario!("pair-cut", repair::cut),
        scenario!("pair-kill", repair::kill),
        scenario!("moved", repair::moved),
        scenario!("door", people::door),
        scenario!("walls", people::walls),
        scenario!("attack", people::attack),
        scenario!("life-pause", life::pause),
        scenario!("life-cut", life::cut),
        scenario!("life-kill", life::kill),
        scenario!("upgrade", upgrade::upgrade),
        scenario!("chain", chain::chain),
        scenario!("chain-cut", chain::cut),
        scenario!("chain-pause", chain::pause),
        scenario!("chain-kill", chain::kill),
        scenario!("chain-ring", chain::ring),
        scenario!("chain-people", chain::people),
        scenario!("chain-long", chain::long),
    ];
    if options.mac.is_some() {
        list.push(scenario!("mac", life::mac));
    }
    if options.model {
        list.push(scenario!("model", life::model));
    }
    list.retain(|(name, _)| options.only.is_empty() || options.only.iter().any(|o| o == name));
    list
}

pub async fn run(options: Options) -> Result<bool> {
    let chosen = all(&options);
    if chosen.is_empty() {
        bail!("no scenario is called {}", options.only.join(", "));
    }
    let began = Instant::now();
    let mut running = tokio::task::JoinSet::new();
    for (name, scenario) in chosen {
        let lab = Lab {
            project: options.project.clone(),
            scenario: name,
            mac: options.mac.clone(),
            used: Arc::default(),
        };
        running.spawn_local(async move {
            let start = Instant::now();
            let used = lab.used.clone();
            let result = tokio::time::timeout(Duration::from_secs(180), scenario(lab))
                .await
                .context("took more than 3 minutes")
                .and_then(|r| r);
            (name, start.elapsed(), result, used)
        });
    }
    let (mut passed, mut failed) = (0, 0);
    while let Some(done) = running.join_next().await {
        let (name, took, result, used) = done?;
        match result {
            Ok(notes) => {
                passed += 1;
                println!("PASS  {name:<12} {:>5.1}s", took.as_secs_f32());
                for note in notes {
                    println!("      {note}");
                }
            }
            Err(error) => {
                failed += 1;
                println!("FAIL  {name:<12} {:>5.1}s", took.as_secs_f32());
                println!("      {}", clip(&format!("{error:#}"), 700));
                let accounts = used.lock().map(|u| u.clone()).unwrap_or_default();
                let mut shown = Vec::new();
                for account in accounts {
                    if shown.contains(&account.label) {
                        continue;
                    }
                    let log = account.log().await;
                    if !log.trim().is_empty() {
                        println!("      --- serve.log of {}", account.label);
                        for line in log.lines().rev().take(8).collect::<Vec<_>>().iter().rev() {
                            println!("      | {}", clip(line, 200));
                        }
                    }
                    shown.push(account.label);
                }
            }
        }
    }
    println!(
        "\n{passed} passed, {failed} failed in {:.0}s",
        began.elapsed().as_secs_f32()
    );
    Ok(failed == 0)
}

fn clip(text: &str, most: usize) -> String {
    let flat = text.trim().replace('\n', "\n      ");
    match flat.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", &flat[..at]),
        None => flat,
    }
}

/// An engine with the test agent, listening for MCP on loopback `port`. `top` goes before the tables.
pub fn config(port: u16, top: &str, tables: &str) -> String {
    let web = match tables.contains("[http]") {
        true => "",
        false => "[http]\nenabled = true\n\n",
    };
    format!(
        "listen = \"127.0.0.1:{port}\"\nmax_wait = \"20s\"\n{top}\n\
         [agents.claude]\ndriver = \"fake\"\n\n[workspaces]\nws = \"~/ws\"\n\n{web}{tables}\n"
    )
}

/// For turns that must still be running: `start` answers after at most this long.
pub fn hasty(config: String) -> String {
    config.replace("max_wait = \"20s\"", "max_wait = \"2s\"")
}

pub fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

pub fn link(name: &str, port: u16) -> String {
    format!("[link]\nname = \"{name}\"\nlisten = \"0.0.0.0:{port}\"\n")
}

/// Asks again until `check` gives a value.
pub async fn until<T, F>(what: &str, limit: Duration, mut check: F) -> Result<T>
where
    F: AsyncFnMut() -> Result<Option<T>>,
{
    let began = Instant::now();
    loop {
        let last = match check().await {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => None,
            Err(error) => Some(error),
        };
        if began.elapsed() > limit {
            match last {
                Some(error) => bail!("timed out waiting for {what}: {error:#}"),
                None => bail!("timed out waiting for {what}"),
            }
        }
        tokio::time::sleep(TICK).await;
    }
}

/// A code, wherever it is in what `control open` printed.
pub async fn open_code(machine: &Account) -> Result<String> {
    let out = machine.cli("control open").await?;
    let code = out
        .all()
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| !c.is_ascii_alphanumeric()))
        .find(|w| w.len() == 14 && w.split('-').count() == 3 && w.split('-').all(|p| p.len() == 4))
        .map(str::to_owned);
    code.with_context(|| {
        format!(
            "{}: `control open` showed no code (exit {}): {}",
            machine.label,
            out.code,
            out.all().trim()
        )
    })
}

pub async fn upstream(machine: &Account) -> Result<serde_json::Value> {
    let out = machine.cli("control --json").await?;
    serde_json::from_str(&out.stdout).with_context(|| {
        format!(
            "{}: `control --json` exited {}: {}",
            machine.label,
            out.code,
            out.all().trim()
        )
    })
}

/// Pairs through the command line, as two people at two terminals would. Returns what the one who said yes had read.
pub async fn pair(main: &Account, machine: &Account, address: &str) -> Result<String> {
    let code = open_code(machine).await?;
    pair_with(main, machine, address, &code).await
}

/// The same with a code that is already open.
pub async fn pair_with(
    main: &Account,
    machine: &Account,
    address: &str,
    code: &str,
) -> Result<String> {
    let add = async {
        let out = main
            .feed(&format!("switchboard add {address}"), &format!("{code}\n"))
            .await?;
        if out.code != 0 {
            bail!(
                "{}: `add {address}` exited {}: {}",
                main.label,
                out.code,
                out.all().trim()
            );
        }
        Ok(())
    };
    let allow = async {
        until(
            "the request to show on the machine",
            Duration::from_secs(10),
            async || {
                Ok(upstream(machine).await?["request"]
                    .is_object()
                    .then_some(()))
            },
        )
        .await?;
        let shown = machine.ok("switchboard control").await?;
        machine.ok("switchboard control allow").await?;
        Ok::<_, anyhow::Error>(shown)
    };
    let ((), shown) = tokio::try_join!(add, allow)?;
    Ok(shown)
}
