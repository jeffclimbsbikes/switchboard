//! What crosses the link, and the checks on names and texts the other side sends.

use std::borrow::Cow;
use std::collections::HashSet;
use std::marker::PhantomData;

use serde::de::{DeserializeOwned, Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::skip_serializing_none;
use sha2::{Digest, Sha256};

use super::keys::KeyHash;
use super::{Above, Sibling};
use crate::api::{AccountError, AccountErrorCode, Error, ErrorCode, StopMode};
use crate::types::{AgentInfo, AttachmentInput, UsageSnapshot};

pub const PREFIX: &str = "/link/v1/";
pub const PROTOCOL: u32 = 1;
pub const DEFAULT_PORT: u16 = 8788;
/// Requests to a machine: attachments travel in them.
pub const BODY_LIMIT: usize = 12 * 1024 * 1024;
/// Pairing messages, the only bodies read from someone unknown.
pub const PAIR_LIMIT: usize = 4 * 1024;
/// Answers from a machine, unless a call sets a smaller limit.
pub const ANSWER_LIMIT: usize = 16 * 1024 * 1024;
/// Values in one answer. Two bytes of JSON can become a hundred in memory, so its size alone says little.
const MOST_VALUES: usize = 500_000;
/// The longest chain above a switchboard: names of one letter fill a path before this is reached.
pub const MOST_ABOVE: usize = 512;
/// What a main one says about the others under it and about who is above; also who asks to control a machine,
/// which has the chain in it.
pub const ABOVE_LIMIT: usize = 512 * 1024;
/// The longest id of anything as it is called here, with the machines in front.
pub const PATH_LIMIT: usize = 1024;
pub const EVENT_LIMIT: usize = 64 * 1024;
/// Whom the main one asks for: `program:<name>` or an email, percent-encoded. Absent for its owner.
pub const FOR_HEADER: &str = "switchboard-for";
/// How long the sender will still wait for the answer, in milliseconds.
pub const WITHIN_HEADER: &str = "switchboard-within";
/// The longest `program:<name>`: the name grows by `main/` with every machine it is passed down.
pub const CALLER_LIMIT: usize = 3_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairProof {
    pub nonce: String,
    pub proof: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairAnswer {
    pub id: String,
    pub name: String,
    pub proof: String,
}

/// Who wants to control the machine, in its own words.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Who {
    pub name: String,
    pub owner: Option<String>,
    pub account: String,
}

impl Who {
    pub fn checked(self) -> Option<Self> {
        Some(Self {
            name: machine_name(&self.name)?,
            owner: match self.owner {
                Some(owner) => Some(plain_text(&owner, 254)?),
                None => None,
            },
            account: plain_text(&self.account, 64)?,
        })
    }
}

/// One switchboard in the chain above a machine: who it is and the hash of its key, by which a loop is told.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub name: String,
    pub owner: Option<String>,
    pub account: String,
    pub key_hash: String,
}

impl Link {
    pub fn new(who: &Who, key: KeyHash) -> Self {
        Self {
            name: who.name.clone(),
            owner: who.owner.clone(),
            account: who.account.clone(),
            key_hash: key.to_string(),
        }
    }

    pub fn key(&self) -> Option<KeyHash> {
        KeyHash::parse(&self.key_hash)
    }

    pub fn checked(self) -> Option<Self> {
        self.key()?;
        let who = Who {
            name: self.name,
            owner: self.owner,
            account: self.account,
        };
        let who = who.checked()?;
        Some(Self {
            name: who.name,
            owner: who.owner,
            account: who.account,
            key_hash: self.key_hash,
        })
    }

    pub fn shown(&self) -> Above {
        Above {
            name: self.name.clone(),
            owner: self.owner.clone(),
            account: self.account.clone(),
        }
    }
}

/// Every entry as it may be kept, or nothing: a chain with a piece missing could hide a loop.
pub fn checked_chain(chain: Vec<Link>) -> Option<Vec<Link>> {
    if chain.len() > MOST_ABOVE {
        return None;
    }
    chain.into_iter().map(Link::checked).collect()
}

