//! Runs the user's own `claude` and turns its stream-json control protocol into switchboard's driver
//! events. The protocol is written down in `docs/claude-driver.md`.

pub mod driver;
pub mod event;
pub mod invocation;
pub mod process;
pub mod protocol;
pub mod session;
pub mod subagents;
pub mod usage;
pub mod wire;
