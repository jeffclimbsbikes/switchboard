//! What a tool says: a line or two to read aloud, then the same data as JSON.

use serde::Serialize;
use serde_json::{Value, json};

use crate::api::StopMode;
use crate::types::{
    AgentInfo, HistoryEntry, HistoryResult, HistoryState, ModelInfo, PendingRequest, RefreshReport,
    SendResult, SessionState, SessionSummary, SessionView, WaitResult, WorkspaceInfo,
};

fn result(text: &str, data: Value) -> Value {
    let pretty = serde_json::to_string_pretty(&data).unwrap_or_default();
    json!({
        "content": [{ "type": "text", "text": format!("{text}\n\n{pretty}") }],
        "structuredContent": data,
    })
}

fn object(value: &impl Serialize) -> Value {
    serde_json::to_value(value).unwrap_or_else(|_| json!({}))
}

fn filled(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|t| !t.is_empty())
}

fn describe_request(pending: &PendingRequest) -> String {
    match pending {
        PendingRequest::Question { questions, .. } => questions
            .iter()
            .map(|q| {
                let options: Vec<String> = q
                    .options
                    .iter()
                    .enumerate()
                    .map(|(i, o)| match filled(&o.description) {
                        Some(d) => format!("{}. {} ({d})", i + 1, o.label),
                        None => format!("{}. {}", i + 1, o.label),
                    })
                    .collect();
                let mut text = q.question.clone();
                if !options.is_empty() {
                    text = format!("{text}\n{}", options.join("\n"));
                }
                if q.multi_select {
                    text.push_str("\n(more than one allowed)");
                }
                text
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        PendingRequest::Approval {
            tool,
            summary,
            options,
            ..
        } => {
            let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
            format!("{tool}: {summary}\nOptions: {}", labels.join(" / "))
        }
    }
}

fn next_step(state: SessionState, waited: Option<&WaitResult>) -> String {
    match state {
        SessionState::Starting | SessionState::Working => format!(
            "Still working. Give the user a one-line update if it helps, then call wait with cursor {}. If they'd rather move on, tell them they'll get a notification.",
            waited.map_or(0, |w| w.cursor)
        ),
        SessionState::Waiting => {
            if matches!(
                waited.and_then(|w| w.pending.as_ref()),
                Some(PendingRequest::Approval { .. })
            ) {
                "The agent needs approval. Unless the user already approved exactly this, ask them, then call respond with allow, deny or always.".into()
            } else {
                "The agent is asking a question. Answer only if the user already told you; otherwise ask them (read the options), then call respond with their answer.".into()
            }
        }
        SessionState::Idle => "The turn is finished. Tell the user the outcome briefly. Use send for follow-ups in this session.".into(),
        SessionState::Failed => {
            let error = waited
                .and_then(|w| filled(&w.error))
                .map(|e| format!(": {e}"))
                .unwrap_or_default();
            format!("The agent stopped with an error{error}. Tell the user; send will try to resume the session.")
        }
        SessionState::Parked => {
            "The session is parked (no process running, context kept). send resumes it.".into()
        }
        SessionState::Closed => "The session is closed. Start a new one for more work.".into(),
    }
}

fn headline(view: &SessionView, waited: &WaitResult) -> String {
    let name = format!("“{}”", view.session);
    match waited.state {
        SessionState::Waiting => match &waited.pending {
            Some(p) => format!("{name} is waiting on you:\n{}", describe_request(p)),
            None => format!("{name} is waiting."),
        },
        SessionState::Idle => match filled(&waited.reply) {
            Some(reply) => format!("{name} finished:\n{reply}"),
            None => format!("{name} is idle."),
        },
        SessionState::Failed => match filled(&waited.error) {
            Some(error) => format!("{name} failed: {error}"),
            None => format!("{name} failed."),
        },
        state => match waited.activity.last().filter(|l| !l.is_empty()) {
            Some(last) => format!("{name} is {state} ({last})."),
            None => format!("{name} is {state}."),
        },
    }
}

pub(super) fn report(view: &SessionView, waited: &WaitResult) -> Value {
    let mut data = json!({
        "session": view.session,
        "agent": view.agent,
        "workspace": view.workspace,
        "title": view.title,
        "state": waited.state,
        "cursor": waited.cursor,
        "activity": waited.activity,
    });
    if let Some(pending) = &waited.pending {
        data["pending"] = object(pending);
    }
    if let Some(reply) = filled(&waited.reply) {
        data["reply"] = json!(reply);
    }
    if let Some(error) = filled(&waited.error) {
        data["error"] = json!(error);
    }
    data["next"] = json!(next_step(waited.state, Some(waited)));
    result(&headline(view, waited), data)
}

/// The session has what it was given, and nothing more is known since.
pub(super) fn accepted(view: &SessionView, lost: &str) -> Value {
    let mut data = object(view);
    data["next"] = json!(
        "The agent already has this: do not start or send it again. Tell the user it was delivered, and call wait or sessions later to see how it went."
    );
    result(
        &format!(
            "“{}” has it, but how it is going cannot be seen right now. {lost}",
            view.session
        ),
        data,
    )
}

pub(super) fn queued(sent: &SendResult) -> Value {
    let place = match sent.position {
        Some(n) if n > 1 => format!("number {n} in line"),
        _ => "next in line".into(),
    };
    let why = match sent.view.state {
        SessionState::Waiting => "is waiting on an answer",
        SessionState::Parked | SessionState::Idle => "is busy or switchboard is restarting",
        _ => "is still working",
    };
    let mut data = object(sent);
    data["next"] = json!(
        "The message is queued. Tell the user it will be delivered when the agent finishes its current turn; keep following with wait if they want updates."
    );
    result(
        &format!(
            "“{}” {why}. The message is queued ({place}) and goes out with its next turn, together with anything queued before it. To interrupt instead, send again with now: true.",
            sent.view.session
        ),
        data,
    )
}

fn money(n: f64) -> String {
    let rounded: f64 = format!("{n:.4}").parse().unwrap_or(n);
    format!("${rounded}")
}

fn describe_model(m: &ModelInfo) -> String {
    let text = [filled(&m.label), filled(&m.description)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(": ");
    let price = match (m.input_price, m.output_price) {
        (Some(i), Some(o)) => format!(" (in/out {}/{} per M)", money(i), money(o)),
        (Some(i), None) => format!(" (in {} per M)", money(i)),
        (None, Some(o)) => format!(" (out {} per M)", money(o)),
        (None, None) => " (no published price)".into(),
    };
    let ranks = m.ranks.as_ref().map_or_else(String::new, |r| {
        [
            (r.coding, "coding (WebDev)"),
            (r.terminal, "coding (Terminal-Bench)"),
            (r.reasoning, "reasoning"),
            (r.intelligence, "intelligence"),
            (r.speed, "speed"),
            (r.value, "value"),
        ]
        .into_iter()
        .filter_map(|(rank, what)| rank.filter(|n| *n > 0).map(|n| format!("#{n} {what}")))
        .collect::<Vec<_>>()
        .join(", ")
    });
    let mut line = format!("  · {}", m.id);
    if !text.is_empty() {
        line.push_str(&format!(" — {text}"));
    }
    line.push_str(&price);
    if m.default {
        line.push_str(" (default)");
    }
    if !ranks.is_empty() {
        line.push_str(&format!(" [{ranks} in this list]"));
    }
    line
}

fn line(id: &str, default: bool, description: Option<&str>, detail: &str) -> String {
    let mut line = id.to_string();
    if default {
        line.push_str(" (default)");
    }
    if let Some(description) = description {
        line.push_str(&format!(" — {description}"));
    }
    if !detail.is_empty() {
        line.push_str(&format!(" · {detail}"));
    }
    line
}

pub(super) fn agents(
    agents: &[AgentInfo],
    workspaces: &[WorkspaceInfo],
    usage: Option<String>,
) -> Value {
    let mut agent_lines = Vec::new();
    for a in agents {
        let detail = [
            filled(&a.model).map(|m| format!("model {m}")),
            filled(&a.host).map(|h| format!("runs on {h}")),
            (a.unreachable == Some(true)).then(|| "NOT ANSWERING right now".into()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        agent_lines.push(line(&a.id, a.default, filled(&a.description), &detail));
        agent_lines.extend(a.models.iter().flatten().map(describe_model));
    }
    let workspace_lines: Vec<String> = workspaces
        .iter()
        .map(|w| {
            let mut detail = match filled(&w.host) {
                Some(host) => format!("{} on {host}", w.path),
                None => w.path.clone(),
            };
            if w.unreachable == Some(true) {
                detail.push_str(" · NOT ANSWERING right now");
            }
            line(&w.id, w.default, filled(&w.description), &detail)
        })
        .collect();
    let mut text = format!(
        "Agents:\n{}\n\nWorkspaces:\n{}",
        agent_lines.join("\n"),
        workspace_lines.join("\n")
    );
    let mut data = json!({ "agents": object(&agents), "workspaces": object(&workspaces) });
    if let Some(usage) = usage {
        text.push_str(&format!("\n\n{usage}"));
        data["usage"] = json!(usage);
    }
    result(&text, data)
}

pub(super) fn sessions(list: &[SessionSummary]) -> Value {
    let lines: Vec<String> = list
        .iter()
        .map(|s| {
            let mut line = format!("{}: {}", s.view.session, s.view.state);
            if s.pending.is_some() {
                line.push_str(" (needs you)");
            }
            if let Some(subagents) = s.subagents.filter(|c| c.running > 0) {
                let plural = if subagents.running == 1 { "" } else { "s" };
                line.push_str(&format!(
                    " · {} subagent{plural} running",
                    subagents.running
                ));
            }
            if let Some(queued) = s.view.queued.filter(|n| *n > 0) {
                line.push_str(&format!(" · {queued} queued"));
            }
            if s.view.unreachable == Some(true) {
                line.push_str(" · its machine is not answering (last known state)");
            }
            line.push_str(&format!(" · {} — {}", s.view.agent, s.view.title));
            line
        })
        .collect();
    let text = if lines.is_empty() {
        "No sessions.".into()
    } else {
        lines.join("\n")
    };
    result(&text, json!({ "sessions": object(&list) }))
}

fn describe_history(e: &HistoryEntry) -> String {
    let date: String = e.created.chars().take(10).collect();
    let state = match e.state {
        HistoryState::Live => format!(
            "live ({})",
            e.session_state.map_or("unknown", SessionState::as_str)
        ),
        HistoryState::Archived => "archived".into(),
    };
    let mut text = format!(
        "{} · {date} · {} · {state} — {}",
        e.session, e.agent, e.title
    );
    for extra in [filled(&e.summary_line), filled(&e.path)]
        .into_iter()
        .flatten()
    {
        text.push_str(&format!("\n  {extra}"));
    }
    text
}

pub(super) fn history(found: &HistoryResult) -> Value {
    let mut text = match filled(&found.summary) {
        Some(summary) => summary.to_string(),
        None if found.entries.is_empty() => "Nothing found.".into(),
        None => found
            .entries
            .iter()
            .map(describe_history)
            .collect::<Vec<_>>()
            .join("\n\n"),
    };
    let mut data = json!({ "entries": object(&found.entries) });
    if let Some(down) = found.unreachable.as_ref().filter(|d| !d.is_empty()) {
        text.push_str(&format!(
            "\n\nNot searched (not answering): {}.",
            down.join(", ")
        ));
        data["unreachable"] = json!(down);
    }
    result(&text, data)
}

fn with_next(view: &SessionView) -> Value {
    let mut data = object(view);
    data["next"] = json!(next_step(view.state, None));
    data
}

pub(super) fn stopped(view: &SessionView, mode: StopMode) -> Value {
    let text = if mode == StopMode::ClearQueue {
        format!(
            "Cleared the queue for “{}”; it is {}.",
            view.session, view.state
        )
    } else {
        format!("“{}” is {}.", view.session, view.state)
    };
    result(&text, with_next(view))
}

pub(super) fn refreshed(view: &SessionView) -> Value {
    result(
        &format!("“{}” was refreshed and is {}.", view.session, view.state),
        with_next(view),
    )
}

pub(super) fn refreshed_all(report: &RefreshReport) -> Value {
    let names: Vec<&str> = report
        .refreshed
        .iter()
        .map(|s| s.session.as_str())
        .collect();
    let mut lines = vec![if names.is_empty() {
        "No idle sessions to refresh.".to_string()
    } else {
        format!("Refreshed: {}.", names.join(", "))
    }];
    lines.extend(
        report
            .skipped
            .iter()
            .map(|s| format!("Skipped {} ({}): {}", s.session, s.state, s.reason)),
    );
    result(&lines.join("\n"), object(report))
}
