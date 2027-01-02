//! The log of the engine that the Mac app runs: launchd keeps no output of its own.

use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

const LIMIT: u64 = 10 << 20;
/// How often its size is looked at, at least.
const LOOK_EVERY: Duration = Duration::from_secs(15);

fn directory(home: &Path) -> PathBuf {
    home.join("Library/Logs/Switchboard")
}

/// Opens `~/Library/Logs/Switchboard/engine.log` for appending, moving a big one aside, and marks the start.
fn open(home: &Path) -> std::io::Result<std::fs::File> {
    let dir = directory(home);
    DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let path = dir.join("engine.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() >= LIMIT) {
        std::fs::rename(&path, dir.join("engine.log.1"))?;
    }
    let mut log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    let now = jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ");
    writeln!(log, "=== switchboard start {now}")?;
    Ok(log)
}

/// Sends this process's output, and that of what it starts, to the log. Without one it stays where it was.
pub fn take_over() {
    let Some(home) = std::env::home_dir() else {
        return;
    };
    if let Ok(log) = open(&home) {
        let _ = rustix::stdio::dup2_stdout(&log);
        let _ = rustix::stdio::dup2_stderr(&log);
    }
}

/// Empties a big log in place, after a copy. Agents and other children write to the same open file, so moving it
/// aside would leave them filling the old one. What is written between the two steps is lost.
fn trim(log: &Path, limit: u64) -> std::io::Result<()> {
    if std::fs::metadata(log)?.len() >= limit {
        std::fs::copy(log, log.with_extension("log.1"))?;
        OpenOptions::new().write(true).open(log)?.set_len(0)?;
    }
    Ok(())
}

/// Keeps the log small while the engine runs, if that is where its output goes.
pub fn keep_small(every: Duration) {
    let Some(log) = std::env::home_dir().map(|home| directory(&home).join("engine.log")) else {
        return;
    };
    let ours = || {
        let out = std::io::stdout().as_fd().try_clone_to_owned();
        let out = out.and_then(|out| std::fs::File::from(out).metadata());
        let (Ok(out), Ok(file)) = (out, std::fs::metadata(&log)) else {
            return false;
        };
        (out.dev(), out.ino()) == (file.dev(), file.ino())
    };
    if !ours() {
        return;
    }
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(every.min(LOOK_EVERY));
            // A full disk, most likely; the next look may do better.
            let _ = trim(&log, LIMIT);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_that_grows_is_emptied_under_those_who_write_to_it() {
        let home = tempfile::tempdir().unwrap();
        let mut writer = open(home.path()).unwrap();
        let log = directory(home.path()).join("engine.log");
        trim(&log, 100).unwrap();
        assert!(std::fs::metadata(&log).unwrap().len() > 0, "still small");
        writer.write_all(&[b'x'; 200]).unwrap();
        trim(&log, 100).unwrap();
        writer.write_all(b"and on").unwrap();
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "and on");
        let old = std::fs::read_to_string(log.with_extension("log.1")).unwrap();
        assert!(old.ends_with("xxx"));
    }

    #[test]
    fn the_log_is_private_appended_to_and_moved_aside_when_big() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("Library/Logs/Switchboard");
        open(home.path()).unwrap();
        open(home.path()).unwrap();
        let text = std::fs::read_to_string(dir.join("engine.log")).unwrap();
        assert_eq!(text.matches("=== switchboard start 2").count(), 2);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("engine.log")), 0o600);

        std::fs::write(dir.join("engine.log"), vec![b'x'; LIMIT as usize]).unwrap();
        open(home.path()).unwrap();
        assert_eq!(
            std::fs::metadata(dir.join("engine.log.1")).unwrap().len(),
            LIMIT
        );
        assert!(std::fs::metadata(dir.join("engine.log")).unwrap().len() < 100);
    }
}
