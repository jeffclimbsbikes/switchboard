//! The commands that talk to the running engine through its control socket.

use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::Path;
use std::time::Duration;

use clap::Subcommand;
use serde_json::{Value, json};

use super::setup::pairing::{self, Paired};
use super::setup::ui::{Stopped, Ui, interactive};
use super::setup::widgets::{Input, Line as Row, Tone, clean, code_shape};
use super::{DONE_STAYS_DONE, EXIT_NOT_RUNNING, KEY_STAYS};
use crate::control::client::{Reply, request};
use crate::control::status::{Status, all, beside, consent, describe, higher, printable};
use crate::link::{Added, ControlRequest, Invitation, Machine, UpstreamState};

const QUICK: Duration = Duration::from_secs(10);
/// Dialling another machine, or waiting for something there to change.
const SLOW: Duration = Duration::from_secs(60);
const INPUT_CAP: u64 = 512;

#[derive(Subcommand)]
pub enum MachinesAction {
    Remove { name: String },
}

#[derive(Subcommand)]
pub enum ControlAction {
    Open,
    Allow,
    Deny,
    Leave,
}

/// `None`, after saying so, when no engine is running.
async fn call(
    socket: &Path,
    method: &str,
    path: &str,
    body: Option<Value>,
    limit: Duration,
) -> anyhow::Result<Option<Reply>> {
    let reply = request(socket, method, path, body, limit).await?;
    match &reply {
        Some(reply) => reply.check()?,
        None => eprintln!("switchboard is not running"),
    }
    Ok(reply)
}

macro_rules! ask {
    ($socket:expr, $method:expr, $path:expr, $body:expr, $limit:expr) => {
        match call($socket, $method, $path, $body, $limit).await? {
            Some(reply) => reply,
            None => return Ok(EXIT_NOT_RUNNING),
        }
    };
}

/// One path segment, with everything else percent-encoded.
fn segment(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_~".contains(&b) {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub async fn status(socket: &Path, json: bool) -> anyhow::Result<u8> {
    let reply = ask!(socket, "GET", "/v1/status", None, QUICK);
    if json {
        println!("{}", reply.text());
    } else {
        println!("{}", describe(&reply.read::<Status>()?));
    }
    Ok(0)
}

fn machine_line(m: &Machine) -> String {
    let state = if m.reachable {
        "answering".to_owned()
    } else {
        format!(
            "not answering ({})",
            m.reason.as_deref().unwrap_or("unknown")
        )
    };
    let address = m.address.as_deref().map(|a| format!("  {a}"));
    let indent = "  ".repeat(m.name.matches('/').count());
    printable(&format!(
        "{indent}{}{}  {state}",
        m.name,
        address.unwrap_or_default()
    ))
}

pub async fn machines(
    socket: &Path,
    action: Option<MachinesAction>,
    json: bool,
) -> anyhow::Result<u8> {
    if let Some(MachinesAction::Remove { name }) = action {
        let path = format!("/v1/machines/{}", segment(&name));
        ask!(socket, "DELETE", &path, None, SLOW);
        if !json {
            println!("Removed {}.", printable(&name));
        }
        return Ok(0);
    }
    let reply = ask!(socket, "GET", "/v1/machines", None, QUICK);
    if json {
        println!("{}", reply.text());
        return Ok(0);
    }
    let machines: Vec<Machine> = reply.read()?;
    if machines.is_empty() {
        println!("No machines yet. Add one with: switchboard add <address>");
    }
    if interactive() {
        let ui = Ui::open()?;
        for m in all(&machines) {
            let line = clean(&machine_line(m));
            if m.reachable {
                ui.done(&line, "");
            } else {
                ui.failed(&line, "");
            }
        }
    } else {
        for m in all(&machines) {
            println!("{}", machine_line(m));
        }
    }
    Ok(0)
}

/// Asks on a terminal, else takes the next line of stdin.
fn read_line(prompt: &str) -> anyhow::Result<String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprint!("{prompt}");
        std::io::stderr().flush()?;
    }
    let mut line = String::new();
    stdin.lock().take(INPUT_CAP).read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

/// Ctrl-C at a question is an answer, not a failure.
fn stopped(ui: &Ui, outcome: anyhow::Result<u8>) -> anyhow::Result<u8> {
    match outcome {
        Err(e) if e.is::<Stopped>() => {
            ui.say(Tone::Plain, "Stopped.");
            Ok(130)
        }
        outcome => outcome,
    }
}

