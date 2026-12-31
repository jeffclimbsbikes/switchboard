//! The control socket.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::until;

fn client(socket: &Path) -> reqwest::Client {
    reqwest::Client::builder()
        .unix_socket(socket)
        .build()
        .expect("a client for the socket")
}

pub async fn try_ask(socket: &Path, method: &str, path: &str) -> anyhow::Result<(u16, Value)> {
    let response = client(socket)
        .request(method.parse()?, format!("http://localhost{path}"))
        .timeout(Duration::from_secs(15))
        .send()
        .await?;
    let status = response.status().as_u16();
    Ok((status, response.json().await?))
}

pub async fn ask(socket: &Path, method: &str, path: &str) -> (u16, Value) {
    try_ask(socket, method, path)
        .await
        .unwrap_or_else(|error| panic!("{method} {path}: {error}"))
}

pub async fn status(socket: &Path) -> Value {
    ask(socket, "GET", "/v1/status").await.1
}

/// Waits for the socket, which opens just after the listeners.
pub async fn listening(socket: &Path) {
    until("the control socket to answer", 10_000, async || {
        try_ask(socket, "GET", "/v1/status").await.ok().map(drop)
    })
    .await;
}

#[derive(Default)]
struct Seen {
    statuses: Vec<Value>,
    content_type: String,
    ended: bool,
}

/// The `status` events of `/v1/events`, collected from when it is called.
pub struct Events {
    seen: Arc<Mutex<Seen>>,
    reader: tokio::task::JoinHandle<()>,
}

pub fn events(socket: &Path) -> Events {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let into = seen.clone();
    let client = client(socket);
    let reader = tokio::spawn(async move {
        let lock = || into.lock().unwrap_or_else(PoisonError::into_inner);
        if let Ok(mut response) = client.get("http://localhost/v1/events").send().await {
            lock().content_type = response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            let mut buffer = Vec::new();
            while let Ok(Some(chunk)) = response.chunk().await {
                buffer.extend_from_slice(&chunk);
                while let Some(end) = buffer.windows(2).position(|w| w == b"\n\n") {
                    let block: Vec<u8> = buffer.drain(..end + 2).collect();
                    let block = String::from_utf8_lossy(&block[..end]);
                    let status = block
                        .strip_prefix("event: status\ndata: ")
                        .and_then(|data| serde_json::from_str(data).ok());
                    lock().statuses.extend(status);
                }
            }
        }
        lock().ended = true;
    });
    Events { seen, reader }
}

impl Events {
    fn lock(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn content_type(&self) -> String {
        self.lock().content_type.clone()
    }

    pub fn ended(&self) -> bool {
        self.lock().ended
    }

    pub fn first(&self) -> Option<Value> {
        self.lock().statuses.first().cloned()
    }

    /// The first status, old or new, that matches; `skip` leaves out the earliest ones.
    pub async fn next(
        &self,
        what: &str,
        ms: u64,
        skip: usize,
        matches: impl Fn(&Value) -> bool,
    ) -> Value {
        let began = Instant::now();
        loop {
            if let Some(status) = self.lock().statuses.iter().skip(skip).find(|s| matches(s)) {
                return status.clone();
            }
            assert!(
                began.elapsed() < Duration::from_millis(ms),
                "timed out waiting for {what}: {:?}",
                self.lock().statuses.last()
            );
            crate::sleep(25).await;
        }
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        self.reader.abort();
    }
}
