//! `door setup` and `door people`: make this computer match `door.toml`, saying first what that takes.

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;

use anyhow::{Context, bail, ensure};
use clap::{Args, Subcommand};
use toml_edit::{DocumentMut, Item, Table, value};

use super::CONFIG_FILE;
use super::config::{self, own_uid};
use here::Here;
use plan::{Computer, Plan, Platform, Wanted};

pub(super) use plan::HERE;

mod here;
mod plan;
#[cfg(test)]
mod tests;
mod trust;

#[derive(Debug, Args)]
pub struct SetupArgs {
    /// The address people use, like https://switchboard.example.com
    #[arg(long)]
    public_url: Option<String>,
    /// Cloudflare Access: the name before .cloudflareaccess.com
    #[arg(long)]
    team: Option<String>,
    /// Cloudflare Access: the application's audience (AUD) tag
    #[arg(long)]
    aud: Option<String>,
    /// Listen on an address like 127.0.0.1:8787 instead of a Unix socket. Any account on this computer can take that
    /// address while the front door restarts.
    #[arg(long)]
    listen: Option<String>,
    /// Someone who may sign in, and their account here (repeat for more)
    #[arg(long = "person", value_name = "EMAIL=ACCOUNT", value_parser = person)]
    people: Vec<(String, String)>,
    /// Do it without asking
    #[arg(long, short)]
    yes: bool,
    /// Only say what would be done
    #[arg(long)]
    dry_run: bool,
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct PeopleArgs {
    #[command(subcommand)]
    change: Option<PeopleChange>,
}

#[derive(Debug, Subcommand)]
pub enum PeopleChange {
    /// Let someone sign in, or give their email another account
    Add {
        email: String,
        account: String,
        /// Only say what would be done
        #[arg(long)]
        dry_run: bool,
    },
    /// Stop letting someone sign in, and end what they have open
    Remove {
        email: String,
        /// Only say what would be done
        #[arg(long)]
        dry_run: bool,
    },
}

fn person(text: &str) -> Result<(String, String), String> {
    let (email, account) = text.split_once('=').ok_or("write it as email=account")?;
    Ok((email.trim().into(), account.trim().into()))
}

pub fn setup(args: SetupArgs) -> anyhow::Result<()> {
    let platform = HERE;
    let running = trust::this_program()?;
    plan::check_platform(platform)?;
    need_root(args.dry_run)?;
    let mut computer = Here;
    let terminal = io::stdin().is_terminal() && io::stdout().is_terminal();
    ensure!(
        terminal || args.yes || args.dry_run,
        "Without a terminal to ask on, add --yes to do it or --dry-run to only see what it would do."
    );

    let old = current(platform, &computer)?;
    let mut ask = |question: &str| terminal.then(|| prompt(question)).transpose();
    let config = write_config(old.as_deref(), platform, &args, &mut ask)?;
    for (_, account) in &args.people {
        must_exist(&computer, account)?;
    }
    if running == platform.program() {
        println!(
            "This is the front door's own copy of the program, which cannot upgrade itself: docs/door.md"
        );
    }
    let program = own_program(&running)?;
    let wanted = Wanted {
        config: &config,
        program: Some(&program),
    };
    let plan = plan::plan(&computer, platform, &wanted)?;
    show(&plan);
    if args.dry_run {
        return Ok(());
    }
    if !plan.steps.is_empty() {
        if !args.yes && !agrees(&prompt("Do this? [y/N]")?) {
            println!("Nothing was changed.");
            return Ok(());
        }
        apply(&mut computer, &plan)?;
    }
    println!("{}", what_next(&config::parse(&config)?, platform));
    Ok(())
}

pub fn people(args: PeopleArgs) -> anyhow::Result<()> {
    let platform = HERE;
    trust::this_program()?;
    let mut computer = Here;
    let Some(change) = args.change else {
        let text = current(platform, &computer)?.context(NOT_SET_UP)?;
        let config = config::parse(&text)?;
        for (email, account) in &config.people {
            println!("{email}\t{account}");
        }
        if config.people.is_empty() {
            println!("Nobody yet. Add someone with: {}", add_someone(platform));
        }
        return Ok(());
    };
    plan::check_platform(platform)?;
    let (PeopleChange::Add { dry_run, .. } | PeopleChange::Remove { dry_run, .. }) = change;
    need_root(dry_run)?;
    let text = current(platform, &computer)?.context(NOT_SET_UP)?;
    if let PeopleChange::Add { account, .. } = &change {
        must_exist(&computer, account)?;
    }
    let config = change_people(&text, &change)?;
    let wanted = Wanted {
        config: &config,
        program: None,
    };
    let plan = plan::plan(&computer, platform, &wanted)?;
    show(&plan);
    if !dry_run {
        apply(&mut computer, &plan)?;
        if !plan.steps.is_empty() {
            println!("Done.");
        }
        if let PeopleChange::Add { account, .. } = &change {
            println!("{}", for_a_person(account, platform));
        }
    }
    Ok(())
}

const NOT_SET_UP: &str =
    "The front door is not set up on this computer. Start with: sudo switchboard door setup";

fn need_root(dry_run: bool) -> anyhow::Result<()> {
    ensure!(
        own_uid() == 0 || dry_run,
        "This changes the whole computer, so an administrator runs it: put sudo in front."
    );
    Ok(())
}

/// The config that is there. Everything setup does follows from it, so it must be root's own.
fn current(platform: Platform, computer: &dyn Computer) -> anyhow::Result<Option<String>> {
    let file = Path::new(CONFIG_FILE);
    if computer.look(file)?.is_none() {
        return Ok(None);
    }
    let mut owners = vec![0];
    owners.extend(computer.account(platform.door_account())?.map(|a| a.uid));
    config::trusted_text(file, &owners).map(Some)
}

fn must_exist(computer: &dyn Computer, account: &str) -> anyhow::Result<()> {
    config::check_account_name(account)?;
    ensure!(
        computer.account(account)?.is_some(),
        "There is no account {account} on this computer. Make it first."
    );
    Ok(())
}

/// What the service will run: a copy of this program.
fn own_program(running: &Path) -> anyhow::Result<Vec<u8>> {
    let path = if cfg!(target_os = "linux") {
        Path::new("/proc/self/exe")
    } else {
        running
    };
    std::fs::read(path).with_context(|| format!("could not read {}", path.display()))
}

type Ask<'a> = dyn FnMut(&str) -> anyhow::Result<Option<String>> + 'a;

/// `door.toml` with what was asked for, keeping everything else in it, comments too. Asks for what is missing.
fn write_config(
    old: Option<&str>,
    platform: Platform,
    args: &SetupArgs,
    ask: &mut Ask<'_>,
) -> anyhow::Result<String> {
    let mut doc: DocumentMut = old
        .unwrap_or(
            "# The front door: docs/door.md. `door people` changes the list and tells the door.\n",
        )
        .parse()?;
    let mut needed = |given: &Option<String>,
                      known: bool,
                      option: &str,
                      question: &str|
     -> anyhow::Result<Option<String>> {
        if given.is_some() || known {
            return Ok(given.clone());
        }
        match ask(question)? {
            Some(answer) if !answer.is_empty() => Ok(Some(answer)),
            _ => bail!("{option} is needed. See switchboard door setup --help"),
        }
    };
    let auth = |doc: &DocumentMut, key: &str| doc.get("auth").and_then(|a| a.get(key)).is_some();
    let url = needed(
        &args.public_url,
        doc.contains_key("public_url"),
        "--public-url",
        "The address people use (https://…):",
    )?;
    let team = needed(
        &args.team,
        auth(&doc, "team"),
        "--team",
        "Cloudflare Access team, the name before .cloudflareaccess.com:",
    )?;
    let aud = needed(
        &args.aud,
        auth(&doc, "aud"),
        "--aud",
        "Cloudflare Access audience (AUD) tag of the application:",
    )?;

    match &args.listen {
        Some(listen) => doc["listen"] = value(listen),
        None if !doc.contains_key("listen") => {
            doc["listen"] = value(format!("unix:{}", platform.door_socket().display()));
        }
        None => {}
    }
    if let Some(url) = url {
        doc["public_url"] = value(config::public_url(&url)?);
    }
    if !doc.contains_key("state_dir") {
        doc["state_dir"] = value(platform.state_dir().display().to_string());
    }
    let table = |doc: &mut DocumentMut, key: &str| {
        if !doc.contains_key(key) {
            doc[key] = Item::Table(Table::new());
        }
    };
    table(&mut doc, "auth");
    if !auth(&doc, "login") {
        doc["auth"]["login"] = value("cloudflare-access");
    }
    if let Some(team) = team {
        doc["auth"]["team"] = value(team);
    }
    if let Some(aud) = aud {
        doc["auth"]["aud"] = value(aud);
    }
    table(&mut doc, "people");
    for (email, account) in &args.people {
        set_person(&mut doc, email, Some(account))?;
    }
    let text = doc.to_string();
    config::parse(&text)?;
    Ok(text)
}

fn change_people(text: &str, change: &PeopleChange) -> anyhow::Result<String> {
    let mut doc: DocumentMut = text.parse()?;
    match change {
        PeopleChange::Add { email, account, .. } => {
            set_person(&mut doc, email, Some(account))?;
        }
        PeopleChange::Remove { email, .. } => {
            ensure!(
                set_person(&mut doc, email, None)?,
                "{email} is not on the list. `door people` shows who is."
            );
        }
    }
    let text = doc.to_string();
    config::parse(&text)?;
    Ok(text)
}

/// Returns whether the email was listed before, however it was spelled.
fn set_person(doc: &mut DocumentMut, email: &str, account: Option<&str>) -> anyhow::Result<bool> {
    let email =
        config::email(email).with_context(|| format!("\"{email}\" is not an email address"))?;
    if !doc.contains_key("people") {
        doc["people"] = Item::Table(Table::new());
    }
    let list = doc["people"]
        .as_table_like_mut()
        .context("[people] in door.toml is not a table")?;
    let listed = list
        .iter()
        .map(|(key, _)| key.to_owned())
        .find(|key| config::email(key).as_deref() == Some(&email));
    if let Some(account) = account {
        config::check_account_name(account)?;
        let key = listed.as_deref().unwrap_or(&email);
        if list.get(key).and_then(Item::as_str) != Some(account) {
            list.insert(key, value(account));
        }
    } else if let Some(key) = &listed {
        list.remove(key);
    }
    Ok(listed.is_some())
}

fn show(plan: &Plan) {
    if plan.steps.is_empty() {
        println!("Nothing to change.");
    } else {
        println!("This will:");
        for step in &plan.steps {
            println!("  - {step}");
        }
    }
    for note in &plan.notes {
        println!("{note}");
    }
}

fn apply(computer: &mut dyn Computer, plan: &Plan) -> anyhow::Result<()> {
    for step in &plan.steps {
        computer.apply(step)?;
    }
    Ok(())
}

fn prompt(question: &str) -> anyhow::Result<String> {
    print!("{question} ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(answer.trim().into())
}

fn agrees(answer: &str) -> bool {
    matches!(answer.to_lowercase().as_str(), "y" | "yes")
}

fn what_next(config: &config::DoorConfig, platform: Platform) -> String {
    let mut text = format!(
        "The front door listens on {}. Point the tunnel or proxy for {} there.",
        config.listen, config.public_url
    );
    match config.people.values().next() {
        Some(account) => {
            text += "\n";
            text += &for_a_person(account, platform);
        }
        None => text += &format!("\nLet someone in with: {}", add_someone(platform)),
    }
    text
}

/// With the copy that belongs to root, which nobody else can have replaced.
fn add_someone(platform: Platform) -> String {
    format!(
        "sudo {} door people add <email> <account>",
        platform.program().display()
    )
}

fn for_a_person(account: &str, platform: Platform) -> String {
    let socket = platform.engine_socket(account);
    format!(
        "In their own switchboard's config, each person needs this, here for {account}:\n\n\
         [door]\nsocket = \"{}\"\nuser = \"{}\"\n",
        socket.display(),
        platform.door_account()
    )
}
