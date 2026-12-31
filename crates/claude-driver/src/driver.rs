//! One live conversation: a task that owns the `claude` process and the [`Session`] state machine.

use std::process::ExitStatus;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use crate::event::{Event, log};
use crate::process::{Claude, Line, MAX_LINE, Step};
use crate::protocol::{Answer, Start};
use crate::session::{Output, Session, initialize_request};
use crate::wire;

const DRAIN: Duration = Duration::from_millis(500);

enum Command {
    Prompt(String),
    Respond {
        request_id: String,
        answer: Answer,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Interrupt,
    Close,
}

/// Dropping it closes the session as `close` does, without waiting.
pub struct Handle {
    commands: mpsc::UnboundedSender<Command>,
    done: watch::Receiver<bool>,
}

/// Starts claude. Every event of the session goes to `sink`, in order: `Process` first, and a fatal `Error`
/// last if claude could not start or ended by itself. `Accepted` and `Refused` are not among them.
pub fn start(start: Start, sink: impl Fn(Event) + Send + 'static) -> Handle {
    let (commands, inbox) = mpsc::unbounded_channel();
    let (finished, done) = watch::channel(false);
    match Claude::spawn(&start) {
        Ok(claude) => {
            sink(Event::Process { pid: claude.pid() });
            claude.send(initialize_request(start.append_system_prompt.as_deref()));
            let prior = start.resume.and(start.prior_cost_usd).unwrap_or(0.0);
            let driver = Driver {
                claude,
                session: Session::new(prior),
                sink,
                closed: false,
                failure: None,
            };
            tokio::spawn(async move {
                driver.run(inbox).await;
                finished.send_replace(true);
            });
        }
        Err(message) => {
            sink(Event::Error {
                message,
                fatal: true,
            });
            finished.send_replace(true);
        }
    }
    Handle { commands, done }
}

impl Handle {
    pub fn prompt(&self, text: &str) {
        let _ = self.commands.send(Command::Prompt(text.to_owned()));
    }

    pub async fn respond(&self, request_id: &str, answer: Answer) -> Result<(), String> {
        let (reply, result) = oneshot::channel();
        let _ = self.commands.send(Command::Respond {
            request_id: request_id.to_owned(),
            answer,
            reply,
        });
        result
            .await
            .unwrap_or_else(|_| Err(format!("no pending request {request_id}")))
    }

    pub fn interrupt(&self) {
        let _ = self.commands.send(Command::Interrupt);
    }

    /// Returns once claude is gone, so a successor for the same conversation can start.
    pub async fn close(&self) {
        let _ = self.commands.send(Command::Close);
        let _ = self.done.clone().wait_for(|done| *done).await;
    }
}

struct Driver<S> {
    claude: Claude,
    session: Session,
    sink: S,
    /// Set once the caller asked for the end; nothing more is reported after that.
    closed: bool,
    /// Why we are ending claude ourselves, when the caller did not ask.
    failure: Option<String>,
}

impl<S: Fn(Event)> Driver<S> {
    fn apply(&mut self, outputs: Vec<Output>) -> Result<(), String> {
        let mut answered = Ok(());
        for output in outputs {
            match output {
                Output::Claude(message) => self.claude.send(message),
                Output::Event(Event::Accepted { .. }) => {}
                Output::Event(Event::Refused { message, .. }) => answered = Err(message),
                Output::Event(event) if !self.closed => (self.sink)(event),
                Output::Event(_) => {}
            }
        }
        answered
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        let denials = self.session.reject_all("session closed");
        let _ = self.apply(denials);
        self.closed = true;
        self.claude.close();
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Close => self.close(),
            Command::Prompt(text) if !self.closed => {
                let out = self.session.prompt(&text);
                let _ = self.apply(out);
            }
            Command::Respond {
                request_id,
                answer,
                reply,
            } if !self.closed => {
                let out = self.session.respond(request_id, answer);
                let _ = reply.send(self.apply(out));
            }
            Command::Interrupt if !self.closed => {
                let out = self.session.interrupt();
                let _ = self.apply(out);
            }
            Command::Prompt(_) | Command::Respond { .. } | Command::Interrupt => {}
        }
    }

    fn line(&mut self, line: Line) {
        match line {
            Line::Data(line) => match wire::parse(&line) {
                Ok(message) => {
                    let out = self.session.receive(message);
                    let _ = self.apply(out);
                }
                Err(err) => log(&format!("skipped a line from claude: {err}")),
            },
            Line::TooLong => {
                self.failure = Some(format!(
                    "claude wrote a line longer than {} MB",
                    MAX_LINE / 1024 / 1024
                ));
                self.claude.close();
            }
        }
    }

    async fn run(mut self, mut inbox: mpsc::UnboundedReceiver<Command>) {
        let mut listening = true;
        let status = loop {
            tokio::select! {
                command = inbox.recv(), if listening => match command {
                    Some(command) => self.command(command),
                    None => {
                        listening = false;
                        self.close();
                    }
                },
                step = self.claude.next() => match step {
                    Step::Line(line) => self.line(line),
                    // With its output gone there is nothing left to drive.
                    Step::StdoutClosed => self.claude.close(),
                    Step::Exited(status) => break status,
                },
            }
        };
        let deadline = Instant::now() + DRAIN;
        while let Some(line) = self.claude.drain(deadline).await {
            self.line(line);
        }
        if !self.closed {
            let message = self.exit_message(status).await;
            (self.sink)(Event::Error {
                message,
                fatal: true,
            });
        }
    }

    async fn exit_message(&mut self, status: Option<ExitStatus>) -> String {
        if let Some(failure) = self.failure.take() {
            return failure;
        }
        let how = match status {
            Some(status) if !status.success() => match status.code() {
                Some(code) => format!("claude exited with code {code}"),
                None => format!("claude was ended by a signal ({status})"),
            },
            _ => "claude exited unexpectedly".to_owned(),
        };
        let tail = self.claude.stderr_tail().await;
        match Some(tail.as_str())
            .filter(|t| !t.is_empty())
            .or(self.session.last_error())
        {
            Some(detail) => format!("{how}: {detail}"),
            None => how,
        }
    }
}
