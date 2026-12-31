//! Tells a person, away from the screen, that a session is done, waits or failed.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::join_all;
use http::header::CONTENT_TYPE;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::{sleep, timeout};

use crate::api::AttentionKind;
use crate::config::Notify;
use crate::fetch::{Fetch, FetchError, Request};

const RETRY_AFTER: Duration = Duration::from_secs(1);
const COMMAND_LIMIT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    pub session: String,
    pub kind: AttentionKind,
    pub text: String,
}

impl AttentionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Waiting => "waiting",
            Self::Failed => "failed",
        }
    }
}

/// Failures are logged; nobody waits for a notification.
#[async_trait]
pub trait Notifier: Send + Sync {
    async fn notify(&self, notification: Notification);
}

pub struct NoNotifier;

#[async_trait]
impl Notifier for NoNotifier {
    async fn notify(&self, _: Notification) {}
}

enum Channel {
    Telegram { token_env: String, chat: String },
    Ntfy { url: String },
    Command { command: Vec<String> },
}

struct Channels {
    channels: Vec<Channel>,
    fetch: Arc<dyn Fetch>,
    /// Added to the engine's own environment; tests put the Telegram token here.
    env: BTreeMap<String, String>,
}

pub fn create_notifier(config: &Notify, fetch: Arc<dyn Fetch>) -> Arc<dyn Notifier> {
    with_env(config, fetch, BTreeMap::new())
}

fn with_env(
    config: &Notify,
    fetch: Arc<dyn Fetch>,
    env: BTreeMap<String, String>,
) -> Arc<dyn Notifier> {
    let mut channels = Vec::new();
    if let Some(telegram) = &config.telegram {
        channels.push(Channel::Telegram {
            token_env: telegram.token_env.clone(),
            chat: telegram.chat.clone(),
        });
    }
    if let Some(url) = &config.ntfy_url {
        channels.push(Channel::Ntfy { url: url.clone() });
    }
    if let Some(command) = &config.command {
        channels.push(Channel::Command {
            command: command.clone(),
        });
    }
    if channels.is_empty() {
        return Arc::new(NoNotifier);
    }
    Arc::new(Channels {
        channels,
        fetch,
        env,
    })
}

#[async_trait]
impl Notifier for Channels {
    async fn notify(&self, n: Notification) {
        let message = format!("{} {}: {}", n.session, n.kind.as_str(), n.text);
        join_all(self.channels.iter().map(async |channel| {
            if let Err(err) = self.send(channel, &n, &message).await {
                tracing::warn!("notification failed: {err}");
            }
        }))
        .await;
    }
}

impl Channels {
    async fn send(&self, channel: &Channel, n: &Notification, message: &str) -> Result<(), String> {
        match channel {
            Channel::Telegram { token_env, chat } => {
                let token = self
                    .env
                    .get(token_env)
                    .cloned()
                    .or_else(|| std::env::var(token_env).ok())
                    .filter(|token| !token.is_empty())
                    .ok_or_else(|| format!("telegram: {token_env} is not set"))?;
                let body = json!({"chat_id": chat, "text": message}).to_string();
                let url = format!("https://api.telegram.org/bot{token}/sendMessage");
                let request = Request::post(&url, body)
                    .and_then(|r| r.header(CONTENT_TYPE, "application/json"))
                    .map_err(|err| format!("telegram: {err}"))?;
                self.post("telegram", request).await
            }
            Channel::Ntfy { url } => {
                let request =
                    Request::post(url, message.to_owned()).map_err(|err| format!("ntfy: {err}"))?;
                self.post("ntfy", request).await
            }
            Channel::Command { command } => self.run(command, n, message).await,
        }
    }

    async fn post(&self, name: &str, request: Request) -> Result<(), String> {
        let mut answer = self.fetch.fetch(request.clone()).await;
        if matches!(answer, Err(FetchError::Network { .. })) {
            sleep(RETRY_AFTER).await;
            answer = self.fetch.fetch(request).await;
        }
        let status = answer.map_err(|err| format!("{name}: {err}"))?.status;
        if !status.is_success() {
            return Err(format!("{name}: HTTP {}", status.as_u16()));
        }
        Ok(())
    }

