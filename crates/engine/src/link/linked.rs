//! Both ends of linking for this engine: the machines it controls and the switchboard that controls it.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use serde::de::IgnoredAny;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout, timeout_at};
use tokio_util::sync::CancellationToken;

use super::client::{Call, CallError, Client, ClientTimes, Trouble};
use super::fleet::{Fleet, FleetOptions};
use super::keys::{KeyHash, Keys, private_dir};
use super::pair::{Code, PairTimes, Transcript, decode, encode, random, same};
use super::remote::{Remote, RemoteTimes};
use super::server::{KeyHold, Limits, Server, ServerOptions};
use super::store::{self, Peer, Role};
use super::tls::Expect;
use super::wire::{
    Address, Decision, Introduction, NOT_OPEN, PAIR_LIMIT, PairAnswer, PairProof, PairState,
    SLOW_DOWN, WRONG_CODE, Who, good_id, machine_name, quoted, segment,
};
use super::{Add, Added, Invitation, Links, Machine, Notify, PickName, UpstreamState};
use crate::api::{Accounts, Core, Error, ErrorCode, Program, Result};
use crate::config::LinkConfig;
use crate::db::Db;

/// How long things take and how much is allowed; the defaults are those of `docs/link.md`.
#[derive(Clone, Default)]
pub struct Times {
    pub(super) limits: Limits,
    pub(super) pairing: PairTimes,
    pub(super) client: ClientTimes,
    pub(super) remote: RemoteTimes,
}

pub struct LinkOptions {
    pub config: LinkConfig,
    /// The email of the person this switchboard belongs to.
    pub owner: Option<String>,
    /// The operating system account it runs as.
    pub account: String,
    pub state_dir: PathBuf,
    pub db: Db,
    /// This machine only: what the fleet wraps, and with the machines below what a main switchboard gets.
    pub core: Arc<dyn Core>,
    pub accounts: Arc<dyn Accounts>,
    pub max_wait: Duration,
    pub pick_name: PickName,
    /// Told about sessions on machines below this one.
    pub notify: Notify,
    /// Where this machine's archive is, if it has one: names in there stay its own.
    pub archive: Option<PathBuf>,
    /// The programs of the config.
    pub programs: Vec<Program>,
    pub times: Times,
}

const PROOF_TRIES: u32 = 4;

struct Adding {
    id: String,
    name: String,
    key: KeyHash,
    /// The machines here that it takes the place of, once someone there has said yes.
    instead_of: Vec<KeyHash>,
    /// Why the machine cannot be asked at the moment.
    trouble: Mutex<Option<String>>,
    /// This switchboard's own key when it asked, which is the one the machine will know.
    mine: KeyHash,
    outcome: watch::Sender<Option<Added>>,
    until: Instant,
    /// Replaced by a newer attempt with the same machine.
    replaced: CancellationToken,
}

pub struct Linked {
    this: Weak<Self>,
    fleet: Arc<Fleet>,
    server: Arc<Server>,
    keys: Arc<Keys>,
    db: Db,
    me: Who,
    cache: PathBuf,
    times: Times,
    adding: Mutex<Vec<Arc<Adding>>>,
    cancel: CancellationToken,
}

fn bad(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::BadInput, message)
}

fn failed(error: impl std::fmt::Display) -> Error {
    tracing::error!("link: {error}");
    bad(format!("That did not work: {error}"))
}

/// What goes before pairing anew with a machine that gave up, or never heard of, a request.
fn start_again(address: &Address) -> String {
    format!(
        "Run `switchboard control open` on that machine for a new code, and `switchboard add {address}` here again."
    )
}

fn same_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

