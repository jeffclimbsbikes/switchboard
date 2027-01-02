//! The machine's side: it waits for its main switchboard, and listens only while there is one or a code is open.
//! Anyone on the network can connect then, so all they get before a key is known is a short, small, single request.

use std::collections::{HashSet, VecDeque};
use std::convert::Infallible;
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use bytes::Bytes;
use http::{Method, Request, Response, StatusCode, header};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use jiff::Timestamp;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

use super::events::{Event, Events, KEPT};
use super::fleet::Fleet;
use super::keys::{KeyHash, Keys};
use super::pace::Pace;
use super::pair::{Deadline, Denied, PairTimes, Pairing};
use super::remote::{Chain, LOOPED};
use super::slots::{Room, Slots};
use super::store::{self, Peer, Role};
use super::wire::{
    ABOVE_LIMIT, ANSWER_LIMIT, AboveBody, BODY_LIMIT, CALLER_LIMIT, CodeBody, Decision, Entry,
    ErrorBody, FOR_HEADER, Hello, Introduction, Link, List, ModelBody, NOT_OPEN, NOT_PAIRED,
    PAIR_LIMIT, PREFIX, PROTOCOL, PairProof, PairState, RespondBody, SLOW_DOWN, SendBody, StopBody,
    UsageAnswer, WITHIN_HEADER, WRONG_CODE, Who, checked_chain, code_name, good_id, machine_name,
    plain_text, tag, unsegment,
};
use super::{
    Above, ControlRequest, Invitation, Notice, Notify, Sibling, Upstream, UpstreamState, address,
    store as db, tls, within,
};
use crate::api::{
    Account, AccountError, AccountErrorCode, Accounts, Attention, AttentionKind, Caller, Core,
    DetailOptions, Error, ErrorCode, Program, SendOptions, StartInput, WaitOptions,
};
use crate::config::LinkConfig;
use crate::db::Db;
use crate::net;
use crate::types::{AgentInfo, DashboardSession, HistoryQuery, WorkspaceInfo};

#[derive(Debug, Clone)]
pub struct Limits {
    pub handshake: Duration,
    pub headers: Duration,
    pub body: Duration,
    /// How long a connection of someone unknown may last, whatever it does.
    pub stranger: Duration,
    /// The same for the main one, except for its event stream.
    pub request: Duration,
    /// How long `pair/<id>` waits for a decision.
    pub poll: Duration,
    pub ping: Duration,
    /// Connections at once; the oldest unknown one makes room for a new one.
    pub room: Room,
    /// Before trying again to listen on a port that was taken.
    pub listen_again: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            handshake: Duration::from_secs(5),
            headers: Duration::from_secs(5),
            body: Duration::from_secs(60),
            stranger: Duration::from_secs(30),
            request: Duration::from_secs(15 * 60),
            poll: Duration::from_secs(20),
            ping: Duration::from_secs(15),
            room: Room {
                strangers: 64,
                per_address: 16,
                main: 64,
            },
            listen_again: Duration::from_secs(10),
        }
    }
}

const MAX_WAIT_MS: u64 = 5 * 60 * 1000;
const FAREWELL: Duration = Duration::from_secs(1);
/// Changes further down come in bursts; the one above is told to look once in this long.
const LOOK_EVERY: Duration = Duration::from_millis(200);
/// Announcements of someone new above, so that a main one cannot flood a phone.
const ANNOUNCED_AT_ONCE: u32 = 8;
const ANNOUNCE_EVERY: Duration = Duration::from_secs(60);
/// Ports after the usual one that are tried when other people here use it, before any free one.
const PORTS_TRIED: u16 = 20;
const UNCONFIRMED: &str =
    "it was allowed but has not connected since; if it does not within ten minutes, this is undone";

/// How long a main one may take from the yes to its first call.
fn patience(times: &PairTimes) -> Duration {
    times.answer * 2
}

pub struct ServerOptions {
    pub config: LinkConfig,
    pub keys: Arc<Keys>,
    pub db: Db,
    /// Everything this switchboard can use itself, as the one above is to see it.
    pub fleet: Arc<Fleet>,
    pub notify: Notify,
    pub limits: Limits,
    pub times: PairTimes,
}

struct State {
    upstream: Option<Peer>,
    /// The other machines of the main one, as it said on the connection that is open now.
    others: Option<Vec<Sibling>>,
    /// Who is above the main one, and whether there may be more, also as said on this connection.
    told: Option<(Vec<Link>, bool)>,
    announcements: Pace,
    /// A former main one may have a copy of the link key: make a new one as soon as nobody needs this one.
    key_due: bool,
    /// How many machines are being added, which will know this switchboard by its key.
    adding: usize,
    pairing: Pairing,
    slots: Slots,
    listening: Option<SocketAddr>,
    /// Why it does not listen although it should.
    problem: Option<String>,
    /// What leads to this machine, looked up when the code was made.
    hosts: Vec<String>,
    /// Until when a main one that was allowed and has not connected yet may still do so.
    unconfirmed: Option<Deadline>,
}

impl State {
    fn controls(&self, key: KeyHash) -> bool {
        self.upstream.as_ref().is_some_and(|u| u.key == key)
    }

    /// The main one as a link of a chain.
    fn upstream_link(&self) -> Option<Link> {
        let u = self.upstream.as_ref()?;
        let who = Who {
            name: u.name.clone(),
            owner: u.owner.clone(),
            account: u.account.clone().unwrap_or_default(),
        };
        Some(Link::new(&who, u.key))
    }

    fn connected(&self) -> bool {
        let upstream = self.upstream.as_ref();
        upstream.is_some_and(|u| self.slots.has_stream(u.key))
    }

    /// Who is above this machine, as far as links that are up say. One that is down proves nothing: the main one
    /// may have given this machine up meanwhile.
    fn live_chain(&self) -> Chain {
        let Some(main) = self.upstream_link() else {
            return Chain::default();
        };
        if !self.connected() {
            return Chain {
                links: Vec::new(),
                partial: true,
            };
        }
        let mut links = vec![main];
        let told = self.told.as_ref();
        links.extend(told.into_iter().flat_map(|(above, _)| above.clone()));
        Chain {
            links,
            partial: told.is_none_or(|(_, partial)| *partial),
        }
    }
}

