//! The `claude` child and the tasks that own its pipes.

use std::io;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout};

use crate::event::log;
use crate::invocation::claude_args;
use crate::protocol::Start;

const TERM_AFTER: Duration = Duration::from_secs(5);
const KILL_AFTER: Duration = Duration::from_secs(3);
const STDERR_TAIL: usize = 2_000;
const STDERR_WAIT: Duration = Duration::from_millis(500);
/// Longer than any message an agent has a reason to write; it bounds what a broken one can make us hold.
pub const MAX_LINE: usize = 32 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub enum Line {
    Data(Vec<u8>),
    /// Longer than [`MAX_LINE`]; nothing can be read after it.
    TooLong,
}

/// The next line, `None` at the end.
pub async fn read_line(
    reader: &mut (impl AsyncBufRead + Unpin),
    max: usize,
) -> io::Result<Option<Line>> {
    let mut line = Vec::new();
    loop {
        let chunk = reader.fill_buf().await?;
        if chunk.is_empty() {
            return Ok((!line.is_empty()).then_some(Line::Data(line)));
        }
        let end = chunk.iter().position(|&b| b == b'\n');
        let take = end.map_or(chunk.len(), |at| at + 1);
        if line.len() + take > max {
            return Ok(Some(Line::TooLong));
        }
        line.extend_from_slice(&chunk[..take]);
        reader.consume(take);
        if end.is_some() {
            return Ok(Some(Line::Data(line)));
        }
    }
}

/// Writes each message as a line; stdin closes once the sender is dropped and everything is written.
pub async fn write_lines(mut pipe: ChildStdin, mut messages: mpsc::UnboundedReceiver<Value>) {
    while let Some(message) = messages.recv().await {
        let mut line = message.to_string().into_bytes();
        line.push(b'\n');
        if pipe.write_all(&line).await.is_err() || pipe.flush().await.is_err() {
            break;
        }
    }
}

/// What `command` starts, and everything that starts in turn, gives way to other work on this computer: macOS's
/// background mode, or the lowest priority elsewhere. It cannot go back by itself to a better nice value.
///
/// Set between fork and exec, so nothing it starts can be too early for it, it stays our direct child, and macOS
/// holds the same app responsible for it as before.
#[expect(
    unsafe_code,
    reason = "std has no safe way to set the priority of a child"
)]
pub fn give_way(command: &mut Command) {
    // SAFETY: between fork and exec only async-signal-safe work is allowed: this is one system call, and an
    // error made from errno, which does not allocate.
    unsafe {
        command.pre_exec(lower_priority);
    }
}

