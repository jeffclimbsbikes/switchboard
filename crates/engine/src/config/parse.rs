//! Reads the TOML, reports every problem at once and builds the [`Config`].

use std::collections::{BTreeMap, BTreeSet};
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::Context;
use regex::Regex;
use toml::{Table, Value};

use super::*;

pub(crate) const MAX_CONFIG: u64 = 1024 * 1024;

const PERMISSION_MODES: [&str; 6] = [
    "default",
    "acceptEdits",
    "plan",
    "bypassPermissions",
    "dontAsk",
    "auto",
];

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ConfigError {
    #[error("{0}")]
    Syntax(String),
    /// One `path.to.key: sentence` each.
    #[error("invalid switchboard config:\n{}", .0.iter().map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n"))]
    Invalid(Vec<String>),
}

pub fn load(path: &Path) -> anyhow::Result<Config> {
    let text = crate::files::read_guarded(path, crate::files::Kind::Config, MAX_CONFIG)
        .context("cannot use the config")?;
    Ok(parse(&text)?)
}

pub fn parse(text: &str) -> Result<Config, ConfigError> {
    let root: Table = text
        .parse()
        .map_err(|e: toml::de::Error| ConfigError::Syntax(e.to_string()))?;
    let mut problems = Problems::default();
    let config = read(&root, &mut problems);
    match config {
        Some(config) if problems.0.is_empty() => Ok(config),
        _ => Err(ConfigError::Invalid(problems.0)),
    }
}

fn is_loopback_url(url: &str) -> bool {
    match url::Url::parse(url).ok().as_ref().and_then(url::Url::host) {
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => crate::net::is_loopback(ip.into()),
        Some(url::Host::Ipv6(ip)) => crate::net::is_loopback(ip.into()),
        None => false,
    }
}

pub fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

pub fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home_dir().join(rest),
        None if path == "~" => home_dir(),
        None => PathBuf::from(path),
    }
}

pub fn default_config_path() -> PathBuf {
    match std::env::var_os("SWITCHBOARD_CONFIG") {
        Some(path) => PathBuf::from(path),
        None => home_dir().join(".config/switchboard/config.toml"),
    }
}

pub fn default_state_dir() -> PathBuf {
    home_dir().join(".local/state/switchboard")
}

/// An address someone could be told to write to.
pub fn is_email(text: &str) -> bool {
    static EMAIL: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"^[A-Za-z0-9_'+\-.]*[A-Za-z0-9_+\-]@([A-Za-z0-9][A-Za-z0-9\-]*\.)+[A-Za-z]{2,}$",
        )
        .ok()
    });
    !text.starts_with('.')
        && !text.contains("..")
        && EMAIL.as_ref().is_some_and(|r| r.is_match(text))
}

#[derive(Default)]
struct Problems(Vec<String>);

impl Problems {
    fn add(&mut self, path: &str, message: impl std::fmt::Display) {
        let path = if path.is_empty() { "(root)" } else { path };
        self.0.push(format!("{path}: {message}"));
    }

    fn wrong_type(&mut self, path: &str, expected: &str, found: Option<&Value>) {
        let received = match found {
            None => "undefined",
            Some(Value::String(_)) => "string",
            Some(Value::Integer(_)) => "number",
            Some(Value::Float(f)) if f.is_nan() => "NaN",
            Some(Value::Float(_)) => "number",
            Some(Value::Boolean(_)) => "boolean",
            Some(Value::Datetime(_)) => "date",
            Some(Value::Array(_)) => "array",
            Some(Value::Table(_)) => "object",
        };
        self.add(
            path,
            format_args!("Invalid input: expected {expected}, received {received}"),
        );
    }
}

/// A table being read, with where it is, for the messages.
#[derive(Clone, Copy)]
struct At<'a> {
    table: &'a Table,
    path: &'a str,
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

/// Length as the previous engine counted it, in UTF-16 units.
fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

impl<'a> At<'a> {
    fn path(&self, key: &str) -> String {
        join(self.path, key)
    }

