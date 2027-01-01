//! Both ends of linking for this engine: the machines it controls and the switchboard that controls it.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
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
use super::{Added, Invitation, Links, Machine, Notify, PickName, UpstreamState};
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

struct Adding {
    id: String,
    name: String,
    key: KeyHash,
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

fn same_name(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

impl Linked {
    /// Nothing is connected before `dial` and `listen`; until then machines show what they last said.
    pub fn new(o: LinkOptions) -> anyhow::Result<Arc<Self>> {
        store::migrate(&o.db.lock())?;
        let dir = o.state_dir.join("link");
        let keys = Arc::new(Keys::new(dir.clone()));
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
            linked.control(&peer)?;
        }
        Ok(linked)
    }

    /// Connects to the machines below, in the background. Needs a running tokio runtime, as `listen` does.
    pub fn dial(&self) {
        self.server.keep();
        self.fleet.open();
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
        let identity = self.keys.get()?;
        Ok(Client::new(
            address,
            &identity,
            expect,
            self.times.client.clone(),
        )?)
    }

    fn control(&self, peer: &Peer) -> anyhow::Result<Arc<Remote>> {
        let address = Address::parse(&peer.address)
            .ok_or_else(|| anyhow::anyhow!("{} has no usable address", peer.name))?;
        private_dir(&self.cache)?;
        Ok(self.fleet.add(Remote::new(
            peer.name.clone(),
            peer.key,
            self.client(address, Expect::Only(peer.key))?,
            self.cache.join(format!("{}.json", peer.name)),
            self.times.remote.clone(),
            self.fleet.outlet(),
        )))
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
    ) -> Result<Arc<Adding>> {
        let mut adding = self.adding();
        adding.retain(|a| {
            let old = a.key == key;
            if old {
                a.replaced.cancel();
            }
            !old
        });
        let taken = self.fleet.remote(&name).is_some()
            || adding
                .iter()
                .any(|a| a.outcome.borrow().is_none() && same_name(&a.name, &name));
        if taken {
            return Err(Error::new(
                ErrorCode::NameTaken,
                format!(
                    "There already is a machine called {name}. If this is the same one, remove it here first. If not, give one of them another name (name under [link] in its config). Then make a new code."
                ),
            ));
        }
        let started = Arc::new(Adding {
            id: answer.id.clone(),
            name,
            key,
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
                reason: format!("Nobody allowed it on {} in time.", adding.name),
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
            match client.call::<PairState>(call).await {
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
                Err(CallError::Trouble(Trouble::Down(_) | Trouble::Slow)) => {}
                Err(_) => {
                    return Err(format!(
                        "{} no longer knows about this request. Make a new code there and try again.",
                        adding.name
                    ));
                }
            }
            sleep(self.times.remote.pause_min).await;
        }
    }

    async fn allowed(&self, adding: &Adding, client: &Client) -> Added {
        let peer = Peer {
            name: adding.name.clone(),
            address: client.address.to_string(),
            key: adding.key,
            owner: None,
            account: None,
            added_at: crate::time::now(),
        };
        let stored = self
            .keys
            .while_it_is(adding.mine, || {
                store::add(&self.db, Role::Machine, &peer).map_err(anyhow::Error::from)
            })
            .unwrap_or_else(|| Err(anyhow::anyhow!("this switchboard has a new key since then")))
            .and_then(|()| self.control(&peer));
        match stored {
            Ok(remote) => {
                remote.settled(self.times.client.connect).await;
                Added::Connected {
                    machine: self.fleet.machine(&remote),
                }
            }
            Err(e) => {
                let _ = store::remove(&self.db, Role::Machine, peer.key);
                let _ = client.call::<serde_json::Value>(Call::delete("me")).await;
                Added::Refused {
                    reason: failed(e).message,
                }
            }
        }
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
                "{address} has no code open: it is used, too old, or had far too many wrong tries. Make a new one there."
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
                "Something answers at {address}, but not as a switchboard with an open code does."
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

    async fn add(&self, address: &str, code: &str) -> Result<Added> {
        let address = Address::parse(address).ok_or_else(|| {
            bad("That is not an address. It looks like mini.local, or mini.local:9000 when it shows a port.")
        })?;
        let code = Code::parse(code).ok_or_else(|| {
            bad("That is not a code. It has 12 letters and digits, like XXXX-XXXX-XXXX.")
        })?;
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
                "{address} is above this switchboard: it already controls this one, directly or through others. Controlling it would make a loop."
            )));
        }
        if let Some(known) = self.fleet.remotes().iter().find(|r| r.key == machine) {
            return Err(Error::new(
                ErrorCode::NameTaken,
                format!(
                    "That machine is already here, as {}. Remove it first to pair again.",
                    known.name
                ),
            ));
        }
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
        let call = Call::post("pair", &proof)
            .map_err(explain)?
            .up_to(PAIR_LIMIT);
        let answer: PairAnswer = client.call(call).await.map_err(explain)?;
        let expected = transcript.machine_proof(&code, &answer.name);
        if !decode(&answer.proof).is_some_and(|proof| same(&proof, &expected)) {
            return Err(in_between(&address));
        }
        let name = machine_name(&answer.name)
            .filter(|_| good_id(&answer.id))
            .ok_or_else(|| bad("That machine has a name that cannot be used here."))?;

        let adding = self.reserve(&answer, name.clone(), machine, mine)?;
        let path = format!("pair/{}", segment(&adding.id));
        let introduction = Introduction {
            who: me,
            above,
            partial,
        };
        let introduced = match Call::post(&path, &introduction) {
            Ok(call) => client.call::<PairState>(call.up_to(PAIR_LIMIT)).await,
            Err(e) => Err(e),
        };
        if let Err(e) = introduced {
            self.adding().retain(|a| a.id != adding.id);
            return Err(match e {
                CallError::Refused { error, .. } => bad(format!(
                    "{name} did not take the request: {}",
                    quoted(&error.message)
                )),
                e => explain(e),
            });
        }
        let id = adding.id.clone();
        if let Some(this) = self.this.upgrade() {
            tokio::spawn(this.follow(adding, client, hold));
        }
        Ok(Added::WaitingForApproval { id, name })
    }

    async fn added(&self, id: &str) -> Result<Added> {
        let adding = self.adding().iter().find(|a| a.id == id).cloned();
        let adding = adding.ok_or_else(|| {
            Error::new(
                ErrorCode::NotFound,
                "That request is over. Add the machine again.",
            )
        })?;
        let mut outcome = adding.outcome.subscribe();
        let _ = timeout(self.times.limits.poll, outcome.wait_for(Option::is_some)).await;
        let known = outcome.borrow().clone();
        Ok(match known {
            None => Added::WaitingForApproval {
                id: adding.id.clone(),
                name: adding.name.clone(),
            },
            // How it is now, not how it was.
            Some(Added::Connected { machine }) => Added::Connected {
                machine: self
                    .fleet
                    .remote(&machine.name)
                    .map_or(machine, |r| self.fleet.machine(&r)),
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
        let client = remote.client.clone();
        let name = remote.name.clone();
        // Before this answers, so that what comes next has the new key. The goodbye still goes out with the old one.
        self.server.machine_removed();
        // Its own list of who controls it is on the machine; it can only be told when it is there.
        let goodbye = async move {
            let call = Call::delete("me");
            if client.call::<serde_json::Value>(call).await.is_err() {
                tracing::warn!("{name} could not be told; remove this switchboard there as well");
            }
        };
        match answers {
            true => goodbye.await,
            false => drop(tokio::spawn(goodbye)),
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