    async fn run(&self, command: &[String], n: &Notification, message: &str) -> Result<(), String> {
        let [program, args @ ..] = command else {
            return Err("the notify command is empty".into());
        };
        let failed = |err: std::io::Error| format!("{program}: {err}");
        let mut child = Command::new(program)
            .args(args)
            .envs(&self.env)
            .env("SWITCHBOARD_SESSION", &n.session)
            .env("SWITCHBOARD_KIND", n.kind.as_str())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(failed)?;
        let stdin = child.stdin.take();
        let work = async {
            if let Some(mut stdin) = stdin {
                // It may not care for the message and have closed its end.
                let _ = stdin.write_all(message.as_bytes()).await;
            }
            child.wait().await
        };
        match timeout(COMMAND_LIMIT, work).await {
            Ok(ended) => ended.map(drop).map_err(failed),
            Err(_) => Err(format!("{program} did not finish and was ended")),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::config::Telegram;
    use crate::fetch::fake::{FakeFetch, answer};

    fn config() -> Notify {
        Notify {
            telegram: None,
            ntfy_url: None,
            command: None,
            nag_after: Duration::from_secs(600),
        }
    }

    fn telegram() -> Option<Telegram> {
        Some(Telegram {
            token_env: "SWITCHBOARD_TEST_TOKEN".into(),
            chat: "42".into(),
        })
    }

    fn token() -> BTreeMap<String, String> {
        [("SWITCHBOARD_TEST_TOKEN".to_owned(), "abc".to_owned())].into()
    }

    fn done() -> Notification {
        Notification {
            session: "otter".into(),
            kind: AttentionKind::Done,
            text: "all good".into(),
        }
    }

    fn down() -> FetchError {
        FetchError::Network {
            host: "x".into(),
            reason: "down".into(),
        }
    }

    #[tokio::test]
    async fn posts_to_telegram_with_the_token_from_the_environment() {
        let fetch = Arc::new(FakeFetch::new(|_| Ok(answer(200, "{}"))));
        let config = Notify {
            telegram: telegram(),
            ..config()
        };
        with_env(&config, fetch.clone(), token())
            .notify(done())
            .await;
        let [request] = &fetch.requests()[..] else {
            panic!("one request")
        };
        assert_eq!(
            request.url.as_str(),
            "https://api.telegram.org/botabc/sendMessage"
        );
        assert_eq!(request.headers[CONTENT_TYPE], "application/json");
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(
            body,
            json!({"chat_id": "42", "text": "otter done: all good"})
        );
    }

    #[tokio::test]
    async fn says_nothing_to_telegram_without_a_token() {
        let fetch = Arc::new(FakeFetch::new(|_| Ok(answer(200, "{}"))));
        let config = Notify {
            telegram: telegram(),
            ..config()
        };
        create_notifier(&config, fetch.clone()).notify(done()).await;
        assert!(fetch.requests().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn tries_a_broken_network_twice_and_the_other_channels_anyway() {
        let fetch = Arc::new(FakeFetch::new(|r| match r.url.host_str() {
            Some("ntfy.example") => Ok(answer(200, "")),
            _ => Err(down()),
        }));
        let config = Notify {
            telegram: telegram(),
            ntfy_url: Some("https://ntfy.example/topic".into()),
            ..config()
        };
        with_env(&config, fetch.clone(), token())
            .notify(done())
            .await;
        let requests = fetch.requests();
        assert_eq!(requests.len(), 3);
        let ntfy = requests
            .iter()
            .find(|r| r.url.as_str() == "https://ntfy.example/topic")
            .unwrap();
        assert_eq!(&ntfy.body[..], b"otter done: all good");
    }

    #[tokio::test]
    async fn runs_the_command_with_the_message_on_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let script = r#"{ cat; echo "|$SWITCHBOARD_SESSION|$SWITCHBOARD_KIND|$1"; } > "$0""#;
        let config = Notify {
            command: Some(vec![
                "sh".into(),
                "-c".into(),
                script.into(),
                out.display().to_string(),
                "arg".into(),
            ]),
            ..config()
        };
        let fetch = Arc::new(FakeFetch::new(|_| Err(down())));
        create_notifier(&config, fetch).notify(done()).await;
        assert_eq!(
            std::fs::read_to_string(out).unwrap(),
            "otter done: all good|otter|done|arg\n"
        );
    }
}
