//! A machine's session changes, numbered, with the last ones kept for a main one that lost its connection.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::broadcast;

use super::wire::{EVENT_LIMIT, shorten};
use crate::api::SessionChange;
use crate::types::SessionState;

pub const KEPT: usize = 500;
const QUIET: Duration = Duration::from_secs(2);
const TEXT_LIMIT: usize = 4_000;

#[derive(Debug, Clone)]
pub enum Event {
    /// Ready to send: `id`, `event` and `data` lines.
    Session(Arc<str>),
    /// Where someone who never listened before comes in, ready to send.
    Start(Arc<str>),
    /// Something was missed here: read everything again.
    Resync,
    /// This machine is no longer controlled by whoever is listening.
    Removed,
    /// Its agents, workspaces, accounts or the machines below changed: read everything again.
    Changed,
}

struct Inner {
    kept: VecDeque<(u64, Arc<str>)>,
    n: u64,
    /// Everything up to here may be missing from `kept`.
    lost: u64,
    last: HashMap<String, (SessionState, Instant)>,
}

/// Chatty updates (the same state again) are thinned to one every two seconds per session; attention never is.
pub struct Events {
    pub boot: String,
    size: usize,
    inner: Mutex<Inner>,
    out: broadcast::Sender<Event>,
}

pub fn parse_id(id: &str) -> Option<(&str, u64)> {
    let (boot, n) = id.split_once(':')?;
    let good = (1..=64).contains(&boot.len())
        && boot.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    good.then_some((boot, n.parse().ok()?))
}

impl Events {
    pub fn new(size: usize) -> Self {
        Self {
            boot: uuid::Uuid::new_v4().to_string(),
            size,
            inner: Mutex::new(Inner {
                kept: VecDeque::new(),
                n: 0,
                lost: 0,
                last: HashMap::new(),
            }),
            out: broadcast::channel(size.max(16)).0,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn push(&self, mut change: SessionChange) {
        let now = Instant::now();
        let mut inner = self.lock();
        if change.attention.is_none()
            && inner.last.get(&change.name).is_some_and(|(state, at)| {
                *state == change.state && now.duration_since(*at) < QUIET
            })
        {
            return;
        }
        if inner.last.len() >= 1_000 {
            inner
                .last
                .retain(|_, (_, at)| now.duration_since(*at) < QUIET);
        }
        if let Some(attention) = &mut change.attention {
            attention.text = shorten(&attention.text, TEXT_LIMIT).into_owned();
        }
        let Ok(data) = serde_json::to_string(&change) else {
            return;
        };
        if data.len() >= EVENT_LIMIT / 2 {
            drop(inner);
            return self.gap();
        }
        inner.last.insert(change.name, (change.state, now));
        inner.n += 1;
        let n = inner.n;
        let frame: Arc<str> =
            format!("id: {}:{n}\nevent: session\ndata: {data}\n\n", self.boot).into();
        inner.kept.push_back((n, frame.clone()));
        if inner.kept.len() > self.size
            && let Some((dropped, _)) = inner.kept.pop_front()
        {
            inner.lost = dropped;
        }
        // Under the lock, so that `subscribe` sees each event exactly once.
        let _ = self.out.send(Event::Session(frame));
    }

    /// Changes were lost before they got here; nobody can catch up from what is kept.
    pub fn gap(&self) {
        let mut inner = self.lock();
        inner.kept.clear();
        inner.n += 1;
        inner.lost = inner.n;
        let _ = self.out.send(Event::Resync);
    }

    /// Not kept: whoever connects anew reads everything anyway.
    pub fn changed(&self) {
        let _inner = self.lock();
        let _ = self.out.send(Event::Changed);
    }

    pub fn removed(&self) {
        let _inner = self.lock();
        let _ = self.out.send(Event::Removed);
    }

    /// What came after `last_id`, or one `Resync` when that cannot be told, and everything from now on. Someone
    /// who last listened before this engine started has missed all it kept since then, too.
    pub fn subscribe(
        &self,
        last_id: Option<&str>,
    ) -> (VecDeque<Event>, broadcast::Receiver<Event>) {
        let inner = self.lock();
        let live = self.out.subscribe();
        let missed = match last_id.map(parse_id) {
            None => {
                let frame = format!(
                    "id: {}:{}\nevent: start\ndata: {{}}\n\n",
                    self.boot, inner.n
                );
                VecDeque::from([Event::Start(frame.into())])
            }
            Some(Some((boot, n))) if boot == self.boot && n >= inner.lost && n <= inner.n => inner
                .kept
                .iter()
                .filter(|(kept, _)| *kept > n)
                .map(|(_, frame)| Event::Session(frame.clone()))
                .collect(),
            Some(Some((boot, _))) if boot != self.boot => [Event::Resync]
                .into_iter()
                .chain(inner.kept.iter().map(|(_, f)| Event::Session(f.clone())))
                .collect(),
            Some(_) => VecDeque::from([Event::Resync]),
        };
        (missed, live)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{Attention, AttentionKind};

    fn change(name: &str, state: SessionState, attention: bool) -> SessionChange {
        SessionChange {
            name: name.into(),
            state,
            updated_at: "2026-01-01T00:00:00.000Z".into(),
            owner: None,
            attention: attention.then(|| Attention {
                kind: AttentionKind::Done,
                text: "x".into(),
            }),
        }
    }

    fn numbers(missed: &VecDeque<Event>) -> Vec<u64> {
        missed
            .iter()
            .map(|e| match e {
                Event::Session(frame) | Event::Start(frame) => {
                    let id = frame.lines().next().unwrap().strip_prefix("id: ");
                    parse_id(id.unwrap()).unwrap().1
                }
                _ => 0,
            })
            .collect()
    }

    #[test]
    fn replays_what_was_missed_and_says_so_when_it_cannot() {
        let events = Events::new(3);
        for i in 0..5 {
            events.push(change(&format!("s{i}"), SessionState::Idle, true));
        }
        let since = |n: u64| numbers(&events.subscribe(Some(&format!("{}:{n}", events.boot))).0);
        assert_eq!(since(3), [4, 5]);
        assert_eq!(since(2), [3, 4, 5]);
        assert_eq!(since(5), [0; 0]);
        assert_eq!(since(1), [0], "too old");
        assert_eq!(since(9), [0], "never sent");
        let restarted = numbers(&events.subscribe(Some("other:2")).0);
        assert_eq!(restarted, [0, 3, 4, 5], "all of it is new to them");
        assert_eq!(numbers(&events.subscribe(Some("junk")).0), [0]);
        assert_eq!(numbers(&events.subscribe(None).0), [5], "only where it is");
        events.gap();
        assert_eq!(since(5), [0]);
        assert_eq!(since(6), [0; 0]);
    }

    #[test]
    fn thins_repeats_but_never_attention_or_a_new_state() {
        let events = Events::new(10);
        let (_, mut live) = events.subscribe(None);
        events.push(change("otter", SessionState::Working, false));
        events.push(change("otter", SessionState::Working, false));
        events.push(change("otter", SessionState::Working, true));
        events.push(change("otter", SessionState::Idle, false));
        let mut seen = 0;
        while live.try_recv().is_ok() {
            seen += 1;
        }
        assert_eq!(seen, 3);
    }
}
