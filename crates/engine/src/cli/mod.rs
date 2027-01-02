//! The commands: what `switchboard <command>` does, what it prints and how it exits.

mod check;
mod remote;
pub mod serve;
pub mod setup;

mod door;
mod logfile;
mod replaced;

use std::ffi::OsString;
use std::io::IsTerminal;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf, absolute};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::error::ErrorKind;
use clap::{Parser, Subcommand};

use crate::config::Config;
use crate::config::parse::{default_config_path, load};
use crate::control::status::printable;
use crate::control::{init, paths};

const USAGE: &str = concat!(
    "switchboard ",
    env!("CARGO_PKG_VERSION"),
    " — MCP control plane for coding-agent sessions

usage: switchboard <command> [--config <file>]

  serve      run the engine: MCP and the dashboard over HTTP, the control socket, linked machines
  stdio      MCP over stdin/stdout, for local clients (Claude Code, Desktop)
  setup      ask what this computer should do and set it up
  check      validate the config and look for the agent executables
  status     what the running serve is doing; --json. Exits 3 when none is running
  init       write a first config: --workspace <dir>... [--owner <email>], once; --json
  paths      where the config, state and control socket are (--json)
  machines   the machines this one controls; machines remove <name>
  add        control another machine: add [address] [--replace], then the code it shows
  control    who controls this one; control open, allow, deny, leave
  grants     list connected clients; --revoke signs them all out
  archive    summarize old sessions into the archive and remove them; --dry-run lists them
  door       the front door for several people on one computer (docs/door.md)

config: --config, $SWITCHBOARD_CONFIG, or ~/.config/switchboard/config.toml"
);

/// Exit status when another engine holds the state directory.
/// For a person who ends the control of another switchboard.
pub const DONE_STAYS_DONE: &str = "It had this account's access until now, so it could have copied keys, changed files or left something running: that is not undone.";
/// The same, when this switchboard controls machines itself.
pub const KEY_STAYS: &str = "The machines this one controls know it by a key that could have been copied too. If you no longer trust the other switchboard, remove them all here and add them again: that makes a new key.";
pub const EXIT_STATE_TAKEN: u8 = 4;
pub const EXIT_NOT_RUNNING: u8 = 3;
const EXIT_USAGE: u8 = 2;