/// `add` for a person at a terminal.
async fn guided_add(ui: &Ui, socket: &Path, address: Option<String>) -> anyhow::Result<u8> {
    ui.blank();
    ui.show(&[Row::new(
        &[(Tone::Plain, "  ")],
        Tone::Bold,
        "Control another machine from this one".to_owned(),
    )]);
    let address = match address {
        Some(address) => address,
        None => {
            let input = Input::new("Address", "")
                .hint("On that machine, run: switchboard control open")
                .check(|typed| {
                    if typed.is_empty() {
                        Err("Type the address it shows.".into())
                    } else {
                        Ok(())
                    }
                });
            ui.input(input).await?
        }
    };
    ui.done("Address", &clean(&address));
    let input = Input::new("Code", "")
        .hint("Twelve characters; dashes type themselves.")
        .shape(code_shape)
        .check(|typed| {
            if typed.len() == 14 {
                Ok(())
            } else {
                Err("The code is twelve characters.".into())
            }
        });
    let code = ui.input(input).await?;
    ui.done("Code", &code);
    let body = json!({ "address": address, "code": code });
    let mut added: Added = ui
        .spin(
            "Connecting",
            pairing::api(socket, "POST", "/v1/machines", Some(body)),
        )
        .await??
        .read()?;
    loop {
        match added {
            Added::WaitingForApproval { id, name } => {
                let path = format!("/v1/machines/added/{}", segment(&id));
                let label = format!("Waiting for a yes on {}", clean(&name));
                let wait = async {
                    pairing::api(socket, "GET", &path, None)
                        .await?
                        .read::<Added>()
                };
                added = match ui.spin(&label, wait).await {
                    Ok(added) => added?,
                    Err(e) => {
                        ui.say(
                            Tone::Plain,
                            "`switchboard machines` shows whether it was allowed after all.",
                        );
                        return Err(e);
                    }
                };
            }
            Added::Connected { machine } => {
                ui.blank();
                let name = clean(&machine.name);
                ui.done(&format!("This machine now controls {name}"), "");
                ui.show(&[Row::new(
                    &[(Tone::Plain, "    ")],
                    Tone::Dim,
                    clean(&machine.agents.join("  ")),
                )]);
                return Ok(0);
            }
            Added::Refused { reason } => {
                ui.failed(&format!("Not added: {}", clean(&reason)), "");
                return Ok(1);
            }
        }
    }
}

pub async fn add(socket: &Path, address: Option<String>, json: bool) -> anyhow::Result<u8> {
    // Before asking for anything, so nothing is typed for nothing.
    ask!(socket, "GET", "/v1/status", None, QUICK);
    if interactive() && !json {
        let ui = Ui::open()?;
        return stopped(&ui, guided_add(&ui, socket, address).await);
    }
    let address = match address {
        Some(address) => address,
        None if std::io::stdin().is_terminal() => read_line("Address of that machine: ")?,
        None => String::new(),
    };
    if address.is_empty() {
        eprintln!("Say which machine: switchboard add <address>");
        return Ok(super::EXIT_USAGE);
    }
    let code = read_line("Code shown on that machine: ")?;
    if code.is_empty() {
        eprintln!("No code was given.");
        return Ok(1);
    }
    let body = json!({ "address": address, "code": code });
    let mut reply = ask!(socket, "POST", "/v1/machines", Some(body), SLOW);
    let mut said = false;
    loop {
        match reply.read::<Added>()? {
            Added::WaitingForApproval { id, name } => {
                if !said {
                    eprintln!("Waiting for a yes on {}…", printable(&name));
                    said = true;
                }
                let path = format!("/v1/machines/added/{}", segment(&id));
                reply = ask!(socket, "GET", &path, None, SLOW);
            }
            Added::Connected { machine } => {
                if json {
                    println!("{}", reply.text());
                } else {
                    println!(
                        "Connected to {}. Its agents: {}",
                        printable(&machine.name),
                        printable(&machine.agents.join(", "))
                    );
                }
                return Ok(0);
            }
            Added::Refused { reason } => {
                if json {
                    println!("{}", reply.text());
                } else {
                    eprintln!("Not added: {}", printable(&reason));
                }
                return Ok(1);
            }
        }
    }
}

