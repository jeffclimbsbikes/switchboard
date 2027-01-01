//! What has to change on this computer so that the front door runs as its config says. Looks and never touches.

use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};

use super::super::config::{self, DoorConfig, Listen};
use super::super::people::check_uid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    Mac,
}

pub const HERE: Platform = if cfg!(target_os = "macos") {
    Platform::Mac
} else {
    Platform::Linux
};

impl Platform {
    pub const fn door_account(self) -> &'static str {
        match self {
            Self::Linux => "switchboard-door",
            Self::Mac => "_switchboard-door",
        }
    }

    /// One directory per account in it, for the sockets. On a Mac not in `/var/run`, which is emptied at each start
    /// and which a group can write to.
    pub fn sockets(self) -> &'static Path {
        Path::new(match self {
            Self::Linux => "/run/switchboard",
            Self::Mac => "/var/db/switchboard",
        })
    }

    pub fn engine_socket(self, account: &str) -> PathBuf {
        self.sockets().join(account).join("engine.sock")
    }

    pub fn state_dir(self) -> &'static Path {
        Path::new(match self {
            Self::Linux => "/var/lib/switchboard-door",
            Self::Mac => "/var/db/switchboard-door",
        })
    }

    pub fn door_socket(self) -> PathBuf {
        self.sockets().join(self.door_account()).join("door.sock")
    }

    /// The copy that the service runs, which belongs to root.
    pub fn program(self) -> &'static Path {
        Path::new(match self {
            Self::Linux => "/usr/local/libexec/switchboard-door",
            Self::Mac => "/Library/PrivilegedHelperTools/switchboard-door",
        })
    }
}

const UNIT: &str = "switchboard-door.service";
const UNIT_FILE: &str = "/etc/systemd/system/switchboard-door.service";
const TMPFILES: &str = "/etc/tmpfiles.d/switchboard-door.conf";
const LABEL: &str = "io.github.jeffclimbsbikes.switchboard.door";
const DAEMON: &str = "system/io.github.jeffclimbsbikes.switchboard.door";
const PLIST: &str = "/Library/LaunchDaemons/io.github.jeffclimbsbikes.switchboard.door.plist";
/// macOS keeps these numbers for accounts of services.
const MAC_SERVICE_IDS: std::ops::Range<u32> = 450..500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub uid: u32,
    pub gid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub directory: bool,
    pub uid: u32,
    pub gid: u32,
    /// The lowest 12 bits.
    pub mode: u32,
}

/// The computer as setup sees it.
pub trait Computer {
    fn account(&self, name: &str) -> anyhow::Result<Option<Account>>;
    /// The entry itself, not what a link points to.
    fn look(&self, path: &Path) -> anyhow::Result<Option<Found>>;
    fn read(&self, path: &Path) -> anyhow::Result<Option<Vec<u8>>>;
    /// Whether a command that only looks succeeded, and what it said.
    fn ask(&self, command: &[&str]) -> anyhow::Result<(bool, String)>;
    fn apply(&mut self, step: &Step) -> anyhow::Result<()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    Root,
    /// Belongs to root, and this account's group may read it.
    RootFor(String),
    Account(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Run {
        why: String,
        command: Vec<String>,
        /// Try for a while: launchd needs a moment to let go of a service.
        patient: bool,
    },
    Directory {
        path: PathBuf,
        owner: Owner,
        mode: u32,
    },
    File {
        path: PathBuf,
        contents: Vec<u8>,
        owner: Owner,
        mode: u32,
    },
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Run { why, command, .. } => write!(f, "{why}: {}", command.join(" ")),
            Self::Directory { path, owner, mode } => {
                write!(
                    f,
                    "make the directory {} ({owner}, {mode:04o})",
                    path.display()
                )
            }
            Self::File {
                path, owner, mode, ..
            } => write!(f, "write {} ({owner}, {mode:04o})", path.display()),
        }
    }
}

impl fmt::Display for Owner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Root => write!(f, "root's"),
            Self::RootFor(group) => write!(f, "root's, readable for {group}"),
            Self::Account(name) => write!(f, "{name}'s"),
        }
    }
}

pub struct Wanted<'a> {
    /// The whole of `door.toml`.
    pub config: &'a str,
    /// The program the service will run, or `None` to leave the one that is there.
    pub program: Option<&'a [u8]>,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub steps: Vec<Step>,
    /// Things to tell whoever runs it.
    pub notes: Vec<String>,
}

