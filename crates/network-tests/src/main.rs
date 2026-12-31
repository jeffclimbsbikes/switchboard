//! Holds the engine to its promises from the outside, on a network of machines in Docker Compose.
//! `test/network/README.md` says how to run it.

mod door;
mod lab;
mod probe;
mod scenarios;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the scenarios against machines that are already up.
    Run(scenarios::Options),
    /// Write the state directory of the upgrade scenario again. Needs the TypeScript engine.
    Fixture {
        #[arg(long)]
        project: String,
    },
    /// The front door, with its signing keys from a file.
    Door {
        #[arg(long)]
        config: std::path::PathBuf,
        #[arg(long)]
        keys: std::path::PathBuf,
    },
    /// The MCP client that runs inside a machine.
    #[command(subcommand)]
    Probe(probe::Probe),
}

#[tokio::main]
async fn main() -> ExitCode {
    let done = match Cli::parse().command {
        // Scenario futures are not `Send`; they spend their time waiting on other processes anyway.
        Command::Run(options) => {
            tokio::task::LocalSet::new()
                .run_until(scenarios::run(options))
                .await
        }
        Command::Fixture { project } => scenarios::fixture(&project).await.map(|()| true),
        Command::Door { config, keys } => door::run(config, keys).await.map(|()| true),
        Command::Probe(probe) => probe::run(probe).await.map(|()| true),
    };
    match done {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
