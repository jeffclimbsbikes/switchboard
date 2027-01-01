//! Who this switchboard is paired with, in the database.

use std::collections::HashSet;

use rusqlite::{Connection, Row, params};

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
        CREATE TABLE IF NOT EXISTS link_above (key_hash TEXT PRIMARY KEY);",
    )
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
        }))
    };
    let conn = db.lock();
    let mut query = conn.prepare(
        "SELECT name, address, key_hash, owner, account, added_at FROM link_peers
         WHERE role = ? ORDER BY added_at, name",
    )?;
    let rows = query.query_map([role.as_str()], read)?;
    rows.filter_map(Result::transpose).collect()
}

pub fn add(db: &Db, role: Role, peer: &Peer) -> rusqlite::Result<()> {
    db.lock().execute(
        "INSERT INTO link_peers (role, name, address, key_hash, owner, account, added_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![
            role.as_str(),
            peer.name,
            peer.address,
            peer.key.to_string(),
            peer.owner,
            peer.account,
            peer.added_at
        ],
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
        }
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
