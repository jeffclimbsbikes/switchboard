//! What the stand-ins share. Each is one thread that handles stdin lines and timers in turn, so what one
//! of them does is finished before the next line is read.

#![allow(dead_code)]

use std::fs::OpenOptions;
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

pub enum Input {
    Line(String),
    Closed,
    Terminate,
}

/// Called with `true` when the time has passed, `false` when cancelled.
pub type Then<S> = Box<dyn FnOnce(&mut S, bool)>;

pub struct Timers<S> {
    list: Vec<(Instant, u64, Then<S>)>,
    next: u64,
}

impl<S> Default for Timers<S> {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            next: 0,
        }
    }
}

impl<S> Timers<S> {
    pub fn after(&mut self, ms: f64, then: impl FnOnce(&mut S, bool) + 'static) -> u64 {
        self.next += 1;
        let wait = Duration::from_secs_f64(ms.clamp(0.0, 1e9) / 1000.0);
        self.list
            .push((Instant::now() + wait, self.next, Box::new(then)));
        self.next
    }

    pub fn take(&mut self, id: u64) -> Option<Then<S>> {
        let at = self.list.iter().position(|t| t.1 == id)?;
        Some(self.list.remove(at).2)
    }

    fn earliest(&self) -> Option<(Instant, u64)> {
        self.list.iter().map(|t| (t.0, t.1)).min()
    }
}

pub trait Fake: Sized {
    fn timers(&mut self) -> &mut Timers<Self>;
    fn line(&mut self, line: &str);
    fn closed(&mut self) {}
    fn terminate(&mut self) {}
}

/// Runs until stdin has closed and no timer is left.
pub fn run<S: Fake>(fake: &mut S, events: (Sender<Input>, mpsc::Receiver<Input>)) {
    let (sender, inputs) = events;
    let lines = sender.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if lines.send(Input::Line(line)).is_err() {
                return;
            }
        }
        let _ = lines.send(Input::Closed);
    });
    let mut open = true;
    loop {
        let next = fake.timers().earliest();
        if let Some((at, id)) = next
            && at <= Instant::now()
        {
            if let Some(then) = fake.timers().take(id) {
                then(fake, true);
            }
            continue;
        }
        if !open && next.is_none() {
            return;
        }
        let input = match next {
            Some((at, _)) => inputs.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => inputs.recv().map_err(Into::into),
        };
        match input {
            Ok(Input::Line(line)) => fake.line(&line),
            Ok(Input::Closed) => {
                open = false;
                fake.closed();
            }
            Ok(Input::Terminate) => fake.terminate(),
            Err(_) => {}
        }
    }
}

pub fn send(message: &Value) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{message}")
        .and_then(|()| out.flush())
        .is_err()
    {
        std::process::exit(1);
    }
}

pub fn append(path: impl AsRef<Path>, line: &Value) {
    let file = OpenOptions::new().create(true).append(true).open(path);
    file.and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()))
        .expect("append");
}

/// Notes which `SWITCHBOARD_` variables arrived, in the file `FAKE_ENV_LOG` names.
pub fn log_env() {
    let Some(path) = std::env::var_os("FAKE_ENV_LOG") else {
        return;
    };
    let seen: Map<String, Value> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.to_string_lossy().into())))
        .filter(|(k, _): &(String, Value)| k.starts_with("SWITCHBOARD_"))
        .collect();
    append(path, &Value::Object(seen));
}

/// The command, its words, and everything after it.
pub fn command(text: &str) -> (&str, Vec<&str>, &str) {
    let text = text.trim();
    let mut words = text.split_whitespace();
    let cmd = words.next().unwrap_or("");
    (cmd, words.collect(), text[cmd.len()..].trim())
}

pub fn number(word: Option<&&str>, otherwise: f64) -> f64 {
    word.map_or(otherwise, |w| w.parse().unwrap_or(0.0))
}

pub fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// What `command` prints, or how it failed.
pub fn shell(command: &str) -> String {
    let done = std::process::Command::new("/bin/sh")
        .args(["-c", command])
        .stdin(std::process::Stdio::null())
        .output();
    match done {
        Ok(done) => String::from_utf8_lossy(&done.stdout).trim().to_owned(),
        Err(err) => err.to_string(),
    }
}