pub fn plan(
    computer: &dyn Computer,
    platform: Platform,
    wanted: &Wanted<'_>,
) -> anyhow::Result<Plan> {
    let door = platform.door_account();
    let config_file = Path::new(super::super::CONFIG_FILE);
    let config = config::parse(wanted.config)?;
    check_places(platform, &config)?;
    let mut p = Planner {
        computer,
        plan: Plan::default(),
    };

    match platform {
        Platform::Linux => p.linux_account(door)?,
        Platform::Mac => p.mac_account(door)?,
    }
    let door_uid = computer.account(door)?.map(|a| a.uid);
    if let Some(uid) = door_uid {
        ensure!(uid != 0, "the account {door} is the administrator's");
    }

    let mut accounts = Vec::new();
    for account in config.people.values() {
        match computer.account(account)? {
            Some(found) => {
                check_uid(account, found.uid, door_uid.unwrap_or(u32::MAX))?;
                ensure!(account != door, "people: nobody can be given {door}");
                accounts.push(account.as_str());
            }
            None => p.plan.notes.push(format!(
                "There is no account {account} on this computer; its person will get no answer."
            )),
        }
    }
    accounts.sort_unstable();
    accounts.dedup();

    p.parents(config_file)?;
    p.directory(Path::new("/etc/switchboard"), Owner::Root, 0o755)?;
    let old = computer.read(config_file)?;
    let same_service = old
        .as_deref()
        .and_then(|text| config::parse(std::str::from_utf8(text).ok()?).ok())
        .is_some_and(|old| {
            DoorConfig {
                people: config.people.clone(),
                ..old
            } == config
        });
    let readable = Owner::RootFor(door.into());
    let mut reload = p.file(config_file, wanted.config.as_bytes(), readable, 0o640)?;
    let mut restart = !same_service;
    if let Some(program) = wanted.program {
        let path = platform.program();
        p.parents(path)?;
        if let Some(dir) = path.parent()
            && computer.look(dir)?.is_none()
        {
            p.directory(dir, Owner::Root, 0o755)?;
        }
        restart |= p.file(path, program, Owner::Root, 0o755)?;
    }
    match platform {
        Platform::Linux => {
            reload |= p.linux_directories(&accounts)?;
            p.linux_service(restart, reload)?;
        }
        Platform::Mac => {
            reload |= p.mac_directories(door, &accounts)?;
            p.mac_service(door, restart, reload)?;
        }
    }
    Ok(p.plan)
}

/// The service may only write where setup put things.
fn check_places(platform: Platform, config: &DoorConfig) -> anyhow::Result<()> {
    ensure!(
        config.state_dir == platform.state_dir(),
        "state_dir must be {} for the service that setup makes",
        platform.state_dir().display()
    );
    if let Listen::Socket(path) = &config.listen {
        ensure!(
            *path == platform.door_socket(),
            "listen must be unix:{} (or an address like 127.0.0.1:8787) for the service that setup makes",
            platform.door_socket().display()
        );
    }
    Ok(())
}

struct Planner<'a> {
    computer: &'a dyn Computer,
    plan: Plan,
}

