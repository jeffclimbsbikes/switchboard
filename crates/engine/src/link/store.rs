//! Who this switchboard is paired with, in the database.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, Row, params};

use super::keys::KeyHash;
use crate::db::Db;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// It is controlled from here.
    Machine,
    /// It controls this one. At most one.
    Upstream,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Self::Machine => "machine",
            Self::Upstream => "upstream",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub name: String,
    pub address: String,
    pub key: KeyHash,
    pub owner: Option<String>,
    pub account: Option<String>,
    pub added_at: String,
    /// Whether the two have talked since the yes. Until then either side may have lost the other on the way.
    pub confirmed: bool,
}

pub fn migrate(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS link_peers (
            role TEXT NOT NULL CHECK (role IN ('machine', 'upstream')),
            name TEXT NOT NULL COLLATE NOCASE,
            address TEXT NOT NULL,
            key_hash TEXT NOT NULL,
            owner TEXT,
            account TEXT,
            added_at TEXT NOT NULL,
            PRIMARY KEY (role, name),
            UNIQUE (role, key_hash)
        );
        CREATE UNIQUE INDEX IF NOT EXISTS link_peers_one_upstream ON link_peers (role) WHERE role = 'upstream';
        CREATE TABLE IF NOT EXISTS link_above (key_hash TEXT PRIMARY KEY);
        CREATE TABLE IF NOT EXISTS link_port (one INTEGER PRIMARY KEY CHECK (one = 1), port INTEGER NOT NULL);",
    )?;
    let known = db.prepare("SELECT confirmed FROM link_peers").is_ok();
    if !known {
        db.execute_batch("ALTER TABLE link_peers ADD COLUMN confirmed INTEGER NOT NULL DEFAULT 1")?;
    }
    Ok(())
}

/// The port this machine was last found on, when the config names none.
pub fn port(db: &Db) -> rusqlite::Result<Option<u16>> {
    let conn = db.lock();
    let found = conn.query_row("SELECT port FROM link_port", [], |row| row.get(0));
    found.optional()
}

pub fn set_port(db: &Db, port: u16) -> rusqlite::Result<()> {
    db.lock().execute(
        "INSERT OR REPLACE INTO link_port (one, port) VALUES (1, ?)",
        [port],
    )?;
    Ok(())
}

/// The keys of those above the main one that the person here has been told about.
pub fn above(db: &Db) -> rusqlite::Result<HashSet<KeyHash>> {
    let conn = db.lock();
    let mut query = conn.prepare("SELECT key_hash FROM link_above")?;
    let rows = query.query_map([], |row| row.get::<_, String>(0))?;
    let keys: rusqlite::Result<Vec<String>> = rows.collect();
    Ok(keys?.iter().filter_map(|k| KeyHash::parse(k)).collect())
}

pub fn set_above(db: &Db, keys: &HashSet<KeyHash>) -> rusqlite::Result<()> {
    let mut conn = db.lock();
    let write = conn.transaction()?;
    write.execute("DELETE FROM link_above", [])?;
    for key in keys {
        write.execute(
            "INSERT INTO link_above (key_hash) VALUES (?)",
            params![key.to_string()],
        )?;
    }
    write.commit()
}

pub fn list(db: &Db, role: Role) -> rusqlite::Result<Vec<Peer>> {
    let read = |row: &Row<'_>| -> rusqlite::Result<Option<Peer>> {
        let key: String = row.get(2)?;
        let Some(key) = KeyHash::parse(&key) else {
            return Ok(None);
        };
        Ok(Some(Peer {
            name: row.get(0)?,
            address: row.get(1)?,
            key,
            owner: row.get(3)?,
            account: row.get(4)?,
            added_at: row.get(5)?,
            confirmed: row.get(6)?,
        }))
    };
    let conn = db.lock();
    let mut query = conn.prepare(
        "SELECT name, address, key_hash, owner, account, added_at, confirmed FROM link_peers
         WHERE role = ? ORDER BY added_at, name",
    )?;
    let rows = query.query_map([role.as_str()], read)?;
    rows.filter_map(Result::transpose).collect()
}

/// Adds it in place of those with the `old` keys, or changes nothing.
pub fn replace(db: &Db, role: Role, old: &[KeyHash], peer: &Peer) -> rusqlite::Result<()> {
    let mut conn = db.lock();
    let write = conn.transaction()?;
    for key in old {
        write.execute(
            "DELETE FROM link_peers WHERE role = ? AND key_hash = ?",
            params![role.as_str(), key.to_string()],
        )?;
    }
    write.execute(
        "INSERT INTO link_peers (role, name, address, key_hash, owner, account, added_at, confirmed)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            role.as_str(),
            peer.name,
            peer.address,
            peer.key.to_string(),
            peer.owner,
            peer.account,
            peer.added_at,
            peer.confirmed
        ],
    )?;
    write.commit()
}

