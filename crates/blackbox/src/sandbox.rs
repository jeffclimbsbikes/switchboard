//! One test's own directory, processes and ports.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use rustix::process::Signal;
use serde_json::{Value, json};

use crate::process::{Exit, Out, Proc, SPAWNING, program};
use crate::{Mcp, mcp_status, until};

pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free port")
        .port()
}

/// `over`'s keys replace those of `base`, whole.
pub fn merged(mut base: Value, over: Value) -> Value {
    if let (Some(base), Value::Object(over)) = (base.as_object_mut(), over) {
        base.extend(over);
    }
    base
}

pub struct Sandbox {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
    procs: Mutex<Vec<Proc>>,
    configs: AtomicUsize,
    path: Mutex<String>,
    env: Vec<(String, String)>,
}

impl Default for Sandbox {
    fn default() -> Self {
        Self::new()
    }
}

impl Sandbox {
    pub fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("sb-bb-")
            .tempdir()
            .expect("a temporary directory");
        let root = dir.path().canonicalize().expect("its real path");
        std::fs::create_dir(root.join("home")).expect("home");
        Self {
            _dir: dir,
            root,
            procs: Mutex::default(),
            configs: AtomicUsize::new(0),
            path: Mutex::new(std::env::var("PATH").unwrap_or_default()),
            env: Vec::new(),
        }
    }

    /// Given to everything spawned from here on.
    pub fn set_env(&mut self, name: &str, value: &str) {
        self.env.push((name.to_owned(), value.to_owned()));
    }

    pub fn state(&self) -> PathBuf {
        self.root.join("state")
    }

    /// The control socket of the engine that uses the default state directory.
    pub fn socket(&self) -> PathBuf {
        self.state().join("control.sock")
    }

    /// An absolute path inside the sandbox, as text.
    pub fn at(&self, name: &str) -> String {
        self.root.join(name).to_string_lossy().into_owned()
    }

    pub fn dir(&self, name: &str) -> String {
        std::fs::create_dir_all(self.root.join(name)).expect("a directory");
        self.at(name)
    }

    pub fn file(&self, name: &str, content: &str) -> String {
        std::fs::write(self.root.join(name), content).expect("a file");
        self.at(name)
    }

    /// An executable `/bin/sh` script.
    pub fn script(&self, name: &str, body: &str) -> String {
        let path = self.root.join(name);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
        let _spawning = SPAWNING.lock().unwrap_or_else(PoisonError::into_inner);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("a script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("executable");
        path.to_string_lossy().into_owned()
    }

    /// Puts a directory first on the `PATH` of everything spawned afterwards.
    pub fn prepend_path(&self, directory: &Path) {
        let mut path = self.path.lock().unwrap_or_else(PoisonError::into_inner);
        *path = format!("{}:{path}", directory.display());
    }

    pub fn settings(&self, port: u16, over: Value) -> Value {
        let base = json!({
            "listen": format!("127.0.0.1:{port}"),
            "state_dir": self.state(),
            "max_wait": "20s",
            "http": { "enabled": true },
            "agents": { "claude": { "driver": "claude" } },
            "workspaces": { "ws": { "path": self.dir("ws"), "default": true } },
        });
        merged(base, over)
    }

    pub fn write_config(&self, settings: &Value) -> String {
        let n = self.configs.fetch_add(1, Ordering::Relaxed) + 1;
        let toml = toml::to_string(settings).expect("settings that TOML can hold");
        self.file(&format!("config-{n}.toml"), &toml)
    }

    /// `env` comes on top of `PATH` and `HOME`, which is all a program gets otherwise.
    pub fn spawn_with(&self, args: &[&str], env: &[(&str, &str)], input: Option<&str>) -> Proc {
        self.spawn_program(program(), args, env, input)
    }

    /// The first `bytes` of the program under test, or all of it, as a file of its own.
    pub fn copy_program(&self, name: &str, bytes: Option<u64>) -> PathBuf {
        let (from, words) = program();
        assert!(words.is_empty(), "SWITCHBOARD_BIN is not one file");
        let to = self.root.join(name);
        std::fs::create_dir_all(to.parent().expect("a parent")).expect("a directory");
        let _spawning = SPAWNING.lock().unwrap_or_else(PoisonError::into_inner);
        std::fs::copy(from, &to).expect("a copy");
        if let Some(bytes) = bytes {
            let file = std::fs::File::options().write(true).open(&to);
            file.and_then(|f| f.set_len(bytes)).expect("a shorter copy");
        }
        to
    }

    /// Runs the program at this path instead of the one under test.
    pub fn spawn_at(&self, program: &Path, args: &[&str], env: &[(&str, &str)]) -> Proc {
        self.spawn_program((program.to_owned(), Vec::new()), args, env, None)
    }

    fn spawn_program(
        &self,
        program: (PathBuf, Vec<String>),
        args: &[&str],
        env: &[(&str, &str)],
        input: Option<&str>,
    ) -> Proc {
        let mut all = vec![
            (
                "PATH".to_owned(),
                self.path
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
            ),
            ("HOME".to_owned(), self.at("home")),
        ];
        all.extend(self.env.iter().cloned());
        all.extend(env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
        let proc = Proc::spawn(program, args, &self.root, all, input.map(str::to_owned));
        self.procs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(proc.clone());
        proc
    }

    pub fn spawn(&self, args: &[&str]) -> Proc {
        self.spawn_with(args, &[], None)
    }

    pub async fn cli_with(&self, args: &[&str], env: &[(&str, &str)]) -> Out {
        let proc = self.spawn_with(args, env, None);
        let exit = proc.exited().await;
        Out {
            code: exit.code,
            stdout: proc.stdout(),
            stderr: proc.stderr(),
        }
    }

    pub async fn cli(&self, args: &[&str]) -> Out {
        self.cli_with(args, &[]).await
    }

    /// A running `serve` with [`Self::settings`] and `over`.
    pub async fn server(&self, over: Value) -> Server {
        self.server_on(free_port(), over).await
    }

    pub async fn server_on(&self, port: u16, over: Value) -> Server {
        let settings = self.settings(port, over);
        let socket = (settings["http"]["enabled"] == false).then(|| {
            Path::new(settings["state_dir"].as_str().expect("state_dir")).join("control.sock")
        });
        let config = self.write_config(&settings);
        let proc = self.spawn(&["serve", "--config", &config]);
        let server = Server {
            proc: Mutex::new(proc),
            config,
            port,
            socket,
        };
        server.listening().await;
        server
    }

    /// A server that signs `EMAIL` in without an identity provider.
    pub async fn sign_in_server(&self, over: Value) -> Server {
        let port = free_port();
        let base = json!({
            "public_url": format!("http://127.0.0.1:{port}"),
            "auth": { "login": "dev", "email": crate::EMAIL },
        });
        self.server_on(port, merged(base, over)).await
    }

    fn logs(&self) -> String {
        let procs = self.procs.lock().unwrap_or_else(PoisonError::into_inner);
        procs.iter().map(Proc::log).collect::<Vec<_>>().join("\n")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("{}", self.logs());
        }
        let procs = self.procs.lock().unwrap_or_else(PoisonError::into_inner);
        procs.iter().for_each(Proc::destroy);
    }
}

