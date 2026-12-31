//! `switchboard door`, until the front door's own entry point takes its place.

/// `args` is everything after `door`, as typed. The result is the exit status.
pub async fn run(_args: Vec<String>) -> anyhow::Result<u8> {
    anyhow::bail!("`switchboard door` is not written yet")
}
