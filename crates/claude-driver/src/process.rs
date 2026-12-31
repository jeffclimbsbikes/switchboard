//! The `claude` child (or the sudo or ssh in front of it) and the threads that own its pipes.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;

use crate::event::{log, write_line};
use crate::invocation::invocation;
use crate::protocol::Start;

const TERM_AFTER: Duration = Duration::from_secs(5);
const KILL_AFTER: Duration = Duration::from_secs(3);
const STDERR_TAIL: usize = 2_000;
const STDERR_WAIT: Duration = Duration::from_millis(500);

/// A line of claude's stdout, or `None` when it ends.
pub type Line = Option<Vec<u8>>;

pub struct Claude {
    child: Child,
    stdin: Option<Sender<Value>>,
    tail: Arc<Mutex<Vec<u8>>>,
    stderr_done: Receiver<()>,
    closed_at: Option<Instant>,
    terminated: bool,
}

impl Claude {
    pub fn spawn<M: Send + 'static>(
        start: &Start,
        sink: Sender<M>,
        wrap: fn(Line) -> M,
    ) -> Result<Self, String> {
        let inv = invocation(start);
        let wrapped = start.ssh.is_some() || start.run_as.is_some();
        let mut child = Command::new(&inv.program)
            .args(&inv.args)
            .current_dir(&inv.cwd)
            .env_clear()
            .envs(&start.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| format!("cannot start {} in {}: {err}", inv.program, inv.cwd))?;

        let (stdin, lines) = mpsc::channel::<Value>();
        if let Some(mut pipe) = child.stdin.take() {
            thread::spawn(move || {
                for message in lines {
                    if write_line(&mut pipe, &message).is_err() {
                        break;
                    }
                }
            });
        }

        if let Some(pipe) = child.stdout.take() {
            thread::spawn(move || {
                let mut reader = BufReader::new(pipe);
                loop {
                    let mut line = Vec::new();
                    match reader.read_until(b'\n', &mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if sink.send(wrap(Some(line))).is_err() {
                                return;
                            }
                        }
                    }
                }
                let _ = sink.send(wrap(None));
            });
        }

        let tail = Arc::new(Mutex::new(Vec::new()));
        let (done, stderr_done) = mpsc::channel();
        if let Some(mut pipe) = child.stderr.take() {
            let tail = Arc::clone(&tail);
            thread::spawn(move || {
                let mut chunk = [0; 4096];
                while let Ok(n @ 1..) = pipe.read(&mut chunk) {
                    if wrapped {
                        let _ = std::io::stderr().write_all(&chunk[..n]);
                    }
                    if let Ok(mut tail) = tail.lock() {
                        tail.extend_from_slice(&chunk[..n]);
                        let excess = tail.len().saturating_sub(STDERR_TAIL);
                        tail.drain(..excess);
                    }
                }
                let _ = done.send(());
            });
        }

        Ok(Self {
            child,
            stdin: Some(stdin),
            tail,
            stderr_done,
            closed_at: None,
            terminated: false,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Never blocks: a writer thread owns the pipe.
    pub fn send(&self, message: Value) {
        if let Some(stdin) = &self.stdin {
            let _ = stdin.send(message);
        }
    }

    pub fn closing(&self) -> bool {
        self.closed_at.is_some()
    }

    /// Closes stdin once everything queued is written; `enforce` then holds claude to the deadlines.
    pub fn close(&mut self) {
        self.stdin = None;
        self.closed_at.get_or_insert_with(Instant::now);
    }

    pub fn enforce(&mut self) {
        let Some(since) = self.closed_at.map(|at| at.elapsed()) else {
            return;
        };
        if since >= TERM_AFTER + KILL_AFTER {
            if let Err(err) = self.child.kill() {
                log(&format!("could not kill claude: {err}"));
            }
        } else if since >= TERM_AFTER && !self.terminated {
            self.terminated = true;
            let pid = i32::try_from(self.pid()).ok().and_then(Pid::from_raw);
            if let Some(Err(err)) = pid.map(|pid| kill_process(pid, Signal::TERM)) {
                log(&format!("could not stop claude: {err}"));
            }
        }
    }

    pub fn exited(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// The end of what claude wrote to stderr.
    pub fn stderr_tail(&self) -> String {
        let _ = self.stderr_done.recv_timeout(STDERR_WAIT);
        let tail = self.tail.lock().map(|t| t.clone()).unwrap_or_default();
        String::from_utf8_lossy(&tail).trim().to_owned()
    }
}
