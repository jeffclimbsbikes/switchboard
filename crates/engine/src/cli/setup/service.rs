//! The service manager: what it says now, and the few commands that change it.

use std::path::{Path, PathBuf, absolute};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use super::plan::Manager;

pub const UNIT: &str = "switchboard.service";
/// What `brew services` installed, before the formula stopped offering it. Setup takes it over.
pub const BREW_UNIT: &str = "sh.brew.switchboard.service";
const PACKAGED: &str = include_str!("../../../../../packaging/linux/switchboard.service");
const PACKAGED_PROGRAM: &str = "\"%h/.local/bin/switchboard\"";
const LIMIT: Duration = Duration::from_secs(30);

/// Runs a command of the system's; `Err` carries what it said.
pub async fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let command = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        // Its own group: a Ctrl-C meant for setup must not cut a step in half.
        .process_group(0)
        .output();
    let output = tokio::time::timeout(LIMIT, command)
        .await
        .map_err(|_| format!("{program} did not answer"))?
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        let said = String::from_utf8_lossy(&output.stderr);
        Err(format!("{program}: {}", super::widgets::clean(said.trim())))
    }
}

pub async fn systemctl(args: &[&str]) -> Result<String, String> {
    let mut all = vec!["--user"];
    all.extend(args);
    run("systemctl", &all).await
}

/// The path to start this program by: the one it was started with when that is the same file, which
/// survives an upgrade that moves the real one.
pub fn program() -> std::io::Result<PathBuf> {
    let real = std::env::current_exe()?;
    let started = std::env::args_os().next().map(PathBuf::from);
    let found = started.and_then(|name| {
        if name.components().count() > 1 {
            absolute(&name).ok()
        } else {
            let path = std::env::var_os("PATH")?;
            crate::net::find_on_path(name.to_str()?, &path)
        }
    });
    Ok(found
        .filter(|p| p.canonicalize().ok() == real.canonicalize().ok())
        .unwrap_or(real))
}

fn quoted(text: &str) -> String {
    let text = text
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{text}\"")
}

/// The packaged unit, for this program and, when it is not the usual one, this config.
pub fn unit(program: &Path, config: &Path, home: &Path) -> Result<String, String> {
    let text = |p: &Path| {
        p.to_str()
            .filter(|s| !s.chars().any(char::is_control))
            .map(str::to_owned)
            .ok_or_else(|| format!("cannot put {} in a service file", p.display()))
    };
    let mut unit = PACKAGED.to_owned();
    if program != home.join(".local/bin/switchboard") {
        unit = unit.replace(PACKAGED_PROGRAM, &quoted(&text(program)?));
    }
    if config != home.join(".config/switchboard/config.toml") {
        let set = quoted(&format!("SWITCHBOARD_CONFIG={}", text(config)?));
        // `$` is literal in Environment=, unlike in ExecStart=.
        let set = set.replace("$$", "$");
        unit = unit.replace("[Service]\n", &format!("[Service]\nEnvironment={set}\n"));
    }
    Ok(unit)
}

fn base(variable: &str, home: &Path, fallback: &str) -> PathBuf {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(fallback))
}

/// `XDG_CONFIG_HOME`, or the usual place.
pub fn config_home(home: &Path) -> PathBuf {
    base("XDG_CONFIG_HOME", home, ".config")
}

/// Where setup writes the unit: it wins over one a package put elsewhere.
pub fn unit_path(home: &Path) -> PathBuf {
    config_home(home).join("systemd/user").join(UNIT)
}

fn unit_current(wanted: &str, home: &Path) -> bool {
    let packaged = base("XDG_DATA_HOME", home, ".local/share")
        .join("systemd/user")
        .join(UNIT);
    std::fs::read_to_string(unit_path(home))
        .or_else(|_| std::fs::read_to_string(packaged))
        .is_ok_and(|found| found == wanted)
}

/// The app this program is part of, or one that is installed. `SWITCHBOARD_APP` says where it is, or with
/// an empty value that there is none.
fn app(program: &Path, home: &Path) -> Option<PathBuf> {
    if let Some(set) = std::env::var_os("SWITCHBOARD_APP") {
        return (!set.is_empty()).then(|| set.into());
    }
    let real = program
        .canonicalize()
        .unwrap_or_else(|_| program.to_owned());
    let own = real
        .ancestors()
        .find(|a| a.extension().is_some_and(|e| e == "app"));
    own.map(Path::to_owned).or_else(|| {
        [PathBuf::from("/Applications"), home.join("Applications")]
            .map(|dir| dir.join("Switchboard.app"))
            .into_iter()
            .find(|app| app.is_dir())
    })
}

