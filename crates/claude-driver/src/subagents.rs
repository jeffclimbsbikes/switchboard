//! Derives subagent start and end from the message stream.
//!
//! A top-level `Agent` (newer) or `Task` (older) tool use starts one, and its tool result ends a
//! foreground one. A background subagent gets a "launched" tool result straight away and keeps running,
//! so the `task_*` system messages decide its lifetime whenever they are present.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::event::{Event, SubagentStatus};
use crate::wire::Task;

const DESCRIPTION_CHARS: usize = 120;

#[derive(Clone, Default)]
struct Known {
    background: bool,
    tasked: bool,
    description: String,
    agent_type: Option<String>,
    model: Option<String>,
}

#[derive(Default)]
pub struct Tracker {
    known: HashMap<String, Known>,
    by_task: HashMap<String, String>,
    ended: HashSet<String>,
}

fn trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn first_line(text: &str, max: usize) -> String {
    let line = text.split('\n').next().unwrap_or_default();
    if line.chars().count() <= max {
        return line.to_owned();
    }
    let cut: String = line.chars().take(max - 3).collect();
    format!("{cut}...")
}

fn running(id: &str, entry: &Known) -> Event {
    Event::Subagent {
        id: id.to_owned(),
        status: SubagentStatus::Running,
        description: Some(entry.description.clone()),
        agent_type: entry.agent_type.clone(),
        model: entry.model.clone(),
    }
}

impl Tracker {
    pub fn tool_use(&mut self, id: &str, name: &str, input: &Value) -> Option<Event> {
        if name != "Agent" && name != "Task" {
            return None;
        }
        let field = |key: &str| trimmed(input.get(key).and_then(Value::as_str));
        let entry = Known {
            background: input.get("run_in_background") == Some(&Value::Bool(true)),
            tasked: false,
            description: field("description").unwrap_or_else(|| {
                first_line(
                    &field("prompt").unwrap_or_else(|| name.to_owned()),
                    DESCRIPTION_CHARS,
                )
            }),
            agent_type: field("subagent_type"),
            model: field("model"),
        };
        let event = running(id, &entry);
        self.known.insert(id.to_owned(), entry);
        Some(event)
    }

    pub fn tool_result(&mut self, id: &str, is_error: bool) -> Option<Event> {
        let entry = self.known.get(id)?;
        if entry.tasked || entry.background {
            return None;
        }
        let status = if is_error {
            SubagentStatus::Failed
        } else {
            SubagentStatus::Completed
        };
        self.end(id, status)
    }

    pub fn started(&mut self, task: &Task) -> Option<Event> {
        if task.hidden {
            return None;
        }
        let local_agent = match task.task_type.as_deref().filter(|t| !t.is_empty()) {
            Some(kind) => kind == "local_agent",
            None => task.subagent_type.as_deref().is_some_and(|t| !t.is_empty()),
        };
        if !local_agent {
            return None;
        }
        let id = task.tool_use_id.as_ref().unwrap_or(&task.task_id).clone();
        self.by_task.insert(task.task_id.clone(), id.clone());
        if self.ended.contains(&id) {
            return None;
        }
        let prior = self.known.get(&id);
        let entry = Known {
            background: task
                .backgrounded
                .or(prior.map(|p| p.background))
                .unwrap_or(false),
            tasked: true,
            description: trimmed(task.description.as_deref())
                .or_else(|| prior.map(|p| p.description.clone()))
                .unwrap_or_else(|| "subagent".to_owned()),
            agent_type: trimmed(task.subagent_type.as_deref())
                .or_else(|| prior.and_then(|p| p.agent_type.clone())),
            model: prior.and_then(|p| p.model.clone()),
        };
        let unchanged = prior.is_some_and(|p| {
            p.description == entry.description && p.agent_type == entry.agent_type
        });
        let event = (!unchanged).then(|| running(&id, &entry));
        self.known.insert(id, entry);
        event
    }