struct Listener {
    /// What it shows, which changes when this switchboard makes a new one.
    key: KeyHash,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

pub struct Server {
    o: ServerOptions,
    state: Mutex<State>,
    /// Bumped when pairing or the upstream changes.
    changed: watch::Sender<u64>,
    events: Events,
    listener: tokio::sync::Mutex<Option<Listener>>,
    cancel: CancellationToken,
}

impl Server {
    pub fn new(o: ServerOptions) -> anyhow::Result<Arc<Self>> {
        let upstream = store::list(&o.db, Role::Upstream)?.into_iter().next();
        let home = upstream.as_ref().and_then(|u| u.address.parse().ok());
        let new = upstream.as_ref().filter(|u| !u.confirmed);
        let unconfirmed = new.map(|u| {
            let age = u.added_at.parse::<Timestamp>().ok();
            let age = age.and_then(|then| Timestamp::now().duration_since(then).try_into().ok());
            Deadline::after(patience(&o.times).saturating_sub(age.unwrap_or_default()))
        });
        let server = Arc::new(Self {
            state: Mutex::new(State {
                upstream,
                others: None,
                told: None,
                announcements: Pace::new(ANNOUNCED_AT_ONCE, ANNOUNCE_EVERY),
                // What was due when the engine last ended is not written down. A key nobody knows is no loss.
                key_due: true,
                adding: 0,
                pairing: Pairing::new(o.times),
                slots: Slots::new(o.limits.room, home),
                listening: None,
                problem: None,
                hosts: Vec::new(),
                unconfirmed,
            }),
            changed: watch::Sender::new(0),
            events: Events::new(KEPT),
            listener: tokio::sync::Mutex::new(None),
            cancel: CancellationToken::new(),
            o,
        });
        server.publish();
        Ok(server)
    }

    /// From now on it listens whenever this machine has a main switchboard or a code is open.
    pub fn open(self: &Arc<Self>) {
        tokio::spawn(self.clone().housekeeping());
    }

    /// Keeps what happens from now on for the main switchboard, also before it can connect.
    pub fn keep(self: &Arc<Self>) {
        tokio::spawn(self.clone().follow(self.o.fleet.changes()));
        let shape = self.o.fleet.outlet().shape.subscribe();
        tokio::spawn(self.clone().reshape(shape));
    }

    pub async fn shutdown(&self) {
        self.cancel.cancel();
        self.stop_listening(&mut *self.listener.lock().await).await;
        self.lock().slots.end_all();
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n += 1);
    }

    /// Lets the machines below know who is above them, and the fleet which links would close a ring.
    fn publish(&self) {
        let outlet = self.o.fleet.outlet();
        let changed = outlet.above.send_if_modified(|old| {
            // Looked up in here, or of two at once the older one could be the last to set it.
            let chain = self.lock().live_chain();
            let changed = *old != chain;
            *old = chain;
            changed
        });
        if changed {
            outlet.shape.send_modify(|n| *n += 1);
        }
    }

    /// Whether this machine is above itself: then it offers nothing to whoever controls it.
    fn ringed(&self) -> bool {
        let outlet = self.o.fleet.outlet();
        let chain = outlet.above.borrow().clone();
        !chain.links.is_empty() && self.o.keys.get().is_ok_and(|k| chain.has(k.hash()))
    }

    /// Who is above this machine, nearest first, as far as is known: the main one also while it is away.
    /// And whether there may be more above the last one.
    pub fn above(&self) -> (Vec<Link>, bool) {
        let state = self.lock();
        let main = state.upstream_link();
        let chain = state.live_chain();
        let further = chain.links.into_iter().skip(1);
        (main.into_iter().chain(further).collect(), chain.partial)
    }

    async fn reshape(self: Arc<Self>, mut shape: watch::Receiver<u64>) {
        loop {
            tokio::select! {
                () = self.cancel.cancelled() => return,
                changed = shape.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
            }
            self.events.changed();
            sleep(LOOK_EVERY).await;
        }
    }

    async fn follow(self: Arc<Self>, mut changes: broadcast::Receiver<crate::api::SessionChange>) {
        loop {
            let change = tokio::select! {
                () = self.cancel.cancelled() => return,
                change = changes.recv() => change,
            };
            match change {
                Ok(change) if !self.ringed() => self.events.push(change),
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => self.events.gap(),
                Err(RecvError::Closed) => return,
            }
        }
    }

    async fn housekeeping(self: Arc<Self>) {
        let mut changed = self.changed.subscribe();
        let mut complained = false;
        loop {
            self.give_up_unconfirmed().await;
            self.renew_if_due();
            let listening = self.settle().await;
            if let Err(e) = &listening
                && !complained
            {
                tracing::warn!("no main switchboard can reach this machine: {e}");
            }
            complained = listening.is_err();
            let mut next = {
                let state = self.lock();
                let unconfirmed = state.unconfirmed.as_ref().map(Deadline::left);
                state.pairing.next().into_iter().chain(unconfirmed).min()
            };
            if listening.is_err() {
                next = Some(next.map_or(self.o.limits.listen_again, |n| {
                    n.min(self.o.limits.listen_again)
                }));
            }
            tokio::select! {
                () = self.cancel.cancelled() => return,
                _ = changed.changed() => {}
                () = async {
                    match next {
                        Some(next) => sleep(next + Duration::from_millis(1)).await,
                        None => std::future::pending().await,
                    }
                } => {}
            }
            if self.lock().pairing.expire() {
                self.bump();
            }
        }
    }

    /// The main one may be gone for good between the yes and its first call. Then the yes does not count, and a
    /// new code can be made.
    async fn give_up_unconfirmed(self: &Arc<Self>) {
        let over = {
            let state = self.lock();
            state.unconfirmed.as_ref().is_some_and(Deadline::passed)
        };
        if over {
            tracing::warn!("the switchboard that was allowed never connected; the yes is undone");
            if let Err(e) = self.leave(None).await {
                tracing::warn!("{e}");
            }
        }
    }

    /// The main one is there, so both sides know of the yes.
    fn confirm(&self, key: KeyHash) {
        let mut state = self.lock();
        let upstream = state.upstream.as_mut();
        if let Some(upstream) = upstream.filter(|u| u.key == key && !u.confirmed) {
            upstream.confirmed = true;
            state.unconfirmed = None;
            if let Err(e) = store::confirm(&self.o.db, Role::Upstream, key) {
                tracing::warn!("cannot note that the main switchboard connected: {e}");
            }
        }
    }

