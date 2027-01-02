//! `switchboard setup` as a person meets it: the built program in a pseudo-terminal, with a home of its
//! own, stand-ins for the service manager, and a stand-in engine on the control socket.

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{LocalModes, Winsize, tcgetattr, tcsetwinsize};

const ENTER: &str = "\r";
const DOWN: &str = "\x1b[B";
const CTRL_C: &str = "\x03";
const LIMIT: Duration = Duration::from_secs(30);

fn wait_for<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + LIMIT;
    loop {
        if let Some(found) = found() {
            return found;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn program(path: &Path, body: &str) {
    // Written by another process, so no thread's fork holds it open for writing when it is run.
    let mut writer = Command::new("sh")
        .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let text = format!("#!/bin/sh\n{body}\n");
    writer
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    assert!(writer.wait().unwrap().success());
}

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Self {
        // Short, because a socket path may only be about a hundred bytes.
        let dir = tempfile::Builder::new()
            .prefix("sb-")
            .tempdir_in("/tmp")
            .unwrap();
        let home = Self { dir };
        for folder in ["bin", "code/app/.git", "Switchboard.app"] {
            std::fs::create_dir_all(home.path(folder)).unwrap();
        }
        let seen = home.path("calls");
        let note = format!("echo \"$(basename \"$0\") $*\" >> '{}'", seen.display());
        let at = home.dir.path().display();
        program(
            &home.path("bin/claude"),
            "echo '{\"loggedIn\": true, \"email\": \"sam@example.com\"}'",
        );
        program(&home.path("bin/opencode"), "exit 0");
        program(
            &home.path("bin/systemctl"),
            &format!(
                "{note}\ncase \"$2 $3\" in\n\
                 'is-enabled switchboard.service') test -f '{at}/enabled' ;;\n\
                 is-enabled*|is-active*) exit 1 ;;\n\
                 'enable switchboard.service') : > '{at}/enabled' ;;\n\
                 esac"
            ),
        );
        program(
            &home.path("bin/loginctl"),
            &format!(
                "{note}\ncase $1 in\n\
                 enable-linger) : > '{at}/linger' ;;\n\
                 show-user) if test -f '{at}/linger'; then echo Linger=yes; else echo Linger=no; fi ;;\n\
                 esac"
            ),
        );
        program(&home.path("bin/open"), &note);
        program(
            &home.path("bin/journalctl"),
            "echo 'cannot lock the state directory: Permission denied'",
        );
        home
    }

    fn path(&self, rest: &str) -> PathBuf {
        self.dir.path().join(rest)
    }

    fn config(&self) -> PathBuf {
        self.path(".config/switchboard/config.toml")
    }

    fn read(&self, rest: &str) -> String {
        std::fs::read_to_string(self.path(rest)).unwrap_or_default()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.switchboard(&["setup"]);
        command.args(args);
        command
    }

    fn switchboard(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_switchboard"));
        command
            .args(args)
            .env_clear()
            .env("HOME", self.dir.path())
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("SHELL", "/bin/sh")
            .env("TERM", "xterm")
            .env("SWITCHBOARD_CONFIG", self.config())
            .env("SWITCHBOARD_APP", self.path("Switchboard.app"))
            .current_dir(self.dir.path());
        command
    }
}

/// The program on the other side of a terminal of a given width.
struct Terminal {
    child: Child,
    keys: File,
    slave: File,
    output: Arc<Mutex<Vec<u8>>>,
    read: usize,
}

impl Terminal {
    fn start(mut command: Command, columns: u16) -> Self {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let name = ptsname(&master, Vec::new()).unwrap();
        let slave = File::options()
            .read(true)
            .write(true)
            .open(name.to_str().unwrap())
            .unwrap();
        let size = Winsize {
            ws_row: 60,
            ws_col: columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(&slave, size).unwrap();
        let child = command
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave.try_clone().unwrap())
            .spawn()
            .unwrap();
        let keys = File::from(master);
        let mut screen = keys.try_clone().unwrap();
        let output = Arc::new(Mutex::new(Vec::new()));
        let filled = output.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n @ 1..) = screen.read(&mut chunk) {
                filled.lock().unwrap().extend_from_slice(&chunk[..n]);
            }
        });
        Self {
            child,
            keys,
            slave,
            output,
            read: 0,
        }
    }

    fn raw(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    /// Everything printed, without escape sequences.
    fn text(&self) -> String {
        plain(&self.raw())
    }

    /// Waits for `wanted` after what was waited for before.
    fn expect(&mut self, wanted: &str) {
        let end = Instant::now() + LIMIT;
        loop {
            let text = self.text();
            if let Some(at) = text.get(self.read..).and_then(|t| t.find(wanted)) {
                self.read += at + wanted.len();
                return;
            }
            assert!(Instant::now() < end, "no {wanted:?} in:\n{text}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn send(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).unwrap();
    }

    fn exit(&mut self) -> i32 {
        let status = wait_for("the program to end", || self.child.try_wait().unwrap());
        status.code().unwrap_or(-1)
    }

    fn cooked(&self) -> bool {
        let modes = tcgetattr(&self.slave).unwrap().local_modes;
        modes.contains(LocalModes::ICANON | LocalModes::ECHO)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn plain(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                chars.by_ref().find(|c| c.is_ascii_alphabetic());
            }
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// What the 0.1.0 engine says of itself, which has no `machines`.
const OLD_STATUS: &str = r#"{"api":1,"version":"0.1.0","pid":9,"service":true,"state":"running"}"#;

/// Answers the control socket like an engine that someone is about to ask to control.
fn engine(home: &Home) -> Arc<Mutex<Vec<String>>> {
    let dir = home.path(".local/state/switchboard");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let listener = UnixListener::bind(dir.join("control.sock")).unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let (old, restarted) = (home.path("old"), home.path("restarted"));
    let slow = home.path("slow");
    std::thread::spawn(move || {
        let mut looks = 0;
        let mut pid = 1;
        // From the restart on: how long the old one still answers, and then how long nothing does.
        let mut slow_restart = None;
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 4096];
            let (line, body) = loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                request.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&request).into_owned();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .map_or(0, |l| l.parse().unwrap());
                    if body.len() >= length {
                        let line = head.lines().next().unwrap().to_owned();
                        break (line, body.to_owned());
                    }
                }
                if n == 0 {
                    break (String::new(), String::new());
                }
            };
            let call = line.trim_end_matches(" HTTP/1.1").to_owned();
            seen.lock().unwrap().push(format!("{call} {body}"));
            let invitation = r#"{"address":"mini.local:8788","code":"7F3K-92QM-XD4T","expiresAt":"2099-01-01T00:00:00Z"}"#;
            if call == "POST /v1/restart" {
                pid += 1;
                let times = std::fs::read_to_string(&slow).ok().and_then(|text| {
                    let (old, silent) = text.split_once(' ')?;
                    Some((old.parse().ok()?, silent.parse().ok()?))
                });
                slow_restart = times.map(|(old, silent): (u64, u64)| {
                    let gone = Instant::now() + Duration::from_secs(old);
                    (gone, gone + Duration::from_secs(silent))
                });
            }
            let mut answering = pid;
            if call == "GET /v1/status"
                && let Some((gone, back)) = slow_restart
            {
                if Instant::now() < gone {
                    answering = pid - 1;
                } else if Instant::now() < back {
                    continue;
                }
            }
            let status = r#"{"api":1,"version":"0.1.0","pid":PID,"startedAt":"","service":true,"state":"running","dashboardUrl":null,"counts":{"working":0,"needsYou":0,"idle":0},"sessions":[],"machines":[]}"#;
            let mut http = "200 OK";
            let answer = match call.as_str() {
                "GET /v1/status" if old.exists() && !restarted.exists() => OLD_STATUS.to_owned(),
                "GET /v1/status" => status.replace("PID", &answering.to_string()),
                "POST /v1/upstream/invitation" => invitation.to_owned(),
                "POST /v1/machines" if !body.contains("code") => r#"{"state":"code_needed"}"#.to_owned(),
                "POST /v1/machines" if body.contains("old.local") && body.contains(r#""replace":false"#) => {
                    http = "409 Conflict";
                    r#"{"error":"name_taken","message":"There already is a machine called mini."}"#.to_owned()
                }
                "POST /v1/machines" => r#"{"state":"waiting_for_approval","id":"a1","name":"mini"}"#.to_owned(),
                "GET /v1/machines/added/a1" => r#"{"state":"connected","machine":{"name":"mini","address":"mini.local:8788","reachable":true,"agents":["mini/claude","mini/opencode"]}}"#.to_owned(),
                "GET /v1/upstream" => {
                    looks += 1;
                    // Someone asks on the third look, with a name that tries to clear the screen.
                    if looks < 3 {
                        format!(r#"{{"invitation":{invitation}}}"#)
                    } else {
                        r#"{"request":{"id":"r1","name":"homeserver\u001b[2J","owner":"alex@example.com","account":"alex","from":"192.0.2.7"}}"#.to_owned()
                    }
                }
                _ => "{}".to_owned(),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {http}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    calls
}

/// Up to the question about control, taking what is offered and choosing the one repository.
fn answer_until_control(terminal: &mut Terminal) {
    terminal.expect("Which folders may agents work in?");
    terminal.expect("~/code/app");
    terminal.send(" ");
    terminal.expect("[x]");
    terminal.send(ENTER);
    terminal.expect("Which agents should it use?");
    terminal.send(ENTER);
    terminal.expect("Your email");
    terminal.send("alex@example.com");
    terminal.expect("alex@example.com");
    terminal.send(ENTER);
    if cfg!(target_os = "macos") {
        terminal.expect("with the Switchboard app?");
        terminal.send(ENTER);
    } else {
        terminal.expect("Keep it running in the background?");
        terminal.send(ENTER);
        terminal.expect("while you are logged out?");
        terminal.send(ENTER);
    }
    terminal.expect("Should another switchboard be able to control");
    terminal.expect("ctrl-c stop");
}

#[test]
fn a_first_setup_in_a_terminal_and_running_it_again() {
    let home = Home::new();
    let mut terminal = Terminal::start(home.command(&[]), 80);
    answer_until_control(&mut terminal);
    terminal.send(DOWN);
    terminal.expect("❯ Yes, let another one run agents here");
    terminal.send(ENTER);
    terminal.expect("This will happen:");
    terminal.expect("Go ahead?");
    assert!(!home.config().exists(), "written before the yes");
    terminal.send(ENTER);
    terminal.expect("Waiting for switchboard to run");
    let calls = engine(&home);
    terminal.expect("then enter:");
    terminal.expect("mini.local:8788");
    terminal.expect("7F3K-92QM-XD4T");
    terminal.expect("left · waiting");
    terminal.expect("Let homeserver [2J (alex@example.com) control this computer?");
    terminal.expect("❯ Don't allow");
    terminal.send(DOWN);
    terminal.expect("❯ Allow");
    terminal.send(ENTER);
    terminal.expect("can now run agents here.");
    assert_eq!(terminal.exit(), 0, "{}", terminal.text());
    assert!(terminal.cooked());
    assert!(!terminal.raw().contains("\x1b[2J"), "an escape got through");

    let config = home.read(".config/switchboard/config.toml");
    let app = home.path("code/app").display().to_string();
    for wanted in ["owner = \"alex@example.com\"", "[agents.claude]", &app] {
        assert!(config.contains(wanted), "{wanted} in {config}");
    }
    let made = home.read("calls");
    if cfg!(target_os = "macos") {
        assert!(made.contains("open "), "{made}");
    } else {
        let unit = home.read(".config/systemd/user/switchboard.service");
        assert!(unit.contains(env!("CARGO_BIN_EXE_switchboard")), "{unit}");
        for wanted in [
            "daemon-reload",
            "enable switchboard.service",
            "enable-linger",
        ] {
            assert!(made.contains(wanted), "{wanted} in {made}");
        }
    }
    let answered = calls.lock().unwrap().join("\n");
    assert!(answered.contains(r#""allow":true"#), "{answered}");
    drop(terminal);

    // Again, now that the engine answers: enter keeps everything and nothing is written.
    let mut again = Terminal::start(home.command(&["--no-control"]), 80);
    again.expect("is set up");
    again.expect("~/code/app");
    again.expect("Which folders may agents work in?");
    again.send(ENTER);
    again.expect("Which agents should it use?");
    again.send(ENTER);
    again.expect("Your email");
    again.send(ENTER);
    if !cfg!(target_os = "macos") {
        again.expect("Keep it running in the background?");
        again.send(ENTER);
    }
    // The stand-in engine still has someone asking, which `--no-control` closes.
    again.expect("Close the open code");
    again.expect("Go ahead?");
    again.send(DOWN);
    again.send(ENTER);
    again.expect("Nothing was changed.");
    assert_eq!(again.exit(), 0);
    assert_eq!(home.read(".config/switchboard/config.toml"), config);
    drop(again);

    // A new folder is added to the file as it stands, comments and all, with a copy of the old one.
    std::fs::create_dir(home.path("notes")).unwrap();
    let edited = format!("# keep me\n{config}");
    std::fs::write(home.config(), &edited).unwrap();
    let done = home
        .command(&["--folder", "~/notes", "--yes"])
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
    let config = home.read(".config/switchboard/config.toml");
    assert!(config.starts_with("# keep me\n"), "{config}");
    assert!(config.contains("notes = "), "{config}");
    assert_eq!(home.read(".config/switchboard/config.toml.bak"), edited);
    let restarted = calls.lock().unwrap().join("\n");
    assert!(restarted.contains("POST /v1/restart"), "{restarted}");
}

#[test]
fn ctrl_c_at_a_question_leaves_the_terminal_and_the_disk_as_they_were() {
    let home = Home::new();
    let mut terminal = Terminal::start(home.command(&[]), 80);
    answer_until_control(&mut terminal);
    assert!(!terminal.cooked());
    terminal.send(CTRL_C);
    terminal.expect("Stopped. Nothing was changed.");
    assert_eq!(terminal.exit(), 130);
    assert!(terminal.cooked());
    assert!(!home.path(".config").exists());
    assert!(!home.read("calls").contains("--user enable "));
}

#[test]
fn ctrl_c_while_a_code_is_shown_closes_the_code() {
    let home = Home::new();
    let args = [
        "--folder",
        "~/code/app",
        "--agent",
        "claude",
        "--no-owner",
        "--no-service",
        "--control",
        "--yes",
    ];
    let calls = engine(&home);
    let mut terminal = Terminal::start(home.command(&args), 80);
    terminal.expect("7F3K-92QM-XD4T");
    terminal.expect("left · waiting");
    terminal.send(CTRL_C);
    terminal.expect("The code was closed.");
    terminal.expect("What has a tick is done");
    assert_eq!(terminal.exit(), 130);
    assert!(terminal.cooked());
    let calls = calls.lock().unwrap().join("\n");
    assert!(calls.contains("DELETE /v1/upstream/invitation"), "{calls}");
}

#[test]
fn a_dumb_narrow_terminal_gets_plain_numbered_questions() {
    let home = Home::new();
    let mut command = home.command(&[]);
    command.env("TERM", "dumb").env("NO_COLOR", "1");
    let mut terminal = Terminal::start(command, 40);
    terminal.expect("> ");
    terminal.send("1\n");
    terminal.expect("> ");
    terminal.send("\n");
    terminal.expect("Which agents should it use?");
    terminal.expect("> ");
    terminal.send("2\n");
    terminal.expect("> ");
    terminal.send("\n");
    terminal.expect("Your email");
    terminal.expect("> ");
    terminal.send("\n");
    terminal.expect("Number [1]: ");
    terminal.send("2\n");
    terminal.expect("control this one?");
    terminal.expect("Number [1]: ");
    terminal.send("\n");
    terminal.expect("Go ahead?");
    terminal.expect("Number [1]: ");
    terminal.send("\n");
    terminal.expect("claude mcp add switchboard -- ");
    assert_eq!(terminal.exit(), 0);
    let raw = terminal.raw();
    assert!(!raw.contains('\x1b'), "{raw:?}");
    let wide: Vec<&str> = raw
        .lines()
        // The command to copy is one line however long the path is.
        .filter(|l| l.trim_end().chars().count() > 40 && !l.contains("claude mcp add"))
        .collect();
    assert!(wide.is_empty(), "{wide:?}");
    let config = home.read(".config/switchboard/config.toml");
    assert!(config.contains("[agents.claude]"), "{config}");
    assert!(!config.contains("opencode"), "{config}");
}

#[test]
fn without_a_terminal_a_missing_answer_names_its_option() {
    let home = Home::new();
    let refused = home.command(&["--folder", "~/code/app"]).output().unwrap();
    assert_eq!(refused.status.code(), Some(2));
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(said.contains("--agent"), "{said}");
    assert!(!home.path(".config").exists());

    let all = [
        "--json",
        "--folder",
        "~/code/app",
        "--agent",
        "opencode",
        "--owner",
        "alex@example.com",
        "--no-service",
        "--no-control",
    ];
    let unsure = home.command(&all).output().unwrap();
    assert!(String::from_utf8_lossy(&unsure.stderr).contains("--yes"));
    assert!(!home.path(".config").exists());

    let done = home.command(&all).arg("--yes").output().unwrap();
    assert!(done.status.success(), "{done:?}");
    let said: serde_json::Value = serde_json::from_slice(&done.stdout).unwrap();
    let connect = format!(
        "claude mcp add switchboard -- {} stdio",
        env!("CARGO_BIN_EXE_switchboard")
    );
    assert_eq!(said["claudeCode"], connect.as_str(), "{said}");
    assert!(said["mcpUrl"].is_null(), "{said}");
    let config = home.read(".config/switchboard/config.toml");
    assert!(config.contains("[http]\nenabled = false"), "{config}");
    let mode = home.config().metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    let again = home.command(&["--yes"]).output().unwrap();
    assert!(String::from_utf8_lossy(&again.stdout).contains("Nothing to change."));
}

#[test]
fn add_asks_for_the_address_and_the_code_and_waits_for_the_yes() {
    let home = Home::new();
    let calls = engine(&home);
    let mut terminal = Terminal::start(home.switchboard(&["add"]), 80);
    terminal.expect("Address");
    terminal.expect("ctrl-c stop");
    terminal.send("mini.local");
    terminal.send(ENTER);
    terminal.expect("Twelve characters");
    terminal.expect("ctrl-c stop");
    terminal.send("7f3k92qmxd4t");
    terminal.expect("7F3K-92QM-XD4T");
    terminal.send(ENTER);
    terminal.expect("This machine now controls mini");
    terminal.expect("mini/claude  mini/opencode");
    assert_eq!(terminal.exit(), 0, "{}", terminal.text());
    assert!(terminal.cooked());
    let calls = calls.lock().unwrap().join("\n");
    assert!(calls.contains(r#""code":"7F3K-92QM-XD4T""#), "{calls}");
}

/// Sets up, then adds a folder to an engine whose restart takes this long.
fn restart_that_takes(old: u64, silent: u64) -> std::process::Output {
    let home = Home::new();
    engine(&home);
    let first = home.command(&EVERYTHING).output().unwrap();
    assert!(first.status.success(), "{first:?}");
    std::fs::create_dir(home.path("notes")).unwrap();
    std::fs::write(home.path("slow"), format!("{old} {silent}")).unwrap();
    // As the app runs it, on a Mac.
    std::fs::write(home.path("enabled"), "").unwrap();
    home.command(&["--folder", "~/notes", "--yes"])
        .output()
        .unwrap()
}

/// Nothing says whether a Mac's app is still starting the engine, so it gets the long wait.
#[cfg(target_os = "macos")]
#[test]
fn a_restart_without_systemd_may_take_longer_than_20_s() {
    let done = restart_that_takes(0, 25);
    assert!(done.status.success(), "{done:?}");
}

const EVERYTHING: [&str; 8] = [
    "--folder",
    "~/code/app",
    "--agent",
    "claude",
    "--no-owner",
    "--no-control",
    "--service",
    "--yes",
];

/// On a Mac it is the app that runs in the background, so these are about Linux alone.
#[cfg(target_os = "linux")]
mod systemd {
    use super::*;

    fn said(output: &std::process::Output) -> String {
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    #[test]
    fn a_service_that_never_answers_fails_the_step_and_says_why() {
        let home = Home::new();
        let done = home.command(&EVERYTHING).output().unwrap();
        assert_eq!(done.status.code(), Some(1), "{done:?}");
        let said = said(&done);
        for wanted in [
            "failed: Start switchboard now and at every boot",
            "did not start answering",
            "cannot lock the state directory: Permission denied",
        ] {
            assert!(said.contains(wanted), "{wanted} in {said}");
        }
        let printed = String::from_utf8_lossy(&done.stdout);
        assert!(!printed.contains("done: Start"), "{printed}");
    }

    #[test]
    fn a_config_others_can_change_stops_setup() {
        let home = Home::new();
        std::fs::create_dir_all(home.config().parent().unwrap()).unwrap();
        std::fs::write(
            home.config(),
            "[agents.claude]\ndriver = \"claude\"\n[workspaces]\napp = \"/tmp\"\n",
        )
        .unwrap();
        std::fs::set_permissions(home.config(), std::fs::Permissions::from_mode(0o666)).unwrap();
        let done = home.command(&["--service", "--yes"]).output().unwrap();
        assert_eq!(done.status.code(), Some(1), "{done:?}");
        assert!(said(&done).contains("chmod go-w"), "{done:?}");
    }

    #[test]
    fn a_refused_linger_is_a_failed_step_and_the_rest_is_done() {
        let home = Home::new();
        program(
            &home.path("bin/loginctl"),
            "case $1 in enable-linger) echo 'Access denied' >&2; exit 1 ;; show-user) echo Linger=no ;; esac",
        );
        engine(&home);
        let done = home.command(&EVERYTHING).output().unwrap();
        assert_eq!(done.status.code(), Some(1), "{done:?}");
        let said = said(&done);
        assert!(said.contains("failed: Keep it running while"), "{said}");
        assert!(said.contains("sudo loginctl enable-linger"), "{said}");
        let printed = String::from_utf8_lossy(&done.stdout);
        assert!(printed.contains("done: Start switchboard"), "{printed}");
        assert!(!printed.contains("done: Keep it running"), "{printed}");
    }

    #[test]
    fn an_engine_too_old_to_read_is_restarted_and_the_new_one_awaited() {
        let home = Home::new();
        engine(&home);
        let first = home.command(&EVERYTHING).output().unwrap();
        assert!(first.status.success(), "{first:?}");
        std::fs::write(home.path("old"), "").unwrap();
        program(
            &home.path("bin/systemctl"),
            &format!(
                "case \"$2 $3\" in\n\
                 'is-enabled switchboard.service') exit 0 ;;\n\
                 is-enabled*|is-active*) exit 1 ;;\n\
                 'restart --no-block') : > '{}' ;;\n\
                 esac",
                home.path("restarted").display()
            ),
        );
        let done = home.command(&["--yes"]).output().unwrap();
        assert!(done.status.success(), "{done:?}");
        let printed = String::from_utf8_lossy(&done.stdout);
        assert!(printed.contains("older than this program"), "{printed}");
        assert!(home.path("restarted").exists());
    }

    #[test]
    fn the_time_to_come_up_counts_from_when_the_old_engine_is_gone() {
        let done = restart_that_takes(8, 15);
        assert!(done.status.success(), "{done:?}");
    }

    #[test]
    fn a_set_up_computer_without_the_service_keeps_its_no() {
        let home = Home::new();
        std::fs::create_dir_all(home.config().parent().unwrap()).unwrap();
        std::fs::write(
            home.config(),
            "[agents.claude]\ndriver = \"claude\"\n[workspaces]\napp = \"/tmp\"\n",
        )
        .unwrap();
        let args = ["--folder", "~/code/app", "--agent", "claude", "--no-owner"];
        let mut terminal = Terminal::start(home.command(&args), 80);
        terminal.expect("Keep it running in the background?");
        terminal.expect("❯ No, I will run");
        terminal.send(CTRL_C);
        terminal.expect("Stopped.");
    }

    #[test]
    fn the_question_offers_yes_after_a_failure_and_no_after_a_no() {
        let home = Home::new();
        program(
            &home.path("bin/systemctl"),
            "case \"$2\" in is-enabled|is-active|enable) exit 1 ;; esac",
        );
        let failed = home.command(&EVERYTHING).output().unwrap();
        assert_eq!(failed.status.code(), Some(1), "{failed:?}");
        let ask = |wanted: &str| {
            let args = ["--folder", "~/code/app", "--agent", "claude", "--no-owner"];
            let mut terminal = Terminal::start(home.command(&args), 80);
            terminal.expect("Keep it running in the background?");
            terminal.expect(wanted);
            terminal.send(CTRL_C);
            terminal.expect("Stopped.");
        };
        ask("❯ Yes, start it now");
        let no = home.command(&["--no-service", "--yes"]).output().unwrap();
        assert!(no.status.success(), "{no:?}");
        ask("❯ No, I will run");
    }
}

#[test]
fn asking_for_the_background_where_there_is_none_exits_1() {
    let home = Home::new();
    program(&home.path("bin/systemctl"), "exit 1");
    let mut command = home.command(&EVERYTHING);
    command.env("SWITCHBOARD_APP", "");
    let done = command.output().unwrap();
    assert_eq!(done.status.code(), Some(1), "{done:?}");
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(said.contains("Not running in the background"), "{said}");
    assert!(home.config().exists(), "the rest is done");
}

#[test]
fn add_offers_to_replace_a_machine_that_was_set_up_again() {
    let home = Home::new();
    let calls = engine(&home);
    let mut terminal = Terminal::start(home.switchboard(&["add", "old.local"]), 80);
    terminal.expect("Twelve characters");
    terminal.expect("ctrl-c stop");
    terminal.send("7f3k92qmxd4t");
    terminal.expect("7F3K-92QM-XD4T");
    terminal.send(ENTER);
    terminal.expect("Yes, replace the old entry");
    terminal.send(DOWN);
    terminal.send(ENTER);
    terminal.expect("This machine now controls mini");
    assert_eq!(terminal.exit(), 0, "{}", terminal.text());
    let calls = calls.lock().unwrap().join("\n");
    assert!(calls.contains(r#""replace":true"#), "{calls}");
}