impl Linked {
    /// Nothing is connected before `dial` and `listen`; until then machines show what they last said.
    pub fn new(o: LinkOptions) -> anyhow::Result<Arc<Self>> {
        store::migrate(&o.db.lock())?;
        let dir = o.state_dir.join("link");
        let paired = {
            let db = o.db.clone();
            let any = move |role| store::list(&db, role).map_or(true, |peers| !peers.is_empty());
            move || any(Role::Machine) || any(Role::Upstream)
        };
        let keys = Arc::new(Keys::new(dir.clone(), paired));
        let me = Who {
            name: o.config.name.clone(),
            owner: o.owner,
            account: o.account,
        };
        let fleet = Fleet::new(FleetOptions {
            local: o.core.clone(),
            accounts: o.accounts.clone(),
            max_wait: o.max_wait,
            pick_name: o.pick_name,
            notify: o.notify.clone(),
            archive: o.archive,
            programs: o.programs,
            me: me.clone(),
            keys: keys.clone(),
        });
        let server = Server::new(ServerOptions {
            config: o.config,
            keys: keys.clone(),
            db: o.db.clone(),
            fleet: fleet.offered(),
            notify: o.notify,
            limits: o.times.limits.clone(),
            times: o.times.pairing,
        })?;
        let linked = Arc::new_cyclic(|this| Self {
            this: this.clone(),
            fleet,
            server,
            keys,
            db: o.db,
            me,
            cache: dir.join("cache"),
            times: o.times,
            adding: Mutex::default(),
            cancel: CancellationToken::new(),
        });
        for peer in store::list(&linked.db, Role::Machine)? {
            if let Err(e) = linked.control(&peer) {
                tracing::warn!("{} cannot be connected: {e:#}", peer.name);
            }
        }
        // Everything else works without the link.
        if let Some(e) = linked.keys.trouble() {
            tracing::error!("nothing can be connected to other machines: {e}");
        }
        Ok(linked)
    }

    /// Connects to the machines below, in the background. Needs a running tokio runtime, as `listen` does.
    pub fn dial(&self) {
        self.server.keep();
        self.fleet.open();
        for remote in self.fleet.remotes().iter() {
            if !self.is_confirmed(remote.key) {
                self.watch_over(remote.clone());
            }
        }
    }

    /// Returns once every machine below has answered or failed to, so that the first to ask after a
    /// start does not hear that a machine which is there is not.
    pub async fn settled(&self) {
        self.fleet.settled(self.times.remote.probe).await;
    }

    /// Waits for the main switchboard, if there is one, also in the background. Only after `dial`.
    pub fn listen(&self) {
        self.server.open();
    }

    /// This machine and those below it as one; what every front end should talk to.
    pub fn fleet(&self) -> Arc<Fleet> {
        self.fleet.clone()
    }

    /// Hangs up on everyone. Sessions here and there go on.
    pub async fn shutdown(&self) {
        self.cancel.cancel();
        tokio::join!(self.server.shutdown(), self.fleet.shutdown());
    }

    fn client(&self, address: Address, expect: Expect) -> anyhow::Result<Client> {
        let client = Client::new(
            address,
            self.keys.clone(),
            expect,
            self.times.client.clone(),
        );
        client.config()?;
        Ok(client)
    }

    fn control(&self, peer: &Peer) -> anyhow::Result<Arc<Remote>> {
        let address = Address::parse(&peer.address)
            .ok_or_else(|| anyhow::anyhow!("{} has no usable address", peer.name))?;
        let cache = match private_dir(&self.cache) {
            Ok(()) => Some(self.cache.join(format!("{}.json", peer.name))),
            Err(e) => {
                tracing::warn!("what {} last said is not kept: {e:#}", peer.name);
                None
            }
        };
        let client = Client::new(
            address,
            self.keys.clone(),
            Expect::Only(peer.key),
            self.times.client.clone(),
        );
        // It keeps the key it is known by; without one it says why it does not connect.
        let _ = client.config();
        Ok(self.fleet.add(Remote::new(
            peer.name.clone(),
            peer.key,
            client,
            cache,
            self.times.remote.clone(),
            self.fleet.outlet(),
        )))
    }

    fn is_confirmed(&self, key: KeyHash) -> bool {
        let peers = store::list(&self.db, Role::Machine).unwrap_or_default();
        peers.iter().all(|p| p.key != key || p.confirmed)
    }

    /// Until the first connection, the machine may have given up on this switchboard: it undoes a yes that
    /// nothing came of. Then it is taken off the list here too, as if it had never been allowed.
    fn watch_over(&self, remote: Arc<Remote>) {
        let Some(this) = self.this.upgrade() else {
            return;
        };
        tokio::spawn(async move {
            let answered = tokio::select! {
                () = this.cancel.cancelled() => return,
                () = remote.cancel.cancelled() => return,
                answered = remote.first_word() => answered,
            };
            let noted = match answered {
                true => store::confirm(&this.db, Role::Machine, remote.key),
                false => {
                    tracing::warn!(
                        "{} undid its yes before anything was connected",
                        remote.name
                    );
                    let removed = store::remove(&this.db, Role::Machine, remote.key);
                    this.fleet.remove(&remote).await;
                    this.server.machine_removed();
                    removed
                }
            };
            if let Err(e) = noted {
                tracing::warn!("cannot note how adding {} ended: {e}", remote.name);
            }
        });
    }