    fn get(&self, key: &str) -> Option<&'a Value> {
        self.table.get(key)
    }

    fn string(&self, key: &str, p: &mut Problems) -> Option<&'a str> {
        match self.get(key) {
            None => None,
            Some(Value::String(s)) => Some(s),
            other => {
                p.wrong_type(&self.path(key), "string", other);
                None
            }
        }
    }

    fn required(&self, key: &str, p: &mut Problems) -> Option<&'a str> {
        if self.get(key).is_none() {
            p.wrong_type(&self.path(key), "string", None);
        }
        self.string(key, p)
    }

    fn owned(&self, key: &str, p: &mut Problems) -> Option<String> {
        self.string(key, p).map(str::to_owned)
    }

    fn bounded(&self, key: &str, min: usize, max: usize, p: &mut Problems) -> Option<String> {
        let text = self.string(key, p)?;
        if length(text) < min {
            p.add(
                &self.path(key),
                format_args!("Too small: expected string to have >={min} characters"),
            );
        } else if length(text) > max {
            p.add(
                &self.path(key),
                format_args!("Too big: expected string to have <={max} characters"),
            );
        }
        Some(text.to_owned())
    }

    fn boolean(&self, key: &str, default: bool, p: &mut Problems) -> bool {
        match self.get(key) {
            None => default,
            Some(Value::Boolean(b)) => *b,
            other => {
                p.wrong_type(&self.path(key), "boolean", other);
                default
            }
        }
    }

    fn positive(&self, key: &str, default: usize, p: &mut Problems) -> usize {
        match self.get(key) {
            None => default,
            Some(Value::Integer(n)) if *n > 0 => usize::try_from(*n).unwrap_or(usize::MAX),
            Some(Value::Integer(_)) => {
                p.add(&self.path(key), "Too small: expected number to be >0");
                default
            }
            Some(Value::Float(_)) => {
                p.add(
                    &self.path(key),
                    "Invalid input: expected int, received number",
                );
                default
            }
            other => {
                p.wrong_type(&self.path(key), "number", other);
                default
            }
        }
    }

    fn price(&self, key: &str, p: &mut Problems) -> Option<f64> {
        let number = match self.get(key)? {
            Value::Integer(n) => *n as f64,
            Value::Float(f) if f.is_finite() => *f,
            other => {
                p.wrong_type(&self.path(key), "number", Some(other));
                return None;
            }
        };
        if number < 0.0 {
            p.add(&self.path(key), "Too small: expected number to be >=0");
        }
        Some(number)
    }

    /// Milliseconds as a number, or `"25s"` and the like.
    fn duration(&self, key: &str, default: Duration, p: &mut Problems) -> Duration {
        let parsed = match self.get(key) {
            None => return default,
            Some(Value::Integer(ms)) => u64::try_from(*ms).ok().map(Duration::from_millis),
            Some(Value::String(text)) => parse_duration(text),
            Some(_) => None,
        };
        parsed.unwrap_or_else(|| {
            p.add(&self.path(key), "Invalid input");
            default
        })
    }

    fn url(&self, key: &str, p: &mut Problems) -> Option<String> {
        let text = self.string(key, p)?;
        if url::Url::parse(text).is_err() {
            p.add(&self.path(key), "Invalid URL");
        }
        Some(text.to_owned())
    }

    /// A list of strings with at least `min` entries.
    fn strings(&self, key: &str, min: usize, p: &mut Problems) -> Option<Vec<String>> {
        let path = self.path(key);
        let items = match self.get(key)? {
            Value::Array(items) => items,
            other => {
                p.wrong_type(&path, "array", Some(other));
                return None;
            }
        };
        if items.len() < min {
            p.add(
                &path,
                format_args!("Too small: expected array to have >={min} items"),
            );
        }
        let mut list = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            match item {
                Value::String(s) => list.push(s.clone()),
                other => p.wrong_type(&join(&path, &i.to_string()), "string", Some(other)),
            }
        }
        Some(list)
    }

    /// Runs `body` on the sub-table `key`, if there is one.
    fn section<T>(
        &self,
        key: &str,
        p: &mut Problems,
        body: impl FnOnce(At<'_>, &mut Problems) -> T,
    ) -> Option<T> {
        match self.get(key)? {
            Value::Table(table) => {
                let path = self.path(key);
                Some(body(At { table, path: &path }, p))
            }
            other => {
                p.wrong_type(&self.path(key), "object", Some(other));
                None
            }
        }
    }

    /// Each entry of the sub-table `key` that is itself a table, in file order.
    fn each(&self, key: &str, p: &mut Problems, mut body: impl FnMut(&str, At<'_>, &mut Problems)) {
        self.section(key, p, |section, p| {
            for (id, value) in section.table {
                match value {
                    Value::Table(table) => {
                        let path = section.path(id);
                        body(id, At { table, path: &path }, p);
                    }
                    other => p.wrong_type(&section.path(id), "object", Some(other)),
                }
            }
        });
    }

    fn removed(&self, key: &str, instead: &str, p: &mut Problems) {
        if self.get(key).is_some() {
            p.add(&self.path(key), instead);
        }
    }
}

fn parse_duration(text: &str) -> Option<Duration> {
    let split = text.find(|c: char| !c.is_ascii_digit())?;
    let (number, unit) = text.split_at(split);
    let scale: u64 = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return None,
    };
    let number: u64 = number.parse().ok()?;
    number.checked_mul(scale).map(Duration::from_millis)
}

