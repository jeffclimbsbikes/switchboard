//! The machines this switchboard controls and whether each is online, for telling every one about the others.

use tokio::sync::watch;

use super::Sibling;
use super::keys::KeyHash;

pub struct Roster(watch::Sender<Vec<(KeyHash, Sibling)>>);

impl Default for Roster {
    fn default() -> Self {
        Self(watch::Sender::new(Vec::new()))
    }
}

impl Roster {
    pub fn join(&self, key: KeyHash, name: String) {
        self.0.send_modify(|all| {
            all.push((
                key,
                Sibling {
                    name,
                    online: false,
                },
            ));
            all.sort_by(|(_, a), (_, b)| a.name.cmp(&b.name));
        });
    }

    pub fn leave(&self, key: KeyHash) {
        self.0.send_modify(|all| all.retain(|(k, _)| *k != key));
    }

    /// Of one that has left, nothing is noted.
    pub fn online(&self, key: KeyHash, online: bool) {
        self.0.send_if_modified(|all| {
            let known = all.iter_mut().find(|(k, _)| *k == key);
            known.is_some_and(|(_, s)| std::mem::replace(&mut s.online, online) != online)
        });
    }

    pub fn follow(&self, key: KeyHash) -> Others {
        Others {
            key,
            all: self.0.subscribe(),
        }
    }
}

/// What one machine is told.
pub struct Others {
    key: KeyHash,
    all: watch::Receiver<Vec<(KeyHash, Sibling)>>,
}

impl Others {
    pub fn now(&mut self) -> Vec<Sibling> {
        let all = self.all.borrow_and_update();
        let others = all.iter().filter(|(key, _)| *key != self.key);
        others.map(|(_, s)| s.clone()).collect()
    }

    pub async fn changed(&mut self) {
        if self.all.changed().await.is_err() {
            std::future::pending().await
        }
    }
}