    /// Connects to a machine that is here already at the address it has now. `None` when it no longer lets this
    /// switchboard in, which then needs a code like any other.
    async fn known(&self, remote: &Arc<Remote>, address: &Address) -> Result<Option<Added>> {
        let client = self
            .client(address.clone(), Expect::Only(remote.key))
            .map_err(failed)?;
        let hello = Call::get("hello").up_to(PAIR_LIMIT);
        match client.call::<IgnoredAny>(hello).await {
            Ok(_) => {}
            Err(CallError::Trouble(Trouble::NotPaired)) => return Ok(None),
            Err(e) => return Err(explain(address, e)),
        }
        if remote.client.address() != *address {
            store::moved(&self.db, remote.key, &address.to_string()).map_err(failed)?;
            let most = self.times.client.connect;
            remote.move_to(address.clone(), most).await;
        } else {
            // It may be pausing between two attempts, and is there again.
            remote.answers().await;
        }
        Ok(Some(Added::Connected {
            machine: self.fleet.machine(remote),
            known: true,
        }))
    }

    /// The machines here that a new one called `name` would take the place of. One that answers never is; one
    /// that does not only if the person said so, unless nothing ever came of adding it.
    async fn in_the_way(
        &self,
        name: &str,
        key: KeyHash,
        address: &Address,
        replace: bool,
    ) -> Result<Vec<KeyHash>> {
        let mut found = Vec::new();
        for remote in self.fleet.remotes().iter() {
            if remote.key == key {
                found.push(key);
                continue;
            }
            if !same_name(&remote.name, name) {
                continue;
            }
            let rename = "give one of them another name (name under [link] in its config)";
            if remote.answers().await {
                return Err(bad(format!(
                    "There already is a machine called {name}, and it answers. If this is another one, {rename}. If you no longer need the old one, run `switchboard machines remove {}` here. The code is still good.",
                    remote.name
                )));
            }
            if !replace && self.is_confirmed(remote.key) {
                return Err(Error::new(
                    ErrorCode::NameTaken,
                    format!(
                        "There already is a machine called {name}, which does not answer. If this is the same one, set up again, run `switchboard add {address} --replace` here. If not, {rename}. The code is still good."
                    ),
                ));
            }
            found.push(remote.key);
        }
        Ok(found)
    }

