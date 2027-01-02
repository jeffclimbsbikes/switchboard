//! `switchboard setup`: looks at what is here, asks (or takes options), says what it will do, then does it.

mod discover;
mod edit;
pub(crate) mod pairing;
mod plan;
mod service;
pub(crate) mod ui;
pub(crate) mod widgets;

use std::ffi::OsString;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, ValueEnum};
use serde_json::json;

use self::edit::{Changes, NewAgent};
use self::plan::{Answers, Current, Engine, Manager, Present, Step, plan};
use self::ui::{Stopped, Ui};
use self::widgets::{Input, Item, Line, Multi, Picked, Select, Tone, clean};
use crate::config::AgentKind;
use crate::config::parse::{MAX_CONFIG, expand_home, home_dir, is_email, parse};
use crate::control::client::request;
use crate::control::status::{EngineState, Status};
use crate::control::{checks, paths};
use crate::files::{Kind, read_guarded};
use crate::link::{Invitation, UpstreamState};

const EXIT_USAGE: u8 = 2;
const EXIT_STOPPED: u8 = 130;
const FIRST_PORT: u16 = 8787;
const LINK_PORT: u16 = 8788;
/// How long the service gets to answer after it is started; longer while it is still at it.
const UP_LIMIT: Duration = Duration::from_secs(20);
const SLOW_UP_LIMIT: Duration = Duration::from_secs(45);
pub(crate) use service::{config_home, serves};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Tool {
    Claude,
    #[value(name = "opencode")]
    OpenCode,
}

impl Tool {
    const ALL: [Tool; 2] = [Tool::Claude, Tool::OpenCode];

    fn id(self) -> &'static str {
        match self {
            Tool::Claude => "claude",
            Tool::OpenCode => "opencode",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Tool::Claude => "Claude Code",
            Tool::OpenCode => "OpenCode",
        }
    }

    fn get_it(self) -> &'static str {
        match self {
            Tool::Claude => "curl -fsSL https://claude.ai/install.sh | bash",
            Tool::OpenCode => "curl -fsSL https://opencode.ai/install | bash",
        }
    }
}

/// Every question has an option; with all of them given, nothing is asked. On a computer that is already
/// set up, what is not given stays as it is, and folders and agents are added to the ones there.
#[derive(Parser, Default)]
#[command(name = "switchboard setup", no_binary_name = true)]
struct Args {
    /// A folder agents may work in; repeat for more.
    #[arg(long = "folder", value_name = "DIR")]
    folders: Vec<String>,
    /// A coding agent to use; repeat for more.
    #[arg(long = "agent", value_name = "NAME")]
    agents: Vec<Tool>,
    /// Your email, shown on machines you control.
    #[arg(long, value_name = "EMAIL", conflicts_with = "no_owner")]
    owner: Option<String>,
    #[arg(long)]
    no_owner: bool,
    /// Run in the background, also after a reboot.
    #[arg(long, conflicts_with = "no_service")]
    service: bool,
    #[arg(long)]
    no_service: bool,
    /// Show a code so another switchboard can control this one.
    #[arg(long, conflicts_with = "no_control")]
    control: bool,
    #[arg(long)]
    no_control: bool,
    /// Do it without asking for a last yes.
    #[arg(long, short)]
    yes: bool,
    /// Ask nothing and print the result as JSON.
    #[arg(long)]
    json: bool,
    #[arg(long, short, value_name = "FILE")]
    config: Option<PathBuf>,
}

fn either(yes: bool, no: bool) -> Option<bool> {
    (yes || no).then_some(yes)
}

struct Found {
    tool: Tool,
    executable: Option<PathBuf>,
    signed_in: Option<bool>,
}

/// This computer as setup found it.
struct Host {
    home: PathBuf,
    cwd: PathBuf,
    path: PathBuf,
    text: Option<String>,
    socket: PathBuf,
    program: PathBuf,
    found: Vec<Found>,
    /// Agents in the config that are neither Claude Code nor OpenCode; setup leaves them alone.
    others: Vec<String>,
    present: Present,
}

fn tool_of(kind: &AgentKind) -> Option<Tool> {
    match kind {
        AgentKind::Claude { .. } => Some(Tool::Claude),
        AgentKind::Acp { command, .. } => command
            .first()
            .and_then(|c| Path::new(c).file_name())
            .is_some_and(|n| n == "opencode")
            .then_some(Tool::OpenCode),
        AgentKind::Fake => None,
    }
}

/// On the `PATH` of whoever runs setup, else on the one a login shell would have.
async fn find_agents() -> Vec<Found> {
    let own = std::env::var_os("PATH").unwrap_or_default();
    let find = |path: &OsString| Tool::ALL.map(|t| crate::net::find_on_path(t.id(), path));
    let mut executables = find(&own);
    if executables.contains(&None) {
        let login = OsString::from(crate::net::login_path(|_| {}));
        for (have, more) in executables.iter_mut().zip(find(&login)) {
            *have = have.take().or(more);
        }
    }
    let mut found = Vec::new();
    for (tool, executable) in Tool::ALL.into_iter().zip(executables) {
        let signed_in = match (&executable, tool) {
            (Some(path), Tool::Claude) => checks::signed_in(path).await,
            _ => None,
        };
        found.push(Found {
            tool,
            executable,
            signed_in,
        });
    }
    found
}

/// What whoever listens on the control socket says of itself.
struct Seen {
    pid: u32,
    service: bool,
    finishing: bool,
    /// `None` when this program cannot read it: an older engine answers.
    status: Option<Status>,
}