    /// Where to listen; the first that is free. Once a main one knows the port, it stays.
    fn places(&self) -> Vec<SocketAddr> {
        let LinkConfig { listen, .. } = self.o.config;
        if self.o.config.listen_given || listen.port() == 0 {
            return vec![listen];
        }
        let kept = store::port(&self.o.db).ok().flatten();
        let usual = listen.port()..listen.port().saturating_add(PORTS_TRIED);
        let ports: Vec<u16> = match self.lock().upstream.is_some() {
            true => vec![kept.unwrap_or(listen.port())],
            false => kept.into_iter().chain(usual).chain([0]).collect(),
        };
        let at = |port| SocketAddr::new(listen.ip(), port);
        ports.into_iter().map(at).collect()
    }

    async fn bind(&self) -> anyhow::Result<TcpListener> {
        let mut failed = None;
        for place in self.places() {
            match TcpListener::bind(place).await {
                Ok(socket) => {
                    let port = socket.local_addr()?.port();
                    if !self.o.config.listen_given
                        && let Err(e) = store::set_port(&self.o.db, port)
                    {
                        tracing::warn!("cannot note the link port: {e}");
                    }
                    return Ok(socket);
                }
                Err(e) => {
                    let taken = e.kind() == ErrorKind::AddrInUse;
                    failed = Some((place, e));
                    if !taken {
                        break;
                    }
                }
            }
        }
        let (place, e) = failed.context("there is nowhere to listen")?;
        if e.kind() == ErrorKind::AddrInUse {
            bail!(
                "another program, or another person's switchboard, already uses port {} on this computer. Stop it, or set another port as listen under [link] in the config, restart switchboard, and run `switchboard add <address>:<port>` on the main switchboard",
                place.port()
            );
        }
        bail!(
            "cannot listen on {place}: {e}. Correct listen under [link] in the config and restart switchboard"
        )
    }

    /// Listens exactly while there is someone to listen for.
    async fn settle(self: &Arc<Self>) -> anyhow::Result<()> {
        let settled = self.try_to_listen().await;
        self.lock().problem = settled.as_ref().err().map(|e| format!("{e:#}"));
        settled
    }

    async fn try_to_listen(self: &Arc<Self>) -> anyhow::Result<()> {
        let mut listener = self.listener.lock().await;
        let wanted = {
            let state = self.lock();
            !self.cancel.is_cancelled() && (state.upstream.is_some() || state.pairing.active())
        };
        if !wanted {
            self.stop_listening(&mut listener).await;
            return Ok(());
        }
        let identity = self.o.keys.get()?;
        if listener.as_ref().is_some_and(|l| l.key != identity.hash()) {
            self.stop_listening(&mut listener).await;
        }
        if listener.is_none() {
            let acceptor = TlsAcceptor::from(tls::server(&identity)?);
            let socket = self.bind().await?;
            self.lock().listening = Some(socket.local_addr()?);
            let cancel = self.cancel.child_token();
            let task = tokio::spawn(self.clone().accept(socket, acceptor, cancel.clone()));
            *listener = Some(Listener {
                key: identity.hash(),
                cancel,
                task,
            });
        }
        Ok(())
    }

    async fn stop_listening(&self, listener: &mut Option<Listener>) {
        if let Some(Listener { cancel, task, .. }) = listener.take() {
            cancel.cancel();
            let _ = task.await;
            self.lock().listening = None;
        }
    }

    async fn accept(
        self: Arc<Self>,
        socket: TcpListener,
        acceptor: TlsAcceptor,
        cancel: CancellationToken,
    ) {
        loop {
            let accepted = tokio::select! {
                () = cancel.cancelled() => return,
                accepted = socket.accept() => accepted,
            };
            match accepted {
                Ok((tcp, from)) => {
                    let connection = self.admit(from.ip());
                    tokio::spawn(connection.serve(tcp, acceptor.clone()));
                }
                // Out of file descriptors, most likely: give others time to finish.
                Err(_) => sleep(Duration::from_millis(200)).await,
            }
        }
    }

    fn admit(self: &Arc<Self>, from: IpAddr) -> Connection {
        let from = from.to_canonical();
        // Asking for the own addresses is only worth it where the answer matters.
        let near = from.is_ipv6() && net::own_addresses().is_ok_and(|own| net::is_near(from, &own));
        let (id, cancel) = self.lock().slots.admit(from, near);
        Connection {
            server: self.clone(),
            id,
            from,
            cancel,
        }
    }

    // ---- what a person here does ---------------------------------------------------------------------------

    pub fn view(&self) -> UpstreamState {
        let broken = self.o.keys.trouble();
        let mine = self.o.keys.get().ok().map(|k| k.hash().to_string());
        let ringed = self.ringed();
        let state = self.lock();
        let connected = state.connected();
        let listen = state.listening.unwrap_or(self.o.config.listen);
        let mut addresses = state.hosts.iter().map(|h| address::with_port(h, listen));
        // Up to where it would come back to this machine or go in a circle.
        let above = |(above, partial): &(Vec<Link>, bool)| {
            let mut seen: HashSet<&str> = mine.as_deref().into_iter().collect();
            let shown = above.iter().take_while(|l| seen.insert(&l.key_hash));
            (!partial).then(|| shown.map(Link::shown).collect::<Vec<Above>>())
        };
        UpstreamState {
            problem: state.problem.clone().or(broken),
            upstream: state.upstream.as_ref().map(|u| Upstream {
                name: u.name.clone(),
                owner: u.owner.clone(),
                account: u.account.clone().unwrap_or_default(),
                since: u.added_at.clone(),
                connected,
                reason: match ringed {
                    true => Some(LOOPED.into()),
                    false => (!u.confirmed).then(|| UNCONFIRMED.into()),
                },
                others: state.others.clone().filter(|_| connected),
                above: state.told.as_ref().filter(|_| connected).and_then(above),
            }),
            invitation: state.pairing.invitation().map(|(code, until)| Invitation {
                address: addresses.next().unwrap_or_default(),
                also: addresses.collect(),
                code: code.to_string(),
                expires_at: crate::time::iso(until),
            }),
            request: state.pairing.waiting().map(|r| ControlRequest {
                id: r.id,
                name: r.who.who.name,
                owner: r.who.who.owner,
                account: r.who.who.account,
                from: r.from,
                above: r.who.above.iter().map(Link::shown).collect(),
                partial: r.who.partial,
            }),
        }
    }