fn check_id(kind: &str, id: &str, p: &mut Problems) {
    if id.is_empty() {
        p.add(kind, "an id cannot be empty");
    } else if id.contains('/') {
        p.add(
            &join(kind, id),
            "an id cannot contain \"/\", which separates a machine from what is on it",
        );
    }
}

/// `host:port` or `[v6]:port`; a host name is looked up once.
fn address(at: At<'_>, key: &str, default: &str, p: &mut Problems) -> Option<SocketAddr> {
    let text = at.string(key, p).unwrap_or(default);
    let found = text.parse().ok().or_else(|| {
        let (host, port) = text.rsplit_once(':')?;
        if host.is_empty() || host.contains(':') {
            return None;
        }
        let mut all: Vec<SocketAddr> = (host, port.parse::<u16>().ok()?)
            .to_socket_addrs()
            .ok()?
            .collect();
        all.sort_by_key(SocketAddr::is_ipv6);
        all.first().copied()
    });
    if found.is_none() {
        p.add(
            &at.path(key),
            format_args!("listen must be host:port, got {text}"),
        );
    }
    found
}

fn models(at: At<'_>, p: &mut Problems) -> Vec<Model> {
    let path = at.path("models");
    let items = match at.get("models") {
        None => return Vec::new(),
        Some(Value::Array(items)) => items,
        other => {
            p.wrong_type(&path, "array", other);
            return Vec::new();
        }
    };
    let mut list = Vec::new();
    let mut seen = BTreeSet::new();
    for (i, item) in items.iter().enumerate() {
        let path = join(&path, &i.to_string());
        let Value::Table(table) = item else {
            p.wrong_type(&path, "object", Some(item));
            continue;
        };
        let m = At { table, path: &path };
        if m.get("id").is_none() {
            p.wrong_type(&m.path("id"), "string", None);
        }
        let id = m.bounded("id", 1, usize::MAX, p).unwrap_or_default();
        if !id.is_empty() && !seen.insert(id.clone()) {
            p.add(&m.path("id"), format_args!("duplicate model \"{id}\""));
        }
        let price_ref = m.owned("price_ref", p);
        if let Some(reference) = &price_ref {
            let ok = ["ollama:", "anthropic:"].iter().any(|prefix| {
                reference
                    .strip_prefix(prefix)
                    .is_some_and(|r| !r.is_empty())
            });
            if !ok {
                p.add(
                    &m.path("price_ref"),
                    "must look like \"ollama:<model>\" or \"anthropic:<model>\"",
                );
            }
        }
        let arena = match m.get("arena") {
            Some(Value::String(one)) if !one.is_empty() => vec![one.clone()],
            Some(Value::Array(names))
                if !names.is_empty()
                    && names
                        .iter()
                        .all(|n| n.as_str().is_some_and(|n| !n.is_empty())) =>
            {
                names
                    .iter()
                    .filter_map(|n| n.as_str())
                    .map(str::to_owned)
                    .collect()
            }
            None => Vec::new(),
            Some(_) => {
                p.add(&m.path("arena"), "Invalid input");
                Vec::new()
            }
        };
        list.push(Model {
            id,
            label: m.bounded("label", 0, 100, p),
            description: m.bounded("description", 0, 300, p),
            input_price: m.price("input_price", p),
            output_price: m.price("output_price", p),
            price_ref,
            arena,
            aa: m.bounded("aa", 1, usize::MAX, p),
            tbench: m.bounded("tbench", 1, usize::MAX, p),
            notes: m.bounded("notes", 0, 500, p),
            default: m.boolean("default", false, p),
        });
    }
    if list.iter().filter(|m| m.default).count() > 1 {
        p.add(&path, "at most one model can be the default");
    }
    list
}

