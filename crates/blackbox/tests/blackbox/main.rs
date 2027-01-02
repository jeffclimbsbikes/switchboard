//! The black-box suite: everything a chat client or a person relies on, held to the built program.
//! `cargo build -p switchboard && cargo test -p blackbox --test blackbox`.

mod cli;
mod clients;
mod contract;
mod control;
mod disk_full;
mod lifecycle;
mod pairing;
mod repair;
mod signin;
mod update;
