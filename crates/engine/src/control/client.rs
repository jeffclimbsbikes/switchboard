//! How the commands talk to the running engine.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, anyhow};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use tokio::net::UnixStream;

const BODY_CAP: usize = 16 * 1024 * 1024;

pub struct Reply {
    pub status: u16,
    pub body: Bytes,
}

impl Reply {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The body as `T`, or the engine's own sentence about what went wrong.
    pub fn read<T: DeserializeOwned>(&self) -> anyhow::Result<T> {
        self.check()?;
        serde_json::from_slice(&self.body).context("the engine answered something unexpected")
    }

    /// Which error it is, when it is one.
    pub fn code(&self) -> Option<String> {
        let body: serde_json::Value = serde_json::from_slice(&self.body).ok()?;
        let failed = !(200..300).contains(&self.status);
        failed.then(|| Some(body.get("error")?.as_str()?.to_owned()))?
    }

    pub fn check(&self) -> anyhow::Result<()> {
        if (200..300).contains(&self.status) {
            return Ok(());
        }
        let message = serde_json::from_slice::<serde_json::Value>(&self.body)
            .ok()
            .and_then(|v| Some(v.get("message")?.as_str()?.to_owned()))
            .unwrap_or_else(|| format!("the engine answered {}: {}", self.status, self.text()));
        Err(anyhow!(message))
    }
}

/// `None` when no engine is listening on `socket`.
pub async fn request(
    socket: &Path,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
    limit: Duration,
) -> anyhow::Result<Option<Reply>> {
    let exchange = async {
        let stream = match UnixStream::connect(socket).await {
            Ok(stream) => stream,
            Err(e) if not_running(&e) => return Ok(None),
            Err(e) => {
                return Err(e).with_context(|| format!("cannot reach {}", socket.display()));
            }
        };
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        let connection = tokio::spawn(connection);
        let request = http::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "switchboard")
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(
                body.map(|b| b.to_string()).unwrap_or_default(),
            )))?;
        let response = sender.send_request(request).await?;
        let status = response.status().as_u16();
        let body = Limited::new(response.into_body(), BODY_CAP)
            .collect()
            .await
            .map_err(|e| anyhow!("reading the engine's answer: {e}"))?
            .to_bytes();
        connection.abort();
        Ok(Some(Reply { status, body }))
    };
    tokio::time::timeout(limit, exchange)
        .await
        .map_err(|_| anyhow!("the engine did not answer"))?
}

fn not_running(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    matches!(error.kind(), NotFound | ConnectionRefused)
        || error.raw_os_error() == Some(rustix::io::Errno::NOTSOCK.raw_os_error())
}
