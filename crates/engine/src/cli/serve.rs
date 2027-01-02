//! `serve`, `stdio` and the other commands that need the engine's own parts.

use std::future::{Future, pending};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rusqlite::Connection;
use serde_json::json;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

use super::replaced::{self, Program};
use super::{EXIT_STATE_TAKEN, log};
use crate::api::Core;
use crate::config::Config;
use crate::control::{self, status::printable};
use crate::core::archive::Failed;
use crate::core::sessions::DRAIN_LIMIT;
use crate::db::Db;
use crate::engine;
use crate::http::auth;
use crate::link::Links;

/// What the running engine does besides answering as a [`Core`].
#[async_trait]
pub trait Engine: Send + Sync {
    /// Starts everything that runs on its own and opens the web, door and link listeners.
    async fn open(&self) -> anyhow::Result<()>;
    /// No new turns from the moment this returns (`Core::draining` is true by then); the future resolves,
    /// with the sessions it had to interrupt, once the running ones ended.
    fn drain(&self) -> Pin<Box<dyn Future<Output = Vec<String>> + Send + '_>>;
    /// Whether a restart now would go unnoticed: nothing runs, waits for a person, or would start by itself
    /// afterwards.
    fn quiet(&self) -> bool;
    /// What of this engine does not work, each with what to do about it.
    fn problems(&self) -> Vec<String> {
        Vec::new()
    }
    /// Closes the listeners and ends every agent process.
    async fn close(&self);
    /// MCP over stdin and stdout, until stdin ends.
    async fn stdio(&self) -> anyhow::Result<()>;
}

pub struct Parts {
    pub core: Arc<dyn Core>,
    pub links: Arc<dyn Links>,
    pub engine: Arc<dyn Engine>,
}

/// One connected client, as `grants` prints it: a line of JSON each.
fn connected_clients(db: &Db) -> anyhow::Result<Vec<String>> {
    let grants = auth::list_grants(db)?;
    Ok(grants
        .iter()
        .map(serde_json::to_string)
        .collect::<Result<_, _>>()?)
}

/// Signs every connected client out and says how many tokens that ended.
fn revoke_clients(db: &Db) -> anyhow::Result<usize> {
    Ok(auth::revoke_all(db)?)
}

/// Holds the state directory until dropped or the process ends, however it ends. The TypeScript engine
/// takes the same lock, so the two never serve one directory at once.
pub struct Claim(#[allow(dead_code)] Connection);

#[derive(Debug, thiserror::Error)]
pub enum ClaimError {
    #[error("switchboard is already running on {}; stop it first", .0.display())]
    Taken(PathBuf),
    #[error("cannot lock the state directory {}: {why}", dir.display())]
    Failed { dir: PathBuf, why: String },
}

pub fn claim_state(dir: &Path) -> Result<Claim, ClaimError> {
    let failed = |e: &dyn std::fmt::Display| ClaimError::Failed {
        dir: dir.to_owned(),
        why: e.to_string(),
    };
    crate::files::private_directory(dir).map_err(|e| failed(&format!("{e:#}")))?;
    let lock = Connection::open(dir.join("serve.lock")).map_err(|e| failed(&e))?;
    lock.busy_timeout(Duration::from_secs(1))
        .map_err(|e| failed(&e))?;
    match lock.execute_batch("BEGIN EXCLUSIVE") {
        Ok(()) => Ok(Claim(lock)),
        Err(e) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) => {
            Err(ClaimError::Taken(dir.to_owned()))
        }
        Err(e) => Err(failed(&e)),
    }
}

/// One message per SIGTERM or SIGINT from now on.
fn signals() -> std::io::Result<mpsc::UnboundedReceiver<()>> {
    let (send, receive) = mpsc::unbounded_channel();
    for kind in [SignalKind::terminate(), SignalKind::interrupt()] {
        let mut stream = signal(kind)?;
        let send = send.clone();
        tokio::spawn(
            async move { while stream.recv().await.is_some() && send.send(()).is_ok() {} },
        );
    }
    Ok(receive)
}

