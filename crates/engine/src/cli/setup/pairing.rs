//! Showing the code and waiting for the other switchboard, for `setup` and `control open`.

use std::path::Path;
use std::time::Duration;

use jiff::Timestamp;
use serde_json::{Value, json};

use super::ui::{Stopped, Ui};
use super::widgets::{Key, Line, Select, Tone, clean};
use crate::control::client::{Reply, request};
use crate::control::status::consent;
use crate::link::{ControlRequest, Invitation, UpstreamState};

const LIMIT: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(1);

#[derive(Debug, PartialEq, Eq)]
pub enum Paired {
    Controlled(String),
    Refused,
    /// Given up on here; the code no longer works.
    Cancelled,
    /// The code stopped working: its time ran out, or it was typed wrong too often.
    Gone,
}

/// The engine's answer, or its own sentence about what went wrong.
pub async fn api(
    socket: &Path,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> anyhow::Result<Reply> {
    let reply = request(socket, method, path, body, LIMIT)
        .await?
        .ok_or_else(|| anyhow::anyhow!("switchboard is not running"))?;
    reply
        .check()
        .map_err(|e| anyhow::anyhow!(clean(&e.to_string())))?;
    Ok(reply)
}

fn left(expires_at: &str, now: Timestamp) -> String {
    let seconds = expires_at
        .parse::<Timestamp>()
        .map_or(0, |end| end.duration_since(now).as_secs().max(0));
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// The address and the code, set apart so they can be read across a room.
pub fn card(invitation: &Invitation) -> Vec<Line> {
    let address = clean(&invitation.address);
    let code = clean(&invitation.code);
    let bar = "─".repeat(code.chars().count().max(address.chars().count()).min(34) + 4);
    let big = |label: &str, value: &str| {
        [
            Line::new(&[(Tone::Plain, "  ")], Tone::Dim, label),
            Line::new(&[(Tone::Plain, "    ")], Tone::Bold, value),
        ]
    };
    let mut lines = vec![
        Line::blank(),
        Line::new(
            &[(Tone::Plain, "  ")],
            Tone::Plain,
            "On your main switchboard run `switchboard add`, then enter:",
        ),
        Line::new(&[(Tone::Plain, "  ")], Tone::Dim, bar.clone()),
    ];
    lines.extend(big("Address", &address));
    for other in &invitation.also {
        let or = format!("or  {}", clean(other));
        lines.push(Line::new(&[(Tone::Plain, "    ")], Tone::Plain, or));
    }
    lines.extend(big("Code", &code));
    lines.push(Line::new(&[(Tone::Plain, "  ")], Tone::Dim, bar));
    lines
}

fn who(request: &ControlRequest) -> String {
    let owner = request
        .owner
        .as_deref()
        .map_or_else(String::new, |o| format!(" ({o})"));
    clean(&format!("{}{owner}", request.name))
}

/// Shows who is asking and takes a yes or a no; no is where the cursor starts.
async fn decide(ui: &Ui, socket: &Path, asked: &ControlRequest) -> anyhow::Result<Paired> {
    let name = clean(&asked.name);
    let question = Select::new(
        format!("Let {} control this computer?", who(asked)),
        &["Don't allow", "Allow"],
        0,
    )
    .hint(clean(&format!(
        "Account {} at {} is asking. It will be able to run agents here as you. {}",
        asked.account,
        asked.from,
        consent(asked)
    )));
    let allow = match ui.select(question).await {
        Ok(chosen) => chosen == 1,
        // Walking away is a no, not a question left for later.
        Err(e) => {
            let body = json!({ "id": asked.id, "allow": false });
            let _ = api(socket, "POST", "/v1/upstream/answer", Some(body)).await;
            return Err(e);
        }
    };
    let body = json!({ "id": asked.id, "allow": allow });
    api(socket, "POST", "/v1/upstream/answer", Some(body)).await?;
    Ok(if allow {
        ui.done(&format!("{name} can now run agents on this computer"), "");
        ui.say(Tone::Dim, &clean(&consent(asked)));
        Paired::Controlled(name)
    } else {
        ui.done(&format!("Refused {name}"), "");
        Paired::Refused
    })
}

async fn watch(ui: &Ui, socket: &Path, invitation: &Invitation) -> anyhow::Result<Paired> {
    ui.show(&card(invitation));
    if ui.plain() {
        ui.say(
            Tone::Dim,
            "Works once, for 10 minutes. Waiting… (ctrl-c cancels)",
        );
    }
    let mut live = (!ui.plain()).then(|| ui.live()).transpose()?;
    let asked = loop {
        let state: UpstreamState = api(socket, "GET", "/v1/upstream", None).await?.read()?;
        if let Some(asked) = state.request {
            break Ok(asked);
        }
        if let Some(upstream) = state.upstream {
            break Err(Paired::Controlled(clean(&upstream.name)));
        }
        if state.invitation.is_none() {
            break Err(Paired::Gone);
        }
        let Some(drawn) = &mut live else {
            tokio::time::sleep(EVERY).await;
            if ui.stopped() {
                return Err(Stopped.into());
            }
            continue;
        };
        let status = format!(
            "Works once · {} left · waiting…",
            left(&invitation.expires_at, Timestamp::now())
        );
        ui.draw(
            drawn,
            &[
                Line::new(&[(Tone::Plain, "  ")], Tone::Plain, status),
                Line::new(&[(Tone::Plain, "  ")], Tone::Dim, "q or ctrl-c cancels"),
            ],
        );
        if matches!(ui.key(EVERY).await?, Some(Key::Escape | Key::Char('q'))) {
            break Err(Paired::Cancelled);
        }
    };
    if let Some(live) = live {
        ui.close(live);
    }
    match asked {
        Ok(asked) => decide(ui, socket, &asked).await,
        Err(end) => Ok(end),
    }
}

/// Makes a code and waits with it. Leaving without an answer closes the code again.
pub async fn run(ui: &Ui, socket: &Path) -> anyhow::Result<Paired> {
    let invitation: Invitation = api(socket, "POST", "/v1/upstream/invitation", None)
        .await?
        .read()?;
    let outcome = watch(ui, socket, &invitation).await;
    match &outcome {
        Ok(Paired::Controlled(_) | Paired::Refused) => {}
        Ok(Paired::Gone) => ui.failed("The code no longer works. Nobody was let in.", ""),
        Ok(Paired::Cancelled) | Err(_) => {
            // Best effort: the code dies by itself after ten minutes anyway.
            let _ = api(socket, "DELETE", "/v1/upstream/invitation", None).await;
            ui.say(Tone::Plain, "The code was closed. Nobody was let in.");
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_down_to_the_end_and_no_further() {
        let now: Timestamp = "2026-01-05T09:00:00Z".parse().unwrap();
        assert_eq!(left("2026-01-05T09:09:41.500Z", now), "9:41");
        assert_eq!(left("2026-01-05T08:00:00Z", now), "0:00");
        assert_eq!(left("nonsense", now), "0:00");
    }

    #[test]
    fn what_another_machine_sends_cannot_steer_the_terminal() {
        let invitation = Invitation {
            address: "mini.local\x1b]0;x\x07".into(),
            also: Vec::new(),
            code: "7F3K-92QM-XD4T".into(),
            expires_at: String::new(),
        };
        assert!(card(&invitation).iter().all(|l| !l.text.contains('\x1b')));
    }
}