    fn adding(&self) -> MutexGuard<'_, Vec<Arc<Adding>>> {
        let mut adding = self.adding.lock().unwrap_or_else(PoisonError::into_inner);
        adding.retain(|a| a.until > Instant::now());
        adding
    }

    /// Keeps the name for a machine while someone there makes up their mind.
    fn reserve(
        &self,
        answer: &PairAnswer,
        name: String,
        key: KeyHash,
        mine: KeyHash,
        instead_of: Vec<KeyHash>,
    ) -> Result<Arc<Adding>> {
        let mut adding = self.adding();
        adding.retain(|a| {
            let old = a.key == key;
            if old {
                a.replaced.cancel();
            }
            !old
        });
        let taken = adding
            .iter()
            .any(|a| a.outcome.borrow().is_none() && same_name(&a.name, &name));
        if taken {
            return Err(bad(format!(
                "Another machine called {name} is waiting for a yes just now. Answer there first, or give one of them another name (name under [link] in its config). The code is still good."
            )));
        }
        let started = Arc::new(Adding {
            id: answer.id.clone(),
            name,
            key,
            instead_of,
            trouble: Mutex::default(),
            mine,
            outcome: watch::Sender::new(None),
            until: Instant::now() + self.times.pairing.answer * 2,
            replaced: CancellationToken::new(),
        });
        adding.push(started.clone());
        Ok(started)
    }

    /// Waits for the answer on the other machine and takes it from there, whether or not anyone still asks.
    async fn follow(self: Arc<Self>, adding: Arc<Adding>, client: Client, _hold: KeyHold) {
        let answer = tokio::select! {
            () = self.cancel.cancelled() => return,
            () = adding.replaced.cancelled() => return,
            // Its machine should have said no by then; one that does not is not waited for.
            answer = timeout_at(adding.until, self.decision(&adding, &client)) => answer,
        };
        let outcome = match answer {
            Ok(Ok(())) => self.allowed(&adding, &client).await,
            Ok(Err(reason)) => Added::Refused { reason },
            Err(_) => Added::Refused {
                reason: match adding.trouble() {
                    Some(_) => format!(
                        "{} stopped answering before anyone allowed it. {}",
                        adding.name,
                        start_again(&client.address())
                    ),
                    None => format!("Nobody allowed it on {} in time.", adding.name),
                },
            },
        };
        adding.outcome.send_replace(Some(outcome));
    }

    /// Returns with a yes, or with why there is none.
    async fn decision(&self, adding: &Adding, client: &Client) -> Result<(), String> {
        let path = format!("pair/{}", segment(&adding.id));
        let patience = self.times.limits.poll + self.times.client.call;
        loop {
            let call = Call::get(&path).within(patience).up_to(PAIR_LIMIT);
            let said = client.call::<PairState>(call).await;
            let trouble = said.as_ref().err().and_then(CallError::passing);
            adding.set_trouble(trouble.map(|t| format!("it does not answer at the moment: {t}")));
            match said {
                Ok(PairState { state }) => match state {
                    Decision::Waiting => {}
                    Decision::Allowed => return Ok(()),
                    Decision::Refused => {
                        return Err(format!(
                            "Nobody allowed it on {} in time, or someone said no.",
                            adding.name
                        ));
                    }
                },
                Err(e) if e.passing().is_some() => {}
                Err(_) => {
                    return Err(format!(
                        "{} no longer knows about this request: it was started again, or a newer code was made. {}",
                        adding.name,
                        start_again(&client.address())
                    ));
                }
            }
            sleep(self.times.remote.pause_min).await;
        }
    }

    async fn allowed(&self, adding: &Adding, client: &Client) -> Added {
        let remotes = self.fleet.remotes();
        let old = remotes
            .iter()
            .filter(|r| adding.instead_of.contains(&r.key));
        let old: Vec<Arc<Remote>> = old.cloned().collect();
        for remote in old.iter().filter(|r| r.key != adding.key) {
            if remote.answers().await {
                let _ = client.call::<IgnoredAny>(Call::delete("me")).await;
                return Added::Refused {
                    reason: format!(
                        "The machine called {} that was here answers again, so it stays and nothing was replaced.",
                        remote.name
                    ),
                };
            }
        }
        let peer = Peer {
            name: adding.name.clone(),
            address: client.address().to_string(),
            key: adding.key,
            owner: None,
            account: None,
            added_at: crate::time::now(),
            confirmed: false,
        };
        let stored = self
            .keys
            .while_it_is(adding.mine, || {
                store::replace(&self.db, Role::Machine, &adding.instead_of, &peer)
                    .map_err(anyhow::Error::from)
            })
            .unwrap_or_else(|| Err(anyhow::anyhow!("this switchboard has a new key since then")));
        if stored.is_ok() {
            for remote in &old {
                self.fleet.remove(remote).await;
                if remote.key != adding.key {
                    tokio::spawn(goodbye(remote.clone()));
                }
            }
        }
        match stored.and_then(|()| self.control(&peer)) {
            Ok(remote) => {
                self.watch_over(remote.clone());
                remote.settled(self.times.client.connect).await;
                Added::Connected {
                    machine: self.fleet.machine(&remote),
                    known: false,
                }
            }
            Err(e) => {
                let _ = client.call::<serde_json::Value>(Call::delete("me")).await;
                Added::Refused {
                    reason: failed(e).message,
                }
            }
        }
    }
}

