//! Whether root should be running this program at all. Whoever can replace it, or a directory on the way to it,
//! decides what `sudo` runs. This catches the mistake; a program that was already replaced does not ask.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, bail};
use nix::unistd::{Group, Uid, User};

use super::super::config::{account_of, own_uid};
use super::plan::HERE;

const MAX_LINKS: usize = 40;

/// Those who may change the program: whoever could become root here anyway.
#[derive(Debug, Default)]
pub struct Trusted {
    /// Besides root, the administrator who called sudo.
    pub caller: Option<u32>,
    /// Besides root's.
    pub groups: Vec<u32>,
}

impl Trusted {
    /// As `sudo` left it. It sets `SUDO_UID` itself, so whoever calls it cannot choose another.
    fn from_sudo() -> anyhow::Result<Self> {
        let mut trusted = Self::default();
        if cfg!(target_os = "macos") {
            // Everyone in it can use sudo, and it may write to Homebrew's folders and to /Applications.
            trusted
                .groups
                .extend(Group::from_name("admin")?.map(|g| g.gid.as_raw()));
        }
        let uid = std::env::var("SUDO_UID").ok();
        let Some(uid) = uid.and_then(|uid| uid.parse().ok()) else {
            return Ok(trusted);
        };
        trusted.caller = Some(uid);
        if let Some(user) = User::from_uid(Uid::from_raw(uid))?
            && let Some(group) = Group::from_gid(user.gid)?
            && group.name == user.name
            && group.mem.iter().all(|member| *member == user.name)
        {
            // Many Linux systems give each account a group of its own.
            trusted.groups.push(group.gid.as_raw());
        }
        Ok(trusted)
    }

    fn owner(&self, uid: u32) -> bool {
        uid == 0 || self.caller == Some(uid)
    }

    fn closed(&self, gid: u32, mode: u32) -> bool {
        mode & 0o002 == 0 && (mode & 0o020 == 0 || gid == 0 || self.groups.contains(&gid))
    }

    /// Goes to `program` one step at a time, links included, and returns where it really is. Refuses when someone
    /// else can change any of the steps.
    pub fn follow(&self, program: &Path) -> anyhow::Result<PathBuf> {
        let mut links = 0;
        let mut at = PathBuf::from("/");
        let mut left = steps(program);
        self.check(&at)?;
        while let Some(step) = left.pop_front() {
            if step == ".." {
                at.pop();
                continue;
            }
            let next = at.join(&step);
            if std::fs::symlink_metadata(&next)
                .with_context(|| format!("could not look at {}", next.display()))?
                .is_symlink()
            {
                links += 1;
                if links > MAX_LINKS {
                    bail!("{} has too many links", program.display());
                }
                let target = std::fs::read_link(&next)?;
                if target.is_absolute() {
                    at = PathBuf::from("/");
                }
                // The directory it is in was checked, or is sticky and only its owner can change it.
                self.check(&next)?;
                let mut to = steps(&target);
                to.append(&mut left);
                left = to;
            } else {
                self.check(&next)?;
                at = next;
            }
        }
        Ok(at)
    }

    fn check(&self, path: &Path) -> anyhow::Result<()> {
        let meta = std::fs::symlink_metadata(path)?;
        if !self.owner(meta.uid()) {
            bail!("{} belongs to {}", path.display(), account_of(meta.uid()));
        }
        // The mode of a link means nothing. In a sticky directory only the owner of an entry can replace it.
        let sticky = meta.is_dir() && meta.mode() & 0o1000 != 0;
        if !meta.is_symlink() && !sticky && !self.closed(meta.gid(), meta.mode()) {
            bail!("other accounts can write to {}", path.display());
        }
        Ok(())
    }
}

fn steps(path: &Path) -> VecDeque<OsString> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name.to_owned()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        })
        .collect()
}

/// Where this program is. As root, refuses to go on unless only root and the administrator who called sudo can
/// have changed it.
pub fn this_program() -> anyhow::Result<PathBuf> {
    let program = std::env::current_exe().context("could not find this program")?;
    if own_uid() != 0 {
        return Ok(program);
    }
    Trusted::from_sudo()?.follow(&program).map_err(|why| {
        let own = HERE.program();
        let people = if own.exists() {
            format!(
                "To change who may sign in, use the front door's own copy: sudo {} door people\n",
                own.display()
            )
        } else {
            String::new()
        };
        anyhow::anyhow!(
            "Nothing was done, because someone else decides what this program is: {why:#}. With sudo it could do \
             anything to this computer.\n{people}\
             To set up or upgrade the front door, download switchboard with your own account, into your home, and \
             run that one with sudo. Don't copy this one."
        )
    })
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    /// Laid out as Homebrew does it: a link in `bin` to a program somewhere below `Cellar`.
    fn homebrew() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["bin", "Cellar/switchboard/1/bin"] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        let program = dir.path().join("Cellar/switchboard/1/bin/switchboard");
        fs::write(&program, "").unwrap();
        for path in [
            "",
            "bin",
            "Cellar",
            "Cellar/switchboard",
            "Cellar/switchboard/1",
        ] {
            mode(&dir.path().join(path), 0o755);
        }
        mode(&program, 0o755);
        let link = dir.path().join("bin/switchboard");
        symlink("../Cellar/switchboard/1/bin/switchboard", &link).unwrap();
        (dir, link)
    }

    fn mode(path: &Path, mode: u32) {
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    }

    fn me() -> Trusted {
        Trusted {
            caller: Some(own_uid()),
            groups: vec![],
        }
    }

    #[test]
    fn the_program_of_whoever_calls_sudo_is_fine_and_anyone_elses_is_not() {
        let (dir, link) = homebrew();
        let found = me().follow(&link).unwrap();
        assert_eq!(
            found,
            dir.path()
                .canonicalize()
                .unwrap()
                .join("Cellar/switchboard/1/bin/switchboard")
        );
        if own_uid() == 0 {
            return;
        }
        for caller in [None, Some(own_uid() + 1)] {
            let other = Trusted {
                caller,
                groups: vec![],
            };
            let why = other.follow(&link).unwrap_err().to_string();
            assert!(why.contains("belongs to"), "{why}");
        }
    }

    #[test]
    fn nobody_else_may_write_to_any_step_on_the_way() {
        let (dir, link) = homebrew();
        for step in [
            "",
            "bin",
            "Cellar",
            "Cellar/switchboard",
            "Cellar/switchboard/1/bin/switchboard",
        ] {
            let step = dir.path().join(step);
            for open in [0o775, 0o757] {
                mode(&step, open);
                let why = me().follow(&link).unwrap_err().to_string();
                assert!(why.contains("can write to"), "{why}");
            }
            let group = Trusted {
                groups: vec![fs::metadata(&step).unwrap().gid()],
                ..me()
            };
            assert!(group.follow(&link).is_err(), "0757 is open to everyone");
            mode(&step, 0o775);
            group.follow(&link).unwrap();
            mode(&step, 0o755);
        }
    }

    #[test]
    fn links_that_go_in_circles_end() {
        let dir = tempfile::tempdir().unwrap();
        symlink("b", dir.path().join("a")).unwrap();
        symlink("a", dir.path().join("b")).unwrap();
        let why = me().follow(&dir.path().join("a")).unwrap_err().to_string();
        assert!(why.contains("too many links"), "{why}");
    }
}