fn agent(id: &str, a: At<'_>, p: &mut Problems) -> Option<Agent> {
    a.removed(
        "run_as",
        "run_as is gone: an agent runs as the account that runs switchboard, so run a switchboard in that account and add it with `switchboard add`",
        p,
    );
    a.removed(
        "host",
        "host is gone: run switchboard on that machine and add it here with `switchboard add`",
        p,
    );
    let kind = match a.get("driver").and_then(Value::as_str) {
        Some("claude") => {
            let mode = a.string("permission_mode", p).unwrap_or("default");
            if !PERMISSION_MODES.contains(&mode) {
                let all = PERMISSION_MODES.map(|m| format!("\"{m}\"")).join("|");
                p.add(
                    &a.path("permission_mode"),
                    format_args!("Invalid option: expected one of {all}"),
                );
            }
            AgentKind::Claude {
                executable: a
                    .string("executable", p)
                    .map(|e| expand_home(e).to_string_lossy().into_owned()),
                permission_mode: mode.to_owned(),
                append_system_prompt: a.owned("append_system_prompt", p),
            }
        }
        Some("acp") => {
            if a.get("command").is_none() {
                p.wrong_type(&a.path("command"), "array", None);
            }
            let command = a.strings("command", 1, p).unwrap_or_default();
            let env = a
                .section("env", p, |env, p| {
                    env.table
                        .keys()
                        .filter_map(|k| Some((k.clone(), env.owned(k, p)?)))
                        .collect()
                })
                .unwrap_or_default();
            AgentKind::Acp { command, env }
        }
        Some("fake") => AgentKind::Fake,
        _ => {
            p.add(
                &a.path("driver"),
                "Invalid discriminator value. Expected 'claude' | 'acp' | 'fake'",
            );
            return None;
        }
    };
    let model = match kind {
        AgentKind::Fake => None,
        _ => a.owned("model", p),
    };
    Some(Agent {
        id: id.to_owned(),
        model,
        workspace: a.bounded("workspace", 1, usize::MAX, p),
        models: models(a, p),
        description: a.bounded("description", 0, 300, p),
        default: a.boolean("default", false, p),
        background: a.boolean("background", false, p),
        kind,
    })
}

fn workspaces(root: At<'_>, p: &mut Problems) -> (Vec<Workspace>, Vec<String>) {
    let mut list = Vec::new();
    let mut ids = Vec::new();
    root.section("workspaces", p, |section, p| {
        for (id, value) in section.table {
            check_id("workspaces", id, p);
            ids.push(id.clone());
            let path = section.path(id);
            let workspace = match value {
                Value::String(folder) => Workspace {
                    id: id.clone(),
                    path: expand_home(folder),
                    description: None,
                    default: false,
                },
                Value::Table(table) => {
                    let w = At { table, path: &path };
                    w.removed(
                        "host",
                        "host is gone: run switchboard on that machine, list the folder in its config and add the machine with `switchboard add`",
                        p,
                    );
                    Workspace {
                        id: id.clone(),
                        path: expand_home(w.required("path", p).unwrap_or_default()),
                        description: w.bounded("description", 0, 300, p),
                        default: w.boolean("default", false, p),
                    }
                }
                other => {
                    p.wrong_type(&path, "string", Some(other));
                    continue;
                }
            };
            list.push(workspace);
        }
    });
    let chosen = list.iter().position(|w| w.default).unwrap_or(0);
    for (i, w) in list.iter_mut().enumerate() {
        w.default = i == chosen;
    }
    (list, ids)
}