async fn probe(socket: &Path) -> Option<Seen> {
    let limit = Duration::from_secs(5);
    let reply = request(socket, "GET", "/v1/status", None, limit).await;
    let reply = reply.ok().flatten()?;
    let said: serde_json::Value = serde_json::from_slice(&reply.body).unwrap_or_default();
    let status: Option<Status> = reply.read().ok();
    Some(Seen {
        pid: said["pid"]
            .as_u64()
            .and_then(|p| p.try_into().ok())
            .unwrap_or(0),
        service: said["service"].as_bool().unwrap_or(true),
        finishing: said["state"] == "finishing",
        status,
    })
}

async fn look(path: &Path) -> Result<Host, String> {
    let home = home_dir();
    // Read as the engine will, which refuses a file that others can change.
    let text = match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        _ => Some(read_guarded(path, Kind::Config, MAX_CONFIG).map_err(|e| {
            format!(
                "{} has to be fixed first; setup changes nothing in it.\n{e:#}",
                path.display()
            )
        })?),
    };
    let config = text.as_deref().map(parse).transpose().map_err(|e| {
        format!(
            "{} has to be fixed first; setup changes nothing in it.\n{e}",
            path.display()
        )
    })?;
    let socket = paths::resolve(path).socket;
    let program = service::program().map_err(|e| format!("cannot find this program: {e}"))?;
    let engine = probe(&socket).await.map(|s| Engine {
        pid: s.pid,
        service: s.service,
        old: s.status.is_none(),
    });
    let upstream = match &engine {
        Some(_) => pairing::api(&socket, "GET", "/v1/upstream", None)
            .await
            .and_then(|r| r.read::<UpstreamState>())
            .unwrap_or_default(),
        None => UpstreamState::default(),
    };
    let current = config.as_ref().map(|c| Current {
        folders: c
            .workspaces
            .iter()
            .map(|w| (w.id.clone(), w.path.clone()))
            .collect(),
        agents: c
            .agents
            .iter()
            .filter_map(|a| Some((tool_of(&a.kind)?, a.id.clone())))
            .collect(),
        owner: c.owner.clone(),
    });
    let others = config.as_ref().map_or_else(Vec::new, |c| {
        c.agents
            .iter()
            .filter(|a| tool_of(&a.kind).is_none())
            .map(|a| a.id.clone())
            .collect()
    });
    let manager = service::look(&program, path, &home).await;
    Ok(Host {
        cwd: std::env::current_dir().unwrap_or_else(|_| home.clone()),
        home,
        path: path.to_owned(),
        text,
        socket,
        program,
        found: find_agents().await,
        others,
        present: Present {
            config: current,
            manager,
            engine,
            upstream,
        },
    })
}

impl Host {
    fn tilde(&self, path: &Path) -> String {
        discover::tilde(path, &self.home)
    }

    fn folder(&self, typed: &str) -> Result<PathBuf, String> {
        let path = discover::expand(typed, &self.home, &self.cwd);
        if typed.is_empty() {
            Err("Type the folder, such as ~/code/app.".into())
        } else if path.is_dir() {
            Ok(path)
        } else {
            Err(format!("{} is not a folder.", self.tilde(&path)))
        }
    }

    fn state_dir(&self) -> &Path {
        self.socket.parent().unwrap_or(&self.home)
    }

    /// Whether to offer running in the background: on a first run, and after a yes, which left a saved `PATH`.
    /// A set-up computer with the service off and nothing saved keeps its no.
    fn offers_service(&self) -> bool {
        self.present.config.is_none() || crate::net::saved_path(self.state_dir()).is_some()
    }

    /// Keeps what a later run, or the service, has to know and cannot ask. Nothing depends on it enough to
    /// stop for, and what is wrong with the directory shows when the service does not start.
    fn remember(&self, answers: &Answers) {
        let wanted = match answers.service {
            Some(yes) => yes,
            None => self.present.service_on(),
        };
        if answers.service.is_none() && !wanted {
            return;
        }
        let dir = self.state_dir();
        if crate::files::private_directory(dir).is_err() {
            return;
        }
        if wanted {
            if let Some(path) = std::env::var_os("PATH").and_then(|p| p.into_string().ok()) {
                let _ = crate::net::save_path(dir, &path);
            }
        } else {
            crate::net::forget_path(dir);
        }
    }

    fn executable(&self, tool: Tool) -> Option<&Path> {
        let found = self.found.iter().find(|f| f.tool == tool)?;
        found.executable.as_deref()
    }

    fn configured(&self, tool: Tool) -> bool {
        let agents = self.present.config.iter().flat_map(|c| &c.agents);
        agents.into_iter().any(|(t, _)| *t == tool)
    }

    /// The agent to add, or the one already in the config.
    fn agent(&self, tool: Tool) -> Result<NewAgent, String> {
        let executable = match self.executable(tool) {
            Some(path) => path.to_owned(),
            None if self.configured(tool) => PathBuf::new(),
            None => {
                return Err(format!(
                    "{} was not found. Get it with: {}",
                    tool.name(),
                    tool.get_it()
                ));
            }
        };
        Ok(NewAgent { tool, executable })
    }

