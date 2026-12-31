//! Who may sign in, and which account each one gets.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};

use anyhow::{Context, ensure};
use nix::unistd::User;
use rusqlite::params;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use tracing::warn;

use super::sign_in::SignIn;
use super::{config, engine_socket};
use crate::db::Db;

/// Requests one person can have open at once, streams included.
pub const OPEN_REQUESTS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    /// As [`config::email`] spells it.
    pub email: String,
    pub account: String,
    /// `None` while this computer has no such account.
    pub uid: Option<u32>,
    /// Where that account's engine listens.
    pub socket: PathBuf,
}

/// Looks the accounts up on this computer.
pub fn look_up(list: BTreeMap<String, String>) -> anyhow::Result<Vec<Person>> {
    list.into_iter()
        .map(|(email, account)| {
            let uid = User::from_name(&account)
                .with_context(|| format!("could not look up the account {account}"))?
                .map(|u| u.uid.as_raw());
            match uid {
                None => warn!(
                    "there is no account {account} on this computer; its person gets no answer"
                ),
                Some(uid) => check_uid(&account, uid, config::own_uid())?,
            }
            Ok(Person {
                socket: engine_socket(&account),
                email,
                account,
                uid,
            })
        })
        .collect()
}

pub(super) fn check_uid(account: &str, uid: u32, door: u32) -> anyhow::Result<()> {
    ensure!(
        uid != 0,
        "people: nobody can be given {account}, the administrator's account"
    );
    ensure!(
        uid != door,
        "people: nobody can be given {account}, the front door's own account"
    );
    Ok(())
}

/// The right to have one request open. Dropping it gives the place back.
#[derive(Debug)]
pub struct Pass {
    pub person: Person,
    /// Cancelled when the person was removed or their account changed.
    pub ended: CancellationToken,
    pub place: OwnedSemaphorePermit,
}

/// This person already has [`OPEN_REQUESTS`] open.
#[derive(Debug, PartialEq, Eq)]
pub struct Full;

struct Entry {
    person: Person,
    places: Arc<Semaphore>,
    ended: CancellationToken,
}

pub struct People {
    list: RwLock<HashMap<String, Entry>>,
    db: Db,
}