fn auth(root: At<'_>, p: &mut Problems) -> Auth {
    root.section("auth", p, |a, p| {
        match a.get("login").and_then(Value::as_str) {
            Some("none") => Auth::None,
            Some("cloudflare-access") => {
                let needed = |key: &str, p: &mut Problems| {
                    a.required(key, p);
                    a.bounded(key, 1, usize::MAX, p).unwrap_or_default()
                };
                let team = needed("team", p);
                let aud = needed("aud", p);
                if a.get("allow").is_none() {
                    p.wrong_type(&a.path("allow"), "array", None);
                }
                let allow = a.strings("allow", 1, p).unwrap_or_default();
                for (i, email) in allow.iter().enumerate() {
                    if !is_email(email) {
                        p.add(&format!("{}.{i}", a.path("allow")), "Invalid email address");
                    }
                }
                Auth::CloudflareAccess { team, aud, allow }
            }
            Some("dev") => {
                let email = a.required("email", p).unwrap_or_default();
                if a.get("email").is_some_and(Value::is_str) && !is_email(email) {
                    p.add(&a.path("email"), "Invalid email address");
                }
                Auth::Dev {
                    email: email.to_owned(),
                }
            }
            _ => {
                p.add(
                    &a.path("login"),
                    "Invalid discriminator value. Expected 'none' | 'cloudflare-access' | 'dev'",
                );
                Auth::None
            }
        }
    })
    .unwrap_or(Auth::None)
}

fn notify(root: At<'_>, p: &mut Problems) -> Notify {
    let nag_after = Duration::from_secs(600);
    root.section("notify", p, |n, p| Notify {
        telegram: n.section("telegram", p, |t, p| Telegram {
            token_env: t
                .owned("token_env", p)
                .unwrap_or_else(|| "TELEGRAM_BOT_TOKEN".into()),
            chat: t.required("chat", p).unwrap_or_default().to_owned(),
        }),
        ntfy_url: n
            .section("ntfy", p, |ntfy, p| {
                ntfy.required("url", p);
                ntfy.url("url", p)
            })
            .flatten(),
        command: n.strings("command", 1, p),
        nag_after: n.duration("nag_after", nag_after, p),
    })
    .unwrap_or(Notify {
        telegram: None,
        ntfy_url: None,
        command: None,
        nag_after,
    })
}

/// The variable an optional section names, or `default` when the section does not say.
fn key_env(section: At<'_>, key: &str, default: &str, p: &mut Problems) -> Option<String> {
    section.section(key, p, |s, p| {
        s.bounded("api_key_env", 1, usize::MAX, p)
            .unwrap_or_else(|| default.to_owned())
    })
}

fn usage(root: At<'_>, p: &mut Problems) -> UsageConfig {
    root.section("usage", p, |u, p| UsageConfig {
        ollama_key_env: key_env(u, "ollama", "OLLAMA_API_KEY", p),
        claude_probe: u.section("claude", p, |c, p| c.boolean("probe", false, p)),
    })
    .unwrap_or_default()
}

fn archive(root: At<'_>, state_dir: &Path, p: &mut Problems) -> Option<Archive> {
    root.section("archive", p, |a, p| {
        if a.get("summarizer").is_none() {
            p.wrong_type(&a.path("summarizer"), "object", None);
        }
        let (agent, model) = a
            .section("summarizer", p, |s, p| {
                s.required("agent", p);
                (
                    s.bounded("agent", 1, usize::MAX, p).unwrap_or_default(),
                    s.bounded("model", 1, usize::MAX, p),
                )
            })
            .unwrap_or_default();
        Archive {
            after: a.duration("after", Duration::from_secs(35 * 86_400), p),
            dir: a
                .string("dir", p)
                .map(expand_home)
                .unwrap_or_else(|| state_dir.join("archive")),
            summarizer_agent: agent,
            summarizer_model: model,
            max_per_run: a.positive("max_per_run", 20, p),
            delete_agent_transcripts: a.boolean("delete_agent_transcripts", false, p),
            agent_hint: a.boolean("agent_hint", true, p),
        }
    })
}

/// What this machine is called where the config names nothing else.
pub fn host_name() -> String {
    let uname = rustix::system::uname();
    let full = uname.nodename().to_string_lossy();
    let short: String = full
        .split('.')
        .next()
        .unwrap_or_default()
        .chars()
        .map(|c| if is_name_char(c) { c } else { '-' })
        .take(40)
        .collect();
    let short = short.trim_matches(['-', '_']);
    if short.is_empty() {
        "machine".into()
    } else {
        short.into()
    }
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

fn link(root: At<'_>, p: &mut Problems) -> Option<LinkConfig> {
    let empty = Table::new();
    let none = At {
        table: &empty,
        path: "link",
    };
    let read = |l: At<'_>, p: &mut Problems| {
        let name = l.owned("name", p);
        if let Some(name) = &name
            && !(name.len() <= 40
                && name.starts_with(|c: char| c.is_ascii_alphanumeric())
                && name.chars().all(is_name_char))
        {
            p.add(
                &l.path("name"),
                "letters, digits, - and _ only, at most 40 of them, starting with a letter or digit",
            );
        }
        let listen = address(l, "listen", "0.0.0.0:8788", p);
        let address = l.bounded("address", 1, 255, p);
        Some(LinkConfig {
            name: name.unwrap_or_else(host_name),
            listen: listen?,
            listen_given: l.get("listen").is_some(),
            address,
        })
    };
    match root.get("link") {
        None => read(none, p),
        Some(_) => root.section("link", p, read).flatten(),
    }
}

