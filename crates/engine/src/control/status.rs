//! The body of `GET /v1/status`, and the few lines `switchboard status` prints from it.

use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;

use crate::api::Core;
use crate::config::Config;
use crate::link::{Above, ControlRequest, Links, Machine, Sibling};
use crate::types::{PendingRequest, SessionState, StatusRow};

const QUESTION_LIMIT: usize = 200;
const OTHERS_SHOWN: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EngineState {
    Running,
    Finishing,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Counts {
    pub working: u32,
    pub needs_you: u32,
    pub idle: u32,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusSession {
    pub name: String,
    pub title: String,
    pub agent: String,
    pub state: SessionState,
    pub since: String,
    pub host: Option<String>,
    pub question: Option<String>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusMachine {
    pub name: String,
    pub reachable: bool,
    pub reason: Option<String>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusUpstream {
    pub name: String,
    pub owner: Option<String>,
    pub connected: bool,
    /// Why nothing is passed on although it is connected.
    pub reason: Option<String>,
    /// The other machines it controls; absent while that is not known.
    pub others: Option<Vec<Sibling>>,
    /// Who controls it, nearest first; absent while that is not known.
    pub above: Option<Vec<Above>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub api: u32,
    pub version: String,
    pub pid: u32,
    pub started_at: String,
    pub service: bool,
    pub state: EngineState,
    pub dashboard_url: Option<String>,
    pub counts: Counts,
    pub sessions: Vec<StatusSession>,
    /// At any depth, each after the one that controls it.
    pub machines: Vec<StatusMachine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<StatusUpstream>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<ControlRequest>,
    /// What of this engine does not work, each with what to do about it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

/// What stays the same for as long as the engine runs.
pub struct Engine {
    pub service: bool,
    pub started_at: String,
    pub dashboard_url: Option<String>,
}

impl Engine {
    pub fn new(config: &Config, service: bool) -> Self {
        let dashboard_url = config.http_enabled.then(|| {
            let base = config
                .public_url
                .clone()
                .unwrap_or_else(|| format!("http://{}", config.listen));
            format!("{}/dashboard", base.trim_end_matches('/'))
        });
        Self {
            service,
            started_at: crate::time::now(),
            dashboard_url,
        }
    }

    pub fn status(&self, core: &dyn Core, links: &dyn Links, mut problems: Vec<String>) -> Status {
        let below = links.machines();
        let machines: Vec<StatusMachine> = all(&below)
            .into_iter()
            .map(|m| StatusMachine {
                reason: (!m.reachable)
                    .then(|| m.reason.clone().unwrap_or_else(|| "not answering".into())),
                name: m.name.clone(),
                reachable: m.reachable,
            })
            .collect();
        let mut rows = core.status_rows();
        // What a silent machine last said is stale.
        rows.retain(|r| {
            !machines
                .iter()
                .any(|m| !m.reachable && r.host.as_deref().is_some_and(|h| within(h, &m.name)))
        });
        let count = |states: &[SessionState]| {
            let n = rows.iter().filter(|r| states.contains(&r.state)).count();
            u32::try_from(n).unwrap_or(u32::MAX)
        };
        let counts = Counts {
            working: count(&[SessionState::Starting, SessionState::Working]),
            needs_you: count(&[SessionState::Waiting]),
            idle: count(&[SessionState::Idle]),
        };
        rows.retain(|r| {
            matches!(
                r.state,
                SessionState::Starting | SessionState::Working | SessionState::Waiting
            )
        });
        rows.sort_by(|a, b| {
            let rank = |r: &StatusRow| u8::from(r.state != SessionState::Waiting);
            (rank(a), &a.since, &a.name).cmp(&(rank(b), &b.since, &b.name))
        });
        let upstream = links.upstream();
        if let Some(problem) = &upstream.problem {
            problems.push(format!(
                "The link to other machines does not work: {problem}."
            ));
        }
        Status {
            api: 1,
            version: crate::VERSION.into(),
            pid: std::process::id(),
            started_at: self.started_at.clone(),
            service: self.service,
            state: if core.draining() {
                EngineState::Finishing
            } else {
                EngineState::Running
            },
            dashboard_url: self.dashboard_url.clone(),
            counts,
            sessions: rows.into_iter().map(session).collect(),
            machines,
            upstream: upstream.upstream.map(|u| StatusUpstream {
                name: u.name,
                owner: u.owner,
                connected: u.connected,
                reason: u.reason,
                others: u.others,
                above: u.above,
            }),
            request: upstream.request,
            problems,
        }
    }
}

/// Whether `host` is the machine or one below it.
fn within(host: &str, machine: &str) -> bool {
    let rest = host.strip_prefix(machine);
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Who a person lets in with a yes: the one asking, and whoever controls that one.
pub fn consent(asking: &ControlRequest) -> String {
    let (name, above) = (&asking.name, &asking.above);
    if above.is_empty() {
        return format!(
            "{name} will control this machine, and so can whoever controls {name}, now or later."
        );
    }
    let all: Vec<String> = above.iter().map(person).collect();
    let more = match asking.partial {
        true => " There may be others further up: a link there is down.",
        false => "",
    };
    format!(
        "{name} will control this machine, and so will whoever controls {name}: {}.{more}",
        all.join(", ")
    )
}

fn person(above: &Above) -> String {
    match &above.owner {
        Some(owner) => format!("{} ({owner})", above.name),
        None => above.name.clone(),
    }
}

/// Who is above the main one, in one line; `None` when nobody is.
pub fn higher(above: Option<&[Above]>) -> Option<String> {
    let Some(above) = above else {
        return Some("not known".into());
    };
    let mut names: Vec<String> = above.iter().take(OTHERS_SHOWN).map(person).collect();
    if above.len() > OTHERS_SHOWN {
        names.push(format!("{} more", above.len() - OTHERS_SHOWN));
    }
    (!names.is_empty()).then(|| names.join(", "))
}

/// Every machine and those below it, in order.
pub fn all(machines: &[Machine]) -> Vec<&Machine> {
    let mut all = Vec::new();
    for machine in machines {
        all.push(machine);
        all.extend(self::all(&machine.below));
    }
    all
}

fn session(row: StatusRow) -> StatusSession {
    let question = match (row.state, &row.pending) {
        (SessionState::Waiting, Some(PendingRequest::Question { questions, .. })) => Some(
            one_line(questions.first().map_or("", |q| q.question.as_str())),
        ),
        (SessionState::Waiting, Some(PendingRequest::Approval { summary, .. })) => {
            Some(one_line(summary))
        }
        _ => None,
    };
    StatusSession {
        name: row.name,
        title: row.title,
        agent: row.agent,
        state: row.state,
        since: row.since,
        host: row.host,
        question,
    }
}

fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= QUESTION_LIMIT {
        return line;
    }
    let cut: String = line.chars().take(QUESTION_LIMIT - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Text that came from an agent or another machine, safe to write to a terminal.
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// The other machines under the main one, in one line; `None` when there are none.
pub fn beside(others: Option<&[Sibling]>) -> Option<String> {
    let Some(others) = others else {
        return Some("not known".into());
    };
    let mut names: Vec<String> = others
        .iter()
        .take(OTHERS_SHOWN)
        .map(|s| {
            let state = if s.online { "online" } else { "offline" };
            format!("{} ({state})", s.name)
        })
        .collect();
    if others.len() > OTHERS_SHOWN {
        names.push(format!("{} more", others.len() - OTHERS_SHOWN));
    }
    (!names.is_empty()).then(|| names.join(", "))
}

pub fn describe(s: &Status) -> String {
    let state = match s.state {
        EngineState::Running => "running",
        EngineState::Finishing => "finishing",
    };
    let url = s
        .dashboard_url
        .as_ref()
        .map_or_else(String::new, |u| format!(" · {u}"));
    let mut lines = vec![
        format!("switchboard {} {state} (pid {}){url}", s.version, s.pid),
        format!(
            "{} need you · {} working · {} idle",
            s.counts.needs_you, s.counts.working, s.counts.idle
        ),
    ];
    lines.extend(s.problems.iter().map(|p| format!("! {p}")));
    for x in &s.sessions {
        let host = x
            .host
            .as_ref()
            .map_or_else(String::new, |h| format!(" on {h}"));
        let question = x
            .question
            .as_ref()
            .map_or_else(String::new, |q| format!(" — {q}"));
        lines.push(format!(
            "  {}  {}  {}{host}  {}{question}",
            x.name, x.state, x.agent, x.title
        ));
    }
    for m in &s.machines {
        lines.push(match &m.reason {
            None => format!("machine {}: answering", m.name),
            Some(reason) => format!("machine {}: not answering ({reason})", m.name),
        });
    }
    if let Some(u) = &s.upstream {
        let connected = if u.connected {
            "connected"
        } else {
            "not connected"
        };
        lines.push(format!("controlled by {} ({connected})", u.name));
        if let Some(reason) = &u.reason {
            lines.push(format!("  {reason}"));
        }
        if let Some(above) = higher(u.above.as_deref()) {
            lines.push(format!("  above it: {above}"));
        }
        if let Some(others) = beside(u.others.as_deref()) {
            lines.push(format!("  its other machines: {others}"));
        }
    }
    if let Some(r) = &s.request {
        lines.push(format!(
            "{} asks to control this machine: switchboard control allow, or control deny",
            r.name
        ));
        lines.push(format!("  {}", consent(r)));
    }
    lines
        .iter()
        .map(|l| printable(l))
        .collect::<Vec<_>>()
        .join("\n")
}