pub struct Server {
    proc: Mutex<Proc>,
    pub config: String,
    pub port: u16,
    /// Set when the web listener is off.
    socket: Option<PathBuf>,
}

impl Server {
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The process of the latest start.
    pub fn proc(&self) -> Proc {
        self.proc
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn listening(&self) {
        let proc = self.proc();
        until("the server to listen", 10_000, async || {
            if let Some(exit) = proc.result() {
                panic!(
                    "server exited with {exit:?} before listening:\n{}",
                    proc.output()
                );
            }
            match &self.socket {
                Some(socket) => crate::try_ask(socket, "GET", "/v1/status")
                    .await
                    .ok()
                    .map(drop),
                None => mcp_status(&self.url(), None).await.ok().map(drop),
            }
        })
        .await;
    }

    pub async fn start(&self, sandbox: &Sandbox) {
        let proc = sandbox.spawn(&["serve", "--config", &self.config]);
        *self.proc.lock().unwrap_or_else(PoisonError::into_inner) = proc;
        self.listening().await;
    }

    pub async fn stop_with(&self, signal: Signal) -> Exit {
        let proc = self.proc();
        proc.signal(signal);
        proc.exited().await
    }

    pub async fn stop(&self) -> Exit {
        self.stop_with(Signal::TERM).await
    }

    pub async fn kill9(&self) {
        self.stop_with(Signal::KILL).await;
    }

    pub async fn client(&self) -> Mcp {
        Mcp::connect(&self.url(), None).await
    }
}
