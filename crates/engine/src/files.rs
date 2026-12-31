//! Who else may get at the files that matter: the state directory, the config and token files.

use std::fs::{DirBuilder, File, Metadata, Permissions};
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};
use rustix::fs::OFlags;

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

fn refusal(path: &Path, meta: &Metadata, kind: Kind) -> Option<String> {
    let shown = path.display();
    if meta.uid() != own_uid() && meta.uid() != 0 {
        return Some(format!(
            "{shown} belongs to another account, which can change it; it must belong to you or to root (sudo chown {} {shown})",
            own_uid()
        ));
    }
    match kind {
        Kind::Config => (meta.mode() & 0o022 != 0)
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
