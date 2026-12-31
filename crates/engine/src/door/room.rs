//! Who gets how many of the door's connections. A connection counts for a person from the moment their request is
//! known to be theirs until its answer was written to the client. All others, new, idle or from strangers, share one
//! part: when that is full the oldest of them makes room, so nobody can keep others out by holding on.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio_util::sync::CancellationToken;

/// Connections without a signed-in request on them.
pub const WAITING: usize = 512;
/// Connections of one person.
pub const EACH: usize = 64;

/// This person's connections are all in use.
#[derive(Debug, PartialEq, Eq)]
pub struct Full;

#[derive(Clone)]
pub struct Room(Arc<Inner>);

struct Inner {
    waiting: usize,
    each: usize,
    open: Mutex<Open>,
}

#[derive(Default)]
struct Open {
    /// Counts up, for ids and for who came first.
    next: u64,
    connections: HashMap<u64, Connection>,
}

struct Connection {
    /// Whose request was on it last.
    person: Option<String>,
    state: State,
    since: u64,
    hangup: CancellationToken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Waiting,
    /// A signed-in request is being answered.
    Busy,
    /// The answer is complete, but the client has not taken all of it.
    Writing,
}

impl Room {
    pub fn new(waiting: usize, each: usize) -> Self {
        Self(Arc::new(Inner {
            waiting,
            each,
            open: Mutex::default(),
        }))
    }

    /// A new connection. It is gone from the room when the returned value is dropped.
    pub fn arrive(&self) -> Arrived {
        let mut open = self.lock();
        let id = open.tick();
        let hangup = CancellationToken::new();
        open.connections.insert(
            id,
            Connection {
                person: None,
                state: State::Waiting,
                since: id,
                hangup: hangup.clone(),
            },
        );
        open.make_room(self.0.waiting);
        Arrived(Seat {
            room: self.clone(),
            id,
            hangup,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Open> {
        self.0.open.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Open {
    fn tick(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn make_room(&mut self, most: usize) {
        let waiting = |c: &&Connection| c.state == State::Waiting;
        if self.connections.values().filter(waiting).count() > most {
            self.drop_oldest(|_| true);
        }
    }

    /// Hangs up on the one that has been waiting longest.
    fn drop_oldest(&mut self, which: impl Fn(&Connection) -> bool) -> bool {
        let oldest = self
            .connections
            .iter()
            .filter(|(_, c)| c.state == State::Waiting && which(c))
            .min_by_key(|(_, c)| c.since)
            .map(|(id, _)| *id);
        match oldest.and_then(|id| self.connections.remove(&id)) {
            Some(connection) => {
                connection.hangup.cancel();
                true
            }
            None => false,
        }
    }
}

pub struct Arrived(Seat);

impl Arrived {
    pub fn seat(&self) -> &Seat {
        &self.0
    }
}

impl Drop for Arrived {
    fn drop(&mut self) {
        self.0.room.lock().connections.remove(&self.0.id);
    }
}

/// In every request: the connection it came in on.
#[derive(Clone)]
pub struct Seat {
    room: Room,
    id: u64,
    hangup: CancellationToken,
}

impl Seat {
    /// Drops the connection, whatever state it is in.
    pub fn hang_up(&self) {
        self.hangup.cancel();
    }

    pub async fn hung_up(&self) {
        self.hangup.cancelled().await;
    }

    /// The request on this connection is from `person`. Of the ones they left open, the oldest makes room.
    pub fn claim(&self, person: &str) -> Result<Place, Full> {
        let mut open = self.room.lock();
        let theirs = |c: &Connection| c.person.as_deref() == Some(person);
        let others = open
            .connections
            .iter()
            .filter(|(id, c)| **id != self.id && theirs(c))
            .count();
        // This connection may be theirs too, and is not the one to drop.
        if let Some(own) = open.connections.get_mut(&self.id) {
            own.state = State::Busy;
        }
        if others >= self.room.0.each && !open.drop_oldest(theirs) {
            self.set(&mut open, State::Waiting);
            return Err(Full);
        }
        // Already hung up on: there is nobody to answer.
        let own = open.connections.get_mut(&self.id).ok_or(Full)?;
        own.person = Some(person.to_owned());
        Ok(Place(self.clone()))
    }

    /// Everything handed to the connection so far was written.
    pub fn written(&self) {
        let mut open = self.room.lock();
        let state = open.connections.get(&self.id).map(|c| c.state);
        if state == Some(State::Writing) {
            self.set(&mut open, State::Waiting);
            open.make_room(self.room.0.waiting);
        }
    }

    fn set(&self, open: &mut Open, state: State) {
        let since = open.tick();
        if let Some(connection) = open.connections.get_mut(&self.id) {
            connection.state = state;
            connection.since = since;
        }
    }
}

/// Held while a person's request is being answered. After that the connection stays theirs until the answer is
/// written.
pub struct Place(Seat);

impl Drop for Place {
    fn drop(&mut self) {
        let mut open = self.0.room.lock();
        self.0.set(&mut open, State::Writing);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gone(arrived: &Arrived) -> bool {
        arrived.seat().hangup.is_cancelled()
    }

    #[test]
    fn the_oldest_waiting_connection_makes_room_and_a_busy_one_never_does() {
        let room = Room::new(2, 9);
        let busy = room.arrive();
        let place = busy.seat().claim("alex");
        let (first, second, third) = (room.arrive(), room.arrive(), room.arrive());
        assert_eq!(
            [&busy, &first, &second, &third].map(gone),
            [false, true, false, false]
        );

        // Answered, but the client has not taken it: still not waiting.
        drop(place);
        let fourth = room.arrive();
        assert_eq!(
            [&busy, &second, &third, &fourth].map(gone),
            [false, true, false, false]
        );
        busy.seat().written();
        assert_eq!([&busy, &third, &fourth].map(gone), [false, true, false]);
    }

    #[test]
    fn a_person_never_has_more_than_their_share() {
        let room = Room::new(100, 2);
        let (a, b, c) = (room.arrive(), room.arrive(), room.arrive());
        let first = a.seat().claim("alex").ok().unwrap();
        let _second = b.seat().claim("alex").ok().unwrap();
        assert!(c.seat().claim("alex").is_err());
        assert!(c.seat().claim("sam").is_ok());

        drop(first);
        assert!(
            room.arrive().seat().claim("alex").is_err(),
            "not written yet"
        );
        a.seat().written();
        let d = room.arrive();
        let _third = d.seat().claim("alex").ok().unwrap();
        assert!(gone(&a), "the one they left open makes room");
        assert!(!gone(&b));
    }

    #[test]
    fn a_connection_serves_one_request_after_the_other() {
        let room = Room::new(1, 1);
        let a = room.arrive();
        for person in ["alex", "alex", "sam", "alex"] {
            drop(a.seat().claim(person).ok().unwrap());
            a.seat().written();
        }
        assert!(!gone(&a));
        drop(a);
        assert!(room.lock().connections.is_empty());
    }
}
