//! `switchboard setup`.

use std::path::Path;

/// `args` is everything after `setup`, as typed. The result is the exit status.
pub async fn run(_config: &Path, _args: Vec<String>) -> anyhow::Result<u8> {
    anyhow::bail!("`switchboard setup` is not written yet; use `switchboard init`")
}
