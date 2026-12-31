//! What the manager holds in memory, and the one way its state changes.
//!
//! `Inner` (live processes, who waits, what is being recovered) and the session tables change together: a
//! step takes the lock on `Inner`, writes the database in one transaction, and only once that committed
//! changes `Inner`. So a crash or a full disk leaves either the old state or the new one, and nobody sees
//! half a step. The lock is never held across an await. Lock order: `Inner`, then the database.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedMutexGuard, broadcast, watch};
use tokio::task::AbortHandle;
use tokio::time::{Instant, sleep};

use super::launch::Spec;
use super::turns::Begun;
use crate::api::{Attention, AttentionKind, Error, ErrorCode, Result, SessionChange};
use crate::core::Deps;
use crate::core::notifier::Notification;
use crate::core::store::{EventData, NewSession, Patch, QueuedRow, Rows, SessionRow, SessionStore};
use crate::drivers::AgentSession;
use crate::types::{SessionState, SessionView};

const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(30);
const LAUNCH_RETRY_WINDOW: Duration = Duration::from_secs(10);

pub(super) struct Shared {
    pub deps: Deps,
    pub store: SessionStore,
    pub changes: broadcast::Sender<SessionChange>,
    /// Nothing is started before agents of an earlier run are gone.
    pub leftovers_ended: watch::Sender<bool>,
    pub recovered: watch::Sender<bool>,
    inner: Mutex<Inner>,
}

#[derive(Default)]
pub(super) struct Inner {
    pub live: BTreeMap<String, Proc>,
    waiters: HashMap<String, watch::Sender<()>>,
    slots: HashMap<String, Arc<AsyncMutex<()>>>,
    /// Sessions recovery has yet to continue: messages to them are queued for it. Closing one takes it out.
    pub recovering: BTreeSet<String>,
    pub draining: bool,
    pub stopped: bool,
    last_id: u64,
}

/// One agent process, from the decision to start it until it is given up. An event or a finished call of
/// one that is no longer in `live` under its `id` changes nothing.
pub(super) struct Proc {
    pub id: u64,
    /// `None` while it is being started.
    pub run: Option<Run>,
    pub spec: Arc<Spec>,
    pub since: Instant,
    /// It reported something, so its death is no failed launch.
    pub alive: bool,
    pub retried: bool,
    /// It died before it could be told anything: why.
    pub stillborn: Option<String>,
    /// `Some` exactly while the session is working or waiting.
    pub turn: Option<Turn>,
    pub last_text: Option<String>,
    /// The request whose answer is on its way.
    pub answering: Option<String>,
    /// Held while an interrupt is on its way, so that it cannot hit the turn after the one it was for.
    pub interrupting: Arc<AsyncMutex<()>>,
    pub park: Option<Timer>,
    pub nag: Option<Timer>,
}

pub(super) struct Run {
    pub agent: Arc<dyn AgentSession>,
    /// See [`Shared::slot`].
    pub slot: OwnedMutexGuard<()>,
}

pub(super) struct Turn {
    pub number: u64,
    /// As the agent is told it.
    pub text: String,
    /// The queued messages in it, which go back to the queue if the agent does not accept them.
    pub taken: Vec<QueuedRow>,
    /// It continues work that a restart cut short, which stays to be done if the agent does not accept it.
    pub carries_on: bool,
    pub accepted: bool,
    /// An interrupt came before the agent accepted the prompt, and may have missed it.
    pub interrupted: bool,
    /// Deliver the queue even if this turn is cancelled: someone sent a message "now".
    pub deliver_next: bool,
    pub over: Arc<Notify>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.over.notify_waiters();
    }
}

/// Ends its task when dropped.
pub(super) struct Timer(pub AbortHandle);

impl Drop for Timer {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Proc {
    pub fn new(id: u64, spec: Arc<Spec>) -> Self {
        Self {
            id,
            run: None,
            spec,
            since: Instant::now(),
            alive: false,
            retried: false,
            stillborn: None,
            turn: None,
            last_text: None,
            answering: None,
            interrupting: Arc::default(),
            park: None,
            nag: None,
        }
    }

    /// Whether its death now is a launch that failed, which gets a second try.
    pub fn failed_to_launch(&self) -> bool {
        !self.alive && !self.retried && self.since.elapsed() <= LAUNCH_RETRY_WINDOW
    }

