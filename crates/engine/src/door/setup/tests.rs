//! Setup against a computer in memory, for Linux and Mac alike. `test/door` does it for real on Linux.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;

use super::plan::{Account, Found, Owner, Step};
use super::*;

struct Fake {
    platform: Platform,
    accounts: BTreeMap<String, Account>,
    files: BTreeMap<PathBuf, (Found, Vec<u8>)>,
    running: bool,
    ran: RefCell<Vec<String>>,
}

fn found(directory: bool, uid: u32, gid: u32, mode: u32) -> Found {
    Found {
        directory,
        uid,
        gid,
        mode,
    }
}

impl Fake {
    fn new(platform: Platform) -> Self {
        let mut fake = Self {
            platform,
            accounts: BTreeMap::new(),
            files: BTreeMap::new(),
            running: false,
            ran: RefCell::default(),
        };
        for (name, id) in [("root", 0), ("alex", 501), ("sam", 502), ("_other", 499)] {
            fake.accounts
                .insert(name.into(), Account { uid: id, gid: id });
        }
        for dir in [
            "/",
            "/etc",
            "/usr",
            "/usr/local",
            "/var",
            "/var/db",
            "/run",
            "/Library",
            "/Library/LaunchDaemons",
            "/etc/systemd/system",
            "/etc/tmpfiles.d",
        ] {
            fake.files
                .insert(dir.into(), (found(true, 0, 0, 0o755), vec![]));
        }
        fake
    }

    fn setup(&mut self, args: &SetupArgs) -> anyhow::Result<Plan> {
        let old = self.config();
        let config = write_config(old.as_deref(), self.platform, args, &mut |_| Ok(None))?;
        self.make(&config, Some(b"the program"))
    }

    fn make(&mut self, config: &str, program: Option<&[u8]>) -> anyhow::Result<Plan> {
        let plan = plan::plan(self, self.platform, &Wanted { config, program })?;
        self.ran.take();
        apply(self, &plan)?;
        Ok(plan)
    }

    fn config(&self) -> Option<String> {
        let (_, text) = self.files.get(Path::new(CONFIG_FILE))?;
        Some(String::from_utf8(text.clone()).unwrap())
    }

    fn people(&mut self, change: &PeopleChange) -> anyhow::Result<Plan> {
        let config = change_people(&self.config().unwrap(), change)?;
        self.make(&config, None)
    }

    fn id(&self, name: &str) -> &Account {
        &self.accounts[name]
    }
}

impl Computer for Fake {
    fn account(&self, name: &str) -> anyhow::Result<Option<Account>> {
        Ok(self.accounts.get(name).cloned())
    }

    fn look(&self, path: &Path) -> anyhow::Result<Option<Found>> {
        Ok(self.files.get(path).map(|(found, _)| found.clone()))
    }

    fn read(&self, path: &Path) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(self.files.get(path).map(|(_, text)| text.clone()))
    }

    fn ask(&self, command: &[&str]) -> anyhow::Result<(bool, String)> {
        Ok(match command {
            ["dscl", ".", "-list", ..] => {
                let lines = self.accounts.iter();
                (
                    true,
                    lines.map(|(n, a)| format!("{n}   {}\n", a.uid)).collect(),
                )
            }
            _ => (self.running, String::new()),
        })
    }

    fn apply(&mut self, step: &Step) -> anyhow::Result<()> {
        let owner = |fake: &Self, owner: &Owner| match owner {
            Owner::Root => (0, 0),
            Owner::RootFor(name) => (0, fake.id(name).gid),
            Owner::Account(name) => (fake.id(name).uid, fake.id(name).gid),
        };
        match step {
            Step::Run { command, .. } => {
                let words: Vec<&str> = command.iter().map(String::as_str).collect();
                match words[..] {
                    ["useradd", .., name] => {
                        self.accounts
                            .insert(name.into(), Account { uid: 999, gid: 999 });
                    }
                    ["dscl", ".", "-create", record, "UniqueID", id] => {
                        let id = id.parse()?;
                        assert!(self.accounts.values().all(|a| a.uid != id), "{id} is taken");
                        let name = record.rsplit('/').next().unwrap();
                        self.accounts
                            .insert(name.into(), Account { uid: id, gid: id });
                    }
                    ["systemd-tmpfiles", "--create", file] => {
                        let text = String::from_utf8(self.read(Path::new(file))?.unwrap())?;
                        for line in text.lines().filter(|l| l.starts_with("d ")) {
                            let words: Vec<_> = line.split_whitespace().collect();
                            let uid = self.id(words[3]).uid;
                            let mode = u32::from_str_radix(words[2], 8)?;
                            self.files
                                .insert(words[1].into(), (found(true, uid, 0, mode), vec![]));
                        }
                    }
                    ["systemctl", "restart", _] | ["launchctl", "bootstrap", ..] => {
                        self.running = true;
                    }
                    _ => {}
                }
                self.ran.borrow_mut().push(words.join(" "));
            }
            Step::Directory {
                path,
                owner: who,
                mode,
            } => {
                let (uid, gid) = owner(self, who);
                self.files
                    .insert(path.clone(), (found(true, uid, gid, *mode), vec![]));
            }
            Step::File {
                path,
                contents,
                owner: who,
                mode,
            } => {
                assert!(self.files.contains_key(path.parent().unwrap()));
                let (uid, gid) = owner(self, who);
                self.files.insert(
                    path.clone(),
                    (found(false, uid, gid, *mode), contents.clone()),
                );
            }
        }
        Ok(())
    }
}