/// A chain that goes in a circle is cut after the first one that comes twice, which is enough for each in the
/// circle to find itself.
pub fn cut_circle(chain: impl IntoIterator<Item = Link>) -> Vec<Link> {
    let mut seen = HashSet::new();
    let mut cut = Vec::new();
    for link in chain {
        let again = !seen.insert(link.key_hash.clone());
        cut.push(link);
        if again || cut.len() >= MOST_ABOVE {
            break;
        }
    }
    cut
}

/// Who asks to control a machine, and who controls that one, nearest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Introduction {
    #[serde(flatten)]
    pub who: Who,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub above: Vec<Link>,
    /// As in `AboveBody`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

/// What a main one still knows of a list: the machine says `304` while it is the same.
pub fn tag(body: &[u8]) -> String {
    let hash = Sha256::digest(body);
    hash[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// `POST above`: the sender's other machines, and the sender with everyone above it.
#[derive(Debug, Serialize, Deserialize)]
pub struct AboveBody {
    pub others: List<Sibling>,
    pub above: Vec<Link>,
    /// There may be more above the last one: a link up there is down.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

/// A machine below the one that tells of it, in `GET machines`.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Below {
    /// From the teller down, such as `workstation/studio`.
    pub machine: String,
    pub reachable: bool,
    /// Why the teller's link to it, or that of the one above it, does not work.
    pub reason: Option<String>,
    pub version: Option<String>,
    /// Its own agents, by the teller's names.
    #[serde(default)]
    pub agents: Vec<String>,
}

impl Entry for Below {
    const MOST: usize = 200;

    fn id(&self) -> &str {
        &self.machine
    }

    fn checked(mut self) -> Option<Self> {
        if !good_path(&self.machine) {
            return None;
        }
        self.reason = self.reason.map(|r| line(&r));
        self.version = self.version.and_then(|v| plain_text(&v, 40));
        let machine = &self.machine;
        self.agents.retain(|a| {
            let own = a
                .strip_prefix(machine.as_str())
                .and_then(|a| a.strip_prefix('/'));
            own.is_some_and(good_id)
        });
        self.agents.truncate(AgentInfo::MOST);
        Some(self)
    }
}

/// The note on plan usage of a machine below the one that tells of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hint {
    pub machine: String,
    pub hint: String,
}

impl Entry for Hint {
    const MOST: usize = 200;

    fn id(&self) -> &str {
        &self.machine
    }

    fn checked(mut self) -> Option<Self> {
        self.hint = shorten(&self.hint, 300).into_owned();
        good_path(&self.machine).then_some(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Waiting,
    Allowed,
    Refused,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PairState {
    pub state: Decision,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub version: String,
    pub boot: String,
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SendBody {
    pub message: String,
    #[serde(default)]
    pub now: bool,
    #[serde(default)]
    pub attachments: Vec<AttachmentInput>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RespondBody {
    pub request_id: String,
    pub answer: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StopBody {
    pub mode: StopMode,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ModelBody {
    pub model: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeBody {
    pub login_id: String,
    pub code: String,
}

#[skip_serializing_none]
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct UsageAnswer {
    pub usage: UsageSnapshot,
    pub hint: Option<String>,
    #[serde(default)]
    pub below: List<Hint>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ErrorBody {
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub code: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub account: bool,
    /// The machine `error` begins with, from the sender down; empty for the sender itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
}

/// Whether there is more in this JSON than any honest answer has; told without reading it into memory.
pub fn too_much(json: &[u8]) -> bool {
    let (mut values, mut text, mut escaped) = (0, false, false);
    for byte in json {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if text => escaped = true,
            b'"' => text = !text,
            b',' | b'[' | b'{' if !text => values += 1,
            _ => {}
        }
    }
    values > MOST_VALUES
}

/// An entry of a list that a machine sends.
pub trait Entry: DeserializeOwned {
    /// How many of them are read; the rest is skipped.
    const MOST: usize;

    fn id(&self) -> &str;

    /// Checks it and cuts what is too long; `None` leaves it out.
    fn checked(self) -> Option<Self>;
}

/// The entries of a list that make sense, each once. They are read one by one, so what is left out takes no room.
#[derive(Debug, Clone)]
pub struct List<T>(pub Vec<T>);

impl<T: Serialize> Serialize for List<T> {
    fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(to)
    }
}

impl<T> Default for List<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<'de, T: Entry> Deserialize<'de> for List<T> {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Reader<T>(PhantomData<T>);

        impl<'de, T: Entry> Visitor<'de> for Reader<T> {
            type Value = List<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a list")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut from: A) -> Result<List<T>, A::Error> {
                let (mut list, mut seen) = (Vec::new(), HashSet::new());
                while list.len() < T::MOST {
                    let Some(entry) = from.next_element::<Value>()? else {
                        return Ok(List(list));
                    };
                    let entry = serde_json::from_value::<T>(entry).ok();
                    if let Some(entry) = entry.and_then(T::checked)
                        && seen.insert(entry.id().to_owned())
                    {
                        list.push(entry);
                    }
                }
                while from.next_element::<IgnoredAny>()?.is_some() {}
                Ok(List(list))
            }
        }

        from.deserialize_seq(Reader(PhantomData))
    }
}

impl Entry for Sibling {
    const MOST: usize = 200;

    fn id(&self) -> &str {
        &self.name
    }

    fn checked(self) -> Option<Self> {
        machine_name(&self.name).map(|name| Self { name, ..self })
    }
}

/// The codes only the link itself uses.
pub const NOT_PAIRED: &str = "not_paired";
pub const NOT_OPEN: &str = "not_open";
pub const WRONG_CODE: &str = "wrong_code";
pub const SLOW_DOWN: &str = "slow_down";

/// The name serde writes for a code.
pub fn code_name(code: impl Serialize) -> String {
    match serde_json::to_value(code) {
        Ok(Value::String(name)) => name,
        _ => String::new(),
    }
}

fn read_code<T: DeserializeOwned>(name: &str) -> Option<T> {
    serde_json::from_value(Value::String(name.to_owned())).ok()
}

impl From<ErrorBody> for Error {
    fn from(body: ErrorBody) -> Self {
        let message = shorten(&body.error, 2_000).into_owned();
        let at = body
            .machine
            .filter(|m| (m.is_empty() || good_path(m)) && message.starts_with(m.as_str()));
        let code = read_code(&body.code)
            // Only this side knows whether it can reach the sender; of what is beyond, the sender knows.
            .filter(|c| *c != ErrorCode::Unreachable || at.is_some())
            .unwrap_or(ErrorCode::BadInput);
        Self { code, message, at }
    }
}

impl From<ErrorBody> for AccountError {
    fn from(body: ErrorBody) -> Self {
        Self {
            code: read_code(&body.code).unwrap_or(AccountErrorCode::BadInput),
            message: shorten(&body.error, 2_000).into_owned(),
        }
    }
}

/// A switchboard's name: it becomes the front half of `mini/claude` and a file name.
pub fn machine_name(text: &str) -> Option<String> {
    let mut chars = text.chars();
    let good = text.len() <= 40
        && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || "-_".contains(c));
    good.then(|| text.to_owned())
}

/// An id as it comes from a machine: its own, or that of something further down with the machines in front.
pub fn good_path(text: &str) -> bool {
    let part = |p: &str| good_id(p) && p != "." && p != "..";
    text.len() <= PATH_LIMIT && text.split('/').all(part)
}

/// Whether `id` of `machine` is not too long to be called `machine/id`.
pub fn fits(machine: &str, id: &str) -> bool {
    machine.len() + 1 + id.len() <= PATH_LIMIT
}

/// What a machine says, cut to one line without anything invisible.
pub fn line(text: &str) -> String {
    let line: String = text
        .chars()
        .map(|c| if unseen(c) { ' ' } else { c })
        .collect();
    let words: Vec<&str> = line.split_whitespace().collect();
    shorten(&words.join(" "), 200).into_owned()
}

/// The id of a session, agent, workspace or account on a machine: no `/`, nothing invisible.
pub fn good_id(text: &str) -> bool {
    !text.is_empty() && text.len() <= 128 && !text.contains('/') && !text.chars().any(unseen)
}

/// Characters that hide or reorder what a person reads.
fn unseen(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
}

/// One line for a person to read, or nothing when it is empty, too long or not honest text.
pub fn plain_text(text: &str, max: usize) -> Option<String> {
    let text = text.trim();
    let good = !text.is_empty() && text.chars().count() <= max && !text.chars().any(unseen);
    good.then(|| text.to_owned())
}

/// What a machine says, as one line for a log or a list. Whoever reads it must see that it is a quote.
pub fn quoted(text: &str) -> String {
    format!("\"{}\"", line(text))
}

pub fn shorten(text: &str, max: usize) -> Cow<'_, str> {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]).into(),
        None => text.into(),
    }
}

/// Where a machine listens: `mini.local`, `mini:9000`, `192.0.2.7`, `[2001:db8::7]:8788`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub host: String,
    pub port: u16,
}

/// An IPv6 address, which may name the network interface it is on: `fe80::1%en0`.
fn is_v6(text: &str) -> bool {
    let (ip, zone) = match text.split_once('%') {
        Some((ip, zone)) => (ip, Some(zone)),
        None => (text, None),
    };
    let named = |zone: &str| {
        (1..=32).contains(&zone.len())
            && zone
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    ip.parse::<std::net::Ipv6Addr>().is_ok() && zone.is_none_or(named)
}

impl Address {
    /// Also as it is pasted from a browser or an SSH command: `https://mini.local/`, `alex@mini.local`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = ["https://", "http://"]
            .iter()
            .find_map(|scheme| text.strip_prefix(scheme))
            .unwrap_or(text);
        let text = text.strip_suffix('/').unwrap_or(text);
        let text = text.rsplit_once('@').map_or(text, |(_, host)| host);
        let (host, port) = if is_v6(text) {
            (text, None)
        } else if let Some(rest) = text.strip_prefix('[') {
            let (host, after) = rest.split_once(']')?;
            is_v6(host).then_some(())?;
            match after {
                "" => (host, None),
                _ => (host, Some(after.strip_prefix(':')?)),
            }
        } else {
            match text.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (text, None),
            }
        };
        let named = host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
        if host.is_empty() || host.len() > 253 || !(named || host.contains(':')) {
            return None;
        }
        let port = match port {
            Some(p) => p.parse().ok().filter(|p| *p != 0)?,
            None => DEFAULT_PORT,
        };
        Some(Self {
            host: host.to_owned(),
            port,
        })
    }
}

impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let v6 = self.host.contains(':');
        match (v6, self.port) {
            (false, DEFAULT_PORT) => f.write_str(&self.host),
            (false, port) => write!(f, "{}:{port}", self.host),
            (true, DEFAULT_PORT) => write!(f, "[{}]", self.host),
            (true, port) => write!(f, "[{}]:{port}", self.host),
        }
    }
}