    pub fn turn_number(&self) -> Option<u64> {
        self.turn.as_ref().map(|turn| turn.number)
    }
}

impl Inner {
    pub fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    pub fn turn(&mut self, begun: Begun) -> Turn {
        Turn {
            number: self.next_id(),
            text: begun.told,
            taken: begun.taken,
            carries_on: begun.carries_on,
            accepted: false,
            interrupted: false,
            deliver_next: false,
            over: Arc::default(),
        }
    }

    pub fn proc(&mut self, name: &str, id: u64) -> Option<&mut Proc> {
        self.live.get_mut(name).filter(|proc| proc.id == id)
    }

    pub fn is_running(&self, name: &str) -> bool {
        self.live.get(name).is_some_and(|proc| proc.run.is_some())
    }

    /// Someone is waiting on the session right now, so there is no need to notify them.
    pub fn waited_on(&self, name: &str) -> bool {
        self.waiters
            .get(name)
            .is_some_and(|w| w.receiver_count() > 0)
    }

    pub fn subscribe(&mut self, name: &str) -> watch::Receiver<()> {
        self.waiters.retain(|_, w| w.receiver_count() > 0);
        self.waiters
            .entry(name.to_owned())
            .or_insert_with(|| watch::Sender::new(()))
            .subscribe()
    }

    pub fn wake_all(&mut self) {
        for (_, waiter) in self.waiters.drain() {
            waiter.send_replace(());
        }
    }
}

/// One transaction over the session tables, and what to tell others once it committed.
pub(super) struct Tx<'a> {
    pub rows: &'a Rows<'a>,
    pub at: String,
    touched: BTreeSet<String>,
    changed: BTreeSet<String>,
    attention: Vec<(String, Attention)>,
}

impl Tx<'_> {
    pub fn row(&self, name: &str) -> rusqlite::Result<SessionRow> {
        self.rows
            .get(name)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)
    }

    pub fn create(&mut self, session: &NewSession<'_>) -> rusqlite::Result<()> {
        self.rows.create(session)?;
        self.changed.insert(session.name.to_owned());
        Ok(())
    }

    pub fn update(&mut self, name: &str, mut patch: Patch) -> rusqlite::Result<()> {
        patch.updated_at = Some(self.at.clone());
        self.rows.update(name, &patch)?;
        self.changed.insert(name.to_owned());
        self.touch(name);
        Ok(())
    }

    /// Moves a session to a state in which no request can be pending.
    pub fn enter(&mut self, name: &str, state: SessionState) -> rusqlite::Result<()> {
        let patch = Patch {
            state: Some(state),
            pending: Some(None),
            ..Patch::default()
        };
        self.update(name, patch)
    }

    /// Not a change anyone sees, so `updated_at` stays.
    pub fn set_carry_on(&mut self, name: &str, carry_on: bool) -> rusqlite::Result<()> {
        let patch = Patch {
            carry_on: Some(carry_on),
            ..Patch::default()
        };
        self.rows.update(name, &patch)
    }

    pub fn append(&mut self, name: &str, data: EventData) -> rusqlite::Result<()> {
        self.rows.append_event(name, &self.at, data)?;
        self.touch(name);
        Ok(())
    }

    pub fn touch(&mut self, name: &str) {
        self.touched.insert(name.to_owned());
    }

    pub fn notify(&mut self, name: &str, kind: AttentionKind, text: impl Into<String>) {
        let text = text.into();
        self.attention
            .push((name.to_owned(), Attention { kind, text }));
    }
}

