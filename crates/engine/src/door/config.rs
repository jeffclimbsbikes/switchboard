//! `door.toml`. Whoever can write it decides who gets into which account, so it is refused when anyone but root
//! or the door's own account could have.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::net::SocketAddr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail, ensure};
use serde::Deserialize;

const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoorConfig {
    pub listen: Listen,
    /// Without a slash at the end.
    pub public_url: String,
    pub state_dir: PathBuf,
    /// Cloudflare Access.
    pub team: String,
    pub aud: String,
    /// Email, in lower case, to account.
    pub people: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listen {
    Socket(PathBuf),
    Port(SocketAddr),
}

impl fmt::Display for Listen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Socket(path) => write!(f, "unix:{}", path.display()),
            Self::Port(at) => write!(f, "{at}"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    listen: String,
    public_url: String,
    state_dir: PathBuf,
    auth: RawAuth,
    #[serde(default)]
    people: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAuth {
    login: String,
    team: Option<String>,
    aud: Option<String>,
}

pub fn read(file: &Path) -> anyhow::Result<DoorConfig> {
    let text = trusted_text(file, &[0, own_uid()])?;
    parse(&text).with_context(|| format!("{} cannot be used", file.display()))
}

pub fn parse(text: &str) -> anyhow::Result<DoorConfig> {
    let raw: Raw = toml::from_str(text)?;
    match raw.auth.login.as_str() {
        "cloudflare-access" => {}
        "none" | "dev" => bail!(
            "auth.login = \"{}\" would let every account on this computer in as anyone; the front door needs \
             \"cloudflare-access\"",
            raw.auth.login
        ),
        other => bail!("auth.login = \"{other}\" is not known; use \"cloudflare-access\""),
    }
    let team = raw.auth.team.unwrap_or_default();
    ensure!(
        !team.is_empty() && team.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
        "auth.team must be the name before .cloudflareaccess.com"
    );
    let aud = raw.auth.aud.unwrap_or_default();
    ensure!(
        !aud.is_empty() && aud.chars().all(|c| c.is_ascii_graphic()),
        "auth.aud must be the application's audience tag"
    );
    ensure!(
        raw.state_dir.is_absolute(),
        "state_dir must be a full path, starting with /"
    );

    let mut people = BTreeMap::new();
    for (email, account) in raw.people {
        let known = self::email(&email)
            .with_context(|| format!("people: \"{email}\" is not an email address"))?;
        check_account_name(&account)?;
        ensure!(
            people.insert(known, account).is_none(),
            "people: {email} is listed twice"
        );
    }
    Ok(DoorConfig {
        listen: listen(&raw.listen)?,
        public_url: public_url(&raw.public_url)?,
        state_dir: raw.state_dir,
        team,
        aud,
        people,
    })
}

fn listen(text: &str) -> anyhow::Result<Listen> {
    if let Some(path) = text.strip_prefix("unix:") {
        ensure!(
            path.starts_with('/'),
            "listen: a Unix socket needs a full path, like unix:/run/switchboard/switchboard-door/door.sock"
        );
        return Ok(Listen::Socket(path.into()));
    }
    text.parse().map(Listen::Port).map_err(|_| {
        anyhow::anyhow!(
            "listen = \"{text}\" must be unix:/a/path or an address like 127.0.0.1:8787"
        )
    })
}

pub(super) fn public_url(text: &str) -> anyhow::Result<String> {
    let url = url::Url::parse(text).context("public_url is not a web address")?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && local),
        "public_url must start with https://"
    );
    ensure!(
        url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.username().is_empty()
            && url.password().is_none(),
        "public_url must be only the address, like https://switchboard.example.com"
    );
    Ok(url.origin().ascii_serialization())
}

