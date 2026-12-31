//! The switchboard engine: one per person per computer. `docs/engine.md` says how the parts fit together.

pub mod api;
pub mod cli;
pub mod config;
pub mod control;
pub mod core;
pub mod db;
pub mod door;
pub mod drivers;
<<<<<<< HEAD
pub mod engine;
=======
#[cfg(test)]
#[path = "../examples/support/find.rs"]
mod fakes;
>>>>>>> rs-fakes
pub mod fetch;
pub mod http;
pub mod link;
pub mod mcp;
pub mod net;
#[cfg(test)]
pub mod testing;
pub mod time;
pub mod types;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