fn args() -> SetupArgs {
    SetupArgs {
        public_url: Some("https://switchboard.example.com".into()),
        team: Some("example".into()),
        aud: Some("abc".into()),
        listen: None,
        people: vec![("alex@example.com".into(), "alex".into())],
        yes: true,
        dry_run: false,
    }
}

fn nothing() -> SetupArgs {
    SetupArgs {
        public_url: None,
        team: None,
        aud: None,
        people: vec![],
        ..args()
    }
}

fn add(email: &str, account: &str) -> PeopleChange {
    PeopleChange::Add {
        email: email.into(),
        account: account.into(),
        dry_run: false,
    }
}

fn remove(email: &str) -> PeopleChange {
    PeopleChange::Remove {
        email: email.into(),
        dry_run: false,
    }
}

const BOTH: [Platform; 2] = [Platform::Linux, Platform::Mac];

#[test]
fn the_second_time_changes_nothing() {
    for platform in BOTH {
        let mut computer = Fake::new(platform);
        assert!(!computer.setup(&args()).unwrap().steps.is_empty());
        for again in [args(), nothing()] {
            let plan = computer.setup(&again).unwrap();
            assert_eq!(plan.steps, [], "{platform:?}");
        }
    }
}

#[test]
fn people_own_their_directory_inside_one_that_is_roots() {
    for platform in BOTH {
        let mut computer = Fake::new(platform);
        computer.setup(&args()).unwrap();
        let at = |path: PathBuf| computer.files[&path].0.clone();
        let sockets = platform.sockets().to_path_buf();
        assert_eq!(
            (at(sockets.clone()).uid, at(sockets.clone()).mode),
            (0, 0o755)
        );
        let alex = at(sockets.join("alex"));
        assert_eq!((alex.uid, alex.mode), (501, 0o711));
        let config = at(CONFIG_FILE.into());
        let door = computer.id(platform.door_account());
        assert_eq!((config.uid, config.gid, config.mode), (0, door.gid, 0o640));
    }
}

#[test]
fn changing_people_tells_the_door_without_a_restart() {
    for platform in BOTH {
        let mut computer = Fake::new(platform);
        computer.setup(&args()).unwrap();
        for change in [
            add("Sam@Example.com", "sam"),
            add("sam@example.com", "alex"),
            remove("SAM@example.com"),
        ] {
            computer.people(&change).unwrap();
            let ran = computer.ran.borrow();
            let last = ran.last().unwrap();
            assert!(
                last.contains("reload") || last.contains("SIGHUP"),
                "{ran:?}"
            );
            assert!(
                !ran.iter()
                    .any(|c| c.contains("restart") || c.contains("kickstart"))
            );
        }
        let config = config::parse(&computer.config().unwrap()).unwrap();
        assert_eq!(config.people.len(), 1);
        assert_eq!(
            computer
                .people(&add("ALEX@example.com", "alex"))
                .unwrap()
                .steps,
            []
        );
        assert!(computer.people(&remove("sam@example.com")).is_err());
    }
}

