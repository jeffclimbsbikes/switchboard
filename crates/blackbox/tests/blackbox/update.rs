//! The program is replaced while an engine runs from it, as another person's update does. The test stands in
//! for the service manager.

use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use blackbox::{EXIT_OK, Mcp, Proc, Sandbox, ask, free_port, status, try_ask, until};
use serde_json::json;

const LOOK_MS: u64 = 200;
/// As launchd and systemd start it.
const SERVICE: [(&str, &str); 2] = [("SWITCHBOARD_SERVICE", "1"), ("SHELL", "/bin/sh")];

struct Installed {
    sandbox: Sandbox,
    program: PathBuf,
    config: String,
    url: String,
}

impl Installed {
    /// Runs from `program`, which `place` makes lead to a copy of the program.
    fn new(program: &str, place: impl FnOnce(&Sandbox)) -> Self {
        let sandbox = Sandbox::new();
        place(&sandbox);
        let port = free_port();
        let over = json!({
            "agents": { "fake": { "driver": "fake" } },
            "link": { "name": "mini", "listen": format!("127.0.0.1:{}", free_port()) },
        });
        Self {
            program: sandbox.root.join(program),
            config: sandbox.write_config(&sandbox.settings(port, over)),
            url: format!("http://127.0.0.1:{port}"),
            sandbox,
        }
    }

    fn plain() -> Self {
        Self::new("bin/switchboard", |s| {
            drop(s.copy_program("bin/switchboard", None))
        })
    }

    fn args(&self) -> [String; 5] {
        let look = LOOK_MS.to_string();
        ["serve", "--config", &self.config, "--look-every", &look].map(String::from)
    }

    async fn start(&self) -> Proc {
        let args = self.args();
        let args = args.each_ref().map(String::as_str);
        let engine = self.sandbox.spawn_at(&self.program, &args, &SERVICE);
        self.up().await;
        engine
    }

    /// A Mac checks a program it has not seen before, which takes seconds, so this and `says` are patient.
    async fn up(&self) {
        let socket = self.sandbox.socket();
        until("the engine", 60_000, async || {
            try_ask(&socket, "GET", "/v1/status").await.ok().map(drop)
        })
        .await;
    }

    async fn stays(&self, engine: &Proc) {
        blackbox::sleep(LOOK_MS * 15).await;
        assert_eq!(engine.result(), None, "{}", self.log(engine));
        assert_eq!(
            status(&self.sandbox.socket()).await["pid"],
            json!(engine.pid())
        );
    }

    async fn says(&self, engine: &Proc, what: &str) {
        until(what, 60_000, async || {
            self.log(engine).contains(what).then_some(())
        })
        .await;
    }

    /// The old engine ends by itself, and the next one is content with what it was started from.
    async fn is_replaced(&self, engine: &Proc) {
        assert_eq!(engine.exited_within(60_000).await, EXIT_OK);
        let log = self.log(engine);
        assert!(log.contains("this program was replaced"), "{log}");
        let next = self.start().await;
        self.stays(&next).await;
    }

    /// A Mac service writes its own log.
    fn log(&self, engine: &Proc) -> String {
        let file = self.sandbox.at("home/Library/Logs/Switchboard/engine.log");
        engine.output() + &std::fs::read_to_string(file).unwrap_or_default()
    }
}

#[tokio::test]
async fn a_new_file_in_its_place_ends_the_engine_once_its_turn_is_done() {
    let installed = Installed::plain();
    let engine = installed.start().await;
    let client = Mcp::connect(&installed.url, None).await;
    let started = client
        .call("start", json!({ "prompt": "slow 600000" }))
        .await;
    assert!(!started.is_error, "{}", started.text);

    let new = installed.sandbox.copy_program("new", None);
    std::fs::rename(new, &installed.program).unwrap();
    installed.says(&engine, "was replaced").await;
    installed.stays(&engine).await;
    let seen = status(&installed.sandbox.socket()).await;
    assert_eq!(seen["state"], "running", "{seen}");
    assert_eq!(seen["counts"]["working"], 1, "{seen}");

    let session = started.data["session"].as_str().unwrap();
    let stop = json!({ "session": session, "mode": "interrupt" });
    assert!(!client.call("stop", stop).await.is_error);
    drop(client);
    installed.is_replaced(&engine).await;
    let log = installed.log(&engine);
    assert!(!log.contains("interrupted"), "{log}");
    // The conversation is there and was not told to carry on.
    let client = Mcp::connect(&installed.url, None).await;
    let sessions = client.call("sessions", json!({})).await;
    assert_eq!(
        sessions.data["sessions"][0]["state"], "parked",
        "{}",
        sessions.data
    );
}