fn who(name: &str, owner: Option<&str>) -> String {
    match owner {
        Some(owner) => clean(&format!("{name} ({owner})")),
        None => clean(name),
    }
}

fn asking(r: &ControlRequest) -> String {
    format!(
        "{}, account {} at {}, asks to control this machine.\n{}\nAllow with `switchboard control allow`, refuse with `switchboard control deny`.",
        who(&r.name, r.owner.as_deref()),
        printable(&r.account),
        printable(&r.from),
        printable(&consent(&r.name, &r.above))
    )
}

fn describe_upstream(state: &UpstreamState) -> String {
    let mut lines = vec![match &state.upstream {
        Some(u) => format!(
            "Controlled by {}, {}.",
            who(&u.name, u.owner.as_deref()),
            if u.connected {
                "connected"
            } else {
                "not connected"
            }
        ),
        None => "Nobody controls this machine.".into(),
    }];
    if let Some(u) = &state.upstream {
        if let Some(reason) = &u.reason {
            lines.push(printable(reason));
        }
        if let Some(above) = higher(u.above.as_deref()) {
            lines.push(format!("Above it: {}.", printable(&above)));
        }
        if let Some(others) = beside(u.others.as_deref()) {
            lines.push(format!("Its other machines: {}.", printable(&others)));
        }
    }
    if let Some(i) = &state.invitation {
        lines.push(format!(
            "A code is open: {} at {}, until {}.",
            printable(&i.code),
            printable(&i.address),
            printable(&i.expires_at)
        ));
    }
    if let Some(r) = &state.request {
        lines.push(asking(r));
    }
    lines.join("\n")
}

pub async fn control(
    socket: &Path,
    action: Option<ControlAction>,
    json: bool,
) -> anyhow::Result<u8> {
    match action {
        None => {
            let reply = ask!(socket, "GET", "/v1/upstream", None, QUICK);
            if json {
                println!("{}", reply.text());
            } else {
                println!("{}", describe_upstream(&reply.read()?));
            }
        }
        Some(ControlAction::Open) if interactive() && !json => {
            // Says so if nothing is running.
            ask!(socket, "GET", "/v1/status", None, QUICK);
            let ui = Ui::open()?;
            let outcome = pairing::run(&ui, socket)
                .await
                .map(|paired| u8::from(!matches!(paired, Paired::Controlled(_))));
            return stopped(&ui, outcome);
        }
        Some(ControlAction::Open) => {
            let reply = ask!(socket, "POST", "/v1/upstream/invitation", None, QUICK);
            if json {
                println!("{}", reply.text());
            } else {
                let i: Invitation = reply.read()?;
                println!(
                    "Code: {}\nOn the other computer run: switchboard add {}\nThe code works once, until {}.",
                    printable(&i.code),
                    printable(&i.address),
                    printable(&i.expires_at)
                );
            }
        }
        Some(verdict @ (ControlAction::Allow | ControlAction::Deny)) => {
            let allow = matches!(verdict, ControlAction::Allow);
            let state: UpstreamState = ask!(socket, "GET", "/v1/upstream", None, QUICK).read()?;
            let Some(asked) = state.request else {
                eprintln!("Nobody is asking to control this machine.");
                return Ok(1);
            };
            let body = json!({ "id": asked.id, "allow": allow });
            let reply = ask!(socket, "POST", "/v1/upstream/answer", Some(body), SLOW);
            if json {
                println!("{}", reply.text());
            } else {
                println!(
                    "{} {}.",
                    if allow { "Allowed" } else { "Refused" },
                    who(&asked.name, asked.owner.as_deref())
                );
                if allow {
                    println!("{}", printable(&consent(&asked.name, &asked.above)));
                }
            }
        }
        Some(ControlAction::Leave) => {
            ask!(socket, "DELETE", "/v1/upstream", None, SLOW);
            if !json {
                println!("This machine is no longer controlled. {DONE_STAYS_DONE}");
                let below = ask!(socket, "GET", "/v1/machines", None, QUICK);
                let below: Vec<Machine> = serde_json::from_slice(&below.body).unwrap_or_default();
                if !below.is_empty() {
                    println!("{KEY_STAYS}");
                }
            }
        }
    }
    Ok(0)
}
