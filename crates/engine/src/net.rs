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
/// A service starts at boot, when a login shell can be slow, and nobody is waiting at a screen for it.
const SERVICE_SHELL_LIMIT: Duration = Duration::from_secs(30);
/// In the state directory: a `PATH` that was good, for when the login shell does not say.
const SAVED: &str = "login-path";
const OUTPUT_CAP: usize = 65_536;

pub fn is_loopback(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

/// The addresses of this computer's network interfaces.
pub fn own_addresses() -> std::io::Result<Vec<IpAddr>> {
    let interfaces = nix::ifaddrs::getifaddrs()?;
    let address = |i: nix::ifaddrs::InterfaceAddress| {
        let address = i.address?;
        let v4 = address.as_sockaddr_in().map(|a| a.ip().into());
        v4.or_else(|| address.as_sockaddr_in6().map(|a| a.ip().into()))
    };
    Ok(interfaces.filter_map(address).collect())
}

/// Whether `ip` is one of the `own` addresses, or on the same IPv6 network as one of them. Those are public
/// addresses as well, so nothing in the address itself says so.
pub fn is_near(ip: IpAddr, own: &[IpAddr]) -> bool {
    let network = |ip: IpAddr| match ip.to_canonical() {
        IpAddr::V6(ip) if !ip.is_loopback() => Some(ip.to_bits() >> 64),
        _ => None,
    };
    own.iter().any(|own| {
        own.to_canonical() == ip.to_canonical()
            || network(ip).is_some_and(|theirs| network(*own) == Some(theirs))
    })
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
    account()
        .map(|a| a.shell)
        .filter(|s| !s.as_os_str().is_empty())
        .unwrap_or_else(|| "/bin/sh".into())
}

/// The account this process runs as, by the system and not by `USER`, which anyone can set.
pub fn account() -> Option<nix::unistd::User> {
    nix::unistd::User::from_uid(nix::unistd::Uid::effective())
        .ok()
        .flatten()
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
    full_path(found.as_deref())
}

fn full_path(found: Option<&str>) -> String {
    join_path(
        found,
        std::env::var_os("PATH").as_deref(),
        &crate::config::parse::home_dir(),
    )
}

pub fn save_path(state_dir: &Path, path: &str) -> std::io::Result<()> {
    std::fs::write(state_dir.join(SAVED), path)
}

pub fn forget_path(state_dir: &Path) {
    let _ = std::fs::remove_file(state_dir.join(SAVED));
}

pub fn saved_path(state_dir: &Path) -> Option<String> {
    let saved = std::fs::read_to_string(state_dir.join(SAVED)).ok()?;
    Some(saved.trim().to_owned()).filter(|s| !s.is_empty())
}

/// [`login_path`] for a service, and whether the shell said. When it did not, the saved one stands in.
pub fn service_path(state_dir: &Path, log: impl Fn(&str)) -> (String, bool) {
    service_path_from(&login_shell(), SERVICE_SHELL_LIMIT, state_dir, log)
}

fn service_path_from(
    shell: &Path,
    limit: Duration,
    state_dir: &Path,
    log: impl Fn(&str),
) -> (String, bool) {
    let found = shell_path(shell, limit);
    let read = found.is_some();
    if !read {
        log("warning: the login shell did not report its PATH; using the one setup saw, if any");
    }
    let found = found.or_else(|| saved_path(state_dir));
    (full_path(found.as_deref()), read)
}

/// Asks the login shell again. `Some(true)` when it names folders this process does not have, which are then
/// saved; `None` when it still does not say.
pub fn more_path(state_dir: &Path) -> Option<bool> {
    let found = shell_path(&login_shell(), SERVICE_SHELL_LIMIT)?;
    let own = std::env::var("PATH").unwrap_or_default();
    let more = adds(&found, &own);
    if more {
        let _ = save_path(state_dir, &full_path(Some(&found)));
    }
    Some(more)
}

fn adds(found: &str, own: &str) -> bool {
    found
        .split(':')
        .any(|dir| !dir.is_empty() && !own.split(':').any(|have| have == dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::script;

    #[test]
    fn near_is_this_computer_and_its_ipv6_network() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let own = ["::1", "192.0.2.7", "2001:db8:1::7"].map(ip);
        for near in [
            "192.0.2.7",
            "::ffff:192.0.2.7",
            "2001:db8:1::7",
            "2001:db8:1::8",
        ] {
            assert!(is_near(ip(near), &own), "{near}");
        }
        for far in ["192.0.2.8", "2001:db8:2::7", "::2", "::ffff:198.51.100.1"] {
            assert!(!is_near(ip(far), &own), "{far}");
        }
        let own = own_addresses().unwrap();
        assert!(own.contains(&ip("127.0.0.1")), "{own:?}");
    }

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
    fn a_service_falls_back_to_the_saved_path_when_the_shell_is_too_slow() {
        let dir = tempfile::tempdir().unwrap();
        let slow = script(dir.path(), "slow", "sleep 60");
        let limit = Duration::from_millis(500);
        let (path, read) = service_path_from(&slow, limit, dir.path(), |_| {});
        assert!(!read && !path.contains("/from/setup"), "{path}");
        save_path(dir.path(), "/from/setup:/usr/bin\n").unwrap();
        let (path, read) = service_path_from(&slow, limit, dir.path(), |_| {});
        assert!(!read && path.starts_with("/from/setup:/usr/bin:"), "{path}");
        let quick = script(
            dir.path(),
            "quick",
            "PATH=/from/the/shell:$PATH; export PATH\neval \"$2\"",
        );
        let (path, read) = service_path_from(&quick, Duration::from_secs(60), dir.path(), |_| {});
        assert!(read && path.starts_with("/from/the/shell:"), "{path}");
        assert!(!path.contains("/from/setup"), "{path}");
        assert!(adds("/a:/b", "/b:/c") && !adds("/b:", "/b:/c"));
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