/// Resolves once the login shell, too slow when the engine started, names folders its `PATH` lacks and
/// nothing is running, so that a restart picks them up. The first try is after `first`.
async fn path_arrived(state_dir: &Path, first: Duration, quiet: impl Fn() -> bool) {
    for wait in [1, 5, 15] {
        tokio::time::sleep(first * wait).await;
        let dir = state_dir.to_owned();
        let more = tokio::task::spawn_blocking(move || crate::net::more_path(&dir)).await;
        if matches!(more, Ok(Some(false))) {
            break;
        }
        if matches!(more, Ok(Some(true))) {
            log("the login shell has reported its PATH; restarting once nothing is running");
            let mut was_quiet = false;
            loop {
                tokio::time::sleep(first).await;
                let is_quiet = quiet();
                if was_quiet && is_quiet {
                    return;
                }
                was_quiet = is_quiet;
            }
        }
    }
    pending().await
}

/// With `service`, something starts the engine again when it exits; the value is how often to look whether the
/// program was replaced. With `path_unread`, the login shell did not say what its `PATH` is.
pub async fn run(
    config: Arc<Config>,
    config_path: &Path,
    service: Option<Duration>,
    path_unread: bool,
) -> anyhow::Result<u8> {
    let path_retry = service.filter(|_| path_unread);
    let program = service.and_then(|every| {
        let found = replaced::started_by().and_then(|path| Program::at(path, config_path));
        match found {
            Ok(program) => Some((program, every)),
            Err(e) => {
                log(&format!(
                    "warning: will not notice an update of this program: {e}"
                ));
                None
            }
        }
    });
    let claim = match claim_state(&config.state_dir) {
        Ok(claim) => claim,
        Err(e @ ClaimError::Taken(_)) => {
            log(&e.to_string());
            return Ok(EXIT_STATE_TAKEN);
        }
        Err(e) => return Err(e.into()),
    };
    let parts = engine::listening(config.clone()).await?;
    let code = supervise(
        config,
        config_path,
        service.is_some(),
        program,
        path_retry,
        parts,
        signals,
    )
    .await?;
    drop(claim);
    // A second signal asks to be gone now, whatever is still running.
    std::process::exit(code.into())
}

/// Serves until told to stop, then drains. The result is the exit status: 0 after a drain, 1 when a
/// second signal cut it short.
async fn supervise(
    config: Arc<Config>,
    config_path: &Path,
    service: bool,
    program: Option<(Program, Duration)>,
    path_retry: Option<Duration>,
    parts: Parts,
    signals: impl FnOnce() -> std::io::Result<mpsc::UnboundedReceiver<()>>,
) -> anyhow::Result<u8> {
    let Parts {
        core,
        links,
        engine,
    } = parts;
    // Before the socket appears: whoever sees it may signal us.
    let mut signals = signals()?;
    engine.open().await?;
    let (restart, mut restarts) = mpsc::unbounded_channel();
    let state_dir = config.state_dir.clone();
    let options = control::Options {
        config,
        config_path: config_path.to_owned(),
        core,
        links,
        problems: {
            let engine = engine.clone();
            Box::new(move || engine.problems())
        },
        service,
        restart: Box::new(move || {
            let _ = restart.send(());
        }),
    };
    let control = match control::open(options).await {
        Ok(control) => Some(control),
        Err(e) => {
            log(&format!("warning: no control socket: {e:#}"));
            None
        }
    };

    let replaced = async {
        match &program {
            Some((program, every)) => program.replaced(*every, || engine.quiet()).await,
            None => pending().await,
        }
    };
    tokio::pin!(replaced);
    let path = async {
        match path_retry {
            Some(first) => path_arrived(&state_dir, first, || engine.quiet()).await,
            None => pending().await,
        }
    };
    tokio::pin!(path);

    let mut signalled = false;
    let mut drain = None;
    let interrupted = loop {
        tokio::select! {
            Some(()) = signals.recv() => {
                if signalled {
                    log("second signal, exiting now; running turns continue after the next start");
                    return Ok(1);
                }
                signalled = true;
            }
            Some(()) = restarts.recv() => {}
            () = &mut replaced, if drain.is_none() => log("restarting into the new program"),
            () = &mut path, if drain.is_none() => {}
            done = async {
                match drain.as_mut() {
                    Some(drain) => drain.await,
                    None => pending().await,
                }
            } => break done,
        }
        if drain.is_none() {
            log(&format!(
                "draining: letting running turns finish (up to {} min)",
                DRAIN_LIMIT.as_secs() / 60
            ));
            drain = Some(engine.drain());
            if let Some(control) = &control {
                control.publish();
            }
        }
    };
    if !interrupted.is_empty() {
        log(&format!(
            "interrupted {}; they continue after the restart",
            interrupted.join(", ")
        ));
    }
    log("shutting down");
    engine.close().await;
    if let Some(control) = control {
        control.close().await;
    }
    Ok(0)
}