impl Adding {
    fn trouble(&self) -> Option<String> {
        let trouble = self.trouble.lock();
        trouble.unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn set_trouble(&self, now: Option<String>) {
        *self.trouble.lock().unwrap_or_else(PoisonError::into_inner) = now;
    }

    fn waiting(&self) -> Added {
        Added::WaitingForApproval {
            id: self.id.clone(),
            name: self.name.clone(),
            reason: self.trouble(),
        }
    }
}

/// A machine keeps its own list of who controls it, and can only be told when it is there.
async fn goodbye(remote: Arc<Remote>) {
    let call = Call::delete("me");
    if remote.client.call::<IgnoredAny>(call).await.is_err() {
        tracing::warn!(
            "{} could not be told that it is no longer controlled from here; if it is still in use, run `switchboard control leave` there",
            remote.name
        );
    }
}

/// What a person is told when pairing stops before the other end has proved the code. It could be anyone until
/// then, so not a word of theirs is passed on.
fn explain(address: &Address, e: CallError) -> Error {
    let code = match e {
        CallError::Trouble(Trouble::Down(why)) => {
            return Error::new(
                ErrorCode::Unreachable,
                format!(
                    "Nothing answers at {address} ({why}). Is the code still shown there, and can this machine reach it?"
                ),
            );
        }
        CallError::Trouble(Trouble::WrongKey) => return in_between(address),
        CallError::Trouble(Trouble::Slow) => {
            let message = format!("{address}: {}.", Trouble::Slow);
            return Error::new(ErrorCode::Unreachable, message);
        }
        CallError::Trouble(Trouble::Lost) => {
            return Error::new(
                ErrorCode::Unreachable,
                format!(
                    "The connection to {address} broke off. Run `switchboard add {address}` again; the code is still good."
                ),
            );
        }
        CallError::Trouble(_) | CallError::Account(_) => String::new(),
        CallError::Refused { code, .. } => code,
    };
    match code.as_str() {
        WRONG_CODE => Error::new(
            ErrorCode::BadAnswer,
            "That code is not right. If you are sure it is, something between the two machines is changing the connection.",
        ),
        NOT_OPEN => Error::new(
            ErrorCode::BadAnswer,
            format!(
                "{address} has no code open: it is used, too old, or had far too many wrong tries. Run `switchboard control open` on that machine for a new one; if another switchboard controls it, run `switchboard control leave` there first."
            ),
        ),
        SLOW_DOWN => Error::new(
            ErrorCode::Busy,
            format!(
                "Someone is trying many codes at {address}, so it takes no more for a moment. Try again in ten seconds; the code is still good."
            ),
        ),
        _ => Error::new(
            ErrorCode::Unreachable,
            format!(
                "Something answers at {address}, but not as a switchboard with an open code does. Compare the address with what `switchboard control open` shows on that machine."
            ),
        ),
    }
}

fn in_between(address: &Address) -> Error {
    Error::new(
        ErrorCode::Forbidden,
        format!(
            "Whoever answers at {address} does not know the code: something sits between the two machines. Nothing was connected."
        ),
    )
}

#[async_trait]
impl Links for Linked {
    fn machines(&self) -> Vec<Machine> {
        self.fleet.machines()
    }

