//! The plan windows, read with claude's `get_usage` control request. No prompt is sent, so no tokens
//! are spent.

use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use tokio::time::{Instant, timeout};

use crate::process::{Claude, Line, Step};
use crate::protocol::Start;
use crate::session::{control_request, initialize_request};
use crate::wire::{Incoming, parse};

const DRAIN: Duration = Duration::from_millis(500);
const NAMED: [&str; 4] = [
    "five_hour",
    "seven_day",
    "seven_day_opus",
    "seven_day_sonnet",
];
const REQUEST: &str = "usage";

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_type: Option<String>,
    /// False for API-key, Bedrock and Vertex sessions, where plan limits do not apply.
    pub available: bool,
    pub windows: Vec<Window>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub window: String,
    /// 0..1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utilization: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

fn window(name: String, raw: &Value) -> Option<Window> {
    raw.is_object().then(|| Window {
        window: name,
        utilization: raw
            .get("utilization")
            .and_then(Value::as_f64)
            .map(|u| u / 100.0),
        resets_at: raw
            .get("resets_at")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    })
}

pub fn parse_usage(response: &Value) -> Usage {
    let limits = response.get("rate_limits").filter(|v| v.is_object());
    let mut windows = Vec::new();
    if let Some(limits) = limits {
        windows.extend(
            NAMED
                .iter()
                .filter_map(|name| window((*name).to_owned(), limits.get(name)?)),
        );
        let scoped = limits.get("model_scoped").and_then(Value::as_array);
        windows.extend(scoped.into_iter().flatten().filter_map(|model| {
            let name = model.get("display_name").and_then(Value::as_str)?;
            window(format!("model:{name}"), model)
        }));
    }
    Usage {
        subscription_type: response
            .get("subscription_type")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        available: limits.is_some()
            && response.get("rate_limits_available") == Some(&Value::Bool(true)),
        windows,
    }
}

/// Asks a claude of its own and ends it again.
pub async fn probe(start: &Start, limit: Duration) -> Result<Usage, String> {
    let mut claude = Claude::spawn(start)?;
    claude.send(initialize_request(None));
    claude.send(control_request(
        REQUEST,
        json!({"subtype": "get_usage", "skip_behaviors": true}),
    ));
    let answer = async {
        loop {
            match claude.next().await {
                Step::Line(Line::Data(line)) => {
                    if let Some(outcome) = answer_in(&line) {
                        return Some(outcome);
                    }
                }
                Step::Exited(_) => {
                    let deadline = Instant::now() + DRAIN;
                    while let Some(Line::Data(line)) = claude.drain(deadline).await {
                        if let Some(outcome) = answer_in(&line) {
                            return Some(outcome);
                        }
                    }
                    return None;
                }
                Step::Line(Line::TooLong) | Step::StdoutClosed => return None,
            }
        }
    };
    let outcome = match timeout(limit, answer).await {
        Ok(Some(outcome)) => outcome,
        Ok(None) => Err(format!(
            "claude exited unexpectedly: {}",
            claude.stderr_tail().await
        )),
        Err(_) => Err("usage probe timed out".into()),
    };
    claude.close();
    while !matches!(claude.next().await, Step::Exited(_)) {}
    outcome
}

fn answer_in(line: &[u8]) -> Option<Result<Usage, String>> {
    match parse(line) {
        Ok(Incoming::Response {
            request_id,
            outcome,
        }) if request_id == REQUEST => Some(outcome.map(|response| parse_usage(&response))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_windows() {
        let usage = parse_usage(&json!({
            "subscription_type": "max",
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": {"utilization": 34, "resets_at": "2027-01-01T00:00:00Z"},
                "seven_day_opus": null,
                "model_scoped": [{"display_name": "Opus", "utilization": null, "resets_at": null}],
            },
        }));
        assert!(usage.available);
        assert_eq!(usage.subscription_type.as_deref(), Some("max"));
        let windows: Vec<_> = usage
            .windows
            .iter()
            .map(|w| (w.window.as_str(), w.utilization))
            .collect();
        assert_eq!(windows, [("five_hour", Some(0.34)), ("model:Opus", None)]);
    }

    #[test]
    fn an_api_key_session_has_no_limits() {
        let usage = parse_usage(&json!({"rate_limits_available": false, "rate_limits": null}));
        assert!(!usage.available && usage.windows.is_empty());
    }
}
