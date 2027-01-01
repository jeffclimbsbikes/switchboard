//! This computer, for real. Runs as root.

use std::fs::{self, File, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{
    DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, fchown, lchown,
};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use nix::unistd::User;

use super::plan::{Account, Computer, Found, Owner, Step};

/// `sudo` can keep the PATH of whoever runs it.
const PATH: &str = "/usr/sbin:/usr/bin:/sbin:/bin";
const PATIENCE: Duration = Duration::from_secs(15);

pub struct Here;

impl Computer for Here {
    fn account(&self, name: &str) -> anyhow::Result<Option<Account>> {
        let found = User::from_name(name)
            .with_context(|| format!("could not look up the account {name}"))?;
        Ok(found.map(|u| Account {
            uid: u.uid.as_raw(),
            gid: u.gid.as_raw(),
        }))
    }

    fn look(&self, path: &Path) -> anyhow::Result<Option<Found>> {
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(e).with_context(|| format!("could not look at {}", path.display()));
            }
        };
        Ok(Some(Found {
            directory: meta.is_dir(),
            uid: meta.uid(),
            gid: meta.gid(),
            mode: meta.mode() & 0o7777,
        }))
    }

    fn read(&self, path: &Path) -> anyhow::Result<Option<Vec<u8>>> {
        match fs::read(path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("could not read {}", path.display())),
        }
    }

    fn ask(&self, command: &[&str]) -> anyhow::Result<(bool, String)> {
        let output = prepare(command)?
            .stderr(Stdio::null())
            .output()
            .with_context(|| format!("could not run {}", command.join(" ")))?;
        let said = String::from_utf8_lossy(&output.stdout).into_owned();
        Ok((output.status.success(), said))
    }

    fn apply(&mut self, step: &Step) -> anyhow::Result<()> {
        match step {
            Step::Run {
                command, patient, ..
            } => run(command, *patient),
            Step::Directory { path, owner, mode } => {
                match fs::DirBuilder::new().mode(0o700).create(path) {
                    Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
                    _ => {}
                }
                // The directory it is in belongs to root, so what the plan saw there is still there.
                let (uid, gid) = self.ids(owner)?;
                lchown(path, Some(uid), Some(gid))?;
                fs::set_permissions(path, Permissions::from_mode(*mode))?;
                Ok(())
            }
            Step::File {
                path,
                contents,
                owner,
                mode,
            } => {
                let name = path.file_name().context("a file needs a name")?;
                let fresh = path.with_file_name(format!(".{}.new", name.to_string_lossy()));
                let _ = fs::remove_file(&fresh);
                let mut file = File::options()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(&fresh)?;
                file.write_all(contents)?;
                let (uid, gid) = self.ids(owner)?;
                fchown(&file, Some(uid), Some(gid))?;
                file.set_permissions(Permissions::from_mode(*mode))?;
                file.sync_all()?;
                drop(file);
                fs::rename(&fresh, path)?;
                Ok(())
            }
        }
        .with_context(|| format!("could not {step}"))
    }
}

impl Here {
    fn ids(&self, owner: &Owner) -> anyhow::Result<(u32, u32)> {
        let account = |name: &str| {
            self.account(name)?
                .with_context(|| format!("there is no account {name}"))
        };
        Ok(match owner {
            Owner::Root => (0, 0),
            Owner::RootFor(name) => (0, account(name)?.gid),
            Owner::Account(name) => {
                let a = account(name)?;
                (a.uid, a.gid)
            }
        })
    }
}

fn prepare<S: AsRef<str>>(command: &[S]) -> anyhow::Result<Command> {
    let (program, args) = command.split_first().context("nothing to run")?;
    let mut prepared = Command::new(find(program.as_ref())?);
    prepared
        .args(args.iter().map(S::as_ref))
        .env_clear()
        .env("PATH", PATH)
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    Ok(prepared)
}

fn find(program: &str) -> anyhow::Result<std::path::PathBuf> {
    PATH.split(':')
        .map(|dir| Path::new(dir).join(program))
        .find(|path| path.is_file())
        .with_context(|| format!("{program} is not on this computer"))
}

fn run(command: &[String], patient: bool) -> anyhow::Result<()> {
    let until = Instant::now() + PATIENCE;
    loop {
        let output = prepare(command)?.output()?;
        if output.status.success() {
            return Ok(());
        }
        if !patient || Instant::now() >= until {
            let said = String::from_utf8_lossy(&output.stderr);
            bail!("{} ({})", said.trim(), output.status);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}