impl People {
    /// Nobody, until [`People::replace`].
    pub fn new(db: Db) -> anyhow::Result<Self> {
        db.lock().execute_batch(
            "CREATE TABLE IF NOT EXISTS door_people (
               email TEXT PRIMARY KEY, account TEXT NOT NULL, uid INTEGER
             );",
        )?;
        Ok(Self {
            list: RwLock::default(),
            db,
        })
    }

    pub fn allows(&self, email: &str) -> bool {
        config::email(email).is_some_and(|email| self.read().contains_key(&email))
    }

    /// `None` when the email is not listed. Listing and the end of a pass are decided together, so a request
    /// cannot slip in while its person is being removed.
    pub fn enter(&self, email: &str) -> Option<Result<Pass, Full>> {
        let email = config::email(email)?;
        let list = self.read();
        let entry = list.get(&email)?;
        Some(match entry.places.clone().try_acquire_owned() {
            Ok(place) => Ok(Pass {
                person: entry.person.clone(),
                ended: entry.ended.clone(),
                place,
            }),
            Err(_) => Err(Full),
        })
    }

    /// Makes `fresh` the list. Ends the open requests and the sign-ins of everyone who is gone or was given
    /// another account, compared with the list served last, before a restart too. Returns how many that were.
    pub fn replace(&self, fresh: Vec<Person>, sign_in: &dyn SignIn) -> anyhow::Result<usize> {
        self.swap(&fresh);

        let fresh: HashMap<&str, &Person> = fresh.iter().map(|p| (p.email.as_str(), p)).collect();
        let before = self.remembered()?;
        let mut ended = 0;
        for (email, (account, uid)) in &before {
            let same = fresh
                .get(email.as_str())
                .is_some_and(|p| p.account == *account && same_uid(p.uid, *uid));
            if !same {
                sign_in
                    .end(email)
                    .context("could not end the sign-ins of someone who was removed")?;
                ended += 1;
            }
        }

        let mut db = self.db.lock();
        let tx = db.transaction()?;
        tx.execute("DELETE FROM door_people", [])?;
        for p in fresh.values() {
            let known = before
                .get(&p.email)
                .filter(|(account, _)| *account == p.account)
                .and_then(|(_, uid)| *uid);
            tx.execute(
                "INSERT INTO door_people (email, account, uid) VALUES (?1, ?2, ?3)",
                params![p.email, p.account, p.uid.or(known)],
            )?;
        }
        tx.commit()?;
        Ok(ended)
    }

    fn swap(&self, fresh: &[Person]) {
        let mut list = self.list.write().unwrap_or_else(PoisonError::into_inner);
        let mut old = std::mem::take(&mut *list);
        for person in fresh {
            let stays = old.get(&person.email).is_some_and(|e| {
                e.person.account == person.account && same_uid(e.person.uid, person.uid)
            });
            let entry = match old.remove(&person.email) {
                Some(entry) if stays => Entry {
                    person: Person {
                        uid: person.uid.or(entry.person.uid),
                        ..person.clone()
                    },
                    ..entry
                },
                other => {
                    if let Some(moved) = other {
                        moved.ended.cancel();
                    }
                    Entry {
                        person: person.clone(),
                        places: Arc::new(Semaphore::new(OPEN_REQUESTS)),
                        ended: CancellationToken::new(),
                    }
                }
            };
            list.insert(person.email.clone(), entry);
        }
        for entry in old.into_values() {
            entry.ended.cancel();
        }
    }

    fn remembered(&self) -> anyhow::Result<HashMap<String, (String, Option<u32>)>> {
        let db = self.db.lock();
        let mut rows = db.prepare("SELECT email, account, uid FROM door_people")?;
        let list = rows
            .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
            .collect::<Result<_, _>>()?;
        Ok(list)
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, HashMap<String, Entry>> {
        self.list.read().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An account that cannot be looked up for a moment is not a different one.
fn same_uid(a: Option<u32>, b: Option<u32>) -> bool {
    a.is_none() || b.is_none() || a == b
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use axum::Router;
    use axum::response::{IntoResponse, Response};
    use http::request::Parts;

    use super::super::sign_in::Way;
    use super::*;

    #[derive(Default)]
    struct Ended(Mutex<Vec<String>>, bool);

    #[async_trait::async_trait]
    impl SignIn for Ended {
        async fn identify(&self, _: &Parts, _: Way) -> Option<String> {
            None
        }
        fn refuse(&self, _: &Parts, _: Way) -> Response {
            ().into_response()
        }
        fn routes(&self) -> Router {
            Router::new()
        }
        fn end(&self, email: &str) -> anyhow::Result<()> {
            ensure!(!self.1, "the disk is full");
            self.0.lock().unwrap().push(email.into());
            Ok(())
        }
    }

    impl Ended {
        fn take(&self) -> Vec<String> {
            let mut list = std::mem::take(&mut *self.0.lock().unwrap());
            list.sort();
            list
        }
    }

    fn person(name: &str, account: &str, uid: impl Into<Option<u32>>) -> Person {
        Person {
            email: format!("{name}@example.com"),
            account: account.into(),
            uid: uid.into(),
            socket: engine_socket(account),
        }
    }

    fn start(list: Vec<Person>) -> (People, Db) {
        let db = Db::in_memory().unwrap();
        let people = People::new(db.clone()).unwrap();
        people.replace(list, &Ended::default()).unwrap();
        (people, db)
    }

    #[test]
    fn removing_or_moving_someone_ends_only_what_is_theirs() {
        let (people, _) = start(vec![
            person("alex", "alex", 1),
            person("sam", "sam", 2),
            person("kim", "kim", 3),
        ]);
        let pass = |who: &str| {
            people
                .enter(&format!("{who}@example.com"))
                .unwrap()
                .unwrap()
        };
        let (alex, sam, kim) = (pass("alex"), pass("SAM"), pass("kim"));

        let ended = Ended::default();
        let fresh = vec![person("alex", "alex", 1), person("sam", "other", 4)];
        assert_eq!(people.replace(fresh, &ended).unwrap(), 2);

        assert_eq!(ended.take(), ["kim@example.com", "sam@example.com"]);
        assert!(!alex.ended.is_cancelled());
        assert!(sam.ended.is_cancelled());
        assert!(kim.ended.is_cancelled());
        assert!(people.enter("kim@example.com").is_none());
        assert!(!people.allows("kim@example.com"));
        let moved = pass("sam");
        assert_eq!(moved.person.account, "other");
        assert!(!moved.ended.is_cancelled());
    }

    #[test]
    fn a_change_while_the_door_was_off_counts_too() {
        let (_, db) = start(vec![person("alex", "alex", 1), person("sam", "sam", 2)]);
        let again = People::new(db).unwrap();
        let ended = Ended::default();
        // The account sam was deleted and made again: a different one with the same name.
        again
            .replace(vec![person("sam", "sam", 9)], &ended)
            .unwrap();
        assert_eq!(ended.take(), ["alex@example.com", "sam@example.com"]);
    }

    #[test]
    fn an_account_that_cannot_be_looked_up_for_a_moment_is_still_the_same_one() {
        let (people, _) = start(vec![person("alex", "alex", 1)]);
        let ended = Ended::default();
        people
            .replace(vec![person("alex", "alex", None)], &ended)
            .unwrap();
        people
            .replace(vec![person("alex", "alex", 1)], &ended)
            .unwrap();
        assert!(ended.take().is_empty());
        people
            .replace(vec![person("alex", "alex", None)], &ended)
            .unwrap();
        let pass = people.enter("alex@example.com").unwrap().unwrap();
        assert_eq!(pass.person.uid, Some(1));
        people
            .replace(vec![person("alex", "alex", 5)], &ended)
            .unwrap();
        assert_eq!(ended.take(), ["alex@example.com"]);
        assert!(pass.ended.is_cancelled());
    }

    #[test]
    fn sign_ins_that_could_not_be_ended_are_tried_again() {
        let (people, db) = start(vec![person("alex", "alex", 1)]);
        assert!(
            people
                .replace(vec![], &Ended(Mutex::default(), true))
                .is_err()
        );
        assert!(!people.allows("alex@example.com"));
        let ended = Ended::default();
        People::new(db).unwrap().replace(vec![], &ended).unwrap();
        assert_eq!(ended.take(), ["alex@example.com"]);
    }

    #[test]
    fn one_person_can_use_up_only_their_own_places() {
        let (people, _) = start(vec![person("alex", "alex", 1), person("sam", "sam", 2)]);
        let open: Vec<_> = (0..OPEN_REQUESTS)
            .map(|_| people.enter("alex@example.com").unwrap().unwrap())
            .collect();
        assert_eq!(people.enter("alex@example.com").unwrap().unwrap_err(), Full);
        assert!(people.enter("sam@example.com").unwrap().is_ok());
        drop(open);
        assert!(people.enter("alex@example.com").unwrap().is_ok());
    }

    #[test]
    fn nobody_is_given_the_administrator_or_the_door() {
        assert!(check_uid("root", 0, 900).is_err());
        assert!(check_uid("switchboard-door", 900, 900).is_err());
        assert!(check_uid("alex", 501, 900).is_ok());
        let root = BTreeMap::from([("alex@example.com".to_owned(), "root".to_owned())]);
        assert!(look_up(root).is_err());
    }
}
