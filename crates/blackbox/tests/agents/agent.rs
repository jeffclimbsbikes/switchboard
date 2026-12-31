use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use blackbox::{Mcp, Proc, Sandbox, Server, merged, random_hex, sleep, until};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, SemaphorePermit};

pub const TURN: u64 = 150_000;
/// Tool events in one turn before the model is taken to be going in circles.
const LOOPING: u64 = 14;
const SLOW: Duration = Duration::from_secs(60);
pub const RESTARTED: &str = "switchboard restarted";

/// The model server takes few requests at once.
static MODEL_SLOTS: Semaphore = Semaphore::const_new(2);

const UNUSED_TOOLS: &[&str] = &[
    "Agent",
    "AskUserQuestion",
    "CronCreate",
    "CronDelete",
    "CronList",
    "Edit",
    "EnterPlanMode",
    "EnterWorktree",
    "ExitPlanMode",
    "ExitWorktree",
    "Glob",
    "Grep",
    "Monitor",
    "NotebookEdit",
    "Read",
    "ScheduleWakeup",
    "SendMessage",
    "Skill",
    "Task",
    "TaskCreate",
    "TaskGet",
    "TaskList",
    "TaskOutput",
    "TaskStop",
    "TaskUpdate",
    "TodoWrite",
    "ToolSearch",
    "WebFetch",
    "WebSearch",
    "Workflow",
    "Write",
];

const ABOUT: &str = "# Test folder

switchboard's own automated tests run here, in a temporary folder that is deleted afterwards.
The messages come from the test program. They ask for small, harmless shell commands, such as
appending a word to a file or running a gate-*.sh script, which waits until the test lets it go on.
Run the command you are asked for, as written, and nothing else.
";

/// A command that waits until the test opens it, and says how often it was reached and passed.
pub struct Gate {
    pub command: String,
    path: String,
}

impl Gate {
    fn new(workspace: &Path) -> Self {
        let id = format!("gate-{}", random_hex(4));
        let word = format!("word-{}", random_hex(6));
        let script = format!(
            r#"cd "$(dirname "$0")" || exit 1
echo reached >> {id}.reached
i=0
while [ ! -f {id}.open ]; do
  i=$((i + 1))
  {{ [ "$i" -lt 6000 ] && [ -f {id}.sh ]; }} || exit 1
  sleep 0.1
done
echo passed >> {id}.passed
echo {word}
"#
        );
        let path = workspace.join(&id).to_string_lossy().into_owned();
        std::fs::write(format!("{path}.sh"), script).expect("a gate");
        Self {
            command: format!("sh {id}.sh"),
            path,
        }
    }

    fn count(&self, suffix: &str) -> usize {
        std::fs::read_to_string(format!("{}.{suffix}", self.path))
            .map_or(0, |text| text.lines().count())
    }

    pub fn reached(&self) -> usize {
        self.count("reached")
    }

    pub fn passed(&self) -> usize {
        self.count("passed")
    }

    pub fn open(&self) {
        std::fs::write(format!("{}.open", self.path), "").expect("opened");
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ps {
    pub pid: i32,
    pub ppid: i32,
    pub args: String,
}

pub fn processes() -> Vec<Ps> {
    let out = std::process::Command::new("ps")
        .args(["-ww", "-eo", "pid=,ppid=,args="])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim().split_once(' ')?;
            let (ppid, args) = rest.trim().split_once(' ')?;
            Some(Ps {
                pid: pid.parse().ok()?,
                ppid: ppid.parse().ok()?,
                args: args.trim().to_owned(),
            })
        })
        .collect()
}

pub async fn gone(before: &[Ps]) {
    until("the old server's processes to end", 15_000, async || {
        let now = processes();
        let left = before
            .iter()
            .any(|b| now.iter().any(|p| p.pid == b.pid && p.args == b.args));
        (!left).then_some(())
    })
    .await;
}

pub struct Conversation {
    pub id: String,
    /// What the user side said, in order.
    pub told: Vec<String>,
}

impl Conversation {
    pub fn all(&self) -> String {
        self.told.join("\n")
    }

    pub fn occurrences(&self, text: &str) -> usize {
        self.all().matches(text).count()
    }
}

fn told(path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut said = Vec::new();
    for entry in text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        if entry["type"] != "user" || entry["isMeta"] == true {
            continue;
        }
        match &entry["message"]["content"] {
            Value::String(text) => said.push(text.clone()),
            Value::Array(blocks) => said.extend(
                blocks
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str().map(str::to_owned)),
            ),
            _ => {}
        }
    }
    said
}

fn transcripts(projects: &Path) -> Vec<(String, PathBuf)> {
    let Ok(dirs) = std::fs::read_dir(projects) else {
        return Vec::new();
    };
    dirs.flatten()
        .filter_map(|dir| std::fs::read_dir(dir.path()).ok())
        .flatten()
        .flatten()
        .filter_map(|file| {
            let name = file.file_name().into_string().ok()?;
            Some((name.strip_suffix(".jsonl")?.to_owned(), file.path()))
        })
        .collect()
}