#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "no crate we use wraps background mode")]
fn lower_priority() -> io::Result<()> {
    // SAFETY: plain numbers in, a number out. 0 is the calling process.
    match unsafe { libc::setpriority(libc::PRIO_DARWIN_PROCESS, 0, libc::PRIO_DARWIN_BG) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Disk access follows: without an I/O priority of its own, a process has the one of its nice value.
#[cfg(not(target_os = "macos"))]
fn lower_priority() -> io::Result<()> {
    Ok(rustix::process::setpriority_process(None, 19)?)
}

pub enum Step {
    Line(Line),
    StdoutClosed,
    Exited(Option<ExitStatus>),
}

pub struct Claude {
    child: Child,
    pid: u32,
    stdin: Option<mpsc::UnboundedSender<Value>>,
    lines: mpsc::Receiver<Line>,
    stdout_ended: bool,
    tail: Arc<Mutex<Vec<u8>>>,
    stderr: Option<JoinHandle<()>>,
    tasks: Vec<JoinHandle<()>>,
    closed_at: Option<Instant>,
    terminated: bool,
    killed: bool,
}

impl Claude {
    pub fn spawn(start: &Start) -> Result<Self, String> {
        let mut command = Command::new(&start.executable);
        command
            .args(claude_args(start))
            .current_dir(&start.cwd)
            .env_clear()
            .envs(&start.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if start.background {
            give_way(&mut command);
        }
        let mut child = command.spawn().map_err(|err| {
            format!(
                "cannot start {} in {}: {err}",
                start.executable,
                start.cwd.display()
            )
        })?;
        let mut tasks = Vec::new();

        let (stdin, messages) = mpsc::unbounded_channel();
        if let Some(pipe) = child.stdin.take() {
            tasks.push(tokio::spawn(write_lines(pipe, messages)));
        }

        // Small, so a claude that writes faster than it is read waits in its pipe, not in our memory.
        let (sink, lines) = mpsc::channel(4);
        if let Some(pipe) = child.stdout.take() {
            tasks.push(tokio::spawn(async move {
                let mut reader = BufReader::new(pipe);
                while let Ok(Some(line)) = read_line(&mut reader, MAX_LINE).await {
                    let last = line == Line::TooLong;
                    if sink.send(line).await.is_err() || last {
                        break;
                    }
                }
            }));
        }

        let tail = Arc::new(Mutex::new(Vec::new()));
        let stderr = child.stderr.take().map(|mut pipe| {
            let tail = Arc::clone(&tail);
            tokio::spawn(async move {
                let mut chunk = [0; 4096];
                while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
                    if let Ok(mut tail) = tail.lock() {
                        tail.extend_from_slice(&chunk[..n]);
                        let excess = tail.len().saturating_sub(STDERR_TAIL);
                        tail.drain(..excess);
                    }
                }
            })
        });

        Ok(Self {
            pid: child.id().unwrap_or(0),
            child,
            stdin: Some(stdin),
            lines,
            stdout_ended: false,
            tail,
            stderr,
            tasks,
            closed_at: None,
            terminated: false,
            killed: false,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Never blocks: a writer task owns the pipe.
    pub fn send(&self, message: Value) {
        if let Some(stdin) = &self.stdin {
            let _ = stdin.send(message);
        }
    }

    /// Closes stdin once everything queued is written; `next` then holds claude to the deadlines.
    pub fn close(&mut self) {
        self.stdin = None;
        self.closed_at.get_or_insert_with(Instant::now);
    }

    fn due(&self) -> Option<Instant> {
        let since = self.closed_at?;
        if !self.terminated {
            Some(since + TERM_AFTER)
        } else {
            (!self.killed).then_some(since + TERM_AFTER + KILL_AFTER)
        }
    }

    fn enforce(&mut self) {
        if !self.terminated {
            self.terminated = true;
            let pid = i32::try_from(self.pid).ok().and_then(Pid::from_raw);
            if let Some(Err(err)) = pid.map(|pid| kill_process(pid, Signal::TERM)) {
                log(&format!("could not stop claude: {err}"));
            }
        } else {
            self.killed = true;
            if let Err(err) = self.child.start_kill() {
                log(&format!("could not kill claude: {err}"));
            }
        }
    }

    /// The next thing claude does. Safe to cancel.
    pub async fn next(&mut self) -> Step {
        loop {
            let due = self.due();
            tokio::select! {
                line = self.lines.recv(), if !self.stdout_ended => match line {
                    Some(line) => return Step::Line(line),
                    None => {
                        self.stdout_ended = true;
                        return Step::StdoutClosed;
                    }
                },
                status = self.child.wait() => return Step::Exited(status.ok()),
                () = sleep_until(due.unwrap_or_else(Instant::now)), if due.is_some() => self.enforce(),
            }
        }
    }

    /// After the exit: what claude wrote just before it. A process it left behind may hold the pipe open.
    pub async fn drain(&mut self, deadline: Instant) -> Option<Line> {
        if self.stdout_ended {
            return None;
        }
        tokio::time::timeout_at(deadline, self.lines.recv())
            .await
            .ok()
            .flatten()
    }

    /// The end of what claude wrote to stderr.
    pub async fn stderr_tail(&mut self) -> String {
        if let Some(mut task) = self.stderr.take()
            && timeout(STDERR_WAIT, &mut task).await.is_err()
        {
            task.abort();
        }
        let tail = self.tail.lock().map(|t| t.clone()).unwrap_or_default();
        String::from_utf8_lossy(&tail).trim().to_owned()
    }
}

impl Drop for Claude {
    fn drop(&mut self) {
        for task in self.tasks.iter().chain(&self.stderr) {
            task.abort();
        }
    }
}