impl Shared {
    pub fn new(deps: Deps) -> rusqlite::Result<Self> {
        Ok(Self {
            store: SessionStore::new(deps.db.clone())?,
            deps,
            changes: broadcast::Sender::new(256),
            leftovers_ended: watch::Sender::new(false),
            recovered: watch::Sender::new(false),
            inner: Mutex::default(),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` in one transaction and tells waiters, listeners and the notifier about it once it
    /// committed. `inner` is the held lock: change it only after this returned `Ok`.
    pub fn transact<T, E: From<rusqlite::Error>>(
        &self,
        inner: &Inner,
        f: impl FnOnce(&mut Tx<'_>) -> Result<T, E>,
    ) -> Result<T, E> {
        let (done, tell) = self.store.write(|rows| {
            let mut tx = Tx {
                rows,
                at: crate::time::now(),
                touched: BTreeSet::new(),
                changed: BTreeSet::new(),
                attention: Vec::new(),
            };
            let done = f(&mut tx)?;
            let plain = tx.changed.iter().map(|name| (name, None));
            let marked = tx.attention.iter().map(|(name, a)| (name, Some(a.clone())));
            let mut changes = Vec::new();
            for (name, attention) in plain.chain(marked) {
                let row = tx.row(name)?;
                changes.push(SessionChange {
                    name: row.name,
                    state: row.state,
                    updated_at: row.updated_at,
                    owner: row.owner,
                    attention,
                });
            }
            Ok::<_, E>((done, (tx.touched, changes)))
        })?;
        let (touched, changes) = tell;
        for change in changes {
            if let Some(Attention { kind, text }) = change.attention.clone() {
                let notifier = self.deps.notifier.clone();
                let session = change.name.clone();
                tokio::spawn(async move {
                    notifier
                        .notify(Notification {
                            session,
                            kind,
                            text,
                        })
                        .await;
                });
            }
            let _ = self.changes.send(change);
        }
        for name in touched {
            if let Some(waiter) = inner.waiters.get(&name) {
                waiter.send_replace(());
            }
        }
        Ok(done)
    }

    /// For steps that must not be skipped because the disk is full: an agent has already done or been told
    /// something. Tries until the database takes it. `None` when the session is gone or the engine stops.
    pub async fn insist<T>(&self, mut step: impl FnMut() -> rusqlite::Result<T>) -> Option<T> {
        let mut pause = FIRST_PAUSE;
        loop {
            match step() {
                Ok(done) => return Some(done),
                Err(rusqlite::Error::QueryReturnedNoRows) => return None,
                Err(err) => tracing::error!("could not write the database, trying again: {err}"),
            }
            if self.lock().stopped {
                return None;
            }
            sleep(pause).await;
            pause = (pause * 2).min(LONGEST_PAUSE);
        }
    }

    /// Held by a session's process until it is gone. Whoever takes it knows that no process of that
    /// session runs, so a conversation never has two.
    pub fn slot(&self, name: &str) -> Arc<AsyncMutex<()>> {
        let mut inner = self.lock();
        inner.slots.retain(|_, slot| Arc::strong_count(slot) > 1);
        inner.slots.entry(name.to_owned()).or_default().clone()
    }

    /// Returns once no process of the session is left.
    pub async fn gone(&self, name: &str) {
        drop(self.slot(name).lock_owned().await);
    }

    /// Everything that was or is running, for shutdown.
    pub fn slots(&self) -> Vec<Arc<AsyncMutex<()>>> {
        self.lock().slots.values().cloned().collect()
    }

    pub fn view(&self, name: &str) -> Result<SessionView> {
        self.store
            .read(|rows| Ok(rows.get(name)?.zip(Some(rows.queue_count(name)?))))?
            .map(|(row, queued)| view_of(&row, queued))
            .ok_or_else(|| not_found(name, &[]))
    }
}

/// Takes a process that was removed from `live` out of service. Its slot is freed once it is gone.
pub(super) fn retire(proc: Proc) {
    if let Some(Run { agent, slot }) = proc.run {
        tokio::spawn(async move {
            agent.close().await;
            drop(slot);
        });
    }
}

pub(super) fn view_of(row: &SessionRow, queued: u32) -> SessionView {
    SessionView {
        session: row.name.clone(),
        agent: row.agent.clone(),
        workspace: row.workspace.clone(),
        title: row.title.clone(),
        state: row.state,
        created_at: row.created_at.clone(),
        updated_at: row.updated_at.clone(),
        queued: (queued > 0).then_some(queued),
        unreachable: None,
    }
}

pub(super) fn not_found(name: &str, others: &[String]) -> Error {
    let known = if others.is_empty() {
        String::new()
    } else {
        format!(" Sessions: {}.", others.join(", "))
    };
    Error::new(
        ErrorCode::NotFound,
        format!("There is no session called {name}.{known}"),
    )
}

pub(super) fn closed(name: &str) -> Error {
    Error::new(
        ErrorCode::Closed,
        format!("{name} is closed. Start a new session instead."),
    )
}

pub(super) fn not_running(name: &str) -> Error {
    Error::new(ErrorCode::Busy, format!("{name} is not running."))
}
