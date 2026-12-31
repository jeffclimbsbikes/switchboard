//! The front door: one public address for several people who each have their own switchboard on this computer.
//! It signs a person in and passes the request to the engine in that person's account. `docs/door.md`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use clap::{Args as ClapArgs, Subcommand};
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

pub mod accept;
pub mod config;
pub mod people;
pub mod proxy;
pub mod setup;
pub mod sign_in;
mod wire;

#[cfg(test)]
mod tests;

use crate::db::Db;
use config::{DoorConfig, Listen};
use people::People;
use sign_in::{SignIn, SignInSetup};

/// The header that tells an engine who is asking; it counts only on the engine's own door socket.
pub const EMAIL_HEADER: &str = "x-switchboard-email";

/// The account the front door runs as, unless setup was told otherwise.
pub const DOOR_ACCOUNT: &str = if cfg!(target_os = "macos") {
    "_switchboard-door"
} else {
    "switchboard-door"
};

pub const CONFIG_FILE: &str = "/etc/switchboard/door.toml";

pub(crate) const SOCKETS: &str = if cfg!(target_os = "macos") {
    "/var/db/switchboard"
} else {
    "/run/switchboard"
};

/// Where the engine of `account` listens for the front door.
pub fn engine_socket(account: &str) -> PathBuf {
    Path::new(SOCKETS).join(account).join("engine.sock")
}

#[derive(Debug, ClapArgs)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the front door (the service does this)
    Serve {
        #[arg(long, default_value = CONFIG_FILE)]
        config: PathBuf,
    },
    /// Make its account, config and service on this computer, or bring them up to date
    Setup(setup::SetupArgs),
    /// List, add or remove the people who may sign in
    People(setup::PeopleArgs),
}

/// `sign_in` makes the part that signs people in; only `serve` calls it.
pub async fn run<F>(args: Args, sign_in: F) -> anyhow::Result<()>
where
    F: FnOnce(SignInSetup) -> anyhow::Result<Arc<dyn SignIn>>,
{
    match args.command {
        Command::Serve { config } => {
            let stop = CancellationToken::new();
            let mut term = signal(SignalKind::terminate())?;
            let mut int = signal(SignalKind::interrupt())?;
            let stopping = stop.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = int.recv() => {}
                }
                stopping.cancel();
            });
            serve(&config, sign_in, stop).await
        }
        Command::Setup(args) => tokio::task::spawn_blocking(move || setup::setup(args)).await?,
        Command::People(args) => tokio::task::spawn_blocking(move || setup::people(args)).await?,
    }
}

/// Runs until `stop`. `SIGHUP` reads the list of people again.
pub async fn serve<F>(file: &Path, sign_in: F, stop: CancellationToken) -> anyhow::Result<()>
where
    F: FnOnce(SignInSetup) -> anyhow::Result<Arc<dyn SignIn>>,
{
    if rustix::process::geteuid().is_root() {
        anyhow::bail!(
            "The front door does not run as root. `sudo switchboard door setup` makes an account and a service for it."
        );
    }
    let mut hangup = signal(SignalKind::hangup())?;
    let config = config::read(file)?;
    let db = open_database(&config)?;
    let people = Arc::new(People::new(db.clone())?);
    let sign_in = sign_in(SignInSetup {
        public_url: config.public_url.clone(),
        team: config.team.clone(),
        aud: config.aud.clone(),
        db,
        allowed: {
            let people = people.clone();
            Arc::new(move |email| people.allows(email))
        },
    })?;
    people.replace(people::look_up(config.people.clone())?, sign_in.as_ref())?;

    if let Listen::Port(at) = &config.listen {
        warn!(
            "the front door listens on {at}: while it restarts, any account on this computer can listen there \
             instead and receive everyone's tokens. A Unix socket is safer: docs/door.md"
        );
    }
    let listener = wire::Listener::bind(&config.listen).await?;
    let app = proxy::router(people.clone(), sign_in.clone(), &config.public_url)?;
    info!("the front door listens on {}", config.listen);
    wire::tell_service_manager("READY=1");

    let serving = wire::serve(
        || async { Ok(Some((listener.accept().await?, app.clone()))) },
        stop,
    );
    tokio::pin!(serving);
    loop {
        tokio::select! {
            () = &mut serving => return Ok(()),
            _ = hangup.recv() => match config::read(file).and_then(|c| people::look_up(c.people)) {
                // Whoever was removed must be out: if their tokens cannot be ended, stop, and the next start tries again.
                Ok(fresh) => {
                    let ended = people.replace(fresh, sign_in.as_ref())?;
                    info!("read the list of people again; access ended for {ended}");
                }
                Err(e) => error!("the list of people stays as it was: {e:#}"),
            },
        }
    }
}

fn open_database(config: &DoorConfig) -> anyhow::Result<Db> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = &config.state_dir;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("could not make {}", dir.display()))?;
    config::private_directory(dir)?;
    Db::open(&dir.join("door.db"))
}
