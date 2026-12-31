//! A real MCP client, and a bare one that shows exactly what is on the wire.

use std::time::Duration;

use rmcp::ServiceExt as _;
use rmcp::model::CallToolRequestParams;
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};

const PATIENCE: Duration = Duration::from_secs(30);

pub struct Mcp(RunningService<RoleClient, ()>);

#[derive(Debug, Clone)]
pub struct Answer {
    pub is_error: bool,
    /// `structuredContent`.
    pub data: Value,
    pub text: String,
}

impl Mcp {
    pub async fn connect(url: &str, token: Option<&str>) -> Self {
        let mut config = StreamableHttpClientTransportConfig::with_uri(format!("{url}/mcp"));
        if let Some(token) = token {
            config = config.auth_header(token);
        }
        let transport = StreamableHttpClientTransport::from_config(config);
        let client = tokio::time::timeout(PATIENCE, ().serve(transport))
            .await
            .expect("the MCP server answers")
            .expect("an MCP connection");
        Self(client)
    }

    pub async fn try_call(&self, tool: &str, args: Value) -> anyhow::Result<Answer> {
        let mut params = CallToolRequestParams::new(tool.to_owned());
        if let Value::Object(args) = args {
            params = params.with_arguments(args);
        }
        let result = tokio::time::timeout(PATIENCE, self.0.call_tool(params)).await??;
        let result = serde_json::to_value(result)?;
        Ok(Answer {
            is_error: result["isError"] == true,
            data: result["structuredContent"].clone(),
            text: result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        })
    }

    pub async fn call(&self, tool: &str, args: Value) -> Answer {
        self.try_call(tool, args)
            .await
            .unwrap_or_else(|error| panic!("{tool}: {error}"))
    }

    pub async fn tools(&self) -> Value {
        let tools = tokio::time::timeout(PATIENCE, self.0.list_all_tools())
            .await
            .expect("an answer")
            .expect("tools");
        serde_json::to_value(tools).expect("tools as JSON")
    }
}

/// JSON-RPC over HTTP by hand, so that no client library tidies what the server said.
pub struct Wire {
    http: reqwest::Client,
    url: String,
    session: Option<String>,
    next: u64,
}

impl Wire {
    /// Returns the client and what `initialize` answered.
    pub async fn connect(url: &str) -> (Self, Value) {
        let mut wire = Self {
            http: reqwest::Client::new(),
            url: format!("{url}/mcp"),
            session: None,
            next: 0,
        };
        let initialized = wire
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": { "name": "blackbox", "version": "0.0.0" },
                }),
            )
            .await;
        wire.post(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .await;
        (wire, initialized)
    }

    async fn post(&mut self, message: Value) -> String {
        let mut request = self
            .http
            .post(&self.url)
            .timeout(PATIENCE)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-11-25")
            .json(&message);
        if let Some(session) = &self.session {
            request = request.header("mcp-session-id", session);
        }
        let response = request.send().await.expect("an answer");
        assert!(response.status().is_success(), "{}", response.status());
        if let Some(session) = response.headers().get("mcp-session-id") {
            self.session = session.to_str().ok().map(str::to_owned);
        }
        response.text().await.expect("a body")
    }

    /// The `result` of a request.
    pub async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        let body = self
            .post(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await;
        let mut messages = std::iter::once(body.as_str())
            .chain(body.lines().filter_map(|line| line.strip_prefix("data:")))
            .filter_map(|text| serde_json::from_str::<Value>(text.trim()).ok());
        let mut answer = messages
            .find(|m| m["id"] == id)
            .unwrap_or_else(|| panic!("{method}: no answer in {body}"));
        assert!(answer["error"].is_null(), "{method}: {answer}");
        answer["result"].take()
    }
}
