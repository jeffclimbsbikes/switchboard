//! The machines, the engines on them, and an MCP client talking to one.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

pub const TICK: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub struct Out {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    pub fn all(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

async fn run(command: &mut Command, stdin: &str, limit: Duration) -> Result<Out> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    if let Some(mut pipe) = child.stdin.take() {
        // A command that exits without reading closes the pipe first.
        let _ = pipe.write_all(stdin.as_bytes()).await;
    }
    let output = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .with_context(|| format!("no end after {limit:?}"))??;
    Ok(Out {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

pub async fn docker(args: &[&str]) -> Result<String> {
    let out = run(
        Command::new("docker").args(args),
        "",
        Duration::from_secs(30),
    )
    .await?;
    if out.code != 0 {
        bail!("docker {}: {}", args.join(" "), out.stderr.trim());
    }
    Ok(out.stdout.trim().to_owned())
}

#[derive(Clone, Debug)]
enum Kind {
    Container {
        id: String,
        network: String,
    },
    /// The Mac running the tests: commands run here, with their own home.
    Mac {
        home: PathBuf,
        bin: PathBuf,
    },
}

/// One account on one machine.
#[derive(Clone, Debug)]
pub struct Account {
    pub user: String,
    pub label: String,
    kind: Kind,
}

#[derive(Clone)]
pub struct Machine {
    pub name: String,
    kind: Kind,
}

impl Machine {
    pub async fn find(project: &str, scenario: &str, name: &str) -> Result<Self> {
        let service = format!("{scenario}-{name}");
        let id = docker(&[
            "ps",
            "-q",
            "--filter",
            &format!("label=com.docker.compose.project={project}"),
            "--filter",
            &format!("label=com.docker.compose.service={service}"),
        ])
        .await?;
        if id.is_empty() {
            bail!("no machine {service} is up in {project}");
        }
        Ok(Self {
            name: service,
            kind: Kind::Container {
                id,
                network: format!("{project}_{scenario}"),
            },
        })
    }

    pub fn mac(home: PathBuf, bin: PathBuf) -> Self {
        Self {
            name: "mini".into(),
            kind: Kind::Mac { home, bin },
        }
    }

    pub fn account(&self, user: &str) -> Account {
        Account {
            user: user.into(),
            label: format!("{}({user})", self.name),
            kind: self.kind.clone(),
        }
    }

    fn container(&self) -> Result<(&str, &str)> {
        match &self.kind {
            Kind::Container { id, network } => Ok((id, network)),
            Kind::Mac { .. } => bail!("not a container"),
        }
    }

    /// The same machine as it is on link `n` of a chain, whose networks are `<scenario>-1`, `-2` and `-3`.
    pub fn link(&self, n: usize) -> Self {
        let mut it = self.clone();
        if let Kind::Container { network, .. } = &mut it.kind {
            network.push_str(&format!("-{n}"));
        }
        it
    }

    /// Its address on each of its networks.
    pub async fn addresses(&self) -> Result<Vec<(String, String)>> {
        let each =
            "{{range $name, $it := .NetworkSettings.Networks}}{{$name}} {{$it.IPAddress}}\n{{end}}";
        let out = docker(&["inspect", "-f", each, self.container()?.0]).await?;
        let pairs = out.lines().filter_map(|l| l.split_once(' '));
        Ok(pairs.map(|(n, a)| (n.into(), a.into())).collect())
    }

    pub async fn pause(&self) -> Result<()> {
        docker(&["pause", self.container()?.0]).await.map(drop)
    }

    pub async fn unpause(&self) -> Result<()> {
        docker(&["unpause", self.container()?.0]).await.map(drop)
    }

    pub async fn disconnect(&self) -> Result<()> {
        let (id, network) = self.container()?;
        docker(&["network", "disconnect", network, id])
            .await
            .map(drop)
    }

    pub async fn connect(&self) -> Result<()> {
        self.connect_with(&[]).await
    }

    /// On the same network with another address.
    pub async fn connect_as(&self, ip: &str) -> Result<()> {
        self.connect_with(&["--ip", ip]).await
    }

    async fn connect_with(&self, options: &[&str]) -> Result<()> {
        let (id, network) = self.container()?;
        // `connect` forgets the names compose gave the container unless they are given again.
        let alias = self
            .name
            .rsplit_once('-')
            .map_or(self.name.as_str(), |(_, a)| a);
        let connect = ["network", "connect", "--alias", alias];
        docker(&[&connect, options, &[network, id]].concat())
            .await
            .map(drop)
    }
}

impl Account {
    fn command(&self, script: &str) -> Command {
        match &self.kind {
            Kind::Container { id, .. } => {
                let mut c = Command::new("docker");
                c.args(["exec", "-i", "-u", &self.user]);
                let home = if self.user == "root" {
                    "/root".to_owned()
                } else {
                    format!("/home/{}", self.user)
                };
                c.args(["-e", &format!("HOME={home}"), "-w", "/", id]);
                // `docker exec` starts with whatever umask the daemon has, which may be none at all.
                c.args(["bash", "-c", &format!("umask 022; {script}")]);
                c
            }
            Kind::Mac { home, bin } => {
                let mut c = Command::new("/bin/bash");
                c.args(["-c", script])
                    .env_clear()
                    .env("HOME", home)
                    .env(
                        "PATH",
                        format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", bin.display()),
                    )
                    .current_dir(home);
                c
            }
        }
    }

    pub async fn sh(&self, script: &str) -> Result<Out> {
        self.feed(script, "").await
    }

    pub async fn feed(&self, script: &str, stdin: &str) -> Result<Out> {
        run(&mut self.command(script), stdin, Duration::from_secs(40))
            .await
            .with_context(|| format!("{}: {script}", self.label))
    }

    /// Output of a script that has to succeed.
    pub async fn ok(&self, script: &str) -> Result<String> {
        let out = self.sh(script).await?;
        if out.code != 0 {
            bail!(
                "{}: `{script}` exited {}: {}",
                self.label,
                out.code,
                out.all().trim()
            );
        }
        Ok(out.stdout)
    }

    pub async fn write(&self, path: &str, content: &str) -> Result<()> {
        let out = self
            .feed(
                &format!("mkdir -p \"$(dirname \"{path}\")\" && cat > \"{path}\""),
                content,
            )
            .await?;
        if out.code != 0 {
            bail!("{}: writing {path}: {}", self.label, out.stderr);
        }
        Ok(())
    }

    pub fn spawn(&self, script: &str) -> Result<Child> {
        Ok(self
            .command(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?)
    }

    /// Writes the config, without `state_dir`, which is always `~/state`.
    pub async fn configure(&self, config: &str) -> Result<()> {
        let home = self.ok("printf %s \"$HOME\"").await?;
        self.ok("mkdir -p \"$HOME/ws\"").await?;
        let config = format!(
            "state_dir = \"{home}/state\"\n{}",
            config.replace('~', &home)
        );
        self.write("$HOME/.config/switchboard/config.toml", &config)
            .await
    }

    pub async fn start(&self) -> Result<()> {
        self.start_with("").await
    }

    pub async fn start_with(&self, env: &str) -> Result<()> {
        self.ok(&format!(
            "cd \"$HOME\"; {env} nohup switchboard serve >>serve.log 2>&1 </dev/null & echo $! >\"$HOME/serve.pid\""
        ))
        .await?;
        let began = Instant::now();
        loop {
            // An exit status alone would pass a program that does nothing.
            if self
                .cli("status --json")
                .await?
                .stdout
                .contains("\"state\"")
            {
                return Ok(());
            }
            if !self.alive().await? {
                bail!(
                    "{}: serve exited before its engine answered `status`:\n{}",
                    self.label,
                    self.log().await
                );
            }
            if began.elapsed() > Duration::from_secs(10) {
                bail!(
                    "{}: serve runs but never answered `status`:\n{}",
                    self.label,
                    self.log().await
                );
            }
            tokio::time::sleep(TICK).await;
        }
    }

    pub async fn alive(&self) -> Result<bool> {
        // A zombie still takes a signal, so look at its state.
        Ok(self
            .sh("ps -o stat= -p \"$(cat \"$HOME/serve.pid\")\" | grep -qv Z")
            .await?
            .code
            == 0)
    }

    pub async fn pid(&self) -> Result<String> {
        Ok(self.ok("cat \"$HOME/serve.pid\"").await?.trim().to_owned())
    }

    async fn end(&self, signal: &str) -> Result<()> {
        self.ok(&format!("kill -{signal} \"$(cat \"$HOME/serve.pid\")\""))
            .await?;
        let began = Instant::now();
        while self.alive().await? {
            if began.elapsed() > Duration::from_secs(15) {
                bail!("{}: still running after SIG{signal}", self.label);
            }
            tokio::time::sleep(TICK).await;
        }
        Ok(())
    }

    pub async fn kill9(&self) -> Result<()> {
        self.end("KILL").await
    }

    pub async fn stop(&self) -> Result<()> {
        self.end("TERM").await
    }

    pub async fn log(&self) -> String {
        match self.sh("tail -n 40 \"$HOME/serve.log\" 2>/dev/null").await {
            Ok(out) => out.stdout,
            Err(error) => error.to_string(),
        }
    }

    pub async fn cli(&self, args: &str) -> Result<Out> {
        self.sh(&format!("switchboard {args}")).await
    }

    /// A request on the control socket of this account's engine.
    pub async fn control(&self, path: &str) -> Result<Value> {
        let out = self
            .ok(&format!(
                "s=\"$HOME/state/control.sock\"; [ -S \"$s\" ] || \
                 s=$(switchboard paths --json | grep -o '\"socket\":\"[^\"]*' | cut -d'\"' -f4); \
                 curl -sS -m 25 --unix-socket \"$s\" 'http://x{path}'"
            ))
            .await?;
        serde_json::from_str(&out)
            .with_context(|| format!("{}: GET {path} answered {out}", self.label))
    }

    pub async fn mcp(&self, url: &str, token: Option<&str>) -> Result<Mcp> {
        let token = token.unwrap_or_default();
        let mut child = self.spawn(&format!("exec sb-net probe mcp {url} {token}"))?;
        let stdin = child.stdin.take().context("no stdin")?;
        let lines = BufReader::new(child.stdout.take().context("no stdout")?).lines();
        let mut mcp = Mcp {
            child,
            stdin,
            lines,
            who: format!("{} → {url}", self.label),
        };
        mcp.line().await.context("the MCP client did not connect")?;
        Ok(mcp)
    }
}

/// A live MCP session, held by the probe on the machine.
pub struct Mcp {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    who: String,
}

impl Mcp {
    async fn line(&mut self) -> Result<Value> {
        let next = tokio::time::timeout(Duration::from_secs(30), self.lines.next_line())
            .await
            .with_context(|| format!("{}: no answer", self.who))??;
        match next {
            Some(line) => Ok(serde_json::from_str(&line)?),
            None => {
                let mut stderr = String::new();
                if let Some(mut pipe) = self.child.stderr.take() {
                    tokio::io::AsyncReadExt::read_to_string(&mut pipe, &mut stderr).await?;
                }
                bail!("{}: the client ended: {}", self.who, stderr.trim())
            }
        }
    }

    /// The whole tool result, errors included.
    pub async fn raw(&mut self, tool: &str, args: Value) -> Result<Value> {
        let line = format!("{}\n", json!({ "tool": tool, "args": args }));
        self.stdin.write_all(line.as_bytes()).await?;
        self.line().await
    }

    /// The structured result of a call that has to succeed.
    pub async fn call(&mut self, tool: &str, args: Value) -> Result<Value> {
        let answer = self.raw(tool, args.clone()).await?;
        if answer["isError"] == true || !answer["failed"].is_null() {
            bail!("{}: {tool} {args} failed: {answer}", self.who);
        }
        Ok(answer["structuredContent"].clone())
    }

    /// What a refused call says.
    pub async fn refusal(&mut self, tool: &str, args: Value) -> Result<String> {
        let answer = self.raw(tool, args.clone()).await?;
        if answer["isError"] != true && answer["failed"].is_null() {
            bail!(
                "{}: {tool} {args} should have been refused: {answer}",
                self.who
            );
        }
        Ok(answer.to_string())
    }

    pub async fn start(&mut self, args: Value) -> Result<String> {
        let started = self.call("start", args).await?;
        Ok(started["session"]
            .as_str()
            .with_context(|| format!("no session name in {started}"))?
            .to_owned())
    }

    /// Waits until the session is in `state` and returns that answer.
    pub async fn wait_for(&mut self, session: &str, state: &str, limit: Duration) -> Result<Value> {
        let began = Instant::now();
        loop {
            let answer = self
                .raw(
                    "wait",
                    json!({ "session": session, "seconds": 2, "cursor": 0 }),
                )
                .await?;
            // A parked session is an idle one with no process.
            let now = &answer["structuredContent"]["state"];
            if now == state || (state == "idle" && now == "parked") {
                return Ok(answer["structuredContent"].clone());
            }
            if began.elapsed() > limit {
                bail!("{}: {session} never became {state}: {answer}", self.who);
            }
            tokio::time::sleep(TICK).await;
        }
    }

    pub async fn rows(&mut self) -> Result<Vec<Value>> {
        let listed = self.call("sessions", json!({})).await?;
        Ok(listed["sessions"].as_array().cloned().unwrap_or_default())
    }
}
