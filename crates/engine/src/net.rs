//! Addresses, programs on `PATH`, and the `PATH` a service has to ask the login shell for.

use std::ffi::OsStr;
use std::io::Read;
use std::net::IpAddr;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const MARK: &str = "__SWITCHBOARD_PATH__";
const SHELL_LIMIT: Duration = Duration::from_secs(3);
const OUTPUT_CAP: usize = 65_536;

pub fn is_loopback(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

/// The first runnable file called `name` in the folders of `path`, as an absolute path.
pub fn find_on_path(name: &str, path: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path).find_map(|dir| {
        let file = std::path::absolute(dir.join(name)).ok()?;
        rustix::fs::access(&file, rustix::fs::Access::EXEC_OK).ok()?;
        file.is_file().then_some(file)
    })
}

/// The user's login shell: `SHELL`, else what the system says, else `/bin/sh`.
fn login_shell() -> PathBuf {
    if let Some(shell) = std::env::var_os("SHELL").filter(|s| !s.is_empty()) {
        return shell.into();
    }
    let uid = rustix::process::getuid().as_raw().to_string();
    std::fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(|all| {
            all.lines().find_map(|line| {
                let fields: Vec<&str> = line.split(':').collect();
                (fields.get(2) == Some(&uid.as_str()))
                    .then(|| fields.get(6).map(PathBuf::from))
                    .flatten()
            })
        })
        .unwrap_or_else(|| "/bin/sh".into())
}

/// `PATH` as `shell` sets it up, or `None` if it does not say within `limit`.
fn shell_path(shell: &Path, limit: Duration) -> Option<String> {
    let csh = shell
        .file_name()
        .is_some_and(|n| n.to_string_lossy().ends_with("csh"));
    // An interactive shell would stop itself trying to take over a terminal we are in the background of.
    let terminal = std::fs::File::open("/dev/tty").is_ok();
    // csh accepts -l only on its own; `printenv` gives the colon-separated form in every shell, fish too.
    let flags = match (csh, terminal) {
        (true, true) => "-c",
        (true, false) => "-ic",
        (false, true) => "-lc",
        (false, false) => "-ilc",
    };
    let mut child = Command::new(shell)
        .args([
            flags,
            &format!("printf {MARK}; printenv PATH; printf {MARK}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(n) = stdout.read(&mut chunk) {
            if n == 0 || send.send(chunk[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + limit;
    let mut output = Vec::new();
    let found = loop {
        let Ok(chunk) = receive.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        else {
            break None;
        };
        output.extend(chunk);
        let text = String::from_utf8_lossy(&output);
        let parts: Vec<&str> = text.split(MARK).collect();
        if parts.len() >= 3 {
            let path = parts[parts.len() - 2].trim();
            break (!path.is_empty()).then(|| path.to_owned());
        }
        if output.len() > OUTPUT_CAP {
            output.drain(..output.len() - OUTPUT_CAP);
        }
    };
    if let Some(group) = rustix::process::Pid::from_raw(child.id().cast_signed()) {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
    found
}

/// The login shell's folders, then ours, then the usual places that are missing from both.
fn join_path(found: Option<&str>, current: Option<&OsStr>, home: &Path) -> String {
    let current = current.map(|c| c.to_string_lossy().into_owned());
    let usual = [
        home.join(".local/bin").to_string_lossy().into_owned(),
        "/opt/homebrew/bin".into(),
        "/usr/local/bin".into(),
    ];
    let mut all: Vec<&str> = Vec::new();
    let dirs = [found, current.as_deref()];
    let listed = dirs.into_iter().flatten().flat_map(|p| p.split(':'));
    for dir in listed.chain(usual.iter().map(String::as_str)) {
        if !dir.is_empty() && !all.contains(&dir) {
            all.push(dir);
        }
    }
    all.join(":")
}

/// For launchd, systemd and Finder, which start programs with a bare `PATH`.
pub fn login_path(log: impl Fn(&str)) -> String {
    let found = shell_path(&login_shell(), SHELL_LIMIT);
    if found.is_none() {
        log("warning: the login shell did not report its PATH; adding only the usual places");
    }
    join_path(
        found.as_deref(),
        std::env::var_os("PATH").as_deref(),
        &crate::config::parse::home_dir(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::script;

    #[test]
    fn takes_the_path_from_the_shell_whatever_else_it_prints() {
        let dir = tempfile::tempdir().unwrap();
        let shell = script(
            dir.path(),
            "noisy",
            "echo 'welcome back!'\nsleep 60 &\nPATH=/from/the/shell:$PATH; export PATH\neval \"$2\"\necho bye",
        );
        let found = shell_path(&shell, Duration::from_secs(60)).unwrap();
        assert!(found.starts_with("/from/the/shell:"), "{found}");
    }

    #[test]
    fn gives_up_on_a_shell_that_hangs_and_kills_what_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let pid = dir.path().join("pid");
        let shell = script(
            dir.path(),
            "hanging",
            &format!("sleep 60 &\necho $! > '{}'\nwait", pid.display()),
        );
        let began = Instant::now();
        assert_eq!(shell_path(&shell, Duration::from_secs(8)), None);
        assert!(began.elapsed() < Duration::from_secs(40));
        let child: i32 = std::fs::read_to_string(pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let child = rustix::process::Pid::from_raw(child).unwrap();
        crate::testing::wait_until(|| rustix::process::test_kill_process(child).is_err());
    }

    #[test]
    fn adds_the_usual_places_once() {
        let path = join_path(
            Some("/a:/usr/local/bin"),
            Some(OsStr::new("/a:/b")),
            Path::new("/home/alex"),
        );
        assert_eq!(
            path,
            "/a:/usr/local/bin:/b:/home/alex/.local/bin:/opt/homebrew/bin"
        );
    }

    #[test]
    fn finds_only_files_that_can_be_run() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("plain"), "").unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        let tool = script(dir.path(), "tool", "");
        let path = dir.path().as_os_str();
        assert_eq!(find_on_path("tool", path), Some(tool));
        assert_eq!(find_on_path("plain", path), None);
        assert_eq!(find_on_path("folder", path), None);
    }
}