fn door(root: At<'_>, p: &mut Problems) -> Option<DoorSocket> {
    root.section("door", p, |d, p| {
        let socket = match d.string("socket", p) {
            Some(path) => Some(expand_home(path)),
            None => crate::net::account().map(|a| crate::door::engine_socket(&a.name)),
        };
        if socket.is_none() && d.get("socket").is_none() {
            p.add(
                &d.path("socket"),
                "set it: the account name for the usual path is not known here",
            );
        }
        DoorSocket {
            socket: socket.unwrap_or_default(),
            user: d
                .bounded("user", 1, 64, p)
                .unwrap_or_else(|| crate::door::DOOR_ACCOUNT.into()),
        }
    })
}

/// Names of the listed agents or workspaces; one of another machine is `machine/id` and not known here.
fn allowed(m: At<'_>, key: &str, known: &[String], kind: &str, p: &mut Problems) -> Vec<String> {
    if m.get(key).is_none() {
        p.wrong_type(&m.path(key), "array", None);
    }
    let list = m.strings(key, 1, p).unwrap_or_default();
    for id in &list {
        if !id.contains('/') && !known.contains(id) {
            p.add(
                &m.path(key),
                format_args!("unknown {kind} \"{id}\"; configured: {}", known.join(", ")),
            );
        }
    }
    list
}