    pub async fn invite(self: &Arc<Self>) -> Result<Invitation, Error> {
        if machine_name(&self.o.config.name).is_none() {
            return Err(Error::new(
                ErrorCode::BadInput,
                "This machine needs a name with only letters, digits, - and _: set name under [link] in the config.",
            ));
        }
        let upstream = self.lock().upstream.clone();
        if let Some(upstream) = upstream {
            if upstream.confirmed {
                return Err(Error::new(
                    ErrorCode::Busy,
                    format!(
                        "{} already controls this machine. Run `switchboard control leave` here first.",
                        upstream.name
                    ),
                ));
            }
            // It was allowed, but nothing came of it.
            self.leave(None).await?;
        }
        let LinkConfig {
            address: configured,
            listen,
            ..
        } = self.o.config.clone();
        let look = move || address::hosts(configured.as_deref(), listen.ip());
        let hosts = tokio::task::spawn_blocking(look).await.map_err(internal)?;
        if hosts.is_empty() {
            return Err(Error::new(
                ErrorCode::BadInput,
                "This computer has no address at which another one could reach it. Connect it to a network, or set address under [link] in the config.",
            ));
        }
        {
            let mut state = self.lock();
            // Someone may have been allowed meanwhile.
            if state.upstream.is_some() {
                return Err(Error::new(
                    ErrorCode::Busy,
                    "Another switchboard was allowed to control this machine just now.",
                ));
            }
            state.hosts = hosts;
            state.pairing.open().map_err(internal)?;
        }
        self.bump();
        if let Err(e) = self.settle().await {
            self.lock().pairing.close();
            self.bump();
            return Err(Error::new(
                ErrorCode::BadInput,
                format!("This machine cannot listen for a main switchboard: {e}"),
            ));
        }
        self.view().invitation.ok_or_else(|| {
            Error::new(
                ErrorCode::Busy,
                "Another code was made just now; try again.",
            )
        })
    }

    pub async fn uninvite(self: &Arc<Self>) -> Result<(), Error> {
        self.lock().pairing.close();
        self.bump();
        self.settle().await.map_err(internal)
    }

    pub async fn answer(self: &Arc<Self>, id: &str, allow: bool) -> Result<UpstreamState, Error> {
        {
            let mut state = self.lock();
            state.pairing.expire();
            let asking = state.pairing.waiting().filter(|r| r.id == id);
            let Some(asking) = asking else {
                return Err(Error::new(
                    ErrorCode::NotFound,
                    "That request is no longer waiting. Make a new code with `switchboard control open` and try again.",
                ));
            };
            if allow {
                // The person saw these; only someone who joins them later is news.
                let seen = asking.who.above.iter().filter_map(Link::key).collect();
                db::set_above(&self.o.db, &seen).map_err(internal)?;
                let who = asking.who.who;
                let peer = Peer {
                    name: who.name,
                    address: asking.from,
                    key: asking.key,
                    owner: who.owner,
                    account: Some(who.account),
                    added_at: crate::time::now(),
                    confirmed: false,
                };
                store::add(&self.o.db, Role::Upstream, &peer).map_err(internal)?;
                state.unconfirmed = Some(Deadline::after(patience(&self.o.times)));
                state.upstream = Some(peer);
            }
            state.pairing.decide(id, allow);
        }
        self.publish();
        self.bump();
        Ok(self.view())
    }

    /// Ends all access of the main one now. `except` is the connection it asked on, which still gets its answer.
    pub async fn leave(self: &Arc<Self>, except: Option<u64>) -> Result<(), Error> {
        let stored = {
            let mut state = self.lock();
            let Some(upstream) = state.upstream.take() else {
                return Err(Error::new(
                    ErrorCode::NotFound,
                    "No other switchboard controls this machine.",
                ));
            };
            state.others = None;
            state.told = None;
            state.unconfirmed = None;
            state.pairing.forget();
            self.events.removed();
            let streams = state.slots.end(upstream.key, except);
            tokio::spawn(async move {
                sleep(FAREWELL).await;
                streams.iter().for_each(CancellationToken::cancel);
            });
            let above = db::set_above(&self.o.db, &HashSet::new());
            store::remove(&self.o.db, Role::Upstream, upstream.key).and(above)
        };
        self.publish();
        self.renew_key();
        self.bump();
        stored.map_err(|e| {
            Error::new(
                ErrorCode::BadInput,
                format!("It is out for now, but that could not be saved and it would be back after a restart: {e}"),
            )
        })
    }
}

impl Server {
    /// Takes the main one's word on its other machines, none of which may pass for this machine, for the main
    /// one or for another in the list, and on who is above.
    fn learn(&self, key: KeyHash, body: AboveBody) -> Result<(), Failure> {
        let above = checked_chain(body.above)
            .ok_or_else(|| bad("That list of who is above cannot be read."))?;
        if above.first().and_then(Link::key) != Some(key) {
            return Err(bad(
                "That list of who is above does not start with its sender.",
            ));
        }
        let mine = self.o.keys.get().map_err(internal)?.hash();
        let main = {
            let mut state = self.lock();
            let Some(main) = state.upstream.as_ref().filter(|u| u.key == key) else {
                return Err(Failure::NotPaired);
            };
            let main = main.name.clone();
            let taken = [&self.o.config.name, &main].map(|name| name.to_ascii_lowercase());
            let mut taken = HashSet::from(taken);
            let mut others = body.others.0;
            others.retain(|s| taken.insert(s.name.to_ascii_lowercase()));
            state.others = Some(others);
            state.told = Some((above[1..].to_vec(), body.partial));
            main
        };
        self.publish();
        if !above.iter().any(|l| l.key() == Some(mine)) {
            self.announce(&main, &above[1..], body.partial);
        }
        Ok(())
    }

    /// Tells the person here about anyone above the main one who was not there before.
    fn announce(&self, main: &str, above: &[Link], partial: bool) {
        let seen = match db::above(&self.o.db) {
            Ok(seen) => seen,
            Err(e) => return tracing::warn!("cannot tell who is new above: {e}"),
        };
        let mut now = HashSet::new();
        let mut new = Vec::new();
        for link in above {
            if let Some(key) = link.key()
                && now.insert(key)
                && !seen.contains(&key)
            {
                new.push(link);
            }
        }
        // While a link up there is down, those beyond it are not gone.
        if partial {
            now.extend(seen.iter().copied());
        }
        if now == seen {
            return;
        }
        if let Err(e) = db::set_above(&self.o.db, &now) {
            return tracing::warn!("cannot note who is above: {e}");
        }
        for link in new {
            let owner = link.owner.as_deref();
            let owner = owner.map_or_else(String::new, |o| format!(" ({o})"));
            let text = format!(
                "{}{owner} controls this machine too now, through {main}.",
                link.name
            );
            tracing::warn!("{text}");
            if self.lock().announcements.take() {
                (self.o.notify)(Notice {
                    session: "link".into(),
                    attention: Attention {
                        kind: AttentionKind::Done,
                        text,
                    },
                });
            }
        }
    }