pub fn add(db: &Db, role: Role, peer: &Peer) -> rusqlite::Result<()> {
    replace(db, role, &[], peer)
}

pub fn confirm(db: &Db, role: Role, key: KeyHash) -> rusqlite::Result<()> {
    db.lock().execute(
        "UPDATE link_peers SET confirmed = 1 WHERE role = ? AND key_hash = ?",
        params![role.as_str(), key.to_string()],
    )?;
    Ok(())
}

pub fn moved(db: &Db, key: KeyHash, address: &str) -> rusqlite::Result<()> {
    db.lock().execute(
        "UPDATE link_peers SET address = ? WHERE role = ? AND key_hash = ?",
        params![address, Role::Machine.as_str(), key.to_string()],
    )?;
    Ok(())
}

pub fn remove(db: &Db, role: Role, key: KeyHash) -> rusqlite::Result<()> {
    db.lock().execute(
        "DELETE FROM link_peers WHERE role = ? AND key_hash = ?",
        params![role.as_str(), key.to_string()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::keys::Identity;

    fn peer(name: &str) -> Peer {
        Peer {
            name: name.into(),
            address: "mini.local".into(),
            key: Identity::generate().unwrap().hash(),
            owner: None,
            account: Some("alex".into()),
            added_at: crate::time::now(),
            confirmed: false,
        }
    }

    #[test]
    fn a_pairing_from_before_is_kept_and_counts_as_confirmed() {
        let db = Db::in_memory().unwrap();
        let mini = peer("mini");
        db.lock()
            .execute_batch(
                "CREATE TABLE link_peers (role TEXT NOT NULL, name TEXT NOT NULL COLLATE NOCASE,
                    address TEXT NOT NULL, key_hash TEXT NOT NULL, owner TEXT, account TEXT,
                    added_at TEXT NOT NULL, PRIMARY KEY (role, name), UNIQUE (role, key_hash));",
            )
            .unwrap();
        db.lock()
            .execute(
                "INSERT INTO link_peers VALUES ('machine', 'mini', 'mini.local', ?, NULL, 'alex', ?)",
                params![mini.key.to_string(), mini.added_at],
            )
            .unwrap();
        migrate(&db.lock()).unwrap();
        migrate(&db.lock()).unwrap();
        let old = Peer {
            confirmed: true,
            ..mini
        };
        assert_eq!(list(&db, Role::Machine).unwrap(), [old]);
    }

    #[test]
    fn a_machine_takes_the_place_of_another_or_nothing_changes() {
        let db = Db::in_memory().unwrap();
        migrate(&db.lock()).unwrap();
        let (mini, studio, new) = (peer("mini"), peer("studio"), peer("Mini"));
        add(&db, Role::Machine, &mini).unwrap();
        add(&db, Role::Machine, &studio).unwrap();
        assert!(replace(&db, Role::Machine, &[studio.key], &new).is_err());
        assert_eq!(list(&db, Role::Machine).unwrap().len(), 2);
        replace(&db, Role::Machine, &[mini.key], &new).unwrap();
        confirm(&db, Role::Machine, new.key).unwrap();
        moved(&db, new.key, "192.0.2.9").unwrap();
        let now = list(&db, Role::Machine).unwrap();
        let now = now.iter().find(|p| p.key == new.key).unwrap();
        assert!(now.confirmed && now.address == "192.0.2.9" && now.name == "Mini");
        assert_eq!(port(&db).unwrap(), None);
        set_port(&db, 8789).unwrap();
        set_port(&db, 8790).unwrap();
        assert_eq!(port(&db).unwrap(), Some(8790));
    }

    #[test]
    fn keeps_machines_by_name_and_only_one_upstream() {
        let db = Db::in_memory().unwrap();
        migrate(&db.lock()).unwrap();
        migrate(&db.lock()).unwrap();
        let mini = peer("mini");
        add(&db, Role::Machine, &mini).unwrap();
        assert!(add(&db, Role::Machine, &peer("Mini")).is_err());
        assert!(
            add(
                &db,
                Role::Machine,
                &Peer {
                    name: "other".into(),
                    ..mini.clone()
                }
            )
            .is_err(),
            "one machine under two names"
        );
        add(&db, Role::Upstream, &peer("homeserver")).unwrap();
        assert!(add(&db, Role::Upstream, &peer("second")).is_err());
        assert_eq!(
            list(&db, Role::Machine).unwrap(),
            std::slice::from_ref(&mini)
        );
        remove(&db, Role::Machine, mini.key).unwrap();
        assert!(list(&db, Role::Machine).unwrap().is_empty());
        assert_eq!(list(&db, Role::Upstream).unwrap().len(), 1);
    }
}
