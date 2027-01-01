//! One conversation as a state machine: claude's messages and the engine's commands go in, events for
//! the engine and messages for claude come out. No I/O happens here.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::event::{
    APPROVAL_OPTIONS, Event, PendingRequest, PlanStatus, Provider, Question, QuestionOption,
    StopReason, TokenUsage, ToolStatus, log,
};
use crate::protocol::Answer;
use crate::subagents::{Tracker, first_line};
use crate::wire::{Block, Incoming, PermissionRequest, RateLimitInfo, TurnResult};

const SUMMARY_KEYS: [&str; 8] = [
    "command",
    "file_path",
    "path",
    "pattern",
    "url",
    "query",
    "description",
    "prompt",
];
const SUMMARY_CHARS: usize = 100;
const INITIALIZE: &str = "initialize";

#[derive(Debug, PartialEq)]
pub enum Output {
    Event(Event),
    Claude(Value),
}

struct Pending {
    id: String,
    question: bool,
    input: Value,
    suggestions: Option<Value>,
    tool_use_id: String,
}

#[derive(Default)]
pub struct Session {
    pending: Vec<Pending>,
    titles: HashMap<String, String>,
    subagents: Tracker,
    turn_active: bool,
    interrupting: bool,
    cost_so_far: f64,
    interrupts: u64,
    last_error: Option<String>,
}

pub fn summarize_tool(name: &str, input: &Value) -> String {
    for key in SUMMARY_KEYS {
        if let Some(value) = input.get(key).and_then(Value::as_str).map(str::trim)
            && !value.is_empty()
        {
            return format!("{name}: {}", first_line(value, SUMMARY_CHARS));
        }
    }
    name.to_owned()
}

pub fn control_request(request_id: &str, request: Value) -> Value {
    json!({"type": "control_request", "request_id": request_id, "request": request})
}

pub fn initialize_request(append_system_prompt: Option<&str>) -> Value {
    let mut request = json!({"subtype": "initialize"});
    if let Some(text) = append_system_prompt.filter(|t| !t.is_empty()) {
        request["appendSystemPrompt"] = text.into();
    }
    control_request(INITIALIZE, request)
}

fn respond_to(request_id: &str, response: Value) -> Output {
    Output::Claude(json!({
        "type": "control_response",
        "response": {"subtype": "success", "request_id": request_id, "response": response},
    }))
}

fn deny(pending: &Pending, message: &str, interrupt: bool) -> Output {
    respond_to(
        &pending.id,
        json!({
            "behavior": "deny",
            "message": message,
            "interrupt": interrupt,
            "toolUseID": pending.tool_use_id,
        }),
    )
}

