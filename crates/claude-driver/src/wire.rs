//! What `claude` writes on stdout, parsed once. Unknown types and fields are ignored.

use serde_json::{Map, Value};

#[derive(Debug, PartialEq)]
pub enum Incoming {
    Init {
        session_id: String,
    },
    TaskStarted(Task),
    TaskProgress(Task),
    TaskUpdated {
        task_id: String,
        status: Option<String>,
        backgrounded: bool,
    },
    TaskNotification {
        task_id: String,
        tool_use_id: Option<String>,
        status: String,
    },
    Assistant {
        subagent: bool,
        blocks: Vec<Block>,
    },
    User {
        subagent: bool,
        results: Vec<ToolResult>,
    },
    Result(TurnResult),
    RateLimit(RateLimitInfo),
    CanUseTool(PermissionRequest),
    UnknownRequest {
        request_id: String,
        subtype: String,
    },
    CancelRequest {
        request_id: String,
    },
    Response {
        request_id: String,
        outcome: Result<Value, String>,
    },
    Ignored,
}

#[derive(Debug, Default, PartialEq)]
pub struct Task {
    pub task_id: String,
    pub tool_use_id: Option<String>,
    pub description: Option<String>,
    pub task_type: Option<String>,
    pub subagent_type: Option<String>,
    pub backgrounded: Option<bool>,
    pub hidden: bool,
}

#[derive(Debug, PartialEq)]
pub enum Block {
    Text(String),
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
}

#[derive(Debug, PartialEq)]
pub struct ToolResult {
    pub tool_use_id: String,
    pub is_error: bool,
}

#[derive(Debug, Default, PartialEq)]
pub struct TurnResult {
    pub success: bool,
    pub is_error: bool,
    pub result: Option<String>,
    pub errors: Vec<String>,
    pub terminal_reason: Option<String>,
    pub total_cost_usd: Option<f64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
}

#[derive(Debug, PartialEq)]
pub struct RateLimitInfo {
    pub status: String,
    pub window: Option<String>,
    pub utilization: Option<f64>,
    pub resets_at: Option<f64>,
}

#[derive(Debug, PartialEq)]
pub struct PermissionRequest {
    pub request_id: String,
    pub tool_name: String,
    pub input: Value,
    pub tool_use_id: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub suggestions: Option<Value>,
}

type Object = Map<String, Value>;

fn take(obj: &mut Object, key: &str) -> Value {
    obj.remove(key).unwrap_or_default()
}

fn string(obj: &mut Object, key: &str) -> Option<String> {
    match take(obj, key) {
        Value::String(s) => Some(s),
        _ => None,
    }
}

fn object(value: Value) -> Object {
    match value {
        Value::Object(map) => map,
        _ => Object::new(),
    }
}

fn list(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}