#[test]
fn someone_whose_account_is_gone_can_still_be_removed() {
    for platform in BOTH {
        let mut computer = Fake::new(platform);
        computer.setup(&args()).unwrap();
        computer.people(&add("sam@example.com", "sam")).unwrap();
        computer.accounts.remove("alex");
        let plan = computer.people(&remove("sam@example.com")).unwrap();
        assert!(plan.notes[0].contains("no account alex"));
        computer.people(&remove("alex@example.com")).unwrap();
    }
}

#[test]
fn a_new_program_or_address_starts_the_door_again() {
    for platform in BOTH {
        let mut computer = Fake::new(platform);
        computer.setup(&args()).unwrap();
        let config = computer.config().unwrap();
        computer.make(&config, Some(b"a newer program")).unwrap();
        assert!(computer.ran.borrow().iter().any(|c| c.contains("start")));
        let moved = SetupArgs {
            public_url: Some("https://other.example.com".into()),
            ..nothing()
        };
        let plan = computer.make(
            &write_config(Some(&config), platform, &moved, &mut |_| Ok(None)).unwrap(),
            None,
        );
        assert_eq!(plan.unwrap().steps.len(), 2);
    }
}

#[test]
fn nothing_is_put_where_others_could_replace_it() {
    let mut computer = Fake::new(Platform::Linux);
    let local = Path::new("/usr/local");
    computer.files.get_mut(local).unwrap().0.mode = 0o775;
    let why = computer.setup(&args()).unwrap_err().to_string();
    assert!(
        why.contains("others can change what is in /usr/local"),
        "{why}"
    );
    computer.files.get_mut(local).unwrap().0 = found(true, 501, 0, 0o755);
    assert!(computer.setup(&args()).is_err());
    assert!(computer.ran.borrow().is_empty());
}

#[test]
fn nobody_gets_root_or_the_doors_account() {
    for platform in BOTH {
        let mut computer = Fake::new(platform);
        computer.setup(&args()).unwrap();
        for account in ["root", platform.door_account()] {
            assert!(computer.people(&add("sam@example.com", account)).is_err());
        }
    }
}

#[test]
fn what_an_administrator_wrote_in_the_file_stays() {
    let old = "# mine\nlisten = \"127.0.0.1:8787\" # because\npublic_url = \"https://a.example.com\"\n\
               state_dir = \"/var/lib/switchboard-door\"\n[auth]\nlogin = \"cloudflare-access\"\nteam = \"t\"\naud = \"a\"\n\
               [people]\n# the first\n\"Alex@Example.com\" = \"alex\"\n";
    let same = write_config(Some(old), Platform::Linux, &nothing(), &mut |_| Ok(None)).unwrap();
    assert_eq!(same, old);
    let more = change_people(old, &add("sam@example.com", "sam")).unwrap();
    assert_eq!(more, format!("{old}\"sam@example.com\" = \"sam\"\n"));
}

#[test]
fn asks_for_what_is_missing_and_says_what_it_needs_without_a_terminal() {
    let mut asked = Vec::new();
    let mut answers = ["https://a.example.com", "team", "aud"].into_iter();
    let text = write_config(None, Platform::Mac, &nothing(), &mut |question| {
        asked.push(question.to_owned());
        Ok(answers.next().map(Into::into))
    })
    .unwrap();
    assert_eq!(asked.len(), 3);
    assert_eq!(config::parse(&text).unwrap().team, "team");
    let why = write_config(None, Platform::Mac, &nothing(), &mut |_| Ok(None)).unwrap_err();
    assert!(why.to_string().starts_with("--public-url is needed"));
}

#[cfg(target_os = "macos")]
#[test]
fn the_daemon_file_is_one_launchd_can_read() {
    let mut computer = Fake::new(Platform::Mac);
    computer.setup(&args()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("door.plist");
    let (_, text) = computer
        .files
        .iter()
        .find(|(path, _)| path.extension().is_some_and(|e| e == "plist"))
        .unwrap()
        .1;
    std::fs::write(&file, text).unwrap();
    let lint = std::process::Command::new("/usr/bin/plutil")
        .arg("-lint")
        .arg(&file)
        .output()
        .unwrap();
    assert!(lint.status.success(), "{lint:?}");
}