#[tokio::test]
async fn a_homebrew_upgrade_that_moves_the_links_is_noticed() {
    let installed = Installed::new("opt/switchboard/bin/switchboard", |sandbox| {
        sandbox.copy_program("Cellar/switchboard/1/bin/switchboard", None);
        sandbox.dir("opt");
        symlink(
            "../Cellar/switchboard/1",
            sandbox.root.join("opt/switchboard"),
        )
        .unwrap();
    });
    let engine = installed.start().await;
    let root = &installed.sandbox.root;
    installed
        .sandbox
        .copy_program("Cellar/switchboard/2/bin/switchboard", None);
    installed.stays(&engine).await;
    std::fs::remove_file(root.join("opt/switchboard")).unwrap();
    symlink("../Cellar/switchboard/2", root.join("opt/switchboard")).unwrap();
    std::fs::remove_dir_all(root.join("Cellar/switchboard/1")).unwrap();
    installed.is_replaced(&engine).await;
}

#[tokio::test]
async fn a_folder_that_is_gone_for_a_while_and_then_new_is_noticed() {
    let installed = Installed::new("App.app/Contents/Helpers/switchboard", |sandbox| {
        sandbox.copy_program("App.app/Contents/Helpers/switchboard", None);
    });
    let engine = installed.start().await;
    let root = &installed.sandbox.root;
    std::fs::rename(root.join("App.app"), root.join("old")).unwrap();
    installed.stays(&engine).await;
    installed
        .sandbox
        .copy_program("new/Contents/Helpers/switchboard", None);
    std::fs::rename(root.join("new"), root.join("App.app")).unwrap();
    std::fs::remove_dir_all(root.join("old")).unwrap();
    installed.is_replaced(&engine).await;
}

#[tokio::test]
async fn a_tarball_unpacked_over_it_is_noticed() {
    let installed = Installed::plain();
    let engine = installed.start().await;
    let root = &installed.sandbox.root;
    installed
        .sandbox
        .copy_program("release/bin/switchboard", None);
    let tar = |args: &[&str], dir: &Path| {
        let done = Command::new("tar")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(done.success());
    };
    tar(&["-czf", "../new.tar.gz", "bin"], &root.join("release"));
    tar(&["-xzf", "new.tar.gz"], root);
    installed.is_replaced(&engine).await;
}

#[tokio::test]
async fn part_of_a_program_or_one_that_fails_changes_nothing_until_a_good_one_comes() {
    let installed = Installed::plain();
    let engine = installed.start().await;
    let sandbox = &installed.sandbox;
    let warned = async |times: usize| {
        until("a warning", 60_000, async || {
            let log = installed.log(&engine);
            (log.matches("the old one keeps running").count() == times).then_some(())
        })
        .await;
        installed.stays(&engine).await;
    };
    let whole = std::fs::metadata(&installed.program).unwrap().len();
    for (n, bytes) in [whole / 2, whole - 1].into_iter().enumerate() {
        let part = sandbox.copy_program("part", Some(bytes));
        std::fs::rename(part, &installed.program).unwrap();
        warned(n + 1).await;
    }
    let fails = sandbox.script("fails", "echo 'cannot load a library' >&2; exit 127");
    std::fs::rename(fails, &installed.program).unwrap();
    warned(3).await;

    let good = sandbox.copy_program("good", None);
    std::fs::rename(good, &installed.program).unwrap();
    installed.is_replaced(&engine).await;
}

#[tokio::test]
async fn a_config_the_new_program_refuses_keeps_the_old_one_running() {
    let installed = Installed::plain();
    let engine = installed.start().await;
    let config = std::fs::read_to_string(&installed.config).unwrap();
    std::fs::write(&installed.config, "listen = 1\n").unwrap();
    let new = installed.sandbox.copy_program("new", None);
    std::fs::rename(new, &installed.program).unwrap();
    installed.says(&engine, "does not accept the config").await;
    installed.stays(&engine).await;
    std::fs::write(&installed.config, config).unwrap();
    installed.is_replaced(&engine).await;
}

#[tokio::test]
async fn a_code_someone_is_typing_over_is_not_cut_off() {
    let installed = Installed::plain();
    let engine = installed.start().await;
    let socket = installed.sandbox.socket();
    let (code, invitation) = ask(&socket, "POST", "/v1/upstream/invitation").await;
    assert_eq!(code, 200, "{invitation}");
    let new = installed.sandbox.copy_program("new", None);
    std::fs::rename(new, &installed.program).unwrap();
    installed.says(&engine, "was replaced").await;
    installed.stays(&engine).await;
    // Answers without a body.
    let _ = try_ask(&socket, "DELETE", "/v1/upstream/invitation").await;
    installed.is_replaced(&engine).await;
}

#[tokio::test]
async fn an_engine_that_nothing_would_start_again_does_not_even_look() {
    let installed = Installed::plain();
    let args = installed.args();
    let args = args.each_ref().map(String::as_str);
    let engine = installed
        .sandbox
        .spawn_at(&installed.program, &args, &[("SHELL", "/bin/sh")]);
    installed.up().await;
    let asked = installed.sandbox.at("asked");
    let body = format!("echo \"$1\" >> '{asked}'; echo 9.9.9");
    let new = installed.sandbox.script("new", &body);
    std::fs::rename(new, &installed.program).unwrap();
    installed.stays(&engine).await;
    assert!(!Path::new(&asked).exists());
}