    pub fn progress(&mut self, task: &Task) -> Option<Event> {
        if self.by_task.contains_key(&task.task_id)
            || task.subagent_type.as_deref().is_none_or(str::is_empty)
        {
            return None;
        }
        self.started(&Task {
            task_id: task.task_id.clone(),
            tool_use_id: task.tool_use_id.clone(),
            description: task.description.clone(),
            subagent_type: task.subagent_type.clone(),
            task_type: Some("local_agent".to_owned()),
            backgrounded: None,
            hidden: false,
        })
    }

    pub fn updated(
        &mut self,
        task_id: &str,
        status: Option<&str>,
        backgrounded: bool,
    ) -> Option<Event> {
        let id = self.by_task.get(task_id)?.clone();
        if backgrounded && let Some(entry) = self.known.get_mut(&id) {
            entry.background = true;
        }
        self.end(&id, ended_status(status?)?)
    }

    pub fn notified(
        &mut self,
        task_id: &str,
        tool_use_id: Option<&str>,
        status: &str,
    ) -> Option<Event> {
        let id = self
            .by_task
            .get(task_id)
            .map(String::as_str)
            .or(tool_use_id)?
            .to_owned();
        self.end(&id, ended_status(status)?)
    }

    fn end(&mut self, id: &str, status: SubagentStatus) -> Option<Event> {
        if !self.known.contains_key(id) || !self.ended.insert(id.to_owned()) {
            return None;
        }
        Some(Event::Subagent {
            id: id.to_owned(),
            status,
            description: None,
            agent_type: None,
            model: None,
        })
    }
}

fn ended_status(status: &str) -> Option<SubagentStatus> {
    match status {
        "completed" => Some(SubagentStatus::Completed),
        "failed" => Some(SubagentStatus::Failed),
        "stopped" | "killed" => Some(SubagentStatus::Stopped),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn task(kind: Option<&str>, agent: Option<&str>) -> Task {
        Task {
            task_id: "t1".into(),
            description: Some("d".into()),
            task_type: kind.map(Into::into),
            subagent_type: agent.map(Into::into),
            ..Task::default()
        }
    }

    fn status(event: Option<Event>) -> Option<SubagentStatus> {
        match event {
            Some(Event::Subagent { status, .. }) => Some(status),
            _ => None,
        }
    }

    #[test]
    fn ignores_shell_and_ambient_tasks() {
        let mut t = Tracker::default();
        assert_eq!(t.started(&task(Some("local_bash"), None)), None);
        let hidden = Task {
            hidden: true,
            ..task(Some("local_agent"), None)
        };
        assert_eq!(t.started(&hidden), None);
        assert_eq!(t.notified("t1", None, "completed"), None);
    }

    #[test]
    fn a_task_known_only_from_task_messages_ends_once() {
        let mut t = Tracker::default();
        let started = t.started(&task(Some("local_agent"), Some("Explore")));
        assert_eq!(status(started), Some(SubagentStatus::Running));
        assert_eq!(
            status(t.updated("t1", Some("killed"), false)),
            Some(SubagentStatus::Stopped)
        );
        assert_eq!(t.notified("t1", None, "stopped"), None);
    }

    #[test]
    fn the_tool_call_alone_tracks_a_foreground_subagent() {
        let mut t = Tracker::default();
        let input = json!({"prompt": "x".repeat(200), "subagent_type": "Explore"});
        let Some(Event::Subagent { description, .. }) = t.tool_use("a", "Task", &input) else {
            panic!("no start");
        };
        assert_eq!(description.unwrap(), format!("{}...", "x".repeat(117)));
        assert_eq!(
            status(t.tool_result("a", true)),
            Some(SubagentStatus::Failed)
        );
        assert_eq!(t.tool_use("b", "Bash", &input), None);
    }

    #[test]
    fn a_background_subagent_outlives_its_tool_result() {
        let mut t = Tracker::default();
        t.tool_use("a", "Agent", &json!({"run_in_background": true}));
        assert_eq!(t.tool_result("a", false), None);
        let started = Task {
            tool_use_id: Some("a".into()),
            ..task(Some("local_agent"), None)
        };
        assert!(t.started(&started).is_some());
        assert_eq!(t.started(&started), None);
        assert_eq!(
            status(t.notified("t1", Some("a"), "completed")),
            Some(SubagentStatus::Completed)
        );
    }
}