    /// Whoever controlled this machine could read its key. Machines below know this one by it, so with any of
    /// those it has to stay.
    fn renew_key(&self) {
        let alone = || store::list(&self.o.db, Role::Machine).is_ok_and(|below| below.is_empty());
        if let Err(e) = self.o.keys.renew_if(alone) {
            tracing::warn!("this switchboard keeps its old link key: {e:#}");
        }
    }

    /// With the last machine below gone, nobody has to know this one by its key any more. A former main one may
    /// have a copy, which could not be made worthless while there were any.
    pub fn machine_removed(&self) {
        self.lock().key_due = true;
        self.renew_if_due();
    }

    /// Not while a pairing is open on either side, which is about the key as it is; `housekeeping` comes back to it.
    fn renew_if_due(&self) {
        let mut state = self.lock();
        if state.key_due && state.upstream.is_none() && state.adding == 0 && !state.pairing.active()
        {
            self.renew_key();
            state.key_due = false;
        }
    }

    /// Keeps the link key as it is until the answer is dropped, unless a main one is left meanwhile: that one may
    /// have a copy, which matters more than the machine being added.
    pub fn hold_key(self: &Arc<Self>) -> KeyHold {
        self.lock().adding += 1;
        KeyHold(self.clone())
    }
}

pub struct KeyHold(Arc<Server>);

impl Drop for KeyHold {
    fn drop(&mut self) {
        self.0.lock().adding -= 1;
        self.0.bump();
    }
}

fn internal(error: impl std::fmt::Display) -> Error {
    tracing::error!("link: {error}");
    Error::new(ErrorCode::BadInput, format!("That did not work: {error}"))
}

// ---- one connection ----------------------------------------------------------------------------------------

type Body = UnsyncBoxBody<Bytes, Infallible>;

struct Connection {
    server: Arc<Server>,
    id: u64,
    from: IpAddr,
    cancel: CancellationToken,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.server.lock().slots.close(self.id);
        // It may have been the stream that showed the main one to be there.
        self.server.publish();
    }
}

impl Connection {
    async fn serve(self, tcp: TcpStream, acceptor: TlsAcceptor) {
        let connection = Arc::new(self);
        let cancel = connection.cancel.clone();
        tokio::select! {
            () = cancel.cancelled() => {}
            () = connection.talk(tcp, acceptor) => {}
        }
    }

    async fn talk(self: Arc<Self>, tcp: TcpStream, acceptor: TlsAcceptor) {
        let limits = &self.server.o.limits;
        let _ = tcp.set_nodelay(true);
        let Ok(Ok(stream)) = timeout(limits.handshake, acceptor.accept(tcp)).await else {
            return;
        };
        let Some(key) = tls::peer_key(stream.get_ref().1) else {
            return;
        };
        let Some(known) = self.identify(key) else {
            return;
        };
        let progress = Arc::new(Progress::new());
        let service = {
            let (this, progress) = (self.clone(), progress.clone());
            service_fn(move |request| {
                let (this, progress) = (this.clone(), progress.clone());
                async move { Ok::<_, Infallible>(this.handle(key, request, &progress).await) }
            })
        };
        let served = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(limits.headers)
            .max_headers(32)
            .max_buf_size(16 * 1024)
            .keep_alive(false)
            .serve_connection(TokioIo::new(stream), service);
        let life = if known {
            limits.request
        } else {
            limits.stranger
        };
        tokio::select! {
            _ = served => {}
            () = progress.end(life, limits.ping) => {}
        }
    }

    /// Whether it is the main one, or one that proved the code; `None` when the connection has to end.
    fn identify(&self, key: KeyHash) -> Option<bool> {
        let mut state = self.server.lock();
        let known = state.controls(key) || state.pairing.asks(key);
        state.slots.identify(self.id, key, known).then_some(known)
    }

    async fn handle(
        &self,
        key: KeyHash,
        request: Request<Incoming>,
        progress: &Arc<Progress>,
    ) -> Response<Body> {
        let waits = request.headers().get(WITHIN_HEADER);
        let waits = waits.and_then(|v| v.to_str().ok()?.parse().ok());
        let deadline = waits.map(within::deadline);
        let answered = within::scope(deadline, self.route(key, request, progress)).await;
        answered.unwrap_or_else(|failure| failure.response())
    }

