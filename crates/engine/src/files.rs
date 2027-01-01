//! Who else may get at the files that matter: the state directory, the config and token files.

use std::fs::{DirBuilder, File, Metadata, Permissions};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};
use nix::unistd::{Group, Uid, User};
use rustix::fs::OFlags;

/// The group of this account alone, if it has one: many Linux systems give each account its own, and make new
/// files writable by it.
pub fn own_group(uid: u32) -> nix::Result<Option<u32>> {
    let Some(user) = User::from_uid(Uid::from_raw(uid))? else {
        return Ok(None);
    };
    Ok(Group::from_gid(user.gid)?
        .filter(|g| g.name == user.name && g.mem.iter().all(|member| *member == user.name))
        .map(|g| g.gid.as_raw()))
}

fn own_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Makes `dir` a directory that only this account can enter, correcting one that is more open. Call this
/// before opening any file in a state directory: what is in it is readable by others until then.
pub fn private_directory(dir: &Path) -> anyhow::Result<()> {
    // Without a trailing slash, which would follow a symlink.
    let dir: PathBuf = dir.components().collect();
    let shown = dir.display();
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .with_context(|| format!("could not make {shown}"))?;
    let found = std::fs::symlink_metadata(&dir)?;
    ensure!(
        found.is_dir(),
        "{shown} must be a directory itself, not a link to one"
    );
    ensure!(
        found.uid() == own_uid(),
        "{shown} belongs to another account; choose a state_dir of your own"
    );
    if found.mode() & 0o777 != 0o700 {
        std::fs::set_permissions(&dir, Permissions::from_mode(0o700))
            .with_context(|| format!("could not close {shown} to others"))?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Others may read it, but it says what runs, so only its owner may change it.
    Config,
    /// Whoever can read it has the access it gives.
    Token,
}

fn only_the_owner(meta: &Metadata) -> bool {
    own_group(meta.uid()).is_ok_and(|group| group == Some(meta.gid()))
}

fn refusal(path: &Path, meta: &Metadata, kind: Kind) -> Option<String> {
    let shown = path.display();
    if meta.uid() != own_uid() && meta.uid() != 0 {
        return Some(format!(
            "{shown} belongs to another account, which can change it; it must belong to you or to root (sudo chown {} {shown})",
            own_uid()
        ));
    }
    match kind {
        Kind::Config => (meta.mode() & 0o002 != 0
            || meta.mode() & 0o020 != 0 && !only_the_owner(meta))
        .then(|| format!("others can change {shown}; run: chmod go-w {shown}")),
        Kind::Token => (meta.mode() & 0o066 != 0)
            .then(|| format!("others can read or change {shown}; run: chmod 600 {shown}")),
    }
}

/// The text of a file, at most `limit` bytes of it, if nobody else can get at it in the way `kind` rules
/// out. What is checked is the file that is read.
pub fn read_guarded(path: &Path, kind: Kind, limit: u64) -> anyhow::Result<String> {
    let file = File::options()
        .read(true)
        // A pipe in its place must not hang the reader.
        .custom_flags(OFlags::NONBLOCK.bits().cast_signed())
        .open(path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "{} is not a file", path.display());
    if let Some(why) = refusal(path, &meta, kind) {
        bail!(why);
    }
    let mut text = String::new();
    file.take(limit).read_to_string(&mut text)?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().mode() & 0o777
    }

    fn set(path: &Path, mode: u32) {
        std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn a_state_directory_ends_up_closed_to_others() {
        let root = tempfile::tempdir().unwrap();
        let made = root.path().join("a/b");
        private_directory(&made).unwrap();
        assert_eq!(mode(&made), 0o700);
        set(&made, 0o755);
        private_directory(&made).unwrap();
        assert_eq!(mode(&made), 0o700);
    }

    #[test]
    fn a_link_is_not_taken_for_a_state_directory() {
        let root = tempfile::tempdir().unwrap();
        let (real, link) = (root.path().join("real"), root.path().join("link"));
        std::fs::create_dir(&real).unwrap();
        set(&real, 0o755);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        for path in [link.clone(), PathBuf::from(format!("{}/", link.display()))] {
            let error = private_directory(&path).unwrap_err().to_string();
            assert!(error.contains("not a link"), "{error}");
        }
        assert_eq!(mode(&real), 0o755);
    }

    #[test]
    fn a_file_others_can_get_at_is_refused_with_what_to_run() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("f");
        std::fs::write(&file, "text").unwrap();
        // Where this account has a group of its own, that group is nobody else.
        let shared = own_group(own_uid()).unwrap().is_none();
        let by_group = if shared { 0o664 } else { 0o666 };
        for (kind, fine, bad, fix) in [
            (
                Kind::Config,
                [0o600, 0o644],
                [by_group, 0o646],
                "chmod go-w ",
            ),
            (Kind::Token, [0o600, 0o400], [0o640, 0o604], "chmod 600 "),
        ] {
            for bits in fine {
                set(&file, bits);
                assert_eq!(read_guarded(&file, kind, 100).unwrap(), "text", "{bits:o}");
            }
            for bits in bad {
                set(&file, bits);
                let error = read_guarded(&file, kind, 100).unwrap_err().to_string();
                assert!(error.contains(fix), "{bits:o}: {error}");
            }
        }
        assert!(read_guarded(root.path(), Kind::Config, 100).is_err());
        set(&file, 0o664);
        assert_eq!(read_guarded(&file, Kind::Config, 100).is_ok(), !shared);
    }
}