#[derive(Parser)]
#[command(
    name = "switchboard",
    override_help = USAGE,
    disable_version_flag = true,
    disable_help_subcommand = true
)]
struct Cli {
    #[arg(short, long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Print the raw body.
    #[arg(long, global = true)]
    json: bool,
    #[arg(long)]
    version: bool,
    /// For tests: how often a service looks whether its program was replaced, in milliseconds.
    #[arg(long, global = true, hide = true, value_name = "MS")]
    look_every: Option<u64>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    Serve {
        /// Set by the engine itself when it starts over with the login shell's `PATH`. Here and not on the
        /// command line as a whole, where it would swallow `setup --service`.
        #[arg(long, hide = true)]
        service: bool,
        /// Set with it when the login shell did not say what its `PATH` is.
        #[arg(long, hide = true)]
        path_unread: bool,
    },
    Stdio,
    Check,
    Status,
    Paths,
    Init {
        #[arg(long = "workspace", value_name = "DIR")]
        workspaces: Vec<PathBuf>,
        #[arg(value_name = "DIR")]
        more: Vec<PathBuf>,
        #[arg(long, value_name = "EMAIL")]
        owner: Option<String>,
    },
    Grants {
        #[arg(long)]
        revoke: bool,
    },
    Archive {
        #[arg(long)]
        dry_run: bool,
    },
    Machines {
        #[command(subcommand)]
        action: Option<remote::MachinesAction>,
    },
    Add {
        address: Option<String>,
        /// Take the place of a machine with the same name that does not answer.
        #[arg(long)]
        replace: bool,
    },
    Control {
        #[command(subcommand)]
        action: Option<remote::ControlAction>,
    },
    Setup {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    Door {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

/// The service manager adds the time.
fn log_to_stderr() {
    use tracing_subscriber::filter::{LevelFilter, Targets};
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let ours = Targets::new()
        .with_target("switchboard", LevelFilter::INFO)
        .with_default(LevelFilter::WARN);
    let lines = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_target(false)
        .without_time();
    let _ = tracing_subscriber::registry()
        .with(lines)
        .with(ours)
        .try_init();
}

pub fn log(line: &str) {
    eprintln!("[switchboard] {line}");
}

/// This program with the same arguments but without `SWITCHBOARD_SERVICE`, which is ours alone: agents
/// inherit the engine's environment and must not get it. With `path`, the engine is a service's `serve`.
fn restarted(
    exe: &Path,
    mut args: impl Iterator<Item = OsString>,
    path: Option<(String, bool)>,
) -> std::process::Command {
    let name = args.next().unwrap_or_else(|| OsString::from("switchboard"));
    let mut command = std::process::Command::new(exe);
    command
        .arg0(name)
        .args(args)
        .env_remove("SWITCHBOARD_SERVICE");
    if let Some((path, read)) = path {
        command.env("PATH", path).arg("--service");
        if !read {
            command.arg("--path-unread");
        }
    }
    command
}

/// Replaces this process, keeping its pid, so a service manager notices nothing. Returns only if that failed.
fn start_over(service: Option<&Path>) {
    // Not the file this process runs: an update may have put another one in its place by now.
    let exe = match replaced::started_by() {
        Ok(exe) => exe,
        Err(e) => return log(&format!("warning: cannot find this program: {e}")),
    };
    let path =
        service.map(|config| crate::net::service_path(&paths::resolve(config).state_dir, log));
    let error = restarted(&exe, std::env::args_os(), path).exec();
    log(&format!("warning: could not start over: {error}"));
}

pub fn run() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => return usage_error(&error),
    };
    if let Some(set) = std::env::var_os("SWITCHBOARD_SERVICE") {
        let service = set == "1" && matches!(cli.command, Some(Command::Serve { .. }));
        // Before starting over, so what that says is in the log too.
        if service && cfg!(target_os = "macos") && !std::io::stdout().is_terminal() {
            logfile::take_over();
        }
        let config = cli.config.clone().unwrap_or_else(default_config_path);
        start_over(service.then_some(&config));
    }
    if cli.version {
        println!("{}", crate::VERSION);
        return ExitCode::SUCCESS;
    }
    let Some(command) = cli.command else {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    };
    let config = cli.config.unwrap_or_else(default_config_path);
    let config = absolute(&config).unwrap_or(config);
    log_to_stderr();
    let look = cli
        .look_every
        .map_or(replaced::LOOK_EVERY, Duration::from_millis);
    let service = matches!(command, Command::Serve { service: true, .. });
    if service && cfg!(target_os = "macos") {
        logfile::keep_small(look);
    }
    let outcome = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|runtime| {
            let code = runtime.block_on(dispatch(command, &config, cli.json, look));
            // A read of stdin may still be waiting in the background.
            runtime.shutdown_background();
            code
        });
    match outcome {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            log(&format!("{error:#}"));
            ExitCode::FAILURE
        }
    }
}

fn usage_error(error: &clap::Error) -> ExitCode {
    match error.kind() {
        ErrorKind::DisplayHelp => {
            let _ = error.print();
            ExitCode::SUCCESS
        }
        ErrorKind::InvalidSubcommand => {
            let _ = error.print();
            eprintln!("{USAGE}");
            ExitCode::from(EXIT_USAGE)
        }
        ErrorKind::UnknownArgument => {
            let _ = error.print();
            ExitCode::FAILURE
        }
        _ => {
            let _ = error.print();
            ExitCode::from(EXIT_USAGE)
        }
    }
}

fn read_config(path: &Path) -> anyhow::Result<Arc<Config>> {
    load(path).map(Arc::new)
}