impl Planner<'_> {
    fn run(&mut self, why: &str, command: &[&str]) {
        self.plan.steps.push(Step::Run {
            why: why.into(),
            command: command.iter().map(|&s| s.into()).collect(),
            patient: false,
        });
    }

    fn succeeds(&self, command: &[&str]) -> anyhow::Result<bool> {
        Ok(self.computer.ask(command)?.0)
    }

    /// Root writes there and the service runs from there, so nobody else may be able to.
    fn parents(&self, path: &Path) -> anyhow::Result<()> {
        for dir in path.ancestors().skip(1) {
            let Some(found) = self.computer.look(dir)? else {
                continue;
            };
            // `/etc` on a Mac is a link, which only root can change; what it points to is as closed as itself.
            let shared = found.directory && found.mode & 0o022 != 0 && found.mode & 0o1000 == 0;
            ensure!(
                found.uid == 0 && !shared,
                "others can change what is in {}, so the front door cannot use {}. It must belong to root and be \
                 writable only by root.",
                dir.display(),
                path.display()
            );
        }
        Ok(())
    }

    fn owned(&self, found: &Found, owner: &Owner) -> anyhow::Result<bool> {
        Ok(match owner {
            Owner::Root => found.uid == 0,
            Owner::RootFor(name) => {
                found.uid == 0
                    && self
                        .computer
                        .account(name)?
                        .is_some_and(|a| a.gid == found.gid)
            }
            Owner::Account(name) => self
                .computer
                .account(name)?
                .is_some_and(|a| a.uid == found.uid),
        })
    }

    fn directory(&mut self, path: &Path, owner: Owner, mode: u32) -> anyhow::Result<bool> {
        if let Some(found) = self.computer.look(path)? {
            ensure!(
                found.directory,
                "{} is in the way: it is not a directory",
                path.display()
            );
            if found.mode == mode && self.owned(&found, &owner)? {
                return Ok(false);
            }
        }
        self.plan.steps.push(Step::Directory {
            path: path.into(),
            owner,
            mode,
        });
        Ok(true)
    }

    fn file(
        &mut self,
        path: &Path,
        contents: &[u8],
        owner: Owner,
        mode: u32,
    ) -> anyhow::Result<bool> {
        if let Some(found) = self.computer.look(path)? {
            ensure!(
                !found.directory,
                "{} is in the way: it is a directory",
                path.display()
            );
            if found.mode == mode
                && self.owned(&found, &owner)?
                && self.computer.read(path)?.as_deref() == Some(contents)
            {
                return Ok(false);
            }
        }
        self.plan.steps.push(Step::File {
            path: path.into(),
            contents: contents.into(),
            owner,
            mode,
        });
        Ok(true)
    }

    fn linux_account(&mut self, name: &str) -> anyhow::Result<()> {
        if self.computer.account(name)?.is_none() {
            self.run(
                "make an account for the front door, without a login",
                &[
                    "useradd",
                    "--system",
                    "--user-group",
                    "--no-create-home",
                    "--home-dir",
                    "/nonexistent",
                    "--shell",
                    "/usr/sbin/nologin",
                    name,
                ],
            );
        }
        Ok(())
    }

    fn linux_directories(&mut self, accounts: &[&str]) -> anyhow::Result<bool> {
        let sockets = Platform::Linux.sockets();
        let mut text = format!(
            "# Made by `switchboard door setup`: where each person's engine listens for the front door.\n\
             d {} 0755 root root -\n",
            sockets.display()
        );
        let mut there = matches!(
            self.computer.look(sockets)?,
            Some(found) if found.directory && found.uid == 0 && found.mode == 0o755
        );
        for account in accounts {
            let dir = sockets.join(account);
            text += &format!("d {} 0711 {account} - -\n", dir.display());
            there &= match self.computer.look(&dir)? {
                Some(found) => {
                    found.mode == 0o711 && self.owned(&found, &Owner::Account((*account).into()))?
                }
                None => false,
            };
        }
        let written = self.file(Path::new(TMPFILES), text.as_bytes(), Owner::Root, 0o644)?;
        if !there {
            self.run(
                "make a directory for each person's socket",
                &["systemd-tmpfiles", "--create", TMPFILES],
            );
        }
        Ok(written || !there)
    }

    fn linux_service(&mut self, mut restart: bool, reload: bool) -> anyhow::Result<()> {
        if self.file(Path::new(UNIT_FILE), unit().as_bytes(), Owner::Root, 0o644)? {
            self.run("tell systemd about it", &["systemctl", "daemon-reload"]);
            restart = true;
        }
        if !self.succeeds(&["systemctl", "is-enabled", "--quiet", UNIT])? {
            self.run(
                "start the front door with the computer",
                &["systemctl", "enable", UNIT],
            );
        }
        if restart || !self.succeeds(&["systemctl", "is-active", "--quiet", UNIT])? {
            self.run("start the front door", &["systemctl", "restart", UNIT]);
        } else if reload {
            self.run(
                "tell the front door who may sign in now",
                &["systemctl", "reload", UNIT],
            );
        }
        Ok(())
    }

    fn mac_account(&mut self, name: &str) -> anyhow::Result<()> {
        let listed = |kind: &str, key: &str| -> anyhow::Result<Vec<(String, u32)>> {
            let (fine, text) = self.computer.ask(&["dscl", ".", "-list", kind, key])?;
            ensure!(fine, "could not list the accounts of this Mac");
            Ok(text
                .lines()
                .filter_map(|line| {
                    let mut words = line.split_whitespace();
                    Some((words.next()?.to_owned(), words.next()?.parse().ok()?))
                })
                .collect())
        };
        let users = listed("/Users", "UniqueID")?;
        let groups = listed("/Groups", "PrimaryGroupID")?;
        let group = groups.iter().find(|(n, _)| n == name).map(|(_, id)| *id);
        if let Some(found) = self.computer.account(name)?
            && MAC_SERVICE_IDS.contains(&found.uid)
            && Some(found.gid) == group
        {
            return Ok(());
        }
        // Also finishes one that was left half made.
        let id = MAC_SERVICE_IDS
            .rev()
            .find(|id| {
                !users.iter().any(|(n, taken)| taken == id && n != name)
                    && !groups.iter().any(|(n, taken)| taken == id && n != name)
            })
            .context("this Mac has no number left for another service account (450 to 499)")?
            .to_string();
        let group = format!("/Groups/{name}");
        let user = format!("/Users/{name}");
        let why = "make a hidden account for the front door, without a login";
        // Its own group: the usual one, staff, can read parts of everyone's home directory.
        for (record, key, value) in [
            (&group, "PrimaryGroupID", id.as_str()),
            (&group, "RealName", "switchboard front door"),
            (&user, "UniqueID", &id),
            (&user, "PrimaryGroupID", &id),
            (&user, "RealName", "switchboard front door"),
            (&user, "UserShell", "/usr/bin/false"),
            (&user, "NFSHomeDirectory", "/var/empty"),
            (&user, "IsHidden", "1"),
            (&user, "Password", "*"),
        ] {
            self.run(why, &["dscl", ".", "-create", record, key, value]);
        }
        Ok(())
    }

    fn mac_directories(&mut self, door: &str, accounts: &[&str]) -> anyhow::Result<bool> {
        let sockets = Platform::Mac.sockets();
        self.parents(sockets)?;
        let mut changed = self.directory(sockets, Owner::Root, 0o755)?;
        for account in accounts.iter().chain([&door]) {
            let owner = Owner::Account((*account).into());
            changed |= self.directory(&sockets.join(account), owner, 0o711)?;
        }
        let state = Platform::Mac.state_dir();
        self.directory(state, Owner::Account(door.into()), 0o700)?;
        Ok(changed)
    }

    fn mac_service(&mut self, door: &str, restart: bool, reload: bool) -> anyhow::Result<()> {
        let changed = self.file(Path::new(PLIST), plist(door).as_bytes(), Owner::Root, 0o644)?;
        let mut loaded = self.succeeds(&["launchctl", "print", DAEMON])?;
        if changed && loaded {
            self.run("stop the old service", &["launchctl", "bootout", DAEMON]);
            loaded = false;
        }
        if !loaded {
            self.plan.steps.push(Step::Run {
                why: "start the front door, now and with the computer".into(),
                command: ["launchctl", "bootstrap", "system", PLIST]
                    .map(String::from)
                    .to_vec(),
                patient: true,
            });
        } else if restart {
            self.run(
                "start the front door again",
                &["launchctl", "kickstart", "-k", DAEMON],
            );
        } else if reload {
            self.run(
                "tell the front door who may sign in now",
                &["launchctl", "kill", "SIGHUP", DAEMON],
            );
        }
        Ok(())
    }
}