pub async fn look(program: &Path, config: &Path, home: &Path) -> Manager {
    if cfg!(target_os = "macos") {
        return match app(program, home) {
            Some(app) => Manager::App(app),
            None => Manager::None(
                "To run it in the background on a Mac, install the app: brew install --cask jeffclimbsbikes/tap/switchboard",
            ),
        };
    }
    if systemctl(&["show-environment"]).await.is_err() {
        return Manager::None("There is no systemd user session here to run it in the background.");
    }
    let brew = match systemctl(&["is-enabled", BREW_UNIT]).await.is_ok()
        || systemctl(&["is-active", BREW_UNIT]).await.is_ok()
    {
        true => Some(main_pid(BREW_UNIT).await),
        false => None,
    };
    let own = systemctl(&["is-enabled", UNIT]).await.is_ok();
    let state_dir = crate::control::paths::resolve(config).state_dir;
    let uid = rustix::process::getuid().as_raw().to_string();
    let lingering = run("loginctl", &["show-user", &uid, "--property=Linger"])
        .await
        .is_ok_and(|said| said.ends_with("=yes"));
    Manager::Systemd {
        unit_current: unit(program, config, home).is_ok_and(|u| unit_current(&u, home)),
        enabled: own,
        brew,
        ours: serves(&config_home(home), home, &state_dir),
        lingering,
    }
}

/// 0 when it is not running.
async fn main_pid(unit: &str) -> u32 {
    let said = systemctl(&["show", "--property=MainPID", "--value", unit]).await;
    said.ok().and_then(|pid| pid.parse().ok()).unwrap_or(0)
}

/// Whether systemd has a process of ours running, as opposed to waiting to start it again.
pub async fn is_active() -> bool {
    let said = systemctl(&["show", "--property=ActiveState", "--value", UNIT]).await;
    said.is_ok_and(|state| state == "active")
}

/// What the unit logged from `since` (seconds since 1970) on, if this system keeps a journal a user can read.
pub async fn journal(since: u64) -> Vec<String> {
    let since = format!("--since=@{since}");
    let args = [
        "--user",
        "-u",
        UNIT,
        &since,
        "-n",
        "6",
        "--no-pager",
        "-o",
        "cat",
    ];
    let said = run("journalctl", &args).await.unwrap_or_default();
    said.lines()
        .filter(|l| !l.is_empty() && !l.starts_with("-- "))
        .map(super::widgets::clean)
        .collect()
}

fn unquoted(text: &str) -> String {
    text.replace("%%", "%")
        .replace("\\\"", "\"")
        .replace("\\\\", "\\")
}

/// Whether a service that is switched on for this account serves `state_dir`. Read from the files, since
/// whoever asks may have no way to systemd's bus.
pub fn serves(config_home: &Path, home: &Path, state_dir: &Path) -> bool {
    let wants = config_home.join("systemd/user/default.target.wants");
    [UNIT, BREW_UNIT].into_iter().any(|unit| {
        let link = wants.join(unit);
        if link.symlink_metadata().is_err() {
            return false;
        }
        let text = std::fs::read_to_string(link).unwrap_or_default();
        let set = text.lines().find_map(|line| {
            let value = line.strip_prefix("Environment=\"SWITCHBOARD_CONFIG=")?;
            Some(PathBuf::from(unquoted(value.strip_suffix('"')?)))
        });
        let config = set.unwrap_or_else(|| home.join(".config/switchboard/config.toml"));
        crate::control::paths::resolve(&config).state_dir == state_dir
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_is_the_packaged_one_with_the_running_program() {
        let home = Path::new("/home/alex");
        let usual = home.join(".config/switchboard/config.toml");
        let packaged = unit(&home.join(".local/bin/switchboard"), &usual, home).unwrap();
        assert_eq!(packaged, PACKAGED);
        let other = unit(
            Path::new("/opt/100% $mine/switchboard"),
            Path::new("/etc/s w.toml"),
            home,
        )
        .unwrap();
        assert!(
            other.contains("ExecStart=\"/opt/100%% $$mine/switchboard\" serve\n"),
            "{other}"
        );
        assert!(
            other.contains("[Service]\nEnvironment=\"SWITCHBOARD_CONFIG=/etc/s w.toml\"\n"),
            "{other}"
        );
        assert!(other.contains("KillMode=mixed"));
        assert!(unit(Path::new("/a\nExecStart=x"), &usual, home).is_err());
    }

    #[test]
    fn a_service_that_is_switched_on_serves_its_own_state_directory() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let usual = home.join("state");
        let at = home.join(".config");
        let serves = |home: &Path, state_dir: &Path| serves(&at, home, state_dir);
        let config = home.join("my \"odd\" 100%.toml");
        std::fs::write(&config, format!("state_dir = '{}'", usual.display())).unwrap();
        assert!(!serves(home, &usual));
        let units = home.join(".config/systemd/user");
        std::fs::create_dir_all(units.join("default.target.wants")).unwrap();
        let text = unit(Path::new("/bin/switchboard"), &config, home).unwrap();
        std::fs::write(units.join(UNIT), text).unwrap();
        assert!(!serves(home, &usual), "installed is not switched on");
        std::os::unix::fs::symlink(
            units.join(UNIT),
            units.join("default.target.wants").join(UNIT),
        )
        .unwrap();
        assert!(serves(home, &usual));
        assert!(!serves(home, &home.join("other")));
    }
}
