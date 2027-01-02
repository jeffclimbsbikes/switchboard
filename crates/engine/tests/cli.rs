//! The built program, run as a person or the Mac app would run it. The engine behind the control socket is
//! the real server over stand-in parts.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use serde_json::{Value, json};
use switchboard::{api, link, types};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use link::{ControlRequest, Sibling, Upstream, UpstreamState};
use testing::{StubCore, StubLinks, machine, row, script};
use types::SessionState;

struct Home {
    /// Short, so the control socket's path fits what the system allows.
    dir: tempfile::TempDir,
}

struct Ran {
    code: i32,
    out: String,
    err: String,
}

impl Home {
    fn new() -> Self {
        Self {
            dir: tempfile::Builder::new()
                .prefix("sb")
                .tempdir_in("/tmp")
                .unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn file(&self, name: &str, content: &str) -> PathBuf {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    /// A home with nothing of the person running the tests in it.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_switchboard"));
        command
            .args(args)
            .current_dir(self.dir.path())
            .env_clear()
            .env("HOME", self.dir.path())
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/sh")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }

    async fn run_with(&self, mut command: Command, input: &str) -> Ran {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let _ = stdin.write_all(input.as_bytes()).await;
        drop(stdin);
        let output =
            tokio::time::timeout(std::time::Duration::from_secs(60), child.wait_with_output())
                .await
                .expect("the command ends")
                .unwrap();
        Ran {
            code: output.status.code().unwrap_or(-1),
            out: String::from_utf8_lossy(&output.stdout).into_owned(),
            err: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    async fn run(&self, args: &[&str]) -> Ran {
        self.run_with(self.command(args), "").await
    }

    fn config(&self, extra: &str) -> String {
        let text = format!(
            "{extra}\n[agents.claude]\ndriver = \"claude\"\nexecutable = \"/bin/sh\"\n[workspaces]\nws = \"{}\"\n",
            self.dir.path().display()
        );
        self.file("config.toml", &text).display().to_string()
    }

    async fn engine(&self) -> (Arc<StubCore>, Arc<StubLinks>, switchboard::control::Control) {
        let config = switchboard::config::parse::load(Path::new(
            &self.config(&format!("state_dir = \"{}\"", self.path("state").display())),
        ))
        .unwrap();
        let core = Arc::new(StubCore::default());
        let links = Arc::new(StubLinks::default());
        let control = switchboard::control::open(switchboard::control::Options {
            config: Arc::new(config),
            config_path: self.path("config.toml"),
            core: core.clone(),
            links: links.clone(),
            problems: Box::new(Vec::new),
            service: false,
            restart: Box::new(|| {}),
        })
        .await
        .unwrap();
        (core, links, control)
    }
}

#[tokio::test]
async fn help_and_version_succeed_and_name_the_commands() {
    let home = Home::new();
    for args in [&["--help"][..], &["-h"], &[]] {
        let ran = home.run(args).await;
        assert_eq!(ran.code, 0, "{args:?}");
        for command in [
            "serve", "stdio", "check", "setup", "grants", "archive", "add",
        ] {
            assert!(ran.out.contains(command), "{command} in {args:?}");
        }
    }
    let ran = home.run(&["--version"]).await;
    assert_eq!(ran.out.trim(), switchboard::VERSION);
}

#[tokio::test]
async fn an_unknown_command_exits_2_and_an_unknown_option_1() {
    let home = Home::new();
    let ran = home.run(&["frobnicate", "--config", "x"]).await;
    assert_eq!(ran.code, 2);
    assert!(ran.err.contains("usage: switchboard"), "{}", ran.err);
    let ran = home.run(&["check", "--frobnicate"]).await;
    assert_eq!(ran.code, 1);
    assert!(ran.err.contains("--frobnicate"));
}

#[tokio::test]
async fn a_config_that_cannot_be_used_is_said_and_exits_1() {
    let home = Home::new();
    for command in ["serve", "check", "grants"] {
        let ran = home.run(&[command, "--config", "nowhere.toml"]).await;
        assert_eq!(ran.code, 1);
        assert!(ran.err.contains("nowhere.toml"), "{}", ran.err);
    }
    home.file(".config/switchboard/config.toml", "nonsense = [");
    let ran = home.run(&["check"]).await;
    assert_eq!(ran.code, 1);
    assert!(ran.err.contains("TOML"), "{}", ran.err);
    let bad = home.file("bad.toml", "max_wait = \"soon\"\n[agents]\n");
    let mut command = home.command(&["serve"]);
    command.env("SWITCHBOARD_CONFIG", bad);
    let ran = home.run_with(command, "").await;
    assert_eq!(ran.code, 1);
    assert!(
        ran.err.contains("  max_wait: ") && ran.err.contains("  agents: "),
        "{}",
        ran.err
    );
}

#[tokio::test]
async fn check_says_what_is_there_and_fails_for_what_is_not() {
    let home = Home::new();
    let config = home.config("");
    let ran = home.run(&["check", "--config", &config]).await;
    assert_eq!(ran.code, 0, "{}{}", ran.out, ran.err);
    assert!(ran.out.contains("agent claude: claude → /bin/sh ✓"));
    assert!(ran.out.contains("workspace ws: "));
    assert!(ran.out.contains("auth: none · listen 127.0.0.1:8787"));
    let config = home.config(
        "[agents.other]\ndriver = \"acp\"\ncommand = [\"switchboard-no-such-agent\"]\n[agents.f]\ndriver = \"fake\"",
    );
    let ran = home.run(&["check", "--config", &config]).await;
    assert_eq!(ran.code, 1);
    assert!(
        ran.out
            .contains("agent other: acp → switchboard-no-such-agent ✗ not found")
    );
    assert!(ran.out.contains("agent f: fake\n"));
    let gone = home.file(
        "gone.toml",
        "[agents.f]\ndriver = \"fake\"\n[workspaces]\ngone = \"/no/such/folder\"\n",
    );
    let ran = home
        .run(&["check", "-c", &gone.display().to_string()])
        .await;
    assert_eq!(ran.code, 1);
    assert!(
        ran.out
            .contains("workspace gone: /no/such/folder ✗ missing")
    );
}

#[tokio::test]
async fn paths_answers_without_a_usable_config() {
    let home = Home::new();
    let ran = home.run(&["paths", "--json"]).await;
    assert_eq!(ran.code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&ran.out).unwrap(),
        json!({
            "config": home.path(".config/switchboard/config.toml"),
            "configExists": false,
            "stateDir": home.path(".local/state/switchboard"),
            "socket": home.path(".local/state/switchboard/control.sock"),
        })
    );
    for broken in [
        "state_dir = \"~/elsewhere\"",
        "state_dir = '~/elsewhere'\n[agents.x]\ndriver = \"cl\n",
    ] {
        home.file("partial.toml", broken);
        let ran = home.run(&["paths", "--config", "partial.toml"]).await;
        let body: Value = serde_json::from_str(&ran.out).unwrap();
        assert_eq!(body["stateDir"], json!(home.path("elsewhere")), "{broken}");
        assert_eq!(body["configExists"], true);
    }
}

#[tokio::test]
async fn init_writes_a_config_that_parses_once() {
    let home = Home::new();
    let agent = script(&home.path(""), "claude", "exit 0");
    std::fs::create_dir_all(home.path(".local/bin")).unwrap();
    std::fs::rename(&agent, home.path(".local/bin/claude")).unwrap();
    // The login shell knows where the second one is.
    std::fs::create_dir(home.path("nvm")).unwrap();
    let opencode = script(&home.path("nvm"), "opencode", "exit 0");
    let shell = script(
        &home.path(""),
        "login",
        &format!(
            "PATH='{}':$PATH; export PATH\neval \"$2\"",
            home.path("nvm").display()
        ),
    );
    std::fs::create_dir(home.path("My Project")).unwrap();
    std::fs::create_dir(home.path("notes")).unwrap();
    let mut command = home.command(&[
        "init",
        "--workspace",
        "My Project",
        "--workspace",
        "notes",
        "--owner",
        "alex@example.com",
        "--json",
    ]);
    command.env("SHELL", &shell);
    let ran = home.run_with(command, "").await;
    assert_eq!(ran.code, 0, "{}", ran.err);
    let config = home.path(".config/switchboard/config.toml");
    let body: Value = serde_json::from_str(&ran.out).unwrap();
    let folder = |name: &str| std::fs::canonicalize(home.path("")).unwrap().join(name);
    assert_eq!(body["config"], json!(config));
    assert_eq!(
        body["agents"],
        json!([
            {"id": "claude", "driver": "claude", "executable": home.path(".local/bin/claude")},
            {"id": "opencode", "driver": "acp", "executable": opencode},
        ])
    );
    assert_eq!(
        body["workspaces"],
        json!([
            {"id": "My-Project", "path": folder("My Project")},
            {"id": "notes", "path": folder("notes")},
        ])
    );
    let written = std::fs::read_to_string(&config).unwrap();
    assert!(
        written.starts_with("listen = \"127.0.0.1:8787\"\nowner = \"alex@example.com\"\n"),
        "{written}"
    );
    let parsed = switchboard::config::parse::parse(&written).unwrap();
    assert_eq!(parsed.agents.len(), 2);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&config).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let again = home.run(&["init", "--workspace", "notes"]).await;
    assert_eq!((again.code, again.out.as_str()), (1, ""));
    assert!(again.err.contains("already exists"));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), written);
}

#[tokio::test]
async fn init_writes_nothing_without_an_agent_or_a_folder() {
    let home = Home::new();
    let one_sentence = |ran: &Ran| {
        assert_eq!((ran.code, ran.out.as_str()), (1, ""));
        assert_eq!(ran.err.trim_end().lines().count(), 1, "{}", ran.err);
        assert!(ran.err.trim_end().ends_with('.'), "{}", ran.err);
    };
    let ran = home.run(&["init", "--config", "new.toml", "--json"]).await;
    one_sentence(&ran);
    // The usual places outside the home may hold a real agent on the machine running this.
    if !Path::new("/opt/homebrew/bin/claude").exists()
        && !Path::new("/opt/homebrew/bin/opencode").exists()
        && !Path::new("/usr/local/bin/claude").exists()
        && !Path::new("/usr/local/bin/opencode").exists()
    {
        let ran = home
            .run(&["init", "--config", "new.toml", "--workspace", "."])
            .await;
        one_sentence(&ran);
        assert!(ran.err.contains("Nothing was written"));
    }
    let ran = home
        .run(&["init", "--config", "new.toml", "--workspace", "gone"])
        .await;
    one_sentence(&ran);
    assert!(ran.err.contains("gone is not a folder"));
    assert!(!home.path("new.toml").exists());
}

#[tokio::test]
async fn commands_for_the_engine_exit_3_when_none_is_running() {
    let home = Home::new();
    for args in [
        &["status"][..],
        &["status", "--json"],
        &["machines"],
        &["machines", "remove", "mini"],
        &["add", "mini.local"],
        &["control"],
        &["control", "open"],
        &["control", "allow"],
        &["control", "leave"],
    ] {
        let ran = home.run(args).await;
        assert_eq!(ran.code, 3, "{args:?}: {}", ran.err);
        assert!(ran.err.contains("not running"));
    }
}

#[tokio::test]
async fn status_prints_the_engines_body_or_a_readable_form() {
    let home = Home::new();
    let (core, _, _control) = home.engine().await;
    let mut session = row("heron", SessionState::Working, "2026-01-05T09:00:00.000Z");
    session.title = "tidy \u{1b}[2J the shed".into();
    core.set_rows(vec![session]);
    let config = home.path("config.toml").display().to_string();
    let ran = home.run(&["status", "--json", "--config", &config]).await;
    assert_eq!(ran.code, 0, "{}", ran.err);
    let body: Value = serde_json::from_str(&ran.out).unwrap();
    assert_eq!(body["counts"]["working"], 1);
    let ran = home.run(&["status", "--config", &config]).await;
    assert!(ran.out.contains("running"), "{}", ran.out);
    assert!(ran.out.contains("0 need you · 1 working · 0 idle"));
    assert!(
        ran.out
            .contains("heron  working  claude  tidy  [2J the shed")
    );
    assert!(!ran.out.contains('\u{1b}'));
}

#[tokio::test]
async fn machines_are_listed_added_and_removed() {
    let home = Home::new();
    let (_, links, _control) = home.engine().await;
    let config = home.path("config.toml").display().to_string();
    let with = |args: &[&str]| {
        let mut all = args.to_vec();
        all.extend(["--config", &config]);
        home.command(&all)
    };
    let ran = home.run_with(with(&["machines"]), "").await;
    assert!(
        ran.out.contains("No machines yet"),
        "{}{}",
        ran.out,
        ran.err
    );

    let ran = home
        .run_with(with(&["add", "mini.local"]), "GOOD-CODE\n")
        .await;
    assert_eq!(ran.code, 0, "{}", ran.err);
    assert!(ran.err.contains("Waiting for a yes on mini"));
    assert!(
        ran.out
            .contains("Connected to mini. Its agents: mini/claude")
    );
    assert_eq!(links.calls(), ["add mini.local GOOD-CODE", "added p1"]);

    let ran = home.run_with(with(&["add", "mini.local"]), "BAD\n").await;
    assert_eq!(ran.code, 1);
    assert!(ran.err.contains("Not added: that code is wrong"));
    let ran = home.run_with(with(&["add", "mini.local"]), "").await;
    assert_eq!(ran.code, 1);
    let ran = home.run_with(with(&["add"]), "GOOD-CODE\n").await;
    assert_eq!(ran.code, 2);

    *links.machines.lock().unwrap() = vec![machine("mini", true), machine("attic", false)];
    let ran = home.run_with(with(&["machines"]), "").await;
    assert!(ran.out.contains("mini  mini.example.com:8788  answering"));
    assert!(ran.out.contains("not answering (connection refused)"));
    let ran = home.run_with(with(&["machines", "--json"]), "").await;
    assert_eq!(
        serde_json::from_str::<Value>(&ran.out).unwrap()[1]["name"],
        "attic"
    );
    let ran = home
        .run_with(with(&["machines", "remove", "mini"]), "")
        .await;
    assert_eq!((ran.code, ran.out.trim()), (0, "Removed mini."));
    let ran = home
        .run_with(with(&["machines", "remove", "mini"]), "")
        .await;
    assert_eq!(ran.code, 1);
    assert!(ran.err.contains("no machine \"mini\""), "{}", ran.err);
}

#[tokio::test]
async fn status_and_control_name_the_other_machines_of_the_main_one() {
    let home = Home::new();
    let (_, links, _control) = home.engine().await;
    let config = home.path("config.toml").display().to_string();
    let run = async |command: &str| {
        let command = home.command(&[command, "--config", &config]);
        home.run_with(command, "").await.out
    };
    let sibling = |name: &str, online| Sibling {
        name: name.into(),
        online,
    };
    let many: Vec<_> = (0..15).map(|i| sibling(&format!("m{i}"), true)).collect();
    for (others, expected) in [
        (None, Some("not known")),
        (Some(vec![]), None),
        (
            Some(vec![sibling("office", true), sibling("studio", false)]),
            Some("office (online), studio (offline)"),
        ),
        (Some(many), Some("m11 (online), 3 more")),
    ] {
        links.upstream.lock().unwrap().upstream = Some(Upstream {
            name: "laptop".into(),
            owner: None,
            account: "alex".into(),
            since: String::new(),
            connected: others.is_some(),
            others,
            reason: None,
            above: None,
        });
        for (command, label) in [
            ("status", "  its other machines: "),
            ("control", "Its other machines: "),
        ] {
            let out = run(command).await;
            let line = out.lines().find(|l| l.contains("other machines"));
            match expected {
                Some(expected) => {
                    let line = line.unwrap_or_else(|| panic!("{command}: {out}"));
                    assert!(line.starts_with(label) && line.contains(expected), "{out}");
                }
                None => assert_eq!(line, None, "{command}"),
            }
        }
    }
}

#[tokio::test]
async fn control_shows_a_code_answers_who_asks_and_leaves() {
    let home = Home::new();
    let (_, links, _control) = home.engine().await;
    let config = home.path("config.toml").display().to_string();
    let run = |args: &[&str]| {
        let mut all = args.to_vec();
        all.extend(["--config", &config]);
        let command = home.command(&all);
        home.run_with(command, "")
    };
    let ran = run(&["control"]).await;
    assert_eq!(
        ran.out.trim(),
        "Nobody controls this machine.",
        "{}",
        ran.err
    );
    let ran = run(&["control", "allow"]).await;
    assert_eq!(ran.code, 1);
    assert!(ran.err.contains("Nobody is asking"));

    let ran = run(&["control", "open"]).await;
    assert!(ran.out.contains("Code: ABCD-EFGH-JKMN"));
    assert!(ran.out.contains("switchboard add mini.local:8788"));

    let asked = |links: &StubLinks| {
        *links.upstream.lock().unwrap() = UpstreamState {
            request: Some(ControlRequest {
                id: "r1".into(),
                name: "laptop".into(),
                owner: Some("alex@example.com".into()),
                account: "alex".into(),
                from: "192.0.2.7".into(),
                above: Vec::new(),
                partial: false,
            }),
            ..UpstreamState::default()
        };
    };
    asked(&links);
    let ran = run(&["control"]).await;
    assert!(
        ran.out
            .contains("laptop (alex@example.com), account alex at 192.0.2.7")
    );
    let ran = run(&["control", "allow"]).await;
    assert_eq!(
        ran.out.trim(),
        "Allowed laptop (alex@example.com).\nlaptop will control this machine, and so can whoever controls laptop, now or later."
    );
    asked(&links);
    let ran = run(&["control", "deny", "--json"]).await;
    assert_eq!(serde_json::from_str::<Value>(&ran.out).unwrap(), json!({}));
    assert_eq!(links.calls(), ["answer r1 true", "answer r1 false"]);
    let ran = run(&["control", "leave"]).await;
    assert_eq!(ran.code, 0);
    assert!(ran.out.contains("no longer controlled"));
    assert!(ran.out.contains("not undone"));
}
