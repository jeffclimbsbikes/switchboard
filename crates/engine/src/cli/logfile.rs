//! The log of the engine that the Mac app runs: launchd keeps no output of its own.

use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const LIMIT: u64 = 10 << 20;

/// Opens `~/Library/Logs/Switchboard/engine.log` for appending, moving a big one aside, and marks the start.
fn open(home: &Path) -> std::io::Result<std::fs::File> {
    let dir: PathBuf = home.join("Library/Logs/Switchboard");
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

#[cfg(test)]
mod tests {
    use super::*;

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
