use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::watch;
use tokio::task::{JoinHandle, LocalSet};

use super::*;
use crate::control::client::request;
use crate::testing::{StubCore, StubLinks, script};

/// Drains once `finish` is called.
struct StubEngine {
    core: Arc<StubCore>,
    finish: watch::Sender<bool>,
    quiet: AtomicBool,
    calls: Mutex<Vec<&'static str>>,
}

impl StubEngine {
    fn called(&self, what: &'static str) {
        self.calls.lock().unwrap().push(what);
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Engine for StubEngine {
    async fn open(&self) -> anyhow::Result<()> {
        self.called("open");
        Ok(())
    }
    fn drain(&self) -> Pin<Box<dyn Future<Output = Vec<String>> + Send + '_>> {
        self.called("drain");
        *self.core.draining.lock().unwrap() = true;
        let mut finish = self.finish.subscribe();
        Box::pin(async move {
            let _ = finish.wait_for(|f| *f).await;
            vec!["heron".into()]
        })
    }
    fn quiet(&self) -> bool {
        self.quiet.load(Ordering::SeqCst)
    }
    async fn close(&self) {
        self.called("close");
    }
    async fn stdio(&self) -> anyhow::Result<()> {
        Ok(())
    }
}

struct Served {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    engine: Arc<StubEngine>,
    signal: mpsc::UnboundedSender<()>,
    exit: JoinHandle<anyhow::Result<u8>>,
}

impl Served {
    async fn ask(&self, method: &str, path: &str) -> Option<Value> {
        let reply = request(&self.socket, method, path, None, Duration::from_secs(10))
            .await
            .ok()??;
        serde_json::from_slice(&reply.body).ok()
    }

    async fn until_state(&self, state: &str) {
        let wait = async {
            loop {
                if let Some(status) = self.ask("GET", "/v1/status").await
                    && status["state"] == state
                {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .expect(state);
    }

    async fn exit(self) -> (u8, Vec<&'static str>, bool) {
        let code = tokio::time::timeout(Duration::from_secs(10), self.exit)
            .await
            .expect("an exit")
            .unwrap()
            .unwrap();
        (code, self.engine.calls(), self.socket.exists())
    }
}

async fn serve() -> Served {
    serve_program(None).await
}

async fn serve_program(program: Option<(Program, Duration)>) -> Served {
    let dir = tempfile::Builder::new()
        .prefix("sb")
        .tempdir_in("/tmp")
        .unwrap();
    let text = format!(
        "state_dir = \"{}\"\n[agents.claude]\ndriver = \"fake\"\n[workspaces]\napp = \"/tmp\"\n",
        dir.path().display()
    );
    let config = Arc::new(crate::config::parse::parse(&text).unwrap());
    let socket = config.control_socket();
    let core = Arc::new(StubCore::default());
    let engine = Arc::new(StubEngine {
        core: core.clone(),
        finish: watch::Sender::new(false),
        quiet: AtomicBool::new(false),
        calls: Mutex::default(),
    });
    let parts = Parts {
        core,
        links: Arc::new(StubLinks::default()),
        engine: engine.clone(),
    };
    let (signal, receive) = mpsc::unbounded_channel();
    let exit = tokio::task::spawn_local(async move {
        supervise(
            config,
            Path::new("/c.toml"),
            true,
            program,
            None,
            parts,
            || Ok(receive),
        )
        .await
    });
    let served = Served {
        _dir: dir,
        socket,
        engine,
        signal,
        exit,
    };
    served.until_state("running").await;
    served
}

async fn local(test: impl Future<Output = ()>) {
    LocalSet::new().run_until(test).await;
}

#[tokio::test]
async fn a_signal_drains_and_exits_0() {
    local(async {
        let served = serve().await;
        assert_eq!(
            served.ask("GET", "/v1/status").await.unwrap()["service"],
            true
        );
        served.engine.finish.send_replace(true);
        served.signal.send(()).unwrap();
        let (code, calls, socket) = served.exit().await;
        assert_eq!((code, socket), (0, false));
        assert_eq!(calls, ["open", "drain", "close"]);
    })
    .await;
}

#[tokio::test]
async fn restart_drains_once_and_a_signal_during_it_joins_it() {
    local(async {
        let served = serve().await;
        for _ in 0..2 {
            let answer = served.ask("POST", "/v1/restart").await.unwrap();
            assert_eq!(answer["state"], "finishing");
        }
        served.until_state("finishing").await;
        served.signal.send(()).unwrap();
        served.until_state("finishing").await;
        assert!(!served.exit.is_finished());
        served.engine.finish.send_replace(true);
        let (code, calls, _) = served.exit().await;
        assert_eq!(code, 0);
        assert_eq!(calls, ["open", "drain", "close"]);
    })
    .await;
}

#[tokio::test]
async fn a_replaced_program_drains_like_a_restart_once_nothing_runs() {
    local(async {
        let dir = tempfile::tempdir().unwrap();
        let runs = "echo \"$1\" >> \"$0.asked\"; echo 0.1.0";
        let path = script(dir.path(), "program", runs);
        let program = Program::at(path.clone(), Path::new("/c.toml")).unwrap();
        let served = serve_program(Some((program, Duration::from_millis(10)))).await;
        std::fs::rename(script(dir.path(), "new", runs), path).unwrap();
        while !dir.path().join("program.asked").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        served.until_state("running").await;
        assert_eq!(served.engine.calls(), ["open"]);

        served.engine.quiet.store(true, Ordering::SeqCst);
        served.until_state("finishing").await;
        // Someone else asking for the same meanwhile changes nothing.
        served.ask("POST", "/v1/restart").await.unwrap();
        served.signal.send(()).unwrap();
        served.until_state("finishing").await;
        served.engine.finish.send_replace(true);
        let (code, calls, _) = served.exit().await;
        assert_eq!(code, 0);
        assert_eq!(calls, ["open", "drain", "close"]);
    })
    .await;
}

#[tokio::test]
async fn a_second_signal_exits_at_once() {
    local(async {
        let served = serve().await;
        served.signal.send(()).unwrap();
        served.until_state("finishing").await;
        served.signal.send(()).unwrap();
        let (code, calls, socket) = served.exit().await;
        assert_eq!((code, socket), (1, false));
        assert_eq!(calls, ["open", "drain"]);
    })
    .await;
}

#[test]
fn one_engine_at_a_time_holds_a_state_directory() {
    let dir = tempfile::tempdir().unwrap();
    let first = claim_state(dir.path()).unwrap();
    let error = claim_state(dir.path()).err().unwrap();
    assert!(matches!(error, ClaimError::Taken(_)));
    assert!(error.to_string().contains("already running"));
    drop(first);
    claim_state(dir.path()).unwrap();
}