/// `PrivateUsers` stays off: with it, systemd hides which account is at the other end of a socket.
fn unit() -> String {
    let platform = Platform::Linux;
    let account = platform.door_account();
    format!(
        "\
# Made by `switchboard door setup`, which writes it again after changes here.
[Unit]
Description=switchboard front door
Wants=network-online.target
After=network-online.target nss-user-lookup.target

[Service]
Type=notify
User={account}
Group={account}
ExecStart={program} door serve --config {config}
ExecReload=/bin/kill -HUP $MAINPID
Restart=always
RestartSec=5
StateDirectory=switchboard-door
StateDirectoryMode=0700
RuntimeDirectory=switchboard/{account}
RuntimeDirectoryMode=0711
UMask=0077
LimitNOFILE=8192

CapabilityBoundingSet=
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
ProtectProc=invisible
ProtectClock=yes
ProtectControlGroups=yes
ProtectHostname=yes
ProtectKernelLogs=yes
ProtectKernelModules=yes
ProtectKernelTunables=yes
PrivateDevices=yes
PrivateTmp=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
RemoveIPC=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK
RestrictNamespaces=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
SystemCallArchitectures=native
SystemCallFilter=@system-service
SystemCallFilter=~@privileged @resources
SystemCallErrorNumber=EPERM

[Install]
WantedBy=multi-user.target
",
        program = platform.program().display(),
        config = super::super::CONFIG_FILE,
    )
}

fn plist(account: &str) -> String {
    let platform = Platform::Mac;
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- Made by `switchboard door setup`, which writes it again after changes here. -->
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{program}</string>
		<string>door</string>
		<string>serve</string>
		<string>--config</string>
		<string>{config}</string>
	</array>
	<key>UserName</key>
	<string>{account}</string>
	<key>GroupName</key>
	<string>{account}</string>
	<key>InitGroups</key>
	<false/>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<true/>
	<key>ThrottleInterval</key>
	<integer>5</integer>
	<key>Umask</key>
	<integer>63</integer>
	<key>SoftResourceLimits</key>
	<dict>
		<key>NumberOfFiles</key>
		<integer>8192</integer>
	</dict>
	<key>StandardOutPath</key>
	<string>{state}/door.log</string>
	<key>StandardErrorPath</key>
	<string>{state}/door.log</string>
</dict>
</plist>
"#,
        program = platform.program().display(),
        config = super::super::CONFIG_FILE,
        state = platform.state_dir().display(),
    )
}

/// Says no where setup cannot work, before anything is asked or changed.
pub fn check_platform(platform: Platform) -> anyhow::Result<()> {
    if platform == Platform::Linux && !Path::new("/run/systemd/system").is_dir() {
        bail!(
            "This computer does not use systemd, so setup cannot make the service. docs/door.md says what it needs."
        );
    }
    Ok(())
}