    /// The folders and agents there are now, plus those given as options.
    fn start(&self, args: &Args) -> Result<(Vec<PathBuf>, Vec<NewAgent>), String> {
        let current = self.present.config.as_ref();
        let mut folders: Vec<PathBuf> = current
            .iter()
            .flat_map(|c| c.folders.iter().map(|(_, p)| p.clone()))
            .collect();
        for typed in &args.folders {
            let folder = self.folder(typed)?;
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
        let mut tools: Vec<Tool> = current
            .iter()
            .flat_map(|c| c.agents.iter().map(|(t, _)| *t))
            .collect();
        tools.extend(&args.agents);
        let agents = Tool::ALL
            .into_iter()
            .filter(|t| tools.contains(t))
            .map(|t| self.agent(t))
            .collect::<Result<_, _>>()?;
        Ok((folders, agents))
    }

    fn owner(&self, args: &Args) -> Result<Option<String>, String> {
        if args.no_owner {
            return Ok(None);
        }
        match &args.owner {
            Some(owner) if is_email(owner) => Ok(Some(owner.clone())),
            Some(owner) => Err(format!("--owner: {owner:?} is not an email address.")),
            None => Ok(self.present.config.as_ref().and_then(|c| c.owner.clone())),
        }
    }
}

fn answers_from_options(host: &Host, args: &Args) -> Result<Answers, String> {
    if host.present.config.is_none() {
        let asked = !matches!(host.present.manager, Manager::None(_));
        let missing = [
            (args.folders.is_empty(), "--folder <dir>"),
            (args.agents.is_empty(), "--agent claude or --agent opencode"),
            (
                args.owner.is_none() && !args.no_owner,
                "--owner <email> or --no-owner",
            ),
            (
                asked && !args.service && !args.no_service,
                "--service or --no-service",
            ),
            (
                !args.control && !args.no_control,
                "--control or --no-control",
            ),
        ]
        .into_iter()
        .find_map(|(missing, option)| missing.then_some(option));
        if let Some(option) = missing {
            return Err(format!(
                "Without a terminal nothing is asked: give {option}."
            ));
        }
    }
    let (folders, agents) = host.start(args)?;
    Ok(Answers {
        folders,
        agents,
        owner: host.owner(args)?,
        service: either(args.service, args.no_service),
        linger: args.service,
        control: either(args.control, args.no_control),
    })
}

async fn ask_folders(ui: &Ui, host: &Host, chosen: &[PathBuf]) -> anyhow::Result<Vec<PathBuf>> {
    let mut folders: Vec<(PathBuf, bool)> = chosen.iter().map(|f| (f.clone(), true)).collect();
    for repo in discover::repositories(&host.home) {
        if !chosen.contains(&repo) {
            folders.push((repo, false));
        }
    }
    let mut at = 0;
    let mut type_one = folders.is_empty();
    loop {
        if type_one {
            let (home, cwd) = (host.home.clone(), host.cwd.clone());
            let (check_home, check_cwd) = (home.clone(), cwd.clone());
            let empty_is_fine = !folders.is_empty();
            let input = Input::new("Folder agents may work in", "")
                .hint("Tab completes; ~ is your home folder.")
                .complete(move |typed| discover::complete(typed, &home, &cwd))
                .check(move |typed| {
                    let path = discover::expand(typed, &check_home, &check_cwd);
                    if path.is_dir() && !typed.is_empty() || typed.is_empty() && empty_is_fine {
                        Ok(())
                    } else {
                        Err("Type a folder that exists, such as ~/code/app.".into())
                    }
                });
            let typed = ui.input(input).await?;
            if !typed.is_empty() {
                let path = host.folder(&typed).map_err(anyhow::Error::msg)?;
                at = match folders.iter().position(|(f, _)| *f == path) {
                    Some(at) => at,
                    None => {
                        folders.push((path, false));
                        folders.len() - 1
                    }
                };
                folders[at].1 = true;
            }
        }
        let items = folders
            .iter()
            .map(|(f, on)| Item {
                label: host.tilde(f),
                on: *on,
            })
            .collect();
        let mut multi = Multi::new(
            "Which folders may agents work in?",
            items,
            Some("type a path…"),
        );
        multi.hint = Some("Agents can read, change and run things in them.".into());
        multi.at = at;
        let (items, done) = match ui.multi(multi).await? {
            Picked::Done(items) => (items, true),
            Picked::Add(items) => (items, false),
        };
        for (folder, item) in folders.iter_mut().zip(items) {
            folder.1 = item.on;
        }
        if done {
            break;
        }
        type_one = true;
    }
    let chosen: Vec<PathBuf> = folders
        .into_iter()
        .filter_map(|(f, on)| on.then_some(f))
        .collect();
    let names: Vec<String> = chosen.iter().map(|f| host.tilde(f)).collect();
    ui.done("Folders", &names.join(", "));
    Ok(chosen)
}

fn sign_in_hint(found: &Found) -> String {
    match found.signed_in {
        Some(true) => "signed in".into(),
        Some(false) => "not signed in: run claude, then /login".into(),
        None => "found".into(),
    }
}

async fn ask_agents(ui: &Ui, host: &Host, args: &Args) -> anyhow::Result<Vec<NewAgent>> {
    ui.blank();
    for found in &host.found {
        match &found.executable {
            Some(_) if found.signed_in == Some(false) => {
                ui.failed(found.tool.name(), &sign_in_hint(found));
            }
            Some(_) => ui.done(found.tool.name(), &sign_in_hint(found)),
            None => ui.failed(
                found.tool.name(),
                &format!("not found. Get it with: {}", found.tool.get_it()),
            ),
        }
    }
    if !host.others.is_empty() {
        let names = clean(&host.others.join(", "));
        ui.done("Also", &format!("{names}, left as configured"));
    }
    let offered: Vec<Tool> = Tool::ALL
        .into_iter()
        .filter(|t| host.configured(*t) || host.executable(*t).is_some())
        .collect();
    let first_run = host.present.config.is_none();
    if offered.is_empty() {
        if host.others.is_empty() {
            anyhow::bail!("No coding agent was found. Install one, then run `switchboard setup`.");
        }
        return Ok(Vec::new());
    }
    if !args.agents.is_empty() {
        return Ok(host.start(args).map_err(anyhow::Error::msg)?.1);
    }
    // Nothing to choose between.
    let chosen: Vec<Tool> = if first_run && offered.len() == 1 {
        offered
    } else {
        let items = offered
            .iter()
            .map(|t| Item {
                label: t.name().into(),
                on: first_run || host.configured(*t),
            })
            .collect();
        let mut multi = Multi::new("Which agents should it use?", items, None);
        multi.optional = !host.others.is_empty();
        let (Picked::Done(items) | Picked::Add(items)) = ui.multi(multi).await?;
        let chosen: Vec<Tool> = offered
            .into_iter()
            .zip(items)
            .filter_map(|(t, item)| item.on.then_some(t))
            .collect();
        let names: Vec<&str> = chosen.iter().map(|t| t.name()).collect();
        ui.done("Agents", &names.join(", "));
        chosen
    };
    chosen
        .into_iter()
        .map(|t| host.agent(t).map_err(anyhow::Error::msg))
        .collect()
}

async fn ask(ui: &Ui, host: &Host, args: &Args) -> anyhow::Result<Answers> {
    let present = &host.present;
    let (chosen, _) = host.start(args).map_err(anyhow::Error::msg)?;
    let folders = if args.folders.is_empty() {
        ask_folders(ui, host, &chosen).await?
    } else {
        let names: Vec<String> = chosen.iter().map(|f| host.tilde(f)).collect();
        ui.done("Folders", &names.join(", "));
        chosen
    };
    let agents = ask_agents(ui, host, args).await?;

    let mut owner = host.owner(args).map_err(anyhow::Error::msg)?;
    if args.owner.is_none() && !args.no_owner {
        let input = Input::new(
            "Your email (enter to skip)",
            owner.as_deref().unwrap_or_default(),
        )
        .hint("A machine you control shows it, so you know who is asking.")
        .check(|typed| {
            if typed.is_empty() || is_email(typed) {
                Ok(())
            } else {
                Err("That is not an email address.".into())
            }
        });
        let typed = ui.input(input).await?;
        owner = (!typed.is_empty()).then_some(typed);
        ui.done("Email", owner.as_deref().unwrap_or("none"));
    }

    let mut service = either(args.service, args.no_service);
    let mut linger = args.service;
    match &present.manager {
        Manager::None(why) => {
            ui.blank();
            ui.say(Tone::Plain, why);
            ui.say(Tone::Plain, "Until then, start it with: switchboard serve");
        }
        Manager::App(_) if present.service_on() => {
            ui.done("Background", "the Switchboard app runs it");
        }
        manager => {
            let app = matches!(manager, Manager::App(_));
            if service.is_none() {
                // A step that failed must not turn a yes into a no.
                let at = usize::from(!app && !present.service_on() && !host.offers_service());
                let question = if app {
                    Select::new(
                        "Run it in the background with the Switchboard app?",
                        &["Yes, open the app to turn it on", "No, not now"],
                        at,
                    )
                    .hint("The app looks after the engine; setup adds no service of its own.")
                } else {
                    Select::new(
                        "Keep it running in the background?",
                        &[
                            "Yes, start it now and after a reboot",
                            "No, I will run `switchboard serve` myself",
                        ],
                        at,
                    )
                };
                let yes = ui.select(question).await? == 0;
                ui.done("Background", if yes { "yes" } else { "no" });
                service = Some(yes);
            }
            if let Manager::Systemd {
                lingering: false, ..
            } = manager
                && service == Some(true)
                && !args.service
            {
                let question = Select::new(
                    "Keep it running while you are logged out?",
                    &["Yes", "No, only while I am logged in"],
                    0,
                )
                .hint("Otherwise it stops when your last session ends, SSH included (loginctl enable-linger).");
                linger = ui.select(question).await? == 0;
                ui.done("Logged out", if linger { "keeps running" } else { "stops" });
            }
        }
    }

    let mut control = either(args.control, args.no_control);
    if control.is_none() {
        const WARNING: &str = "Whoever controls it can run agents as you on this computer.";
        control = Some(match &present.upstream.upstream {
            Some(u) => {
                let question = Select::new(
                    clean(&format!("{} controls this computer. Keep it so?", u.name)),
                    &["Yes, keep it", "No, stop being controlled"],
                    0,
                )
                .hint(WARNING);
                ui.select(question).await? == 0
            }
            None => {
                // With a code already open, enter must not close it.
                let open =
                    present.upstream.invitation.is_some() || present.upstream.request.is_some();
                let question = Select::new(
                    "Should another switchboard be able to control this one?",
                    &[
                        "No, use it on its own",
                        "Yes, let another one run agents here",
                    ],
                    usize::from(open),
                )
                .hint(WARNING);
                ui.select(question).await? == 1
            }
        });
        ui.done(
            "Control",
            if control == Some(true) {
                "another switchboard may control this one"
            } else {
                "on its own"
            },
        );
    }
    Ok(Answers {
        folders,
        agents,
        owner,
        service,
        linger,
        control,
    })
}

/// The ports a new config listens on: the usual ones unless something else has them.
fn free_ports(free: impl Fn(u16) -> bool) -> (u16, u16) {
    let listen = (FIRST_PORT..FIRST_PORT + 20)
        .find(|p| free(*p))
        .unwrap_or(FIRST_PORT);
    let link = (LINK_PORT..LINK_PORT + 20)
        .find(|p| *p != listen && free(*p))
        .unwrap_or(LINK_PORT);
    (listen, link)
}

fn place_ports(steps: &mut [Step], host: &Host) {
    if host.text.is_some() {
        return;
    }
    let free = |port| TcpListener::bind(("127.0.0.1", port)).is_ok();
    let (listen, link) = free_ports(free);
    for step in steps {
        if let Step::Config(changes) = step {
            changes.listen = Some(format!("127.0.0.1:{listen}"));
            changes.link_listen = (link != LINK_PORT).then(|| format!("0.0.0.0:{link}"));
        }
    }
}

fn config_lines(host: &Host, changes: &Changes) -> Vec<String> {
    let names = |ids: &[String]| clean(&ids.join(", "));
    let folders: Vec<String> = changes.add_folders.iter().map(|f| host.tilde(f)).collect();
    let agents: Vec<&str> = changes.add_agents.iter().map(|a| a.tool.name()).collect();
    let mut lines = Vec::new();
    if !folders.is_empty() {
        lines.push(format!("add folders: {}", folders.join(", ")));
    }
    if !changes.remove_folders.is_empty() {
        lines.push(format!(
            "remove folders: {}",
            names(&changes.remove_folders)
        ));
    }
    if !agents.is_empty() {
        lines.push(format!("add agents: {}", agents.join(", ")));
    }
    if !changes.remove_agents.is_empty() {
        lines.push(format!("remove agents: {}", names(&changes.remove_agents)));
    }
    match &changes.owner {
        Some(Some(owner)) => lines.push(format!("email: {}", clean(owner))),
        Some(None) => lines.push("remove the email".into()),
        None => {}
    }
    if host.text.is_none() {
        lines.push("no web address: no sign-in is set up".into());
    }
    lines
}

fn describe(host: &Host, step: &Step) -> String {
    match step {
        Step::Config(_) if host.text.is_none() => format!("Write {}", host.tilde(&host.path)),
        Step::Config(_) => format!("Change {}, keeping a copy as .bak", host.tilde(&host.path)),
        Step::WriteUnit => format!("Write {}", host.tilde(&service::unit_path(&host.home))),
        Step::Enable => "Start switchboard now and at every boot".into(),
        Step::Disable => "Stop switchboard and no longer start it".into(),
        Step::Linger => "Keep it running while you are logged out".into(),
        Step::RetireBrew => {
            "Switch off the service `brew services` made; switchboard's own takes over".into()
        }
        Step::Restart if host.present.engine.as_ref().is_some_and(|e| e.old) => {
            "Restart switchboard: the one running is older than this program".into()
        }
        Step::Restart => "Restart switchboard once running turns are done".into(),
        Step::OpenApp(_) => "Open the Switchboard app".into(),
        Step::OpenControl => "Show a code for another switchboard".into(),
        Step::Uninvite => "Close the open code".into(),
        Step::Leave => "Stop being controlled".into(),
    }
}

fn summary(ui: &Ui, host: &Host, steps: &[Step]) {
    ui.blank();
    ui.say(Tone::Bold, "This will happen:");
    for step in steps {
        ui.show(&[Line::new(
            &[(Tone::Plain, "  • ")],
            Tone::Plain,
            describe(host, step),
        )]);
        if let Step::Config(changes) = step {
            for line in config_lines(host, changes) {
                ui.show(&[Line::new(&[(Tone::Plain, "      ")], Tone::Dim, line)]);
            }
        }
    }
    let by_hand = host.present.engine.as_ref().is_some_and(|e| !e.service);
    if by_hand && steps.contains(&Step::Enable) {
        ui.say(
            Tone::Bad,
            "A `switchboard serve` started by hand is running. Stop it; the service takes over.",
        );
    } else if by_hand && matches!(steps.first(), Some(Step::Config(_))) {
        ui.say(
            Tone::Dim,
            "Restart your `switchboard serve` to use the changes.",
        );
    }
}

/// Does one step. The text is something the person has to know about it.
async fn apply(host: &Host, step: &Step) -> Result<Option<String>, String> {
    let engine = |method, path| async move {
        pairing::api(&host.socket, method, path, None)
            .await
            .map(|_| None)
            .map_err(|e| e.to_string())
    };
    match step {
        Step::Config(changes) => {
            let text = edit::edit(host.text.as_deref(), changes)?;
            edit::replace(&host.path, host.text.as_deref(), &text)?;
            Ok(None)
        }
        Step::WriteUnit => {
            let unit = service::unit(&host.program, &host.path, &host.home)?;
            let path = service::unit_path(&host.home);
            let failed = |e: std::io::Error| format!("could not write {}: {e}", path.display());
            let dir = path.parent().ok_or("the service file has no folder")?;
            std::fs::create_dir_all(dir).map_err(failed)?;
            if let Ok(before) = std::fs::read_to_string(&path) {
                edit::put(&path.with_extension("service.bak"), &before, 0o644).map_err(failed)?;
            }
            edit::put(&path, &unit, 0o644).map_err(failed)?;
            service::systemctl(&["daemon-reload"]).await?;
            Ok(None)
        }
        Step::Enable => {
            service::systemctl(&["enable", service::UNIT]).await?;
            // One that gave up would refuse to start.
            let _ = service::systemctl(&["reset-failed", service::UNIT]).await;
            service::systemctl(&["start", "--no-block", service::UNIT]).await?;
            Ok(None)
        }
        Step::Disable => {
            if let Manager::Systemd { enabled, brew, .. } = &host.present.manager {
                if *enabled {
                    stop_unit(service::UNIT).await?;
                }
                if brew.is_some() {
                    stop_unit(service::BREW_UNIT).await?;
                }
            }
            Ok(None)
        }
        Step::RetireBrew => {
            stop_unit(service::BREW_UNIT).await?;
            Ok(None)
        }
        // The caller goes on with the rest, and exits 1.
        Step::Linger => {
            let account = crate::net::account().map_or_else(|| "$USER".into(), |a| a.name);
            service::run("loginctl", &["enable-linger"])
                .await
                .map(|_| None)
                .map_err(|e| {
                    format!(
                        "{e}\nIt stops when you log out. Ask an administrator for: sudo loginctl enable-linger {account}"
                    )
                })
        }
        // An older engine may not know how it is asked; systemd lets its turns finish just the same.
        Step::Restart
            if matches!(host.present.manager, Manager::Systemd { .. })
                && host.present.engine.as_ref().is_some_and(|e| e.old) =>
        {
            service::systemctl(&["daemon-reload"]).await?;
            service::systemctl(&["restart", "--no-block", service::UNIT]).await?;
            Ok(None)
        }
        Step::Restart => engine("POST", "/v1/restart").await,
        Step::OpenApp(app) => {
            let app = app.to_str().ok_or("the app's path is not UTF-8")?;
            service::run("open", &[app]).await?;
            Ok(Some(
                "In the app, turn on running in the background.".into(),
            ))
        }
        Step::Uninvite => engine("DELETE", "/v1/upstream/invitation").await,
        Step::Leave => {
            engine("DELETE", "/v1/upstream").await?;
            Ok(Some(crate::cli::DONE_STAYS_DONE.into()))
        }
        Step::OpenControl => Ok(None),
    }
}

async fn stop_unit(unit: &str) -> Result<(), String> {
    service::systemctl(&["disable", unit]).await?;
    // Waiting would last as long as the turns it lets finish.
    service::systemctl(&["stop", "--no-block", unit]).await?;
    Ok(())
}

/// The process a step replaces, which therefore does not count as the service answering.
fn replaced_by(host: &Host, step: &Step) -> Option<u32> {
    match (step, &host.present.manager) {
        (Step::Restart, _) => host.present.engine.as_ref().map(|e| e.pid),
        (Step::Enable, Manager::Systemd { brew, .. }) => brew.filter(|pid| *pid > 0),
        _ => None,
    }
}

/// Whether the service answers after `step` started it. `Err` says why not, as far as that can be told.
async fn came_up(host: &Host, step: &Step, since: u64) -> Result<Option<String>, String> {
    let old = replaced_by(host, step);
    let systemd = matches!(host.present.manager, Manager::Systemd { .. });
    let began = tokio::time::Instant::now();
    // The time to come up counts from when the old one stops answering.
    let mut gone = None;
    let seen = loop {
        let seen = probe(&host.socket).await;
        if seen.as_ref().is_some_and(|s| {
            s.service
                && Some(s.pid) != old
                && s.status
                    .as_ref()
                    .is_some_and(|s| s.state == EngineState::Running)
        }) {
            return Ok(None);
        }
        if seen.as_ref().is_some_and(|s| Some(s.pid) == old) {
            // Still there this late, it is finishing its turns, or was never told.
            if began.elapsed() >= UP_LIMIT {
                break seen;
            }
            gone = None;
        } else {
            let waited = gone.get_or_insert_with(tokio::time::Instant::now).elapsed();
            // Without systemd there is nothing to ask whether it is still starting.
            if waited >= SLOW_UP_LIMIT
                || waited >= UP_LIMIT && systemd && !service::is_active().await
            {
                break seen;
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    };
    // The old one is letting its turns finish, which may take minutes.
    if seen
        .as_ref()
        .is_some_and(|s| s.finishing && Some(s.pid) == old)
    {
        return Ok(Some(
            "The new one takes over once running turns are done; then check with: switchboard status"
                .into(),
        ));
    }
    Err(why_not(host, seen, since).await)
}

async fn why_not(host: &Host, seen: Option<Seen>, since: u64) -> String {
    let mut why = vec!["switchboard did not start answering.".to_owned()];
    match seen {
        Some(s) if !s.service => why.push(
            "A `switchboard serve` started by hand is running. Stop it, then run `switchboard setup` again.".into(),
        ),
        Some(s) if s.status.is_none() => why.push("An older engine still answers.".into()),
        _ => {}
    }
    match crate::cli::serve::claim_state(host.state_dir()) {
        Err(e @ crate::cli::serve::ClaimError::Failed { .. }) => why.push(e.to_string()),
        Err(e) => why.push(format!("Something else holds it: {e}")),
        Ok(_) => {}
    }
    if let Err(e) = crate::config::parse::load(&host.path) {
        why.push(format!("{e:#}"));
    }
    // A socket's path has a limit of about a hundred bytes.
    if host.socket.as_os_str().len() > 100 {
        why.push(format!(
            "{} is too long for a socket: set a shorter state_dir.",
            host.socket.display()
        ));
    }
    if matches!(host.present.manager, Manager::Systemd { .. }) {
        let lines = service::journal(since).await;
        if !lines.is_empty() {
            why.push("Its last lines in the journal:".into());
            why.extend(lines.into_iter().map(|l| format!("  {l}")));
        }
        why.push("More: journalctl --user -u switchboard".into());
    }
    why.join("\n")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |t| t.as_secs())
}

/// What was asked for and cannot be done here at all.
fn unmet(host: &Host, answers: &Answers) -> Option<String> {
    match host.present.manager {
        Manager::None(why) if answers.service == Some(true) => {
            Some(format!("Not running in the background: {why}"))
        }
        _ => None,
    }
}

/// Waits for an engine that answers and is not the one that was told to restart.
async fn engine_up(socket: &Path, old: Option<u32>, limit: Duration) -> bool {
    let end = tokio::time::Instant::now() + limit;
    loop {
        if let Some(status) = probe(socket).await.and_then(|s| s.status)
            && status.state == EngineState::Running
            && Some(status.pid) != old
        {
            return true;
        }
        if tokio::time::Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// The address others reach over the web, when the config has one and serves it.
fn public_url(path: &Path) -> Option<String> {
    let config = parse(&std::fs::read_to_string(path).ok()?).ok()?;
    let base = config.public_url.filter(|_| config.http_enabled)?;
    Some(format!("{}/mcp", base.trim_end_matches('/')))
}

fn shell_word(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+=:@".contains(c);
    if text.chars().all(plain) {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// How Claude Code on this computer reaches this switchboard: no port, so no other account can.
fn claude_command(host: &Host) -> String {
    let word = |p: &Path| shell_word(&clean(&p.to_string_lossy()));
    let mut command = format!(
        "claude mcp add switchboard -- {} stdio",
        word(&host.program)
    );
    if host.path != host.home.join(".config/switchboard/config.toml") {
        command.push_str(&format!(" --config {}", word(&host.path)));
    }
    command
}

#[derive(Default)]
struct Outcome {
    invitation: Option<Invitation>,
    controller: Option<String>,
    notes: Vec<String>,
}

/// Whether there is, or is about to be, an engine to ask for a code.
fn will_run(host: &Host, steps: &[Step]) -> bool {
    let starting = steps
        .iter()
        .any(|s| matches!(s, Step::Enable | Step::OpenApp(_)));
    let stopping = steps.contains(&Step::Disable);
    starting || host.present.engine.is_some() && !stopping
}

async fn open_control(
    ui: Option<&Ui>,
    host: &Host,
    steps: &[Step],
    outcome: &mut Outcome,
) -> anyhow::Result<()> {
    const LATER: &str = "When it is running, show a code with: switchboard control open";
    if !will_run(host, steps) {
        outcome
            .notes
            .push(format!("Start it with `switchboard serve`. {LATER}"));
        return Ok(());
    }
    let restarted = steps.contains(&Step::Restart);
    let old = host.present.engine.as_ref().filter(|_| restarted);
    let app = steps.iter().any(|s| matches!(s, Step::OpenApp(_)));
    let limit = Duration::from_secs(if app { 180 } else { 30 });
    let waiting = engine_up(&host.socket, old.map(|e| e.pid), limit);
    let up = match ui {
        Some(ui) => ui.spin("Waiting for switchboard to run", waiting).await?,
        None => waiting.await,
    };
    if !up {
        outcome.notes.push(LATER.into());
        return Ok(());
    }
    match ui {
        Some(ui) => {
            if let pairing::Paired::Controlled(name) = pairing::run(ui, &host.socket).await? {
                outcome.controller = Some(name);
            }
        }
        None => {
            let reply = pairing::api(&host.socket, "POST", "/v1/upstream/invitation", None).await?;
            outcome.invitation = Some(reply.read()?);
        }
    }
    Ok(())
}

fn next_steps(ui: &Ui, host: &Host, answers: &Answers, steps: &[Step], outcome: &Outcome) {
    ui.blank();
    for note in &outcome.notes {
        ui.say(Tone::Bad, note);
    }
    if let Some(name) = &outcome.controller {
        ui.say(
            Tone::Good,
            &format!("Done. {name} can now run agents here."),
        );
        return;
    }
    if answers.control == Some(true) && steps.contains(&Step::OpenControl) {
        ui.say(Tone::Plain, "For a new code here: switchboard control open");
        ui.say(
            Tone::Plain,
            "Then on your main switchboard: switchboard add <address>",
        );
        return;
    }
    let running = will_run(host, steps);
    if !running && !matches!(host.present.manager, Manager::None(_)) {
        ui.say(Tone::Plain, "Start it with: switchboard serve");
    }
    if let Some(url) = public_url(&host.path) {
        ui.say(Tone::Plain, &format!("Add this to Claude: {url}"));
    }
    ui.say(Tone::Plain, "Connect Claude Code on this computer:");
    ui.command(&claude_command(host));
    ui.say(
        Tone::Dim,
        "Control another machine from here: switchboard add <address>",
    );
}

fn present_state(ui: &Ui, host: &Host) {
    let Some(now) = &host.present.config else {
        return;
    };
    let folders: Vec<String> = now.folders.iter().map(|(_, p)| host.tilde(p)).collect();
    let mut agents: Vec<&str> = now.agents.iter().map(|(t, _)| t.name()).collect();
    agents.extend(host.others.iter().map(String::as_str));
    ui.done("Folders", &folders.join(", "));
    ui.done("Agents", &clean(&agents.join(", ")));
    ui.done("Email", &clean(now.owner.as_deref().unwrap_or("none")));
    let background = match (&host.present.engine, host.present.service_on()) {
        (Some(e), _) if e.service => "running",
        (Some(_), _) => "running, started by hand",
        (None, true) => "on, not answering",
        (None, false) => "not running",
    };
    ui.done("Background", background);
    let control = host.present.upstream.upstream.as_ref().map_or_else(
        || "on its own".to_owned(),
        |u| clean(&format!("controlled by {}", u.name)),
    );
    ui.done("Control", &control);
}

async fn guided(ui: &Ui, path: &Path, args: &Args, applied: &mut usize) -> anyhow::Result<u8> {
    let host = ui.spin("Looking around", look(path)).await?;
    let host = host.map_err(anyhow::Error::msg)?;
    let name = crate::config::parse::host_name();
    ui.blank();
    ui.show(&[Line::new(
        &[(Tone::Bold, "  Switchboard  ")],
        Tone::Dim,
        if host.present.config.is_some() {
            format!("{name} is set up; enter keeps what is there")
        } else {
            format!("setting up {name}")
        },
    )]);
    if host.present.config.is_some() {
        ui.blank();
        present_state(ui, &host);
    }
    let answers = ask(ui, &host, args).await?;
    let mut steps = plan(&host.present, &answers);
    place_ports(&mut steps, &host);
    let mut outcome = Outcome::default();
    let mut failed = false;
    if steps.is_empty() {
        host.remember(&answers);
        ui.blank();
        ui.done("Nothing to change.", "");
    } else {
        summary(ui, &host, &steps);
        if !args.yes {
            let question = Select::new("Go ahead?", &["Yes", "No, change nothing"], 0);
            if ui.select(question).await? != 0 {
                ui.say(Tone::Plain, "Nothing was changed.");
                return Ok(0);
            }
        }
        ui.blank();
        host.remember(&answers);
        const AGAIN: &str = "What has a tick is done. Run `switchboard setup` again to finish.";
        for step in steps.iter().filter(|s| **s != Step::OpenControl) {
            if ui.stopped() {
                return Err(Stopped.into());
            }
            let what = describe(&host, step);
            let since = now();
            let mut done = apply(&host, step).await;
            if done.is_ok() && matches!(step, Step::Enable | Step::Restart) {
                let waiting = came_up(&host, step, since);
                done = ui.spin("Waiting for switchboard to run", waiting).await?;
            }
            match done {
                Ok(note) => {
                    ui.done(&what, "");
                    if let Some(note) = note {
                        ui.say(Tone::Bad, &note);
                    }
                }
                Err(e) => {
                    ui.failed(&what, "");
                    for line in e.lines() {
                        ui.say(Tone::Bad, &clean(line));
                    }
                    failed = true;
                    if *step == Step::Linger {
                        continue;
                    }
                    ui.say(Tone::Plain, AGAIN);
                    return Ok(1);
                }
            }
            *applied += 1;
        }
        if steps.contains(&Step::OpenControl) {
            open_control(Some(ui), &host, &steps, &mut outcome).await?;
        }
    }
    if let Some(why) = unmet(&host, &answers) {
        ui.blank();
        ui.failed("Keep it running in the background", "");
        ui.say(Tone::Bad, &why);
        failed = true;
    }
    next_steps(ui, &host, &answers, &steps, &outcome);
    Ok(u8::from(failed))
}

/// Without a terminal: every answer is an option, and nothing is asked.
async fn scripted(path: &Path, args: &Args) -> anyhow::Result<u8> {
    let usage = |message: String| {
        eprintln!("{message}");
        Ok(EXIT_USAGE)
    };
    let host = match look(path).await {
        Ok(host) => host,
        Err(message) => {
            eprintln!("{message}");
            return Ok(1);
        }
    };
    let answers = match answers_from_options(&host, args) {
        Ok(answers) => answers,
        Err(message) => return usage(message),
    };
    let mut steps = plan(&host.present, &answers);
    place_ports(&mut steps, &host);
    if !steps.is_empty() && !args.yes {
        return usage("Without a terminal nothing is asked: give --yes to do it.".into());
    }
    let mut outcome = Outcome::default();
    let mut failed = Vec::new();
    let mut done = Vec::new();
    host.remember(&answers);
    for step in steps.iter().filter(|s| **s != Step::OpenControl) {
        let what = describe(&host, step);
        let since = now();
        let mut result = apply(&host, step).await;
        if result.is_ok() && matches!(step, Step::Enable | Step::Restart) {
            result = came_up(&host, step, since).await;
        }
        match result {
            Ok(note) => outcome.notes.extend(note),
            Err(e) => {
                let e: Vec<String> = e.lines().map(clean).collect();
                let said = format!("failed: {what}: {}", e.join("\n"));
                eprintln!("{said}");
                if *step == Step::Linger {
                    failed.push(said);
                    continue;
                }
                return Ok(1);
            }
        }
        if !args.json {
            println!("done: {what}");
        }
        done.push(what);
    }
    if let Some(why) = unmet(&host, &answers) {
        eprintln!("{why}");
        failed.push(why);
    }
    let code = u8::from(!failed.is_empty());
    if steps.contains(&Step::OpenControl) {
        open_control(None, &host, &steps, &mut outcome).await?;
    }
    let url = public_url(&host.path);
    if args.json {
        println!(
            "{}",
            json!({
                "config": host.path,
                "done": done,
                "mcpUrl": url,
                "claudeCode": claude_command(&host),
                "invitation": outcome.invitation,
                "notes": outcome.notes,
                "failed": failed,
            })
        );
        return Ok(code);
    }
    if done.is_empty() && outcome.invitation.is_none() {
        println!("Nothing to change.");
    }
    for note in &outcome.notes {
        println!("{note}");
    }
    if let Some(i) = &outcome.invitation {
        println!(
            "Code: {}\nOn your main switchboard run: switchboard add {}\nThe code works once, until {}. Then: switchboard control allow",
            clean(&i.code),
            clean(&i.address),
            clean(&i.expires_at)
        );
    } else {
        if let Some(url) = url {
            println!("Add this to Claude: {url}");
        }
        println!(
            "Connect Claude Code on this computer: {}",
            claude_command(&host)
        );
    }
    Ok(code)
}

/// `args` is everything after `setup`, as typed. The result is the exit status.
pub async fn run(config: &Path, args: Vec<String>) -> anyhow::Result<u8> {
    let args = match Args::try_parse_from(args) {
        Ok(args) => args,
        Err(e) => {
            let _ = e.print();
            return Ok(if e.use_stderr() { EXIT_USAGE } else { 0 });
        }
    };
    let path = args
        .config
        .as_ref()
        .map_or_else(|| config.to_owned(), |p| expand_home(&p.to_string_lossy()));
    let path = std::path::absolute(&path).unwrap_or(path);
    if args.json || !ui::interactive() {
        return scripted(&path, &args).await;
    }
    let ui = Ui::open()?;
    let mut applied = 0;
    match guided(&ui, &path, &args, &mut applied).await {
        Err(e) if e.is::<Stopped>() => {
            ui.blank();
            ui.say(
                Tone::Plain,
                if applied == 0 {
                    "Stopped. Nothing was changed."
                } else {
                    "Stopped. What has a tick is done; run `switchboard setup` again for the rest."
                },
            );
            Ok(EXIT_STOPPED)
        }
        outcome => outcome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_usual_ports_unless_something_has_them() {
        assert_eq!(free_ports(|_| true), (8787, 8788));
        assert_eq!(free_ports(|p| p != 8787), (8788, 8789));
        assert_eq!(free_ports(|p| p != 8788), (8787, 8789));
    }
}
