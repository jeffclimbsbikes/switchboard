//! Holds what the client sends to the protocol's own types. They forgive a lot (a wrongly typed field
//! becomes its default, unknown ones are dropped), so whatever was sent must also survive being read and
//! written again.

use agent_client_protocol_schema::v1::{
    CancelNotification, CreateElicitationResponse, ElicitationAction, Error, InitializeRequest,
    LoadSessionRequest, NewSessionRequest, PromptRequest, RequestPermissionResponse,
    ResumeSessionRequest, SetSessionConfigOptionRequest,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

pub const PERMISSION: &str = "session/request_permission";
pub const ELICITATION: &str = "elicitation/create";

/// The first thing in `sent` that is not in `read` as it was. `_meta` is anyone's to fill.
fn lost(sent: &Value, read: &Value, at: &str) -> Option<String> {
    match (sent, read) {
        (Value::Object(sent), Value::Object(read)) => sent
            .iter()
            .filter(|(key, _)| *key != "_meta")
            .find_map(|(key, value)| match read.get(key) {
                Some(kept) => lost(value, kept, &format!("{at}.{key}")),
                // Optional in `session/resume`, where the crate does not write an empty one back.
                None if key == "mcpServers" && *value == Value::Array(Vec::new()) => None,
                None => Some(format!("{at}.{key}")),
            }),
        (Value::Array(sent), Value::Array(read)) if sent.len() == read.len() => sent
            .iter()
            .zip(read)
            .enumerate()
            .find_map(|(i, (s, r))| lost(s, r, &format!("{at}[{i}]"))),
        _ => (sent != read).then(|| at.to_owned()),
    }
}

fn fits<T: DeserializeOwned + Serialize>(sent: &Value) -> Result<T, String> {
    let read: T = serde_json::from_value(sent.clone()).map_err(|err| err.to_string())?;
    let written = serde_json::to_value(&read).map_err(|err| err.to_string())?;
    match lost(sent, &written, "") {
        Some(field) => Err(format!("unknown or wrongly typed field {field}")),
        None => Ok(read),
    }
}

fn only(message: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    if message.get("jsonrpc").is_none_or(|v| v != "2.0") {
        return Err("jsonrpc is not \"2.0\"".to_owned());
    }
    match message.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(key) => Err(format!("unexpected member {key}")),
        None => Ok(()),
    }
}

/// A request or a notification.
pub fn call(message: &Map<String, Value>, method: &str) -> Result<(), String> {
    only(message, &["jsonrpc", "id", "method", "params"])?;
    let params = message.get("params").unwrap_or(&Value::Null);
    let request = match method {
        "initialize" => fits::<InitializeRequest>(params).map(|_| true),
        "session/new" => fits::<NewSessionRequest>(params).map(|_| true),
        "session/resume" => fits::<ResumeSessionRequest>(params).map(|_| true),
        "session/load" => fits::<LoadSessionRequest>(params).map(|_| true),
        "session/set_config_option" => fits::<SetSessionConfigOptionRequest>(params).map(|_| true),
        "session/prompt" => fits::<PromptRequest>(params).map(|_| true),
        "session/cancel" => fits::<CancelNotification>(params).map(|_| false),
        _ => Err("unknown method".to_owned()),
    }?;
    match (request, message.get("id")) {
        (true, Some(Value::Number(_) | Value::String(_))) | (false, None) => Ok(()),
        (true, _) => Err("a request without an id".to_owned()),
        (false, _) => Err("a notification with an id".to_owned()),
    }
}

/// The reply to a request of ours.
pub fn response(message: &Map<String, Value>, method: &str) -> Result<(), String> {
    only(message, &["jsonrpc", "id", "result", "error"])?;
    match (message.get("result"), message.get("error")) {
        (Some(result), None) if method == PERMISSION => {
            fits::<RequestPermissionResponse>(result).map(|_| ())
        }
        (Some(result), None) => match fits::<CreateElicitationResponse>(result)?.action {
            ElicitationAction::Accept(_)
            | ElicitationAction::Decline
            | ElicitationAction::Cancel => Ok(()),
            _ => Err("unknown action".to_owned()),
        },
        (None, Some(error)) => fits::<Error>(error).map(|_| ()),
        _ => Err("not exactly one of result and error".to_owned()),
    }
}
