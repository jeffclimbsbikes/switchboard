//! Events as short lines a person can be told.

use std::borrow::Cow;

use super::store::EventData;
use crate::drivers::{DriverEvent, ToolStatus};
use crate::types::{PendingRequest, StopReason};

const TEXT_LIMIT: usize = 200;
const LINES: usize = 12;

/// At most `max` characters, the last one `…` when something was cut.
pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{kept}…")
}

pub fn one_line(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max {
        return line;
    }
    let kept: String = line.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", kept.trim_end())
}

pub fn describe_request(request: &PendingRequest) -> String {
    match request {
        PendingRequest::Approval { tool, summary, .. } => {
            format!("wants approval: {tool} — {}", one_line(summary, 120))
        }
        PendingRequest::Question { questions, .. } => {
            let question = questions
                .first()
                .map_or("a question", |q| q.question.as_str());
            format!("asked: {}", one_line(question, 160))
        }
    }
}

#[derive(PartialEq)]
enum Key<'a> {
    Tool(&'a str),
    Plan,
    Text,
}

struct Line<'a> {
    /// A later event with the same key replaces this line.
    key: Option<Key<'a>>,
    text: Cow<'a, str>,
}

pub fn condense<'a>(events: impl IntoIterator<Item = &'a EventData>) -> Vec<String> {
    let mut lines: Vec<Line<'a>> = Vec::new();
    for event in events {
        let (replaces, key, text): (Option<Key>, Option<Key>, Cow<str>) = match event {
            EventData::Note { text } => (None, None, text.into()),
            EventData::Driver(event) => match event {
                DriverEvent::Tool { id, title, status } => match status {
                    ToolStatus::Pending => continue,
                    ToolStatus::Running => (
                        Some(Key::Tool(id)),
                        Some(Key::Tool(id)),
                        format!("running: {title}").into(),
                    ),
                    ToolStatus::Done => {
                        (Some(Key::Tool(id)), None, format!("done: {title}").into())
                    }
                    ToolStatus::Failed => {
                        (Some(Key::Tool(id)), None, format!("failed: {title}").into())
                    }
                },
                DriverEvent::Plan { entries } => {
                    let done = entries.iter().filter(|e| e.status == "completed").count();
                    let text = format!("plan: {done} of {} done", entries.len());
                    (Some(Key::Plan), Some(Key::Plan), text.into())
                }
                DriverEvent::Request { request } => (None, None, describe_request(request).into()),
                DriverEvent::Text { text } => (
                    Some(Key::Text),
                    Some(Key::Text),
                    one_line(text, TEXT_LIMIT).into(),
                ),
                DriverEvent::TurnEnd { stop_reason, .. } => match stop_reason {
                    StopReason::Cancelled => (None, None, "stopped".into()),
                    StopReason::Refusal => (None, None, "the agent refused".into()),
                    StopReason::MaxTokens => (None, None, "ran out of room".into()),
                    StopReason::EndTurn | StopReason::Error => continue,
                },
                DriverEvent::Error { message, .. } => (
                    None,
                    None,
                    format!("error: {}", one_line(message, 160)).into(),
                ),
                DriverEvent::Process { .. }
                | DriverEvent::Session { .. }
                | DriverEvent::Subagent { .. }
                | DriverEvent::RateLimit { .. } => continue,
            },
            EventData::Prompt { .. } | EventData::Answer { .. } | EventData::Unknown => continue,
        };
        if replaces.is_some() {
            lines.retain(|line| line.key != replaces);
        }
        if !text.is_empty() {
            lines.push(Line { key, text });
        }
    }
    let skipped = lines.len().saturating_sub(LINES);
    lines
        .into_iter()
        .skip(skipped)
        .map(|line| line.text.into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn lines(events: serde_json::Value) -> Vec<String> {
        let events: Vec<EventData> = events
            .as_array()
            .unwrap()
            .iter()
            .map(EventData::read)
            .collect();
        condense(&events)
    }

    #[test]
    fn one_line_per_tool_with_its_latest_state() {
        assert_eq!(
            lines(json!([
                {"type": "tool", "id": "1", "title": "npm test", "status": "running"},
                {"type": "tool", "id": "2", "title": "read file", "status": "running"},
                {"type": "tool", "id": "1", "title": "npm test", "status": "done"},
                {"type": "tool", "id": "3", "title": "lint", "status": "failed"},
            ])),
            ["running: read file", "done: npm test", "failed: lint"]
        );
    }

    #[test]
    fn plans_requests_stops_and_errors() {
        let question = json!({"question": "which db?", "options": [], "multiSelect": false});
        assert_eq!(
            lines(json!([
                {"type": "plan", "entries": [{"content": "a", "status": "pending"}]},
                {"type": "plan", "entries": [
                    {"content": "a", "status": "completed"},
                    {"content": "b", "status": "in_progress"},
                ]},
                {"type": "request", "request": {"id": "r", "kind": "question", "questions": [question]}},
                {"type": "request", "request": {
                    "id": "s", "kind": "approval", "tool": "Bash", "summary": "rm -rf\n build", "options": [],
                }},
                {"type": "turn_end", "stopReason": "cancelled"},
                {"type": "error", "message": "boom", "fatal": false},
            ])),
            [
                "plan: 1 of 2 done",
                "asked: which db?",
                "wants approval: Bash — rm -rf build",
                "stopped",
                "error: boom",
            ]
        );
    }

    #[test]
    fn keeps_the_latest_text_cut_to_size() {
        let long = "é".repeat(500);
        let lines =
            lines(json!([{"type": "text", "text": "first"}, {"type": "text", "text": long}]));
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].chars().count(), 200);
        assert!(lines[0].ends_with('…'));
    }

    #[test]
    fn skips_what_nobody_needs_to_hear_and_keeps_the_newest() {
        let mut events = vec![
            json!({"type": "session", "agentSessionId": "s"}),
            json!({"type": "prompt", "text": "hi"}),
            json!({"type": "from_the_future", "text": "?"}),
        ];
        events.extend((0..30).map(|n| json!({"type": "note", "text": format!("n{n}")})));
        let lines = lines(events.into());
        assert_eq!(lines.len(), 12);
        assert_eq!(lines[11], "n29");
    }
}
