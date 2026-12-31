//! The pipe to the engine: JSON lines of commands on stdin, events on stdout.

use std::io::{BufRead, BufReader, Stdin};
use std::process::{ExitCode, ExitStatus};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use claude_driver::event::{Event, log, write_line};
use claude_driver::process::{Claude, Line};
use claude_driver::protocol::{Command, Start, parse_command};
use claude_driver::session::{Output, Session, initialize_request};
use claude_driver::{usage as plan, wire};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

const POLL: Duration = Duration::from_millis(100);
const DRAIN: Duration = Duration::from_millis(500);
const FLUSH: Duration = Duration::from_secs(5);

enum Msg {
    Command(Command),
    EngineGone,
    Claude(Line),
}

fn read_start(input: &mut BufReader<Stdin>) -> Option<Box<Start>> {
    let mut line = Vec::new();
    match input.read_until(b'\n', &mut line) {
        Ok(0) | Err(_) => return None,
        Ok(_) => {}
    }
    match parse_command(&line) {
        Ok(Command::Start(start)) => Some(start),
        Ok(_) => {
            log("the first command must be `start`");
            None
        }
        Err(err) => {
            log(&format!("bad `start`: {err}"));
            None
        }
    }
}

fn read_commands(mut input: BufReader<Stdin>, sink: Sender<Msg>) {
    loop {
        let mut line = Vec::new();
        match input.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => match parse_command(&line) {
                Ok(command) => {
                    if sink.send(Msg::Command(command)).is_err() {
                        return;
                    }
                }
                Err(err) => log(&format!("ignored a command: {err}")),
            },
        }
    }
    let _ = sink.send(Msg::EngineGone);
}

/// Events leave through their own thread, so a slow engine never stops claude's output being read.
struct Engine {
    events: Sender<Event>,
    flushed: Receiver<()>,
}

impl Engine {
    fn new(sink: Sender<Msg>) -> Self {
        let (events, queue) = mpsc::channel::<Event>();
        let (done, flushed) = mpsc::channel();
        thread::spawn(move || {
            let mut out = std::io::stdout();
            for event in queue {
                if write_line(&mut out, &event).is_err() {
                    let _ = sink.send(Msg::EngineGone);
                    break;
                }
            }
            let _ = done.send(());
        });
        Self { events, flushed }
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    fn finish(self) {
        drop(self.events);
        let _ = self.flushed.recv_timeout(FLUSH);
    }
}

struct Driver {
    claude: Claude,
    session: Session,
    engine: Engine,
    /// Set once the engine asked for the end; nothing more is reported after that.
    closed: bool,
    stdout_ended: bool,
}

impl Driver {
    fn apply(&mut self, outputs: Vec<Output>) {
        for output in outputs {
            match output {
                Output::Claude(message) => self.claude.send(message),
                Output::Event(event) if !self.closed => self.engine.emit(event),
                Output::Event(_) => {}
            }
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        let denials = self.session.reject_all("session closed");
        self.apply(denials);
        self.closed = true;
        self.claude.close();
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::EngineGone | Msg::Command(Command::Close) => self.close(),
            Msg::Command(_) if self.closed => {}
            Msg::Command(Command::Prompt { text }) => {
                let out = self.session.prompt(&text);
                self.apply(out);
            }
            Msg::Command(Command::Respond { request_id, answer }) => {
                let out = self.session.respond(request_id, answer);
                self.apply(out);
            }
            Msg::Command(Command::Interrupt) => {
                let out = self.session.interrupt();
                self.apply(out);
            }
            Msg::Command(Command::Start(_)) => log("ignored a second `start`"),
            Msg::Claude(Some(line)) => match wire::parse(&line) {
                Ok(message) => {
                    let out = self.session.receive(message);
                    self.apply(out);
                }
                Err(err) => log(&format!("skipped a line from claude: {err}")),
            },
            Msg::Claude(None) => {
                self.stdout_ended = true;
                // With its output gone there is nothing left to drive.
                self.claude.close();
            }
        }
    }

    fn run(&mut self, inbox: &Receiver<Msg>) -> ExitStatus {
        loop {
            match inbox.recv_timeout(POLL) {
                Ok(msg) => self.handle(msg),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => self.close(),
            }
            self.claude.enforce();
            if let Some(status) = self.claude.exited() {
                return status;
            }
        }
    }

    /// What claude wrote just before it exited. A process it left behind may hold the pipe open.
    fn drain(&mut self, inbox: &Receiver<Msg>) {
        let deadline = Instant::now() + DRAIN;
        while !self.stdout_ended {
            let left = deadline.saturating_duration_since(Instant::now());
            match inbox.recv_timeout(left) {
                Ok(msg) => self.handle(msg),
                Err(_) => break,
            }
        }
    }

    fn exit_message(&self, status: ExitStatus) -> String {
        let how = if status.success() {
            "claude exited unexpectedly".to_owned()
        } else {
            match status.code() {
                Some(code) => format!("claude exited with code {code}"),
                None => format!("claude was ended by a signal ({status})"),
            }
        };
        let tail = self.claude.stderr_tail();
        match Some(tail.as_str())
            .filter(|t| !t.is_empty())
            .or(self.session.last_error())
        {
            Some(detail) => format!("{how}: {detail}"),
            None => how,
        }
    }
}

pub fn session() -> ExitCode {
    let mut input = BufReader::new(std::io::stdin());
    let Some(start) = read_start(&mut input) else {
        return ExitCode::from(2);
    };
    let (sink, inbox) = mpsc::channel();
    let engine = Engine::new(sink.clone());
    let mut signals = match Signals::new([SIGTERM, SIGINT, SIGHUP]) {
        Ok(signals) => signals,
        Err(err) => {
            log(&format!("cannot watch for signals: {err}"));
            return ExitCode::FAILURE;
        }
    };
    let on_signal = sink.clone();
    thread::spawn(move || {
        for _ in signals.forever() {
            let _ = on_signal.send(Msg::EngineGone);
        }
    });
    let claude = match Claude::spawn(&start, sink.clone(), Msg::Claude) {
        Ok(claude) => claude,
        Err(message) => {
            engine.emit(Event::Error {
                message,
                fatal: true,
            });
            engine.finish();
            return ExitCode::FAILURE;
        }
    };
    engine.emit(Event::Process { pid: claude.pid() });
    claude.send(initialize_request(start.append_system_prompt.as_deref()));
    thread::spawn(move || read_commands(input, sink));

    let prior = start
        .resume
        .as_ref()
        .and(start.prior_cost_usd)
        .unwrap_or(0.0);
    let mut driver = Driver {
        claude,
        session: Session::new(prior),
        engine,
        closed: false,
        stdout_ended: false,
    };
    let status = driver.run(&inbox);
    driver.drain(&inbox);
    if !driver.closed {
        let message = driver.exit_message(status);
        driver.engine.emit(Event::Error {
            message,
            fatal: true,
        });
    }
    driver.engine.finish();
    ExitCode::SUCCESS
}

pub fn usage() -> ExitCode {
    let mut input = BufReader::new(std::io::stdin());
    let Some(start) = read_start(&mut input) else {
        return ExitCode::from(2);
    };
    let mut out = std::io::stdout();
    let (written, code) = match plan::probe(&start) {
        Ok(usage) => (write_line(&mut out, &usage), ExitCode::SUCCESS),
        Err(error) => (
            write_line(&mut out, &serde_json::json!({ "error": error })),
            ExitCode::FAILURE,
        ),
    };
    if written.is_err() {
        log("the engine went away");
    }
    code
}
