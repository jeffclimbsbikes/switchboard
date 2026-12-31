//! The names of this machine's own sessions, live and archived. No other machine's session goes by one of them
//! without the machine's name in front.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use crate::api::{Caller, Core};
use crate::core::archive::{INDEX, read_index};

pub struct Names {
    live: HashSet<String>,
    past: Arc<HashSet<String>>,
}

impl Names {
    pub fn contains(&self, name: &str) -> bool {
        self.live.contains(name) || self.past.contains(name)
    }

    pub fn all(&self) -> impl Iterator<Item = &String> {
        self.live.iter().chain(self.past.iter())
    }
}

/// The index only ever grows, so its size and time tell whether it was read already.
type Stamp = (u64, Option<SystemTime>);

pub struct OwnNames {
    core: Arc<dyn Core>,
    archive: Option<PathBuf>,
    past: Mutex<(Stamp, Arc<HashSet<String>>)>,
}

impl OwnNames {
    pub fn new(core: Arc<dyn Core>, archive: Option<PathBuf>) -> Self {
        Self {
            core,
            archive,
            past: Mutex::default(),
        }
    }

    pub fn live(&self) -> HashSet<String> {
        let list = self.core.list(None, &Caller::owner());
        list.into_iter().map(|s| s.view.session).collect()
    }

    /// Live ones first: a session is in the archive before it leaves the list.
    pub fn read(&self) -> Names {
        Names {
            live: self.live(),
            past: self.past(),
        }
    }

    fn past(&self) -> Arc<HashSet<String>> {
        let Some(dir) = &self.archive else {
            return Arc::default();
        };
        let stamp =
            std::fs::metadata(dir.join(INDEX)).map_or((0, None), |m| (m.len(), m.modified().ok()));
        let mut past = self.past.lock().unwrap_or_else(PoisonError::into_inner);
        if past.0 != stamp {
            let entries = read_index(dir).into_iter();
            // History finds an archived session by its id, too.
            let names = entries.flat_map(|e| [e.id(), e.session]).collect();
            *past = (stamp, Arc::new(names));
        }
        past.1.clone()
    }
}