/// The one spelling the door uses for an email: lower case, and only characters that are safe in a header.
pub fn email(text: &str) -> Option<String> {
    let (name, domain) = text.split_once('@')?;
    let fine = !name.is_empty()
        && !domain.is_empty()
        && text.len() <= 254
        && !domain.contains('@')
        && text
            .chars()
            .all(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\\' | ',' | '<' | '>'));
    fine.then(|| text.to_ascii_lowercase())
}

/// The name becomes part of a path, so it may not say anything else.
pub(super) fn check_account_name(name: &str) -> anyhow::Result<()> {
    let first = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
    ensure!(
        first
            && name.len() <= 32
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')),
        "\"{name}\" is not the name of an account"
    );
    Ok(())
}

pub(super) fn own_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Reads a file that only `owners` can have written.
pub(super) fn trusted_text(file: &Path, owners: &[u32]) -> anyhow::Result<String> {
    let named = std::path::absolute(file)?;
    let real = named
        .canonicalize()
        .with_context(|| format!("{} cannot be read", file.display()))?;
    trusted_directories(&named, owners)?;
    trusted_directories(&real, owners)?;

    let before = std::fs::symlink_metadata(&real)?;
    ensure!(before.is_file(), "{} is not a file", file.display());
    let open =
        std::fs::File::open(&real).with_context(|| format!("{} cannot be read", file.display()))?;
    let meta = open.metadata()?;
    ensure!(
        owners.contains(&meta.uid()),
        "{} belongs to {}, so others can change it. It must belong to {}.",
        file.display(),
        account_of(meta.uid()),
        owners
            .iter()
            .map(|&u| account_of(u))
            .collect::<Vec<_>>()
            .join(" or ")
    );
    ensure!(
        meta.mode() & 0o022 == 0,
        "others can change {}. Fix it with: sudo chmod go-w {}",
        file.display(),
        file.display()
    );
    let mut text = String::new();
    open.take(MAX_BYTES + 1).read_to_string(&mut text)?;
    ensure!(
        text.len() as u64 <= MAX_BYTES,
        "{} is too large",
        file.display()
    );
    Ok(text)
}

/// Whoever can write a directory can replace what is in it. A sticky one, like `/tmp`, is fine: there only the
/// owner of an entry can.
pub(super) fn trusted_directories(path: &Path, owners: &[u32]) -> anyhow::Result<()> {
    for dir in path.ancestors().skip(1) {
        let meta = std::fs::metadata(dir)
            .with_context(|| format!("{} cannot be checked", dir.display()))?;
        let sticky = meta.mode() & 0o1000 != 0;
        if !owners.contains(&meta.uid()) || (meta.mode() & 0o022 != 0 && !sticky) {
            bail!(
                "others can change what is in {}, and so {}",
                dir.display(),
                path.display()
            );
        }
    }
    Ok(())
}

pub(super) fn private_directory(dir: &Path) -> anyhow::Result<()> {
    let meta = std::fs::symlink_metadata(dir)?;
    ensure!(
        meta.is_dir() && meta.uid() == own_uid() && meta.mode() & 0o077 == 0,
        "{} must belong to {} with nobody else let in (mode 0700): it holds the tokens",
        dir.display(),
        account_of(own_uid())
    );
    Ok(())
}

pub(super) fn account_of(uid: u32) -> String {
    nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid))
        .ok()
        .flatten()
        .map_or_else(|| format!("user {uid}"), |u| u.name)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    const GOOD: &str = r#"
listen = "unix:/run/switchboard/switchboard-door/door.sock"
public_url = "https://switchboard.example.com/"
state_dir = "/var/lib/switchboard-door"
[auth]
login = "cloudflare-access"
team = "example"
aud = "abc123"
[people]
"Alex@Example.com" = "alex"
"sam@example.com" = "sam"
"#;

    fn refused(from: &str, to: &str) -> String {
        assert!(GOOD.contains(from));
        format!("{:#}", parse(&GOOD.replace(from, to)).unwrap_err())
    }

    #[test]
    fn reads_the_list_with_emails_in_lower_case() {
        let config = parse(GOOD).unwrap();
        assert_eq!(config.people["alex@example.com"], "alex");
        assert_eq!(config.public_url, "https://switchboard.example.com");
        assert_eq!(
            config.listen.to_string(),
            "unix:/run/switchboard/switchboard-door/door.sock"
        );
    }

    #[test]
    fn refuses_logins_that_any_account_on_the_computer_could_use() {
        for login in ["none", "dev"] {
            let why = refused("cloudflare-access", login);
            assert!(why.contains("every account on this computer"), "{why}");
        }
    }

    #[test]
    fn refuses_account_names_that_would_change_the_path() {
        for name in ["../sam", "a/b", "..", "", "-x", "0", "a b", "a%h"] {
            let why = refused("= \"alex\"", &format!("= \"{name}\""));
            assert!(why.contains("not the name of an account"), "{name}: {why}");
        }
    }

    #[test]
    fn refuses_what_is_not_one_plain_email() {
        for email in [
            "alex",
            "a@b@c",
            "@example.com",
            "a b@example.com",
            "é@example.com",
            "a,b@x.com",
        ] {
            let why = refused("Alex@Example.com", email);
            assert!(why.contains("not an email address"), "{email}: {why}");
        }
        assert!(refused("sam@example.com", "ALEX@example.com").contains("listed twice"));
    }

    #[test]
    fn refuses_unknown_keys_and_odd_addresses() {
        assert!(refused("aud = ", "allow = []\naud = ").contains("allow"));
        assert!(refused("https://switchboard", "http://switchboard").contains("https://"));
        assert!(refused("example.com/\"", "example.com/x\"").contains("only the address"));
        assert!(refused("unix:/run", "unix:run").contains("full path"));
    }

    #[test]
    fn refuses_a_file_others_could_have_written() {
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join("etc");
        fs::create_dir(&inner).unwrap();
        let file = inner.join("door.toml");
        fs::write(&file, GOOD).unwrap();
        let mode = |path: &Path, mode| {
            fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
        };
        mode(&inner, 0o755);
        mode(&file, 0o640);
        read(&file).unwrap();

        for bad in [0o660, 0o602] {
            mode(&file, bad);
            assert!(
                read(&file)
                    .unwrap_err()
                    .to_string()
                    .contains("others can change")
            );
        }
        mode(&file, 0o600);
        for bad in [0o775, 0o757] {
            mode(&inner, bad);
            assert!(
                read(&file)
                    .unwrap_err()
                    .to_string()
                    .contains("others can change")
            );
        }

        // The same through a link in a directory that is fine.
        let link = dir.path().join("link.toml");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(read(&link).is_err());
        mode(&inner, 0o755);
        read(&link).unwrap();
    }

    #[test]
    fn refuses_a_file_of_another_account() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("door.toml");
        fs::write(&file, GOOD).unwrap();
        let why = trusted_text(&file, &[own_uid() + 1]).unwrap_err();
        assert!(why.to_string().contains("others can change"), "{why}");
    }
}