async fn dispatch(
    command: Command,
    config: &Path,
    json: bool,
    look: Duration,
) -> anyhow::Result<u8> {
    let socket = || paths::resolve(config).socket;
    match command {
        Command::Paths => {
            println!("{}", serde_json::to_string(&paths::resolve(config))?);
            Ok(0)
        }
        Command::Status => remote::status(&socket(), json).await,
        Command::Machines { action } => remote::machines(&socket(), action, json).await,
        Command::Add { address, replace } => remote::add(&socket(), address, replace, json).await,
        Command::Control { action } => remote::control(&socket(), action, json).await,
        Command::Init {
            mut workspaces,
            more,
            owner,
        } => {
            workspaces.extend(more);
            Ok(first_config(config, &workspaces, owner.as_deref(), json)?)
        }
        Command::Setup { mut args } => {
            // Before `setup`'s own arguments it is read as the command line's.
            if json {
                args.push("--json".into());
            }
            setup::run(config, args).await
        }
        Command::Door { args } => door::run(args).await,
        Command::Check => check::run(&*read_config(config)?),
        Command::Grants { revoke } => serve::grants_command(&*read_config(config)?, revoke),
        Command::Archive { dry_run } => serve::archive_command(read_config(config)?, dry_run).await,
        Command::Stdio => serve::stdio(read_config(config)?).await,
        Command::Serve {
            service,
            path_unread,
        } => {
            let look = service.then_some(look);
            serve::run(read_config(config)?, config, look, path_unread).await
        }
    }
}

fn first_config(
    config: &Path,
    dirs: &[PathBuf],
    owner: Option<&str>,
    json: bool,
) -> anyhow::Result<u8> {
    // Whoever runs this may have started it with Finder's bare environment.
    let search = OsString::from(crate::net::login_path(|_| {}));
    match init::write(config, dirs, owner, &search) {
        Ok(written) if json => println!("{}", serde_json::to_string(&written)?),
        Ok(written) => println!(
            "wrote {}\n\n{}",
            printable(&written.config.display().to_string()),
            written.content.trim()
        ),
        Err(sentence) => {
            eprintln!("{sentence}");
            return Ok(1);
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_gets_the_login_path_and_is_not_told_about_the_service() {
        let dir = tempfile::tempdir().unwrap();
        let env = dir.path().join("env");
        // Stands for the engine started over, then an agent it starts with its own environment.
        let engine = crate::testing::script(
            dir.path(),
            "engine",
            &format!(
                "echo \"$@\" > '{0}'\n/bin/sh -c /usr/bin/env >> '{0}'",
                env.display()
            ),
        );
        let args = ["switchboard", "serve", "--config", "c.toml"].map(OsString::from);
        let path = Some(("/from/the/shell:/usr/bin".to_owned(), true));
        let mut command = restarted(&engine, args.into_iter(), path);
        assert!(
            command
                .get_envs()
                .any(|(k, v)| k == "SWITCHBOARD_SERVICE" && v.is_none())
        );
        assert!(command.status().unwrap().success());
        let seen = std::fs::read_to_string(env).unwrap();
        assert!(
            seen.starts_with("serve --config c.toml --service\n"),
            "{seen}"
        );
        assert!(seen.contains("\nPATH=/from/the/shell:/usr/bin\n"), "{seen}");
        assert!(!seen.contains("SWITCHBOARD_SERVICE"), "{seen}");
        assert!(Cli::try_parse_from(["switchboard", "serve", "--service"]).is_ok());
        let unread = restarted(
            &engine,
            ["switchboard", "serve"].map(OsString::from).into_iter(),
            Some((String::new(), false)),
        );
        // The Homebrew cask waits for processes that start like this.
        let args: Vec<_> = unread.get_args().collect();
        assert_eq!(args, ["serve", "--service", "--path-unread"]);
    }

    #[test]
    fn door_and_setup_get_everything_after_their_name_as_typed() {
        let parsed = |line: &str| Cli::try_parse_from(line.split(' ')).ok()?.command;
        let typed = ["serve", "--config", "/etc/door.toml"];
        assert!(matches!(
            parsed("switchboard door serve --config /etc/door.toml"),
            Some(Command::Door { args }) if args == typed
        ));
        assert!(matches!(
            parsed("switchboard setup --yes --folder x"),
            Some(Command::Setup { args }) if args == ["--yes", "--folder", "x"]
        ));
        // Nothing of the command line's own takes one of `setup`'s options when it comes first.
        for first in [
            "--folder",
            "--agent",
            "--owner",
            "--no-owner",
            "--service",
            "--no-service",
            "--control",
            "--no-control",
            "--yes",
            "-y",
        ] {
            let typed = format!("switchboard setup {first} --yes");
            assert!(
                matches!(parsed(&typed), Some(Command::Setup { args }) if args == [first, "--yes"]),
                "{typed}"
            );
        }
    }
}