/// MCP over stdin and stdout: through the running engine when there is one, else with one of its own.
pub async fn stdio(config: Arc<Config>) -> anyhow::Result<u8> {
    // A service that is switched on owns the state directory, also in the seconds it is restarting.
    let home = crate::config::parse::home_dir();
    let running = if cfg!(target_os = "linux")
        && super::setup::serves(&super::setup::config_home(&home), &home, &config.state_dir)
    {
        Some(control::mcp::Running::service(&config))
    } else {
        control::mcp::Running::find(&config).await
    };
    if let Some(running) = running {
        let mut signals = signals()?;
        let input = tokio::io::BufReader::new(tokio::io::stdin());
        tokio::select! {
            served = crate::mcp::stdio(Arc::new(running), input, tokio::io::stdout()) => served?,
            // A read of stdin cannot be called off, and would hold up a plain return.
            _ = signals.recv() => std::process::exit(0),
        }
        return Ok(0);
    }
    // Two engines on one database would both pick up its sessions.
    let claim = claim_state(&config.state_dir)?;
    let engine = engine::quiet(config).await?.engine;
    engine.open().await?;
    let mut signals = signals()?;
    let served = tokio::select! {
        served = engine.stdio() => served,
        _ = signals.recv() => Ok(()),
    };
    engine.close().await;
    drop(claim);
    served?;
    Ok(0)
}

fn database(config: &Config) -> anyhow::Result<Db> {
    Db::open(&config.database())
}

pub fn grants_command(config: &Config, revoke: bool) -> anyhow::Result<u8> {
    let db = database(config)?;
    if revoke {
        println!("revoked {} token(s)", revoke_clients(&db)?);
        return Ok(0);
    }
    let grants = connected_clients(&db)?;
    for (name, m) in &config.machine_clients {
        println!(
            "{}",
            json!({
                "machine_client": name,
                "agents": m.agents,
                "workspaces": m.workspaces,
                "token_file": m.token_file,
                "revoke": "delete or rotate the token file",
            })
        );
    }
    if grants.is_empty() {
        println!("no active grants");
    }
    for grant in grants {
        println!("{grant}");
    }
    Ok(0)
}

pub async fn archive_command(config: Arc<Config>, dry_run: bool) -> anyhow::Result<u8> {
    // Only the running engine knows which sessions are in use. A dry run changes nothing.
    let claim = if dry_run || config.archive.is_none() {
        None
    } else {
        Some(claim_state(&config.state_dir)?)
    };
    let Some(archive) = engine::archive_alone(&config, database(&config)?)? else {
        eprintln!("no [archive] section in the config");
        return Ok(1);
    };
    let run = archive.run(dry_run).await;
    drop(claim);
    let verb = if dry_run { "would archive" } else { "archived" };
    let colon = if run.sessions.is_empty() { "" } else { ":" };
    println!("{verb} {} session(s){colon}", run.sessions.len());
    for s in &run.sessions {
        let file = s
            .file
            .as_ref()
            .map_or_else(String::new, |f| format!("  → {f}"));
        let day = s.updated_at.get(..10).unwrap_or(&s.updated_at);
        println!(
            "{}",
            printable(&format!(
                "  {}  {}  {day}  {}{file}",
                s.name, s.agent, s.title
            ))
        );
    }
    for Failed { name, error } in &run.failed {
        eprintln!("{}", printable(&format!("  failed {name}: {error}")));
    }
    Ok(u8::from(!run.failed.is_empty()))
}

#[cfg(test)]
#[path = "serve_tests.rs"]
mod tests;