    async fn route(
        &self,
        key: KeyHash,
        request: Request<Incoming>,
        progress: &Arc<Progress>,
    ) -> Result<Response<Body>, Failure> {
        let (head, body) = request.into_parts();
        let path = head
            .uri
            .path()
            .strip_prefix(PREFIX)
            .and_then(|rest| rest.split('/').map(unsegment).collect::<Option<Vec<_>>>())
            .ok_or(Failure::NoRoute)?;
        let path: Vec<&str> = path.iter().map(String::as_str).collect();
        if path[0] == "pair" {
            return self.pair(key, &head.method, &path[1..], body).await;
        }
        if !self.server.lock().controls(key) {
            return Err(Failure::NotPaired);
        }
        self.server.confirm(key);
        let server = &self.server;
        let core: Arc<dyn Core> = server.o.fleet.clone();
        let accounts: Arc<dyn Accounts> = server.o.fleet.clone();
        let query = Query(head.uri.query().unwrap_or_default());
        let caller = caller(&head, core.as_ref())?;
        let owner = Caller::owner();
        let read = Upload {
            body,
            time: server.o.limits.body,
        };

        // In a ring nothing is offered, and nothing is done for whoever asks from within it.
        if server.ringed() {
            match (head.method.as_str(), path.as_slice()) {
                ("GET", ["hello" | "events"]) | ("POST", ["above"]) | ("DELETE", ["me"]) => {}
                ("GET", ["agents" | "workspaces" | "sessions" | "accounts" | "machines"]) => {
                    return json(&serde_json::json!([]));
                }
                ("GET", ["usage"]) => return json(&UsageAnswer::default()),
                _ => {
                    return Err(Failure::Api(Error::about(
                        ErrorCode::Unreachable,
                        "",
                        format_args!(" cannot be used: {LOOPED}."),
                    )));
                }
            }
        }

        match (head.method.as_str(), path.as_slice()) {
            ("GET", ["hello"]) => json(&Hello {
                protocol: PROTOCOL,
                version: crate::VERSION.into(),
                boot: server.events.boot.clone(),
                name: server.o.config.name.clone(),
            }),
            // Each list stays within what the one above reads: this machine's own come first.
            ("GET", ["agents"]) => {
                let agents: Vec<AgentInfo> = core.agents(&owner);
                unless_known(&head, &fitting(agents, AgentInfo::MOST, 4 * MB))
            }
            ("GET", ["workspaces"]) => {
                let workspaces: Vec<WorkspaceInfo> = core.workspaces(&owner);
                unless_known(&head, &fitting(workspaces, WorkspaceInfo::MOST, MB))
            }
            ("GET", ["sessions"]) => {
                let sessions = core.dashboard_sessions();
                unless_known(
                    &head,
                    &fitting(sessions, DashboardSession::MOST, ANSWER_LIMIT),
                )
            }
            ("GET", ["usage"]) => {
                let usage = UsageAnswer {
                    usage: core.usage(),
                    hint: core.usage_hint(&owner),
                    below: List(server.o.fleet.hints()),
                };
                unless_known(&head, &usage)
            }
            ("GET", ["accounts"]) => {
                let accounts: Vec<Account> = accounts.accounts();
                unless_known(&head, &fitting(accounts, Account::MOST, MB))
            }
            ("GET", ["machines"]) => unless_known(&head, &fitting(server.o.fleet.below(), 200, MB)),
            ("GET", ["accounts", id]) => json(&accounts.status(id).await?),
            ("GET", ["events"]) => {
                let last = head.headers.get("last-event-id");
                self.stream(key, last.map(|v| v.to_str().unwrap_or("?")), progress)
            }
            ("GET", ["sessions", session, "wait"]) => {
                let options = WaitOptions {
                    cursor: query.number("cursor"),
                    max_wait_ms: query.number("max_wait_ms").map(|ms| ms.min(MAX_WAIT_MS)),
                };
                json(&core.wait(session, options, &caller).await?)
            }
            ("GET", ["sessions", session, "detail"]) => {
                let options = DetailOptions {
                    since: query.number("since"),
                    limit: query.number("limit").and_then(|n| n.try_into().ok()),
                };
                json(&core.detail(session, options, &caller).await?)
            }
            ("POST", ["start"]) => {
                let input: StartInput = read.json().await?;
                if input.name.as_deref().is_some_and(|n| !good_id(n)) {
                    return Err(bad("That is not a name for a session."));
                }
                if input.prompt.is_empty() {
                    return Err(bad("What should the agent do? The prompt is empty."));
                }
                finish(async move { core.start(input, &caller).await }).await
            }
            ("POST", ["above"]) => {
                server.learn(key, read.up_to(ABOVE_LIMIT).await?)?;
                json(&serde_json::json!({}))
            }
            ("POST", ["refresh"]) => finish(async move { core.refresh_all(&caller).await }).await,
            ("POST", ["history"]) => {
                let input: HistoryQuery = read.json().await?;
                json(&core.history(input, &caller).await?)
            }
            ("POST", ["sessions", session, action]) => {
                let session = (*session).to_owned();
                match *action {
                    "send" => {
                        let input: SendBody = read.json().await?;
                        if input.message.is_empty() {
                            return Err(bad("There is no message to send."));
                        }
                        let options = SendOptions {
                            now: input.now,
                            attachments: input.attachments,
                        };
                        finish(async move {
                            core.send(&session, &input.message, options, &caller).await
                        })
                        .await
                    }
                    "respond" => {
                        let input: RespondBody = read.json().await?;
                        finish(async move {
                            core.respond(&session, &input.request_id, &input.answer, &caller)
                                .await
                        })
                        .await
                    }
                    "stop" => {
                        let input: StopBody = read.json().await?;
                        finish(async move { core.stop(&session, input.mode, &caller).await }).await
                    }
                    "refresh" => finish(async move { core.refresh(&session, &caller).await }).await,
                    _ => Err(Failure::NoRoute),
                }
            }
            ("POST", ["agents", agent, "model"]) => {
                let input: ModelBody = read.json().await?;
                let agent = (*agent).to_owned();
                finish(async move {
                    core.set_default_model(&agent, input.model.as_deref(), &caller)
                        .await
                })
                .await
            }
            ("POST", ["accounts", id, "login"]) => {
                in_time()?;
                json(&accounts.start_login(id).await?)
            }
            ("POST", ["accounts", id, "code"]) => {
                let input: CodeBody = read.json().await?;
                in_time()?;
                json(
                    &accounts
                        .submit_code(id, &input.login_id, &input.code)
                        .await?,
                )
            }
            ("DELETE", ["me"]) => {
                server.leave(Some(self.id)).await?;
                json(&serde_json::json!({}))
            }
            _ => Err(Failure::NoRoute),
        }
    }

