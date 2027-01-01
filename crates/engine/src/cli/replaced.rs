//! Notices that this program was replaced, by an update or by hand, so that the service manager can start the
//! new one. One installed program serves every account on a computer, and an update only restarts the engine of
//! the person who made it.

use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::log;

pub const LOOK_EVERY: Duration = Duration::from_secs(60);
/// A new program that did not run is tried again after this many looks: the config may have been the reason,
/// or a busy computer.
const TRY_AGAIN_AFTER: u32 = 10;
const ANSWER_LIMIT: Duration = Duration::from_secs(30);
const OUTPUT_CAP: u64 = 32_768;

/// The file this process runs keeps its inode number for as long as it runs, also when it has been deleted, so
/// a replacement never looks the same. Size and time tell of one written in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
}

impl From<std::fs::Metadata> for Identity {
    fn from(file: std::fs::Metadata) -> Self {
        Self {
            device: file.dev(),
            inode: file.ino(),
            size: file.size(),
            modified: (file.mtime(), file.mtime_nsec()),
        }
    }
}

/// The path that leads to this program also after an update. Linux knows only the file itself, which an update
/// leaves behind, but systemd passes the path it was given; launchd passes a name, and macOS knows the path.
pub fn started_by() -> io::Result<PathBuf> {
    match std::env::args_os().next().map(PathBuf::from) {
        Some(path) if path.is_absolute() => Ok(path),
        _ => std::env::current_exe(),
    }
}

/// Whether a Linux program is as long as its header says. Cut off, it can still start and even answer, since
/// its end is only read when it is needed. A cut-off Mac program lacks its signature and never starts.
fn is_whole(path: &Path) -> io::Result<bool> {
    let mut file = std::fs::File::open(path)?;
    let mut header = [0; 64];
    let read = file.read(&mut header)?;
    // 64 bit, little-endian; anything else, such as a script, has no such header.
    if read < header.len() || !header.starts_with(b"\x7fELF\x02\x01") {
        return Ok(true);
    }
    let number = |at: usize, bytes: usize| {
        let bytes = header[at..at + bytes].iter().rev();
        bytes.fold(0u64, |sum, b| sum << 8 | u64::from(*b))
    };
    // The table of sections, which linkers write last.
    let table = number(0x3a, 2) * number(0x3c, 2);
    Ok(file.metadata()?.len() >= number(0x28, 8).saturating_add(table))
}

pub struct Program {
    path: PathBuf,
    config: PathBuf,
    running: Identity,
}

impl Program {
    /// The program at `path`, taken to be the one that runs: call it right after the start.
    pub fn at(path: PathBuf, config: &Path) -> io::Result<Self> {
        Ok(Self {
            running: std::fs::metadata(&path)?.into(),
            config: config.to_owned(),
            path,
        })
    }

    /// Returns when it is time to restart: another program is in place, stayed the same between two looks and
    /// runs, and `quiet` was true at two looks in a row. Until then the old one goes on, however long it takes.
    pub async fn replaced(&self, every: Duration, quiet: impl Fn() -> bool) {
        let mut last = None;
        let mut runs = None;
        let mut failed: Option<(Identity, u32)> = None;
        let mut was_quiet = false;
        loop {
            tokio::time::sleep(every).await;
            let found = tokio::fs::metadata(&self.path).await.ok();
            let found = found.map(Identity::from).filter(|f| *f != self.running);
            let settled = found.filter(|_| found == last);
            last = found;
            let Some(new) = settled else {
                was_quiet = false;
                continue;
            };
            if runs != Some(new) {
                was_quiet = false;
                if let Some((program, looks)) = &mut failed
                    && *program == new
                    && *looks > 0
                {
                    *looks -= 1;
                    continue;
                }
                match self.try_out().await {
                    Ok(version) => {
                        runs = Some(new);
                        log(&format!(
                            "this program was replaced ({} to {version}); restarting once nothing is running",
                            crate::VERSION
                        ));
                    }
                    Err(why) => {
                        if failed.is_none_or(|(program, _)| program != new) {
                            log(&format!(
                                "warning: this program was replaced, but {why}; the old one keeps running"
                            ));
                        }
                        failed = Some((new, TRY_AGAIN_AFTER));
                        continue;
                    }
                }
            }
            if !quiet() {
                was_quiet = false;
            } else if was_quiet {
                return;
            } else {
                was_quiet = true;
            }
        }
    }

    /// The version of the program that is there now, if it runs and would start with this config.
    async fn try_out(&self) -> Result<String, String> {
        let program = self.path.display();
        if !is_whole(&self.path).unwrap_or(false) {
            return Err(format!("{program} is not complete"));
        }
        let (ok, version) = self.ask(&["--version".as_ref()]).await;
        let version = version.trim();
        if !ok || version.is_empty() || version.contains(char::is_whitespace) {
            return Err(format!("{program} does not run"));
        }
        // It also fails for an agent that is not installed, which stops no engine. Only a refused config leaves
        // it with nothing to print.
        let (_, report) = self
            .ask(&["check".as_ref(), "--config".as_ref(), &self.config])
            .await;
        if report.trim().is_empty() {
            let config = self.config.display();
            return Err(format!(
                "it does not accept the config, see {program} check --config {config}"
            ));
        }
        Ok(version.to_owned())
    }

    /// Whether it succeeded, and what it printed.
    async fn ask(&self, args: &[&Path]) -> (bool, String) {
        let answer = async {
            let mut child = Command::new(&self.path)
                .args(args)
                .current_dir("/")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()?;
            let mut said = Vec::new();
            if let Some(stdout) = child.stdout.take() {
                stdout.take(OUTPUT_CAP).read_to_end(&mut said).await?;
            }
            io::Result::Ok((child.wait().await?.success(), said))
        };
        match tokio::time::timeout(ANSWER_LIMIT, answer).await {
            Ok(Ok((ok, said))) => (ok, String::from_utf8_lossy(&said).into_owned()),
            _ => (false, String::new()),
        }
    }
}

#[cfg(test)]
#[path = "replaced_tests.rs"]
mod tests;
