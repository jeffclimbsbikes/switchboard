//! The local control socket described in `docs/control-socket.md`.

pub mod checks;
pub mod client;
pub mod init;
pub mod mcp;
pub mod paths;
mod server;
pub mod status;

pub use server::{Control, Options, open};

#[cfg(test)]
mod tests;