    async fn pair(
        &self,
        key: KeyHash,
        method: &Method,
        path: &[&str],
        body: Incoming,
    ) -> Result<Response<Body>, Failure> {
        let server = &self.server;
        let read = Upload {
            body,
            time: server.o.limits.headers,
        };
        match (method.as_str(), path) {
            ("POST", []) => {
                let proof: PairProof = read.small_json().await?;
                let mine = server.o.keys.get().map_err(internal)?.hash();
                let answer = {
                    let mut state = server.lock();
                    let name = &server.o.config.name;
                    state.pairing.prove(mine, name, key, self.from, &proof)
                };
                server.bump();
                json(&answer.map_err(Failure::Denied)?)
            }
            ("POST", [id]) => {
                // The chain makes this larger than what is read from a stranger.
                if !server.lock().pairing.asks(key) {
                    return Err(Failure::NotPaired);
                }
                let introduced: Introduction = read.up_to(ABOVE_LIMIT).await?;
                let unreadable =
                    || bad("That name, owner or account is not one a person could read.");
                let who = introduced.who.checked().ok_or_else(unreadable)?;
                let above = checked_chain(introduced.above).ok_or_else(unreadable)?;
                let mine = server.o.keys.get().map_err(internal)?.hash();
                if key == mine || above.iter().any(|l| l.key() == Some(mine)) {
                    return Err(bad(
                        "this would make a loop: the one asking is, directly or through others, controlled by this machine already. Run `switchboard machines remove <name>` here first if it should be the other way round",
                    ));
                }
                let introduced = Introduction {
                    who,
                    above,
                    partial: introduced.partial,
                };
                if !server.lock().pairing.introduce(id, key, introduced) {
                    return Err(Failure::NotPaired);
                }
                server.bump();
                json(&PairState {
                    state: Decision::Waiting,
                })
            }
            ("DELETE", [id]) => {
                if !server.lock().pairing.release(id, key) {
                    return Err(Failure::NotPaired);
                }
                server.bump();
                json(&serde_json::json!({}))
            }
            ("GET", [id]) => {
                let mut changed = server.changed.subscribe();
                let end = tokio::time::Instant::now() + server.o.limits.poll;
                loop {
                    let decision = {
                        let mut state = server.lock();
                        if state.controls(key) {
                            Decision::Allowed
                        } else {
                            let known = state.pairing.decision(id, key);
                            known.ok_or(Failure::NotPaired)?
                        }
                    };
                    let waited = tokio::time::timeout_at(end, changed.changed());
                    if decision != Decision::Waiting || waited.await.is_err() {
                        return json(&PairState { state: decision });
                    }
                }
            }
            _ => Err(Failure::NoRoute),
        }
    }

    fn stream(
        &self,
        key: KeyHash,
        last_id: Option<&str>,
        progress: &Arc<Progress>,
    ) -> Result<Response<Body>, Failure> {
        let (missed, live) = self.server.events.subscribe(last_id);
        {
            let mut state = self.server.lock();
            // Removed between the first look and the subscription.
            if !state.controls(key) {
                return Err(Failure::NotPaired);
            }
            state.slots.stream(self.id);
            state.others = None;
            state.told = None;
        }
        self.server.publish();
        progress.stream();
        let feed = Feed {
            missed,
            live,
            ping: self.server.o.limits.ping,
            progress: progress.clone(),
            greeted: false,
            done: false,
        };
        let frames = futures_util::stream::unfold(feed, |mut feed| async move {
            let bytes = feed.next().await?;
            Some((Ok(Frame::data(bytes)), feed))
        });
        let mut response = Response::new(StreamBody::new(frames).boxed_unsync());
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("text/event-stream"),
        );
        Ok(response)
    }
}

/// Notices an event stream whose other end has stopped reading: hyper then no longer asks for the next piece.
struct Progress {
    start: Instant,
    /// Milliseconds since `start` when a stream last moved; 0 while this is no stream.
    moved: AtomicU64,
}

impl Progress {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            moved: AtomicU64::new(0),
        }
    }

    fn stream(&self) {
        let now = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.moved.store(now.max(1), Ordering::Relaxed);
    }

    async fn end(&self, life: Duration, ping: Duration) {
        let started = tokio::time::Instant::now();
        loop {
            sleep(life.min(ping * 3)).await;
            match self.moved.load(Ordering::Relaxed) {
                0 if started.elapsed() >= life => return,
                0 => {}
                moved => {
                    let still = self
                        .start
                        .elapsed()
                        .saturating_sub(Duration::from_millis(moved));
                    if still > ping * 3 {
                        return;
                    }
                }
            }
        }
    }
}

struct Feed {
    missed: VecDeque<Event>,
    live: broadcast::Receiver<Event>,
    ping: Duration,
    progress: Arc<Progress>,
    greeted: bool,
    done: bool,
}

impl Feed {
    async fn next(&mut self) -> Option<Bytes> {
        self.progress.stream();
        if self.done {
            return None;
        }
        if !self.greeted {
            self.greeted = true;
            return Some(Bytes::from_static(b": connected\n\n"));
        }
        let event = match self.missed.pop_front() {
            Some(event) => event,
            None => match timeout(self.ping, self.live.recv()).await {
                Err(_) => return Some(Bytes::from_static(b": ping\n\n")),
                Ok(Ok(event)) => event,
                Ok(Err(RecvError::Lagged(_))) => Event::Resync,
                Ok(Err(RecvError::Closed)) => return None,
            },
        };
        Some(match event {
            Event::Session(frame) | Event::Start(frame) => Bytes::copy_from_slice(frame.as_bytes()),
            Event::Resync => Bytes::from_static(b"event: resync\ndata: {}\n\n"),
            Event::Changed => Bytes::from_static(b"event: changed\ndata: {}\n\n"),
            Event::Removed => {
                self.done = true;
                Bytes::from_static(b"event: removed\ndata: {}\n\n")
            }
        })
    }
}

/// Who the main one asks for. One of its programs becomes a program here that sees only what it started itself.
fn caller(head: &http::request::Parts, core: &dyn Core) -> Result<Caller, Failure> {
    let Some(asked) = head.headers.get(FOR_HEADER) else {
        return Ok(Caller::owner());
    };
    let asked = asked
        .to_str()
        .ok()
        .and_then(unsegment)
        .and_then(|text| plain_text(&text, CALLER_LIMIT))
        .ok_or_else(|| bad("It is not clear who is asking."))?;
    let Some(program) = asked.strip_prefix("program:") else {
        return Ok(Caller {
            email: Some(asked),
            program: None,
        });
    };
    let owner = Caller::owner();
    Ok(Caller {
        email: None,
        program: Some(Arc::new(Program {
            name: format!("main/{program}"),
            agents: core.agents(&owner).into_iter().map(|a| a.id).collect(),
            workspaces: core.workspaces(&owner).into_iter().map(|w| w.id).collect(),
        })),
    })
}

const MB: usize = 1024 * 1024;

/// As many entries from the front as the one above reads.
fn fitting<T: Serialize>(mut list: Vec<T>, most: usize, bytes: usize) -> Vec<T> {
    let (mut room, mut values) = (bytes - bytes / 8, 0);
    let mut keep = 0;
    for entry in list.iter().take(most) {
        let Ok(text) = serde_json::to_vec(entry) else {
            break;
        };
        values += text.iter().filter(|b| b",[{".contains(b)).count();

        if values > 450_000 || text.len() + 1 > room {
            break;
        }
        room -= text.len() + 1;
        keep += 1;
    }
    list.truncate(keep);
    list
}