fn text_of(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

fn questions(input: &Value) -> Vec<Question> {
    let items =
        |value: Option<&Value>| value.and_then(Value::as_array).cloned().unwrap_or_default();
    let string = |value: Option<&Value>| value.and_then(Value::as_str).map(str::to_owned);
    items(input.get("questions"))
        .iter()
        .map(|q| Question {
            question: text_of(q.get("question")),
            header: string(q.get("header")),
            options: items(q.get("options"))
                .iter()
                .map(|o| QuestionOption {
                    label: text_of(o.get("label")),
                    description: string(o.get("description")),
                })
                .collect(),
            multi_select: q.get("multiSelect") == Some(&Value::Bool(true)),
        })
        .collect()
}

pub fn rate_limit_event(info: &RateLimitInfo) -> Option<Event> {
    Some(Event::RateLimit {
        provider: Provider::Claude,
        window: info.window.clone().filter(|w| !w.is_empty())?,
        status: match info.status.as_str() {
            "allowed_warning" => PlanStatus::Warning,
            "rejected" => PlanStatus::Rejected,
            _ => PlanStatus::Allowed,
        },
        // Claude Code reports a fraction; anything above 1 can only be a percentage.
        utilization: info
            .utilization
            .map(|u| if u > 1.0 { u / 100.0 } else { u }),
        resets_at: info.resets_at.map(iso_time),
    })
}

/// Epoch seconds (milliseconds tolerated) as `2027-01-07T11:00:00.000Z`.
pub fn iso_time(epoch: f64) -> String {
    let millis = if epoch < 1e12 { epoch * 1000.0 } else { epoch } as i64;
    let (seconds, ms) = (millis.div_euclid(1000), millis.rem_euclid(1000));
    let (days, time) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{ms:03}Z",
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

impl Session {
    /// `prior_cost_usd` is what a resumed conversation has already cost.
    pub fn new(prior_cost_usd: f64) -> Self {
        Self {
            cost_so_far: prior_cost_usd,
            ..Self::default()
        }
    }

    /// The last error claude reported as a turn's result, which explains an exit that follows it.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn prompt(&mut self, text: &str) -> Vec<Output> {
        self.turn_active = true;
        vec![Output::Claude(json!({
            "type": "user",
            "message": {"role": "user", "content": text},
            "parent_tool_use_id": null,
        }))]
    }

    pub fn interrupt(&mut self) -> Vec<Output> {
        if !self.turn_active {
            return Vec::new();
        }
        self.interrupting = true;
        self.interrupts += 1;
        let request = control_request(
            &format!("interrupt-{}", self.interrupts),
            json!({"subtype": "interrupt"}),
        );
        let mut out = vec![Output::Claude(request)];
        out.extend(self.reject_all("interrupted"));
        out
    }

    /// Denies, and interrupts, everything claude is still asking about.
    pub fn reject_all(&mut self, message: &str) -> Vec<Output> {
        self.pending
            .drain(..)
            .map(|p| deny(&p, message, true))
            .collect()
    }

    pub fn respond(&mut self, request_id: String, answer: Answer) -> Vec<Output> {
        match self.answer(&request_id, answer) {
            Ok(response) => vec![response, Output::Event(Event::Accepted { request_id })],
            Err(message) => vec![Output::Event(Event::Refused {
                command: "respond",
                request_id: Some(request_id),
                message,
            })],
        }
    }

    fn answer(&mut self, request_id: &str, answer: Answer) -> Result<Output, String> {
        let at = self
            .pending
            .iter()
            .position(|p| p.id == request_id)
            .ok_or_else(|| format!("no pending request {request_id}"))?;
        if let Answer::Approval { option_id, .. } = &answer
            && !APPROVAL_OPTIONS.iter().any(|o| o.id == option_id)
        {
            return Err(format!("unknown option {option_id}"));
        }
        if self.pending[at].question != matches!(answer, Answer::Question { .. }) {
            return Err(format!("{request_id} asks for another kind of answer"));
        }
        let p = self.pending.remove(at);
        let response = match answer {
            Answer::Question { answers } => {
                let answers: Map<String, Value> = answers
                    .into_iter()
                    .map(|(question, choice)| (question, choice.joined().into()))
                    .collect();
                let mut input = p.input;
                input["answers"] = answers.into();
                json!({"behavior": "allow", "updatedInput": input, "toolUseID": p.tool_use_id})
            }
            Answer::Approval { option_id, message } => match option_id.as_str() {
                "reject" => json!({
                    "behavior": "deny",
                    "message": message.unwrap_or_else(|| "The user rejected this action.".into()),
                    "toolUseID": p.tool_use_id,
                }),
                chosen => {
                    let mut allow = json!({
                        "behavior": "allow",
                        "updatedInput": p.input,
                        "toolUseID": p.tool_use_id,
                    });
                    if chosen == "always"
                        && let Some(suggestions) = p.suggestions
                    {
                        allow["updatedPermissions"] = suggestions;
                    }
                    allow
                }
            },
        };
        Ok(respond_to(&p.id, response))
    }

    pub fn receive(&mut self, message: Incoming) -> Vec<Output> {
        let mut events = Vec::new();
        match message {
            Incoming::Init { session_id } => events.push(Event::Session {
                agent_session_id: session_id,
            }),
            Incoming::TaskStarted(task) => events.extend(self.subagents.started(&task)),
            Incoming::TaskProgress(task) => events.extend(self.subagents.progress(&task)),
            Incoming::TaskUpdated {
                task_id,
                status,
                backgrounded,
            } => events.extend(
                self.subagents
                    .updated(&task_id, status.as_deref(), backgrounded),
            ),
            Incoming::TaskNotification {
                task_id,
                tool_use_id,
                status,
            } => events.extend(
                self.subagents
                    .notified(&task_id, tool_use_id.as_deref(), &status),
            ),
            Incoming::Assistant {
                subagent: false,
                blocks,
            } => self.assistant(blocks, &mut events),
            Incoming::Assistant { .. } => {}
            Incoming::User { subagent, results } => {
                for r in results {
                    if !subagent {
                        events.extend(self.subagents.tool_result(&r.tool_use_id, r.is_error));
                    }
                    if let Some(title) = self.titles.remove(&r.tool_use_id) {
                        events.push(Event::Tool {
                            id: r.tool_use_id,
                            title,
                            status: if r.is_error {
                                ToolStatus::Failed
                            } else {
                                ToolStatus::Done
                            },
                        });
                    }
                }
            }
            Incoming::Result(result) => events.push(self.turn_end(result)),
            Incoming::RateLimit(info) => events.extend(rate_limit_event(&info)),
            Incoming::CanUseTool(request) => events.push(self.ask(request)),
            Incoming::UnknownRequest {
                request_id,
                subtype,
            } => {
                return vec![Output::Claude(json!({
                    "type": "control_response",
                    "response": {
                        "subtype": "error",
                        "request_id": request_id,
                        "error": format!("unsupported control request: {subtype}"),
                    },
                }))];
            }
            Incoming::CancelRequest { request_id } => self.pending.retain(|p| p.id != request_id),
            Incoming::Response {
                request_id,
                outcome,
            } => {
                if let Err(error) = outcome {
                    log(&format!("claude refused {request_id}: {error}"));
                }
            }
            Incoming::Ignored => {}
        }
        events.into_iter().map(Output::Event).collect()
    }

    fn assistant(&mut self, blocks: Vec<Block>, events: &mut Vec<Event>) {
        for block in blocks {
            match block {
                Block::Text(text) if !text.trim().is_empty() => events.push(Event::Text { text }),
                Block::Text(_) => {}
                Block::ToolUse { id, name, input } => {
                    let title = summarize_tool(&name, &input);
                    events.extend(self.subagents.tool_use(&id, &name, &input));
                    self.titles.insert(id.clone(), title.clone());
                    events.push(Event::Tool {
                        id,
                        title,
                        status: ToolStatus::Running,
                    });
                }
            }
        }
    }

    fn ask(&mut self, request: PermissionRequest) -> Event {
        let id = request.request_id;
        let question = request.tool_name == "AskUserQuestion";
        let pending_request = if question {
            PendingRequest::Question {
                id: id.clone(),
                questions: questions(&request.input),
            }
        } else {
            PendingRequest::Approval {
                id: id.clone(),
                summary: request
                    .title
                    .or(request.description)
                    .unwrap_or_else(|| summarize_tool(&request.tool_name, &request.input)),
                tool: request.tool_name,
                input: request.input.clone(),
                options: &APPROVAL_OPTIONS,
            }
        };
        self.pending.push(Pending {
            id,
            question,
            input: request.input,
            suggestions: request.suggestions,
            tool_use_id: request.tool_use_id,
        });
        Event::Request {
            request: Box::new(pending_request),
        }
    }

    fn turn_end(&mut self, r: TurnResult) -> Event {
        let cancelled =
            self.interrupting || r.terminal_reason.as_deref() == Some("aborted_streaming");
        self.turn_active = false;
        self.interrupting = false;
        self.titles.clear();
        let cost_usd = r.total_cost_usd.map(|total| self.turn_cost(total));
        let tokens = (r.input_tokens.is_some() || r.output_tokens.is_some()).then(|| TokenUsage {
            input: r.input_tokens.unwrap_or(0),
            output: r.output_tokens.unwrap_or(0),
            cache_read: r.cache_read_tokens.unwrap_or(0),
            cache_write: r.cache_write_tokens.unwrap_or(0),
        });
        let (stop_reason, result) = if r.success && !r.is_error {
            (StopReason::EndTurn, Some(r.result.unwrap_or_default()))
        } else {
            let detail = if r.success {
                r.result
            } else {
                Some(r.errors.join("; "))
            };
            let detail = detail.filter(|d| !d.is_empty());
            if cancelled {
                (StopReason::Cancelled, detail)
            } else {
                self.last_error.clone_from(&detail);
                (StopReason::Error, detail)
            }
        };
        Event::TurnEnd {
            stop_reason,
            result,
            cost_usd,
            tokens,
        }
    }

    /// `total_cost_usd` is cumulative for the conversation.
    fn turn_cost(&mut self, total: f64) -> f64 {
        let delta = if total >= self.cost_so_far {
            total - self.cost_so_far
        } else {
            total
        };
        self.cost_so_far = total;
        (delta * 1e6).round() / 1e6
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::parse;

    fn feed(session: &mut Session, line: Value) -> Vec<Output> {
        session.receive(parse(line.to_string().as_bytes()).unwrap())
    }

    fn cost_of(out: Vec<Output>) -> Option<f64> {
        match out.first() {
            Some(Output::Event(Event::TurnEnd { cost_usd, .. })) => *cost_usd,
            _ => panic!("no turn end: {out:?}"),
        }
    }

    fn result(total: f64) -> Value {
        json!({"type": "result", "subtype": "success", "result": "ok", "total_cost_usd": total})
    }

    fn can_use(id: &str) -> Value {
        json!({"type": "control_request", "request_id": id, "request": {
            "subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"},
            "tool_use_id": "t", "permission_suggestions": [{"type": "addRules"}]}})
    }

    fn allow(option: &str) -> Answer {
        Answer::Approval {
            option_id: option.into(),
            message: None,
        }
    }

    #[test]
    fn summarizes_by_the_first_telling_argument() {
        assert_eq!(
            summarize_tool("Bash", &json!({"description": "d", "command": " ls\nrm "})),
            "Bash: ls"
        );
        assert_eq!(summarize_tool("X", &json!({"command": " "})), "X");
        assert_eq!(summarize_tool("X", &Value::Null), "X");
        let long = summarize_tool("Read", &json!({"file_path": "é".repeat(101)}));
        assert_eq!(long, format!("Read: {}...", "é".repeat(97)));
    }

    #[test]
    fn each_turn_costs_the_difference() {
        let mut s = Session::new(0.0);
        assert_eq!(cost_of(feed(&mut s, result(0.25))), Some(0.25));
        assert_eq!(cost_of(feed(&mut s, result(0.6))), Some(0.35));
        assert_eq!(cost_of(feed(&mut s, result(0.1))), Some(0.1));
        let mut resumed = Session::new(1.0);
        assert_eq!(cost_of(feed(&mut resumed, result(1.25))), Some(0.25));
    }

    #[test]
    fn maps_rate_limits() {
        let info = |window: Option<&str>, utilization| RateLimitInfo {
            status: "rejected".into(),
            window: window.map(Into::into),
            utilization,
            resets_at: Some(1_799_319_600.0),
        };
        assert_eq!(
            rate_limit_event(&info(Some("seven_day"), Some(100.0))),
            Some(Event::RateLimit {
                provider: Provider::Claude,
                window: "seven_day".into(),
                status: PlanStatus::Rejected,
                utilization: Some(1.0),
                resets_at: Some("2027-01-07T11:00:00.000Z".into()),
            })
        );
        assert_eq!(rate_limit_event(&info(None, None)), None);
        assert_eq!(iso_time(0.0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_time(1_709_164_800_123.0), "2024-02-29T00:00:00.123Z");
    }

    #[test]
    fn a_withdrawn_request_cannot_be_answered() {
        let mut s = Session::new(0.0);
        feed(&mut s, can_use("a"));
        assert!(
            feed(
                &mut s,
                json!({"type": "control_cancel_request", "request_id": "a"})
            )
            .is_empty()
        );
        assert!(matches!(
            s.respond("a".into(), allow("allow"))[..],
            [Output::Event(Event::Refused { .. })]
        ));
    }

    #[test]
    fn always_allow_returns_the_suggestions_and_an_unknown_option_keeps_the_request() {
        let mut s = Session::new(0.0);
        feed(&mut s, can_use("a"));
        assert!(matches!(
            s.respond("a".into(), allow("nope"))[..],
            [Output::Event(Event::Refused { .. })]
        ));
        let out = s.respond("a".into(), allow("always"));
        let Output::Claude(sent) = &out[0] else {
            panic!("nothing sent");
        };
        assert_eq!(
            sent["response"]["response"]["updatedPermissions"],
            json!([{"type": "addRules"}])
        );
    }

    #[test]
    fn an_answer_to_a_question_approves_nothing_and_the_other_way_round() {
        let mut s = Session::new(0.0);
        feed(&mut s, can_use("approval"));
        let mut question = can_use("question");
        question["request"]["tool_name"] = "AskUserQuestion".into();
        question["request"]["input"] = json!({"questions": []});
        feed(&mut s, question);
        let answers = || Answer::Question {
            answers: Default::default(),
        };
        for (id, wrong, right) in [
            ("approval", answers(), allow("reject")),
            ("question", allow("allow"), answers()),
        ] {
            assert!(matches!(
                s.respond(id.into(), wrong)[..],
                [Output::Event(Event::Refused { .. })]
            ));
            assert!(matches!(
                s.respond(id.into(), right)[..],
                [Output::Claude(_), Output::Event(Event::Accepted { .. })]
            ));
        }
    }

    #[test]
    fn interrupting_asks_claude_first_and_then_denies() {
        let mut s = Session::new(0.0);
        assert!(s.interrupt().is_empty());
        s.prompt("go");
        feed(&mut s, can_use("a"));
        let out = s.interrupt();
        let [Output::Claude(interrupt), Output::Claude(denial)] = &out[..] else {
            panic!("{out:?}");
        };
        assert_eq!(interrupt["request"]["subtype"], "interrupt");
        assert_eq!(denial["response"]["response"]["interrupt"], true);
        let end = feed(
            &mut s,
            json!({"type": "result", "subtype": "error_during_execution"}),
        );
        assert!(matches!(
            end[..],
            [Output::Event(Event::TurnEnd {
                stop_reason: StopReason::Cancelled,
                ..
            })]
        ));
    }

    #[test]
    fn an_unknown_control_request_gets_an_error() {
        let mut s = Session::new(0.0);
        let out = feed(
            &mut s,
            json!({"type": "control_request", "request_id": "r", "request": {"subtype": "new_thing"}}),
        );
        let [Output::Claude(reply)] = &out[..] else {
            panic!("{out:?}");
        };
        assert_eq!(reply["response"]["subtype"], "error");
        assert_eq!(reply["response"]["request_id"], "r");
    }
}