/// `text` as one part of a path.
pub fn segment(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte.into());
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

pub fn unsegment(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            out.push(byte);
            continue;
        }
        let high = char::from(bytes.next()?).to_digit(16)?;
        let low = char::from(bytes.next()?).to_digit(16)?;
        out.push(u8::try_from(high * 16 + low).ok()?);
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_survive_any_text() {
        for text in ["otter", "a/b?c=d%2F", "ünï 1", ""] {
            assert_eq!(unsegment(&segment(text)).as_deref(), Some(text));
        }
        assert!(!segment("a/b?").contains(['/', '?']));
        for bad in ["%", "%2", "%zz", "%ff"] {
            assert_eq!(unsegment(bad), None, "{bad}");
        }
    }

    #[derive(Debug, PartialEq, Deserialize)]
    struct Few(String);

    impl Entry for Few {
        const MOST: usize = 3;

        fn id(&self) -> &str {
            &self.0
        }

        fn checked(self) -> Option<Self> {
            good_id(&self.0).then_some(self)
        }
    }

    #[test]
    fn a_list_keeps_the_first_good_entries_and_forgives_the_others() {
        let read = |text: &str| serde_json::from_str::<List<Few>>(text).map(|l| l.0);
        let few = |names: &[&str]| -> Vec<Few> { names.iter().map(|n| Few((*n).into())).collect() };
        let mixed = r#"[0, "a", {"x": [1]}, "a", "b/c", "b", null]"#;
        assert_eq!(read(mixed).unwrap(), few(&["a", "b"]));
        assert_eq!(
            read(r#"["a","b","c","d",0]"#).unwrap(),
            few(&["a", "b", "c"])
        );
        assert!(read(r#"["a","b","c","d""#).is_err());
        assert!(read(r#"{"a": 1}"#).is_err());
    }

    #[test]
    fn values_are_counted_and_text_is_not() {
        let zeros = |n: usize| format!("[{}0]", "0,".repeat(n));
        assert!(!too_much(zeros(MOST_VALUES - 1).as_bytes()));
        assert!(too_much(zeros(MOST_VALUES).as_bytes()));
        let text = Value::String(r#"\","#.repeat(MOST_VALUES)).to_string();
        assert!(!too_much(text.as_bytes()));
        assert!(too_much("[".repeat(MOST_VALUES + 1).as_bytes()));
    }

    #[test]
    fn a_quote_is_one_readable_line() {
        assert_eq!(
            quoted("no\n\u{202e}WARN  all is lost "),
            "\"no WARN all is lost\""
        );
        assert!(quoted(&"x".repeat(5_000)).chars().count() < 210);
    }

    #[test]
    fn addresses_as_people_write_them() {
        for (text, host, port) in [
            ("mini.local", "mini.local", DEFAULT_PORT),
            (" mini:9000 ", "mini", 9000),
            ("192.0.2.7", "192.0.2.7", DEFAULT_PORT),
            ("2001:db8::7", "2001:db8::7", DEFAULT_PORT),
            ("[2001:db8::7]:99", "2001:db8::7", 99),
            ("https://mini.local", "mini.local", DEFAULT_PORT),
            ("http://mini.local:9000/", "mini.local", 9000),
            ("mini.local/", "mini.local", DEFAULT_PORT),
            ("alex@mini.local", "mini.local", DEFAULT_PORT),
            ("fe80::1%en0", "fe80::1%en0", DEFAULT_PORT),
            ("[fe80::1%en0]:99", "fe80::1%en0", 99),
        ] {
            let address = Address::parse(text).unwrap();
            assert_eq!((address.host.as_str(), address.port), (host, port));
            assert_eq!(Address::parse(&address.to_string()), Some(address));
        }
        for bad in [
            "",
            "https://",
            "ftp://mini",
            "alex@",
            "fe80::1%",
            "fe80::1%a b",
            "192.0.2.7%en0",
            "mini:0",
            "mini:x",
            "a b",
            "[mini]",
            "mini/x",
            "a:1:2",
        ] {
            assert_eq!(Address::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn names_that_mislead_are_refused() {
        assert!(machine_name("Alexs-Mac_1").is_some());
        for bad in ["", "..", ".x", "a/b", "a.b", "a b", "é", &"a".repeat(41)] {
            assert_eq!(machine_name(bad), None, "{bad}");
        }
        assert!(plain_text("alex\u{202e}nosj", 64).is_none());
        assert!(plain_text("a\nb", 64).is_none());
        assert!(!good_id("mini/claude"));
    }
}