/// Nothing is started for someone who has given up waiting.
fn in_time() -> Result<(), Failure> {
    match within::gone() {
        true => Err(Failure::Api(Error::about(
            ErrorCode::Unreachable,
            "",
            " got this too late and did not do it.",
        ))),
        false => Ok(()),
    }
}

/// Runs a change to its end also when the main one hangs up in the middle.
async fn finish<T: Serialize + Send + 'static>(
    call: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> Result<Response<Body>, Failure> {
    in_time()?;
    match tokio::spawn(within::scope(within::current(), call)).await {
        Ok(result) => json(&result?),
        Err(_) => Err(Failure::Internal),
    }
}

struct Query<'a>(&'a str);

impl Query<'_> {
    fn number(&self, name: &str) -> Option<u64> {
        self.0
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value.parse().ok())
    }
}

struct Upload {
    body: Incoming,
    time: Duration,
}

impl Upload {
    async fn small_json<T: DeserializeOwned>(self) -> Result<T, Failure> {
        self.up_to(PAIR_LIMIT).await
    }

    async fn json<T: DeserializeOwned>(self) -> Result<T, Failure> {
        self.up_to(BODY_LIMIT).await
    }

    async fn up_to<T: DeserializeOwned>(self, limit: usize) -> Result<T, Failure> {
        let read = timeout(self.time, Limited::new(self.body, limit).collect());
        let bytes = match read.await {
            Ok(Ok(body)) => body.to_bytes(),
            Ok(Err(e)) if e.is::<http_body_util::LengthLimitError>() => {
                return Err(Failure::TooLarge);
            }
            _ => return Err(bad("The request did not arrive completely.")),
        };
        serde_json::from_slice(&bytes)
            .map_err(|e| bad(&format!("The request could not be read: {e}")))
    }
}

enum Failure {
    NoRoute,
    NotPaired,
    TooLarge,
    Internal,
    Denied(Denied),
    Api(Error),
    Account(AccountError),
}

fn bad(message: &str) -> Failure {
    Failure::Api(Error::new(ErrorCode::BadInput, message))
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Self::Api(e)
    }
}

impl From<AccountError> for Failure {
    fn from(e: AccountError) -> Self {
        Self::Account(e)
    }
}

impl Failure {
    fn response(self) -> Response<Body> {
        let plain = |status, code: &str, error: &str| {
            let body = ErrorBody {
                error: error.into(),
                code: code.into(),
                account: false,
                machine: None,
            };
            (status, body)
        };
        let (status, body) = match self {
            Self::NoRoute => plain(StatusCode::NOT_FOUND, "not_found", "not found"),
            Self::NotPaired => plain(
                StatusCode::FORBIDDEN,
                NOT_PAIRED,
                "This machine is not controlled by your switchboard.",
            ),
            Self::TooLarge => plain(
                StatusCode::PAYLOAD_TOO_LARGE,
                "bad_input",
                "That is too large to send to this machine.",
            ),
            Self::Internal => plain(
                StatusCode::INTERNAL_SERVER_ERROR,
                "bad_input",
                "Something went wrong on that machine.",
            ),
            Self::Denied(Denied::NotOpen) => plain(
                StatusCode::FORBIDDEN,
                NOT_OPEN,
                "No code is open on this machine.",
            ),
            Self::Denied(Denied::WrongCode) => {
                plain(StatusCode::FORBIDDEN, WRONG_CODE, "That code is not right.")
            }
            Self::Denied(Denied::TooFast) => plain(
                StatusCode::TOO_MANY_REQUESTS,
                SLOW_DOWN,
                "Too many codes are being tried on this machine. Try again in a moment.",
            ),
            Self::Api(e) => {
                let status = match e.code {
                    ErrorCode::NotFound => StatusCode::NOT_FOUND,
                    ErrorCode::BadInput | ErrorCode::BadAnswer => StatusCode::BAD_REQUEST,
                    ErrorCode::Forbidden => StatusCode::FORBIDDEN,
                    ErrorCode::Unreachable => StatusCode::SERVICE_UNAVAILABLE,
                    _ => StatusCode::CONFLICT,
                };
                (
                    status,
                    ErrorBody {
                        code: code_name(e.code),
                        error: e.message,
                        account: false,
                        machine: e.at,
                    },
                )
            }
            Self::Account(e) => {
                let status = match e.code {
                    AccountErrorCode::NotFound => StatusCode::NOT_FOUND,
                    AccountErrorCode::BadInput => StatusCode::BAD_REQUEST,
                    AccountErrorCode::Expired => StatusCode::CONFLICT,
                    AccountErrorCode::NoUrl => StatusCode::BAD_GATEWAY,
                    AccountErrorCode::Unreachable => StatusCode::SERVICE_UNAVAILABLE,
                };
                (
                    status,
                    ErrorBody {
                        code: code_name(e.code),
                        error: e.message,
                        account: true,
                        machine: None,
                    },
                )
            }
        };
        let mut response = to_json(&body);
        *response.status_mut() = status;
        response
    }
}

/// Nothing but a `304` when the one above still has this answer.
fn unless_known(
    head: &http::request::Parts,
    value: &impl Serialize,
) -> Result<Response<Body>, Failure> {
    let text = serde_json::to_vec(value).map_err(|_| Failure::Internal)?;
    let tag = tag(&text);
    let asked = head.headers.get(header::IF_NONE_MATCH);
    let mut response = match asked.is_some_and(|asked| asked == tag.as_str()) {
        true => {
            let mut same = Response::new(Full::new(Bytes::new()).boxed_unsync());
            *same.status_mut() = StatusCode::NOT_MODIFIED;
            same
        }
        false => Response::new(Full::new(Bytes::from(text)).boxed_unsync()),
    };
    if let Ok(tag) = tag.parse() {
        response.headers_mut().insert(header::ETAG, tag);
    }
    Ok(response)
}

fn json(value: &impl Serialize) -> Result<Response<Body>, Failure> {
    Ok(to_json(value))
}

fn to_json(value: &impl Serialize) -> Response<Body> {
    let mut response = match serde_json::to_vec(value) {
        Ok(text) => Response::new(Full::new(Bytes::from(text)).boxed_unsync()),
        Err(_) => {
            let mut failed = Response::new(Full::default().boxed_unsync());
            *failed.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            failed
        }
    };
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}