fn truthy(obj: &Object, key: &str) -> bool {
    obj.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Fails only for a line that is not a JSON object.
pub fn parse(line: &[u8]) -> Result<Incoming, String> {
    let value: Value = serde_json::from_slice(line).map_err(|err| err.to_string())?;
    let Value::Object(mut obj) = value else {
        return Err("not a JSON object".into());
    };
    let kind = string(&mut obj, "type").unwrap_or_default();
    Ok(match kind.as_str() {
        "system" => system(obj),
        "assistant" | "user" => message(&kind, obj),
        "result" => result(obj),
        "rate_limit_event" => rate_limit(object(take(&mut obj, "rate_limit_info"))),
        "control_request" => control_request(obj),
        "control_cancel_request" => match string(&mut obj, "request_id") {
            Some(request_id) => Incoming::CancelRequest { request_id },
            None => Incoming::Ignored,
        },
        "control_response" => control_response(object(take(&mut obj, "response"))),
        _ => Incoming::Ignored,
    })
}

fn task(obj: &mut Object) -> Task {
    Task {
        task_id: string(obj, "task_id").unwrap_or_default(),
        tool_use_id: string(obj, "tool_use_id"),
        description: string(obj, "description"),
        task_type: string(obj, "task_type"),
        subagent_type: string(obj, "subagent_type"),
        backgrounded: obj.get("is_backgrounded").and_then(Value::as_bool),
        hidden: truthy(obj, "ambient") || truthy(obj, "skip_transcript"),
    }
}

fn system(mut obj: Object) -> Incoming {
    match string(&mut obj, "subtype").as_deref() {
        Some("init") => match string(&mut obj, "session_id") {
            Some(session_id) => Incoming::Init { session_id },
            None => Incoming::Ignored,
        },
        Some("task_started") => Incoming::TaskStarted(task(&mut obj)),
        Some("task_progress") => Incoming::TaskProgress(task(&mut obj)),
        Some("task_updated") => {
            let mut patch = object(take(&mut obj, "patch"));
            Incoming::TaskUpdated {
                task_id: string(&mut obj, "task_id").unwrap_or_default(),
                backgrounded: truthy(&patch, "is_backgrounded"),
                status: string(&mut patch, "status"),
            }
        }
        Some("task_notification") => Incoming::TaskNotification {
            task_id: string(&mut obj, "task_id").unwrap_or_default(),
            tool_use_id: string(&mut obj, "tool_use_id"),
            status: string(&mut obj, "status").unwrap_or_default(),
        },
        _ => Incoming::Ignored,
    }
}

fn message(kind: &str, mut obj: Object) -> Incoming {
    let subagent = string(&mut obj, "parent_tool_use_id").is_some_and(|id| !id.is_empty());
    let mut inner = object(take(&mut obj, "message"));
    let content = list(take(&mut inner, "content")).into_iter().map(object);
    if kind == "user" {
        let results = content
            .filter_map(|mut block| {
                if string(&mut block, "type")? != "tool_result" {
                    return None;
                }
                Some(ToolResult {
                    tool_use_id: string(&mut block, "tool_use_id")?,
                    is_error: truthy(&block, "is_error"),
                })
            })
            .collect();
        return Incoming::User { subagent, results };
    }
    let blocks = content
        .filter_map(|mut block| match string(&mut block, "type")?.as_str() {
            "text" => string(&mut block, "text").map(Block::Text),
            "tool_use" => Some(Block::ToolUse {
                id: string(&mut block, "id")?,
                name: string(&mut block, "name")?,
                input: take(&mut block, "input"),
            }),
            _ => None,
        })
        .collect();
    Incoming::Assistant { subagent, blocks }
}

fn result(mut obj: Object) -> Incoming {
    let usage = object(take(&mut obj, "usage"));
    let tokens = |key: &str| usage.get(key).and_then(Value::as_f64).map(|n| n as u64);
    Incoming::Result(TurnResult {
        success: string(&mut obj, "subtype").as_deref() == Some("success"),
        is_error: truthy(&obj, "is_error"),
        result: string(&mut obj, "result"),
        errors: list(take(&mut obj, "errors"))
            .into_iter()
            .filter_map(|e| match e {
                Value::String(s) => Some(s),
                _ => None,
            })
            .collect(),
        terminal_reason: string(&mut obj, "terminal_reason"),
        total_cost_usd: obj.get("total_cost_usd").and_then(Value::as_f64),
        input_tokens: tokens("input_tokens"),
        output_tokens: tokens("output_tokens"),
        cache_read_tokens: tokens("cache_read_input_tokens"),
        cache_write_tokens: tokens("cache_creation_input_tokens"),
    })
}

fn rate_limit(mut info: Object) -> Incoming {
    Incoming::RateLimit(RateLimitInfo {
        status: string(&mut info, "status").unwrap_or_default(),
        window: string(&mut info, "rateLimitType"),
        utilization: info.get("utilization").and_then(Value::as_f64),
        resets_at: info.get("resetsAt").and_then(Value::as_f64),
    })
}

fn control_request(mut obj: Object) -> Incoming {
    let Some(request_id) = string(&mut obj, "request_id") else {
        return Incoming::Ignored;
    };
    let mut request = object(take(&mut obj, "request"));
    let subtype = string(&mut request, "subtype").unwrap_or_default();
    let tool_name = string(&mut request, "tool_name");
    let tool_use_id = string(&mut request, "tool_use_id");
    match (subtype.as_str(), tool_name, tool_use_id) {
        ("can_use_tool", Some(tool_name), Some(tool_use_id)) => {
            Incoming::CanUseTool(PermissionRequest {
                request_id,
                tool_name,
                tool_use_id,
                input: Value::Object(object(take(&mut request, "input"))),
                title: string(&mut request, "title"),
                description: string(&mut request, "description"),
                suggestions: request.remove("permission_suggestions"),
            })
        }
        _ => Incoming::UnknownRequest {
            request_id,
            subtype,
        },
    }
}

fn control_response(mut response: Object) -> Incoming {
    let Some(request_id) = string(&mut response, "request_id") else {
        return Incoming::Ignored;
    };
    let outcome = match string(&mut response, "subtype").as_deref() {
        Some("success") => Ok(take(&mut response, "response")),
        _ => Err(string(&mut response, "error").unwrap_or_else(|| "request failed".into())),
    };
    Incoming::Response {
        request_id,
        outcome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_what_it_does_not_know() {
        for line in [
            r#"{"type":"telemetry","x":1}"#,
            r#"{"type":"system","subtype":"session_state_changed"}"#,
            r#"{"no":"type"}"#,
            r#"{"type":"control_response","response":7}"#,
            r#"{"type":"control_request","request":{}}"#,
        ] {
            assert_eq!(parse(line.as_bytes()), Ok(Incoming::Ignored), "{line}");
        }
    }

    #[test]
    fn rejects_only_what_is_not_a_json_object() {
        for line in [&b"not json"[..], b"[1]", b"{\"type\":", b"\xff\xfe"] {
            assert!(parse(line).is_err());
        }
    }

    #[test]
    fn survives_wrongly_typed_fields() {
        let line = br#"{"type":"assistant","message":{"content":"text"},"parent_tool_use_id":5}"#;
        assert_eq!(
            parse(line),
            Ok(Incoming::Assistant {
                subagent: false,
                blocks: vec![]
            })
        );
        let line = br#"{"type":"assistant","message":{"content":[1,{"type":"tool_use"},{"type":"text","text":"hi","new":true}]}}"#;
        assert_eq!(
            parse(line),
            Ok(Incoming::Assistant {
                subagent: false,
                blocks: vec![Block::Text("hi".into())]
            })
        );
    }

    #[test]
    fn a_control_request_it_cannot_serve_is_named_so_it_can_be_answered() {
        let line = br#"{"type":"control_request","request_id":"r","request":{"subtype":"mcp_message","more":1}}"#;
        assert_eq!(
            parse(line),
            Ok(Incoming::UnknownRequest {
                request_id: "r".into(),
                subtype: "mcp_message".into()
            })
        );
    }
}