fn read(root: &Table, p: &mut Problems) -> Option<Config> {
    let root = At {
        table: root,
        path: "",
    };
    root.removed(
        "users",
        "[users] is gone: each person runs their own switchboard, and who may sign in is [auth] allow (or [people] of the front door)",
        p,
    );
    root.removed(
        "peers",
        "[[peers]] is gone: remove it and add each machine with `switchboard add <address>`",
        p,
    );
    root.removed(
        "peer_server",
        "[peer_server] is gone: remove it, run `switchboard control open` here and `switchboard add` on the machine that controls this one",
        p,
    );

    let listen = address(root, "listen", "127.0.0.1:8787", p);
    let public_url = root.url("public_url", p);
    let owner = root.owned("owner", p);
    if owner.as_deref().is_some_and(|o| !is_email(o)) {
        p.add("owner", "Invalid email address");
    }
    let state_dir = root
        .string("state_dir", p)
        .map(expand_home)
        .unwrap_or_else(default_state_dir);
    let state_dir = std::path::absolute(&state_dir).unwrap_or(state_dir);
    let max_wait = root.duration("max_wait", Duration::from_secs(25), p);
    let idle_park_after = root.duration("idle_park_after", Duration::from_secs(1800), p);
    let max_live_sessions = root.positive("max_live_sessions", 10, p);

    let mut agents = Vec::new();
    let mut agent_ids = Vec::new();
    if root.get("agents").is_none() {
        p.wrong_type("agents", "record", None);
    }
    root.each("agents", p, |id, table, p| {
        check_id("agents", id, p);
        agent_ids.push(id.to_owned());
        agents.extend(agent(id, table, p));
    });
    if root
        .get("agents")
        .and_then(Value::as_table)
        .is_some_and(Table::is_empty)
    {
        p.add("agents", "configure at least one agent");
    }

    if root.get("workspaces").is_none() {
        p.wrong_type("workspaces", "record", None);
    }
    let (workspaces, workspace_ids) = workspaces(root, p);
    if root
        .get("workspaces")
        .and_then(Value::as_table)
        .is_some_and(Table::is_empty)
    {
        p.add("workspaces", "configure at least one workspace");
    }

    let http_set = root
        .section("http", p, |h, p| {
            h.get("enabled").map(|_| h.boolean("enabled", false, p))
        })
        .flatten();
    let auth = auth(root, p);
    // Unsaid, only a sign-in turns the web listener on.
    let http_enabled = http_set.unwrap_or(matches!(auth, Auth::CloudflareAccess { .. }));
    let door = door(root, p);
    let link = link(root, p);
    let notify = notify(root, p);
    let usage = usage(root, p);
    let artificial_analysis_key_env = root
        .section("rankings", p, |r, p| {
            key_env(r, "artificial_analysis", "ARTIFICIAL_ANALYSIS_API_KEY", p)
        })
        .flatten();
    let archive = archive(root, &state_dir, p);

    let mut machine_clients = BTreeMap::new();
    root.each("machine_clients", p, |name, m, p| {
        m.removed(
            "user",
            "user is gone: give this client its own `agents` and `workspaces` instead",
            p,
        );
        if name.contains('/') {
            p.add(
                &format!("machine_clients.{name}"),
                "a name with \"/\" stands for a program on another machine; choose one without it",
            );
        }
        let token_file = expand_home(m.required("token_file", p).unwrap_or_default());
        machine_clients.insert(
            name.to_owned(),
            MachineClient {
                token_file,
                agents: allowed(m, "agents", &agent_ids, "agent", p),
                workspaces: allowed(m, "workspaces", &workspace_ids, "workspace", p),
            },
        );
    });

    for a in &agents {
        if let Some(w) = &a.workspace
            && !workspace_ids.contains(w)
        {
            p.add(
                &format!("agents.{}.workspace", a.id),
                format_args!(
                    "unknown workspace \"{w}\"; configured: {}",
                    workspace_ids.join(", ")
                ),
            );
        }
    }
    if let Some(archive) = &archive
        && !archive.summarizer_agent.is_empty()
    {
        let name = &archive.summarizer_agent;
        match agents.iter().find(|a| &a.id == name) {
            None if !agent_ids.contains(name) => p.add(
                "archive.summarizer.agent",
                format_args!(
                    "unknown agent \"{name}\"; configured: {}",
                    agent_ids.join(", ")
                ),
            ),
            Some(agent) => {
                if let Some(model) = &archive.summarizer_model
                    && !agent.models.is_empty()
                    && !agent.models.iter().any(|m| &m.id == model)
                {
                    let catalog: Vec<&str> = agent.models.iter().map(|m| m.id.as_str()).collect();
                    p.add(
                        "archive.summarizer.model",
                        format_args!(
                            "agent \"{name}\" has no model \"{model}\"; catalog: {}",
                            catalog.join(", ")
                        ),
                    );
                }
            }
            None => {}
        }
    }

    let listen = listen?;
    if http_enabled {
        let login = match &auth {
            Auth::None => Some("none"),
            Auth::Dev { .. } => Some("dev"),
            Auth::CloudflareAccess { .. } => None,
        };
        if let Some(login) = login
            && door.is_some()
        {
            p.add(
                "door",
                format_args!(
                    "every account on this computer could use {listen} with auth.login = \"{login}\"; the front door signs people in, so set enabled = false in [http]"
                ),
            );
        }
        if let Some(login) = login
            && !crate::net::is_loopback(listen.ip())
        {
            p.add(
                "auth.login",
                format_args!(
                    "auth.login = \"{login}\" is only allowed when listening on loopback (listen = {listen})"
                ),
            );
        }
        // Neither asks who it is, so neither may be reachable from elsewhere, tunnel or not.
        if let Some(login) = login
            && let Some(url) = &public_url
            && !is_loopback_url(url)
        {
            p.add(
                "public_url",
                format_args!(
                    "auth.login = \"{login}\" lets in everyone who reaches {url}; set up a login, or use a loopback public_url"
                ),
            );
        }
        if auth != Auth::None && public_url.is_none() {
            let login = login.unwrap_or("cloudflare-access");
            p.add(
                "public_url",
                format_args!("public_url is required when auth.login = \"{login}\""),
            );
        }
    }

    Some(Config {
        listen,
        public_url,
        owner,
        state_dir,
        max_wait,
        idle_park_after,
        max_live_sessions,
        agents,
        workspaces,
        http_enabled,
        auth,
        door,
        link: link?,
        notify,
        usage,
        artificial_analysis_key_env,
        archive,
        machine_clients,
    })
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