    async fn add(&self, asked: Add) -> Result<Added> {
        let address = Address::parse(&asked.address).ok_or_else(|| {
            bad("That is not an address. It looks like mini.local, or mini.local:9000 when it shows a port.")
        })?;
        let code = asked.code.as_deref().map(|code| {
            Code::parse(code).ok_or_else(|| {
                bad("That is not a code. It has 12 letters and digits, like XXXX-XXXX-XXXX.")
            })
        });
        let code = code.transpose()?;
        let me = self.me.clone().checked().ok_or_else(|| {
            bad("This switchboard needs a name with only letters, digits, - and _: set name under [link] in the config.")
        })?;
        let hold = self.server.hold_key();
        let mine = self.keys.get().map_err(failed)?.hash();
        let anyone = self
            .client(address.clone(), Expect::Anyone)
            .map_err(failed)?;

        // The proof says which key is expected at the other end, so that key has to be seen first.
        let machine = anyone
            .key()
            .await
            .map_err(|t| explain(&address, t.into()))?;
        if machine == mine {
            return Err(bad(format!("{address} is this switchboard itself.")));
        }
        let (above, partial) = self.server.above();
        if above.iter().any(|l| l.key() == Some(machine)) {
            return Err(bad(format!(
                "{address} is above this switchboard: it already controls this one, directly or through others. Controlling it would make a loop. Run `switchboard control leave` here first if it should be the other way round."
            )));
        }
        let remotes = self.fleet.remotes();
        if let Some(known) = remotes.iter().find(|r| r.key == machine)
            && let Some(added) = self.known(known, &address).await?
        {
            return Ok(added);
        }
        let Some(code) = code else {
            return Ok(Added::CodeNeeded);
        };
        let client = self
            .client(address.clone(), Expect::Only(machine))
            .map_err(failed)?;
        let transcript = Transcript {
            main: mine,
            machine,
            nonce: random().map_err(failed)?,
        };
        let proof = PairProof {
            nonce: encode(&transcript.nonce),
            proof: encode(&transcript.main_proof(&code)),
        };
        let explain = |e| explain(&address, e);
        // Until the machine hears who this is, the same proof can be given again.
        let mut tries = 1..PROOF_TRIES;
        let answer: PairAnswer = loop {
            let call = Call::post("pair", &proof).map_err(explain)?;
            match client.call(call.up_to(PAIR_LIMIT)).await {
                Err(CallError::Trouble(Trouble::Lost)) if tries.next().is_some() => {
                    sleep(self.times.remote.pause_min).await;
                }
                answer => break answer.map_err(explain)?,
            }
        };
        let expected = transcript.machine_proof(&code, &answer.name);
        if !decode(&answer.proof).is_some_and(|proof| same(&proof, &expected)) {
            return Err(in_between(&address));
        }
        let name = machine_name(&answer.name)
            .filter(|_| good_id(&answer.id))
            .ok_or_else(|| bad("That machine has a name that cannot be used here."))?;

        let path = format!("pair/{}", segment(&answer.id));
        let free = self.in_the_way(&name, machine, &address, asked.replace);
        let reserved = free
            .await
            .and_then(|old| self.reserve(&answer, name.clone(), machine, mine, old));
        let adding = match reserved {
            Ok(adding) => adding,
            Err(e) => {
                // Nobody there was asked yet, so the code is free for another try.
                let _ = client.call::<IgnoredAny>(Call::delete(&path)).await;
                return Err(e);
            }
        };
        let introduction = Introduction {
            who: me,
            above,
            partial,
        };
        let until = Instant::now() + self.times.pairing.introduce / 2;
        let introduced = loop {
            let said = match Call::post(&path, &introduction) {
                Ok(call) => client.call::<PairState>(call.up_to(PAIR_LIMIT)).await,
                Err(e) => Err(e),
            };
            match said {
                Err(e) if e.passing().is_some() && Instant::now() < until => {
                    sleep(self.times.remote.pause_min).await;
                }
                said => break said,
            }
        };
        if let Err(e) = introduced {
            self.adding().retain(|a| a.id != adding.id);
            return Err(match e {
                CallError::Refused { error, .. } => bad(format!(
                    "{name} did not take the request: {}",
                    quoted(&error.message)
                )),
                e => Error::new(
                    ErrorCode::Unreachable,
                    match e.passing() {
                        Some(t) => format!(
                            "{name} stopped answering before anyone there was asked ({t}). {}",
                            start_again(&address)
                        ),
                        None => format!(
                            "{name} no longer knows about this request. {}",
                            start_again(&address)
                        ),
                    },
                ),
            });
        }
        let waiting = adding.waiting();
        if let Some(this) = self.this.upgrade() {
            tokio::spawn(this.follow(adding, client, hold));
        }
        Ok(waiting)
    }

    async fn added(&self, id: &str) -> Result<Added> {
        let adding = self.adding().iter().find(|a| a.id == id).cloned();
        let adding = adding.ok_or_else(|| {
            Error::new(
                ErrorCode::NotFound,
                "That request is over. Run `switchboard control open` on that machine for a new code and add it again.",
            )
        })?;
        let mut outcome = adding.outcome.subscribe();
        let _ = timeout(self.times.limits.poll, outcome.wait_for(Option::is_some)).await;
        let known = outcome.borrow().clone();
        Ok(match known {
            None => adding.waiting(),
            // How it is now, not how it was.
            Some(Added::Connected { machine, known }) => Added::Connected {
                machine: self
                    .fleet
                    .remote(&machine.name)
                    .map_or(machine, |r| self.fleet.machine(&r)),
                known,
            },
            Some(refused) => refused,
        })
    }

    async fn remove(&self, machine: &str) -> Result<()> {
        let remote = self.fleet.remote(machine).ok_or_else(|| {
            Error::new(
                ErrorCode::NotFound,
                format!("There is no machine called {machine}."),
            )
        })?;
        let answers = remote.view().up;
        let stored = store::remove(&self.db, Role::Machine, remote.key);
        self.fleet.remove(&remote).await;
        // Before this answers, so that what comes next has the new key. The goodbye still goes out with the old one.
        self.server.machine_removed();
        match answers {
            true => goodbye(remote).await,
            false => drop(tokio::spawn(goodbye(remote))),
        }
        stored.map_err(failed)
    }

    fn upstream(&self) -> UpstreamState {
        self.server.view()
    }

    async fn invite(&self) -> Result<Invitation> {
        self.server.invite().await
    }

    async fn uninvite(&self) -> Result<()> {
        self.server.uninvite().await
    }

    async fn answer(&self, request_id: &str, allow: bool) -> Result<UpstreamState> {
        self.server.answer(request_id, allow).await
    }

    async fn leave(&self) -> Result<()> {
        self.server.leave(None).await
    }
}