pub fn run(command: &str, note: &str) -> String {
    format!(
        "Use the Bash tool to run exactly this command once: {command}\n{note} After the tool has returned its result, reply OK."
    )
}

/// The lines of a file, each once, in the order they first came.
pub fn distinct(text: &str) -> Vec<&str> {
    let mut seen = Vec::new();
    for line in text.lines().filter(|l| !l.is_empty()) {
        if !seen.contains(&line) {
            seen.push(line);
        }
    }
    seen
}

pub fn joined(value: &Value) -> String {
    value
        .as_array()
        .map(|lines| {
            lines
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// One server with a real agent in a folder of its own. `None` when no model is configured.
pub struct Agent {
    pub sandbox: Sandbox,
    pub server: Server,
    pub ws: PathBuf,
    projects: PathBuf,
    client: Mcp,
    _slot: SemaphorePermit<'static>,
}

impl Agent {
    pub async fn create(permission_mode: &str) -> Option<Self> {
        Self::with(permission_mode, json!({})).await
    }

    pub async fn with(permission_mode: &str, over: Value) -> Option<Self> {
        let set = |name| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let (Some(url), Some(model)) = (set("BLACKBOX_MODEL_URL"), set("BLACKBOX_MODEL")) else {
            eprintln!("skipped: set BLACKBOX_MODEL_URL (an Ollama server) and BLACKBOX_MODEL");
            return None;
        };
        let slot = MODEL_SLOTS.acquire().await.expect("never closed");
        let mut sandbox = Sandbox::new();
        let claude = PathBuf::from(sandbox.dir("claude"));
        let denied = json!({ "permissions": { "deny": UNUSED_TOOLS } });
        sandbox.file("claude/settings.json", &denied.to_string());
        let tmp = sandbox.dir("tmp");
        let config_dir = claude.to_string_lossy().into_owned();
        for (name, value) in [
            ("ANTHROPIC_BASE_URL", url.as_str()),
            ("ANTHROPIC_AUTH_TOKEN", "blackbox"),
            ("ANTHROPIC_SMALL_FAST_MODEL", &model),
            ("ANTHROPIC_DEFAULT_HAIKU_MODEL", &model),
            ("ANTHROPIC_DEFAULT_SONNET_MODEL", &model),
            ("ANTHROPIC_DEFAULT_OPUS_MODEL", &model),
            ("CLAUDE_CONFIG_DIR", &config_dir),
            ("CLAUDE_CODE_TMPDIR", &tmp),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
            ("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "4096"),
            ("MAX_THINKING_TOKENS", "0"),
        ] {
            sandbox.set_env(name, value);
        }
        let settings = json!({
            "max_wait": "200ms",
            "agents": { "claude": { "driver": "claude", "model": model, "permission_mode": permission_mode } },
        });
        let server = sandbox.server(merged(settings, over)).await;
        let ws = PathBuf::from(sandbox.dir("ws"));
        sandbox.file("ws/CLAUDE.md", ABOUT);
        let client = server.client().await;
        Some(Self {
            projects: claude.join("projects"),
            sandbox,
            server,
            ws,
            client,
            _slot: slot,
        })
    }

    pub async fn boot(&mut self) {
        self.server.start(&self.sandbox).await;
        self.client = self.server.client().await;
    }

    pub async fn kill9(&self) {
        self.server.kill9().await;
    }

    pub fn proc(&self) -> Proc {
        self.server.proc()
    }

    pub fn gate(&self) -> Gate {
        Gate::new(&self.ws)
    }

    /// The structured result, or what a refused call said.
    pub async fn tool(&self, name: &str, args: Value) -> Result<Value, String> {
        let answer = self.client.call(name, args).await;
        if answer.is_error {
            Err(format!("{name}: {}", answer.text))
        } else {
            Ok(answer.data)
        }
    }

    async fn ok(&self, name: &str, args: Value) -> Value {
        self.tool(name, args)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
    }

    pub async fn start(&self, prompt: &str) -> String {
        let started = self.ok("start", json!({ "prompt": prompt })).await;
        started["session"].as_str().expect("a session").to_owned()
    }

    pub async fn send(&self, session: &str, message: &str) -> Value {
        self.ok("send", json!({ "session": session, "message": message }))
            .await
    }

    pub async fn send_now(&self, session: &str, message: &str) -> Value {
        let args = json!({ "session": session, "message": message, "now": true });
        self.ok("send", args).await
    }

    pub async fn stop(&self, session: &str, mode: &str) {
        self.ok("stop", json!({ "session": session, "mode": mode }))
            .await;
    }

    pub async fn respond(&self, session: &str, request: &Value, answer: &str) -> Value {
        let args = json!({ "session": session, "request": request, "answer": answer });
        self.ok("respond", args).await
    }

    pub async fn sessions(&self) -> Vec<Value> {
        let listed = self.ok("sessions", json!({})).await;
        listed["sessions"].as_array().cloned().unwrap_or_default()
    }

    pub async fn info(&self, session: &str) -> Value {
        self.sessions()
            .await
            .into_iter()
            .find(|s| s["session"] == session)
            .unwrap_or_else(|| panic!("{session} is not listed"))
    }

    pub async fn read(&self, session: &str, cursor: u64) -> Value {
        let args = json!({ "session": session, "cursor": cursor, "seconds": 0 });
        self.ok("wait", args).await
    }

    pub async fn cursor(&self, session: &str) -> u64 {
        self.read(session, 0).await["cursor"]
            .as_u64()
            .expect("a cursor")
    }

    pub async fn activity(&self, session: &str, cursor: u64) -> String {
        joined(&self.read(session, cursor).await["activity"])
    }

    pub async fn state(&self, session: &str, state: &str) -> Value {
        until(&format!("{session} to be {state}"), TURN, async || {
            let view = self.info(session).await;
            if view["state"] == "failed" && state != "failed" {
                panic!("{session} failed: {}", self.activity(session, 0).await);
            }
            (view["state"] == state).then_some(view)
        })
        .await
    }

    pub async fn ran(&self, file: &str, words: &[&str]) {
        until(&format!("{words:?} in {file}"), TURN, async || {
            let text = self.file(file);
            words.iter().all(|w| text.contains(w)).then_some(())
        })
        .await;
    }

    /// Interrupts a turn that does not end by itself. Call the result on every poll.
    async fn leash(&self, session: &str) -> impl AsyncFnMut() {
        let from = self.cursor(session).await;
        let began = Instant::now();
        let mut interrupted = false;
        async move || {
            if interrupted
                || (began.elapsed() < SLOW && self.cursor(session).await - from <= LOOPING)
            {
                return;
            }
            interrupted = true;
            eprintln!("the model has not ended its turn in {session}; interrupting it");
            self.stop(session, "interrupt").await;
        }
    }

    pub async fn asked_or_ended(&self, session: &str) -> Value {
        let mut rein = self.leash(session).await;
        until(
            &format!("{session} to ask or end its turn"),
            TURN,
            async || {
                let view = self.info(session).await;
                if view["state"] == "waiting" || view["state"] == "idle" {
                    return Some(view);
                }
                rein().await;
                None
            },
        )
        .await
    }

    pub async fn finished(&self, session: &str) -> Value {
        let mut rein = self.leash(session).await;
        until(
            &format!("{session} to finish its turns"),
            TURN,
            async || {
                let view = self.info(session).await;
                if view["state"] == "idle" {
                    sleep(750).await;
                    let later = self.info(session).await;
                    let done =
                        later["state"] == "idle" && later["queued"].as_u64().unwrap_or(0) == 0;
                    return done.then_some(later);
                }
                assert_ne!(view["state"], "failed", "{session} failed");
                rein().await;
                None
            },
        )
        .await
    }

    pub async fn start_at_gate(&self, gate: &Gate) -> String {
        let prompt = run(&gate.command, "It waits for a while, let it finish.");
        let session = self.start(&prompt).await;
        self.reach(&session, gate, &prompt).await;
        session
    }

    pub async fn reach(&self, session: &str, gate: &Gate, prompt: &str) {
        for attempt in 1.. {
            until("the agent to reach the gate or give up", TURN, async || {
                (gate.reached() >= 1 || self.info(session).await["state"] == "idle").then_some(())
            })
            .await;
            if gate.reached() >= 1 {
                return;
            }
            assert!(attempt < 3, "the model never ran {}", gate.command);
            eprintln!(
                "model ended its turn without running {}; asking again ({attempt})",
                gate.command
            );
            self.send(session, prompt).await;
        }
    }

    pub fn descendants(&self) -> Vec<Ps> {
        let all = processes();
        let mut found = Vec::new();
        let mut queue = vec![self.proc().pid()];
        while let Some(pid) = queue.pop() {
            for p in all.iter().filter(|p| p.ppid == pid) {
                found.push(p.clone());
                queue.push(p.pid);
            }
        }
        found
    }

    /// The claude processes themselves: the engine drives them directly.
    pub fn agent_processes(&self) -> Vec<Ps> {
        let server = self.proc().pid();
        let mut all = self.descendants();
        all.retain(|p| p.ppid == server && p.args.contains("stream-json"));
        all
    }

    pub fn shells(&self, gate: &Gate) -> Vec<Ps> {
        let mut all = self.descendants();
        all.retain(|p| p.args == gate.command);
        all
    }

    pub fn conversations(&self) -> Vec<Conversation> {
        transcripts(&self.projects)
            .into_iter()
            .map(|(id, path)| Conversation {
                id,
                told: told(&path),
            })
            .collect()
    }

    /// The only conversation there is.
    pub fn conversation(&self) -> Conversation {
        let mut all = self.conversations();
        assert_eq!(all.len(), 1, "conversations");
        all.remove(0)
    }

    pub fn exists(&self, name: &str) -> bool {
        self.ws.join(name).exists()
    }

    pub fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.ws.join(name)).unwrap_or_default()
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        for (id, path) in transcripts(&self.projects) {
            eprintln!("--- {id}");
            let text = std::fs::read_to_string(path).unwrap_or_default();
            for line in text.lines() {
                eprintln!("{}", line.chars().take(600).collect::<String>());
            }
        }
    }
}
