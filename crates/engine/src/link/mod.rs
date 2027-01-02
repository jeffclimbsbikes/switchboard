//! One switchboard controlling another: pairing, the connection, and the fleet that joins them.
//! The protocol is `docs/link.md`.

mod address;
mod client;
mod events;
mod fleet;
mod keys;
mod linked;
mod names;
mod pace;
mod pair;
mod remote;
mod roster;
mod server;
mod slots;
mod store;
mod tls;
mod wire;
mod within;

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;

pub use fleet::Fleet;
pub use linked::{LinkOptions, Linked, Times};
pub use remote::LOOPED;
pub use store::migrate;

use crate::api::{Attention, Result};

/// A session on a machine below needs someone, is done or has failed; or, with the session `link`, someone new
/// is above this machine.
#[derive(Debug, Clone, PartialEq)]
pub struct Notice {
    /// As it is called here.
    pub session: String,
    pub attention: Attention,
}

/// Tells a person. Sessions of this machine are not passed to it: their own manager does that.
pub type Notify = Arc<dyn Fn(Notice) + Send + Sync>;

/// A session name that is not in the set.
pub type PickName = Arc<dyn Fn(&HashSet<String>) -> String + Send + Sync>;

/// A machine this switchboard controls, directly or through others.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Machine {
    /// As it is called here: `mini`, or `mini/studio` for one below `mini`.
    pub name: String,
    /// Only of a machine controlled directly.
    pub address: Option<String>,
    pub reachable: bool,
    /// Why not, in a few words; only when not reachable.
    pub reason: Option<String>,
    pub version: Option<String>,
    /// Its own agents as they are called here, such as `mini/claude`.
    pub agents: Vec<String>,
    /// The machines it controls.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub below: Vec<Machine>,
}

/// A switchboard above this one or above one that asks to control this one.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Above {
    pub name: String,
    pub owner: Option<String>,
    /// The account it runs in there.
    pub account: String,
}

/// Which machine to control from here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Add {
    pub address: String,
    /// What that machine shows. One that is known by its key and still lets this switchboard in needs none.
    #[serde(default)]
    pub code: Option<String>,
    /// Take the place of a machine with the same name that does not answer.
    #[serde(default)]
    pub replace: bool,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Added {
    /// Only without a code: this machine has to show one first.
    CodeNeeded,
    /// The code was right and someone has to allow it on that machine. Ask again with `added`.
    WaitingForApproval {
        id: String,
        name: String,
        /// Why it cannot be told at the moment whether someone did.
        reason: Option<String>,
    },
    Connected {
        machine: Machine,
        /// It was here already and has this address from now on.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        known: bool,
    },
    Refused {
        reason: String,
    },
}

/// The code this machine shows so that another switchboard can ask to control it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Invitation {
    pub address: String,
    /// Other addresses that lead to this machine, for when the first does not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<String>,
    /// `XXXX-XXXX-XXXX`.
    pub code: String,
    pub expires_at: String,
}

/// Someone who knew the code and is waiting for a yes here.
#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlRequest {
    pub id: String,
    /// The main switchboard's name.
    pub name: String,
    pub owner: Option<String>,
    /// The account it runs in there.
    pub account: String,
    pub from: String,
    /// Who controls the one asking, as it says itself, nearest first. They control this machine with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub above: Vec<Above>,
    /// A link up there is down, so there may be more.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

/// Another machine under the same main switchboard: all that this one learns about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sibling {
    pub name: String,
    pub online: bool,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Upstream {
    pub name: String,
    pub owner: Option<String>,
    pub account: String,
    pub since: String,
    pub connected: bool,
    /// Why nothing is passed on although it is connected: the two control each other, through others perhaps. Or
    /// that it was allowed and has not connected since.
    pub reason: Option<String>,
    /// The other machines it controls. Absent while that is not known: it is not connected or has not said.
    pub others: Option<Vec<Sibling>>,
    /// Who controls it, nearest first; empty when nobody does. Absent while that is not known: it is not
    /// connected, has not said, or a link further up is down.
    pub above: Option<Vec<Above>>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UpstreamState {
    /// Why no main switchboard can reach this machine, and what to do about it.
    pub problem: Option<String>,
    /// Who controls this machine, if anyone.
    pub upstream: Option<Upstream>,
    pub invitation: Option<Invitation>,
    pub request: Option<ControlRequest>,
}

/// Both ends of linking, as the control socket, the command line, the Mac app and the web dashboard use it.
#[async_trait]
pub trait Links: Send + Sync {
    fn machines(&self) -> Vec<Machine>;
    async fn add(&self, asked: Add) -> Result<Added>;
    /// How an `add` that waits for approval is going; answers after a change or about 20 s.
    async fn added(&self, id: &str) -> Result<Added>;
    async fn remove(&self, machine: &str) -> Result<()>;

    fn upstream(&self) -> UpstreamState;
    /// Starts listening and makes a new code; an older one stops working.
    async fn invite(&self) -> Result<Invitation>;
    async fn uninvite(&self) -> Result<()>;
    async fn answer(&self, request_id: &str, allow: bool) -> Result<UpstreamState>;
    /// Stop being controlled.
    async fn leave(&self) -> Result<()>;
}
