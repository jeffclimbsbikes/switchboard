//! The program under test, run as its own process group.

use std::os::unix::process::ExitStatusExt as _;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rustix::process::{Pid, Signal};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;
use tokio::sync::watch;

/// Held while a process starts and while a script is written: a child forked in between would hold the
/// script open, and running it would fail with "text file busy".
pub(crate) static SPAWNING: Mutex<()> = Mutex::new(());

pub(crate) fn program() -> (PathBuf, Vec<String>) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bin = std::env::var("SWITCHBOARD_BIN").unwrap_or_default();
    let mut words = bin.split_whitespace().map(|word| {
        let local = root.join(word);
        if word.contains('/') || local.exists() {
            local.to_string_lossy().into_owned()
        } else {
            word.to_owned()
        }
    });
    if let Some(command) = words.next() {
        return (command.into(), words.collect());
    }
    // A test binary sits somewhere under target/<profile>, beside which the program is built.
    let built = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            exe.ancestors()
                .map(|dir| dir.join("switchboard"))
                .find(|path| path.is_file())
        })
        .expect("no program to test: `cargo build -p switchboard`, or set SWITCHBOARD_BIN");
    (built, Vec::new())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

pub const EXIT_OK: Exit = Exit {
    code: Some(0),
    signal: None,
};

#[derive(Debug)]
pub struct Out {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Clone)]
pub struct Proc(Arc<Inner>);

struct Inner {
    args: String,
    pid: Pid,
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    exit: watch::Receiver<Option<Exit>>,
}

fn text(of: &Mutex<Vec<u8>>) -> String {
    String::from_utf8_lossy(&of.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
}

async fn collect(mut pipe: impl AsyncRead + Unpin, into: Arc<Mutex<Vec<u8>>>) {
    let mut chunk = [0; 4096];
    while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
        into.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(&chunk[..n]);
    }
}

impl Proc {
    pub(crate) fn spawn(
        (command, first): (PathBuf, Vec<String>),
        args: &[&str],
        cwd: &std::path::Path,
        env: Vec<(String, String)>,
        input: Option<String>,
    ) -> Self {
        let mut command = Command::new(command);
        command
            .args(first)
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .envs(env)
            .process_group(0)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = {
            let _spawning = SPAWNING.lock().unwrap_or_else(PoisonError::into_inner);
            command.spawn().expect("the program starts")
        };
        let pid = child
            .id()
            .and_then(|id| Pid::from_raw(id.cast_signed()))
            .expect("a pid");
        if let (Some(mut pipe), Some(input)) = (child.stdin.take(), input) {
            tokio::spawn(async move {
                // A command that exits without reading closes the pipe first.
                let _ = pipe.write_all(input.as_bytes()).await;
            });
        }
        let stdout = Arc::new(Mutex::new(Vec::new()));
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let out = tokio::spawn(collect(
            child.stdout.take().expect("stdout"),
            stdout.clone(),
        ));
        let err = tokio::spawn(collect(
            child.stderr.take().expect("stderr"),
            stderr.clone(),
        ));
        let (done, exit) = watch::channel(None);
        tokio::spawn(async move {
            let status = child.wait().await.expect("wait");
            // Something the program started may keep a pipe open long after it.
            let _ = tokio::time::timeout(Duration::from_secs(1), async {
                let _ = out.await;
                let _ = err.await;
            })
            .await;
            done.send_replace(Some(Exit {
                code: status.code(),
                signal: status.signal(),
            }));
        });
        Self(Arc::new(Inner {
            args: args.join(" "),
            pid,
            stdout,
            stderr,
            exit,
        }))
    }

    pub fn pid(&self) -> i32 {
        self.0.pid.as_raw_nonzero().get()
    }

    pub fn stdout(&self) -> String {
        text(&self.0.stdout)
    }

    pub fn stderr(&self) -> String {
        text(&self.0.stderr)
    }

    pub fn output(&self) -> String {
        self.stdout() + &self.stderr()
    }

    pub fn result(&self) -> Option<Exit> {
        *self.0.exit.borrow()
    }

    pub fn signal(&self, signal: Signal) {
        if self.result().is_none() {
            let _ = rustix::process::kill_process(self.0.pid, signal);
        }
    }

    pub async fn exited(&self) -> Exit {
        self.exited_within(10_000).await
    }

    pub async fn exited_within(&self, ms: u64) -> Exit {
        let mut exit = self.0.exit.clone();
        let waited =
            tokio::time::timeout(Duration::from_millis(ms), exit.wait_for(Option::is_some)).await;
        match waited {
            Ok(Ok(exit)) => exit.expect("an exit"),
            _ => panic!("\"{}\" did not exit:\n{}", self.0.args, self.output()),
        }
    }

    /// Ends the program and everything left in its process group.
    pub(crate) fn destroy(&self) {
        let _ = rustix::process::kill_process_group(self.0.pid, Signal::KILL);
    }

    pub(crate) fn log(&self) -> String {
        format!(
            "--- switchboard {} → {:?}\n{}",
            self.0.args,
            self.result(),
            self.output()
        )
    }
}
