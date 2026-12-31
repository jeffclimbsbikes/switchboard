//! Clients, codes and tokens, in the tables of `src/http/auth/store.ts` so sign-ins survive the change of
//! engine. Only hashes of codes and tokens are stored. Times are milliseconds.

use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, OptionalExtension, Result, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::db::Db;

pub(super) const ACCESS_TTL_MS: i64 = 3_600_000;
const REFRESH_TTL_MS: i64 = 30 * 86_400_000;
const CODE_TTL_MS: i64 = 60_000;
const PENDING_TTL_MS: i64 = 600_000;
const UNUSED_CLIENT_TTL_MS: i64 = 86_400_000;
const MAX_CLIENTS: i64 = 1_000;
const MAX_PENDING: i64 = 1_000;

#[derive(Debug, Clone)]
pub(super) struct Client {
    pub id: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
}

#[derive(Debug, Clone)]
pub(super) struct Pending {
    pub client_id: String,
    pub redirect_uri: String,
    pub state: Option<String>,
    pub challenge: String,
    pub resource: String,
    pub scope: String,
    pub email: String,
    pub csrf: String,
}

#[derive(Debug, Clone)]
pub(super) struct CodeGrant {
    pub client_id: String,
    pub redirect_uri: String,
    pub challenge: String,
    pub resource: String,
    pub scope: String,
    pub email: String,
}

pub(super) struct TokenPair {
    pub access: String,
    pub refresh: String,
    pub scope: String,
}

pub(super) struct Access {
    pub email: String,
    pub resource: String,
}

/// One connected client, as `switchboard grants` prints it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub family: String,
    pub client_id: String,
    pub client_name: Option<String>,
    pub email: String,
    pub created_at: String,
    pub expires_at: String,
}

pub(super) fn hex_sha256(value: &str) -> String {
    Sha256::digest(value.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) fn random_token(bytes: usize) -> std::io::Result<String> {
    use base64::Engine;
    let mut buffer = vec![0; bytes];
    SystemRandom::new()
        .fill(&mut buffer)
        .map_err(|_| std::io::Error::other("no random numbers from the system"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buffer))
}

fn token(bytes: usize) -> Result<String> {
    random_token(bytes).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

pub fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS oauth_clients (
          client_id TEXT PRIMARY KEY, name TEXT NOT NULL, redirect_uris TEXT NOT NULL, created_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS oauth_pending (
          id TEXT PRIMARY KEY, client_id TEXT NOT NULL, redirect_uri TEXT NOT NULL, state TEXT, challenge TEXT NOT NULL,
          resource TEXT NOT NULL, scope TEXT NOT NULL, email TEXT NOT NULL, csrf TEXT NOT NULL, expires_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS oauth_codes (
          hash TEXT PRIMARY KEY, client_id TEXT NOT NULL, redirect_uri TEXT NOT NULL, challenge TEXT NOT NULL,
          resource TEXT NOT NULL, scope TEXT NOT NULL, email TEXT NOT NULL, family TEXT NOT NULL,
          used INTEGER NOT NULL DEFAULT 0, expires_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS oauth_tokens (
          hash TEXT PRIMARY KEY, kind TEXT NOT NULL, family TEXT NOT NULL, client_id TEXT NOT NULL, email TEXT NOT NULL,
          resource TEXT NOT NULL, scope TEXT NOT NULL, used INTEGER NOT NULL DEFAULT 0, revoked INTEGER NOT NULL DEFAULT 0,
          created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS oauth_tokens_family ON oauth_tokens (family);",
    )
}

pub(super) fn sweep(db: &Db, now: i64) -> Result<()> {
    let conn = db.lock();
    for table in ["oauth_pending", "oauth_codes", "oauth_tokens"] {
        conn.execute(&format!("DELETE FROM {table} WHERE expires_at < ?1"), [now])?;
    }
    Ok(())
}

/// Registers a client, after dropping those nobody ever used. When there are very many, the oldest
/// without a grant give way; false only if every one has a grant or a consent under way.
pub(super) fn register(db: &Db, client: &Client, now: i64) -> Result<bool> {
    let conn = db.lock();
    conn.execute(
        "DELETE FROM oauth_clients WHERE created_at < ?1
           AND client_id NOT IN (SELECT client_id FROM oauth_tokens)
           AND client_id NOT IN (SELECT client_id FROM oauth_pending)
           AND client_id NOT IN (SELECT client_id FROM oauth_codes)",
        [now - UNUSED_CLIENT_TTL_MS],
    )?;
    conn.execute(
        "DELETE FROM oauth_clients WHERE client_id IN (
           SELECT client_id FROM oauth_clients
             WHERE client_id NOT IN (SELECT client_id FROM oauth_tokens)
               AND client_id NOT IN (SELECT client_id FROM oauth_pending)
               AND client_id NOT IN (SELECT client_id FROM oauth_codes)
             ORDER BY created_at, rowid
             LIMIT MAX(0, (SELECT COUNT(*) FROM oauth_clients) - ?1))",
        [MAX_CLIENTS - 1],
    )?;
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM oauth_clients", [], |r| r.get(0))?;
    if count >= MAX_CLIENTS {
        return Ok(false);
    }
    let uris = serde_json::Value::from(client.redirect_uris.clone()).to_string();
    conn.execute(
        "INSERT OR REPLACE INTO oauth_clients VALUES (?1, ?2, ?3, ?4)",
        params![client.id, client.name, uris, now],
    )?;
    Ok(true)
}

pub(super) fn find_client(db: &Db, id: &str) -> Result<Option<Client>> {
    db.lock()
        .query_row(
            "SELECT name, redirect_uris FROM oauth_clients WHERE client_id = ?1",
            [id],
            |r| {
                Ok(Client {
                    id: id.to_string(),
                    name: r.get(0)?,
                    redirect_uris: serde_json::from_str(&r.get::<_, String>(1)?)
                        .unwrap_or_default(),
                })
            },
        )
        .optional()
}

/// Whether any code or token was ever handed to this client and is still kept.
pub(super) fn client_has_grants(db: &Db, id: &str) -> Result<bool> {
    db.lock().query_row(
        "SELECT EXISTS (SELECT 1 FROM oauth_codes WHERE client_id = ?1)
             OR EXISTS (SELECT 1 FROM oauth_tokens WHERE client_id = ?1)",
        [id],
        |r| r.get(0),
    )
}

/// Returns the id of the new pending authorization. The oldest give way when there are very many.
pub(super) fn create_pending(db: &Db, p: &Pending, now: i64) -> Result<String> {
    let id = token(16)?;
    let conn = db.lock();
    conn.execute(
        "DELETE FROM oauth_pending WHERE id IN
           (SELECT id FROM oauth_pending ORDER BY expires_at DESC LIMIT -1 OFFSET ?1)",
        [MAX_PENDING - 1],
    )?;
    conn.execute(
        "INSERT INTO oauth_pending VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            id,
            p.client_id,
            p.redirect_uri,
            p.state,
            p.challenge,
            p.resource,
            p.scope,
            p.email,
            p.csrf,
            now + PENDING_TTL_MS
        ],
    )?;
    Ok(id)
}

pub(super) fn find_pending(db: &Db, id: &str, now: i64) -> Result<Option<Pending>> {
    db.lock()
        .query_row(
            "SELECT client_id, redirect_uri, state, challenge, resource, scope, email, csrf
             FROM oauth_pending WHERE id = ?1 AND expires_at >= ?2",
            params![id, now],
            |r| {
                Ok(Pending {
                    client_id: r.get(0)?,
                    redirect_uri: r.get(1)?,
                    state: r.get(2)?,
                    challenge: r.get(3)?,
                    resource: r.get(4)?,
                    scope: r.get(5)?,
                    email: r.get(6)?,
                    csrf: r.get(7)?,
                })
            },
        )
        .optional()
}

pub(super) fn delete_pending(db: &Db, id: &str) -> Result<bool> {
    Ok(db
        .lock()
        .execute("DELETE FROM oauth_pending WHERE id = ?1", [id])?
        == 1)
}

pub(super) fn issue_code(db: &Db, p: &Pending, now: i64) -> Result<String> {
    let code = token(32)?;
    let family = token(12)?;
    db.lock().execute(
        "INSERT INTO oauth_codes VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9)",
        params![
            hex_sha256(&code),
            p.client_id,
            p.redirect_uri,
            p.challenge,
            p.resource,
            p.scope,
            p.email,
            family,
            now + CODE_TTL_MS
        ],
    )?;
    Ok(code)
}

fn revoke_family(conn: &Connection, family: &str) -> Result<()> {
    conn.execute(
        "UPDATE oauth_tokens SET revoked = 1 WHERE family = ?1",
        [family],
    )?;
    Ok(())
}

fn issue(conn: &Connection, family: &str, grant: &CodeGrant, now: i64) -> Result<TokenPair> {
    let pair = TokenPair {
        access: token(32)?,
        refresh: token(32)?,
        scope: grant.scope.clone(),
    };
    for (value, kind, ttl) in [
        (&pair.access, "access", ACCESS_TTL_MS),
        (&pair.refresh, "refresh", REFRESH_TTL_MS),
    ] {
        conn.execute(
            "INSERT INTO oauth_tokens VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, 0, ?8, ?9)",
            params![
                hex_sha256(value),
                kind,
                family,
                grant.client_id,
                grant.email,
                grant.resource,
                grant.scope,
                now,
                now + ttl
            ],
        )?;
    }
    Ok(pair)
}

/// Spends a code and, when `proof` accepts its grant, issues tokens for it, all under one lock so that a
/// replay cannot slip between the two. A code used twice takes its tokens with it.
pub(super) fn redeem_code(
    db: &Db,
    code: &str,
    now: i64,
    proof: impl FnOnce(&CodeGrant) -> bool,
) -> Result<Option<TokenPair>> {
    let hash = hex_sha256(code);
    let mut conn = db.lock();
    let tx = conn.transaction()?;
    let row = tx
        .query_row(
            "SELECT client_id, redirect_uri, challenge, resource, scope, email, family, used, expires_at
             FROM oauth_codes WHERE hash = ?1",
            [&hash],
            |r| {
                Ok((
                    CodeGrant {
                        client_id: r.get(0)?,
                        redirect_uri: r.get(1)?,
                        challenge: r.get(2)?,
                        resource: r.get(3)?,
                        scope: r.get(4)?,
                        email: r.get(5)?,
                    },
                    r.get::<_, String>(6)?,
                    r.get::<_, bool>(7)?,
                    r.get::<_, i64>(8)?,
                ))
            },
        )
        .optional()?;
    let Some((grant, family, used, expires)) = row else {
        return Ok(None);
    };
    let mut pair = None;
    if used {
        revoke_family(&tx, &family)?;
    } else if expires >= now {
        tx.execute("UPDATE oauth_codes SET used = 1 WHERE hash = ?1", [&hash])?;
        if proof(&grant) {
            pair = Some(issue(&tx, &family, &grant, now)?);
        }
    }
    tx.commit()?;
    Ok(pair)
}

/// Rotates a refresh token. Replaying a spent one ends the whole grant.
pub(super) fn refresh(
    db: &Db,
    refresh: &str,
    client_id: &str,
    now: i64,
    allowed: impl FnOnce(&str) -> bool,
) -> Result<Option<TokenPair>> {
    let hash = hex_sha256(refresh);
    let mut conn = db.lock();
    let tx = conn.transaction()?;
    let row = tx
        .query_row(
            "SELECT client_id, email, resource, scope, family, used OR revoked, expires_at
             FROM oauth_tokens WHERE hash = ?1 AND kind = 'refresh'",
            [&hash],
            |r| {
                Ok((
                    CodeGrant {
                        client_id: r.get(0)?,
                        redirect_uri: String::new(),
                        challenge: String::new(),
                        email: r.get(1)?,
                        resource: r.get(2)?,
                        scope: r.get(3)?,
                    },
                    r.get::<_, String>(4)?,
                    r.get::<_, bool>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            },
        )
        .optional()?;
    let Some((grant, family, spent, expires)) = row else {
        return Ok(None);
    };
    if grant.client_id != client_id {
        return Ok(None);
    }
    let mut pair = None;
    if spent {
        revoke_family(&tx, &family)?;
    } else if expires >= now && allowed(&grant.email) {
        tx.execute("UPDATE oauth_tokens SET used = 1 WHERE hash = ?1", [&hash])?;
        pair = Some(issue(&tx, &family, &grant, now)?);
    }
    tx.commit()?;
    Ok(pair)
}

pub(super) fn verify_access(db: &Db, token: &str, now: i64) -> Result<Option<Access>> {
    db.lock()
        .query_row(
            "SELECT email, resource FROM oauth_tokens
             WHERE hash = ?1 AND kind = 'access' AND revoked = 0 AND expires_at >= ?2",
            params![hex_sha256(token), now],
            |r| {
                Ok(Access {
                    email: r.get(0)?,
                    resource: r.get(1)?,
                })
            },
        )
        .optional()
}

/// Signs every client out; returns how many tokens that ended.
pub fn revoke_all(db: &Db) -> Result<usize> {
    let conn = db.lock();
    migrate(&conn)?;
    conn.execute("UPDATE oauth_tokens SET revoked = 1 WHERE revoked = 0", [])
}

/// Signs one person out: their tokens, and any code or consent still on its way to becoming one.
pub fn revoke_email(db: &Db, email: &str) -> Result<usize> {
    let conn = db.lock();
    migrate(&conn)?;
    conn.execute(
        "DELETE FROM oauth_pending WHERE lower(email) = lower(?1)",
        [email],
    )?;
    conn.execute(
        "DELETE FROM oauth_codes WHERE lower(email) = lower(?1)",
        [email],
    )?;
    conn.execute(
        "UPDATE oauth_tokens SET revoked = 1 WHERE revoked = 0 AND lower(email) = lower(?1)",
        [email],
    )
}

/// Signs out everyone `allowed` no longer lets in.
pub fn revoke_others(db: &Db, allowed: &dyn Fn(&str) -> bool) -> Result<()> {
    let emails: Vec<String> = {
        let conn = db.lock();
        migrate(&conn)?;
        let mut query = conn.prepare(
            "SELECT email FROM oauth_tokens WHERE revoked = 0
             UNION SELECT email FROM oauth_codes UNION SELECT email FROM oauth_pending",
        )?;
        let rows = query.query_map([], |r| r.get(0))?;
        rows.collect::<Result<_>>()?
    };
    for email in emails.iter().filter(|e| !allowed(&e.to_ascii_lowercase())) {
        revoke_email(db, email)?;
    }
    Ok(())
}

pub fn list_grants(db: &Db) -> Result<Vec<Grant>> {
    list_grants_at(db, jiff::Timestamp::now().as_millisecond())
}

pub(crate) fn list_grants_at(db: &Db, now: i64) -> Result<Vec<Grant>> {
    let iso = |ms| {
        jiff::Timestamp::from_millisecond(ms)
            .map(crate::time::iso)
            .unwrap_or_default()
    };
    let conn = db.lock();
    migrate(&conn)?;
    let mut statement = conn.prepare(
        "SELECT t.family, t.client_id, t.email, MIN(t.created_at) AS created_at, MAX(t.expires_at), c.name
         FROM oauth_tokens t LEFT JOIN oauth_clients c ON c.client_id = t.client_id
         WHERE t.revoked = 0 AND t.expires_at >= ?1
         GROUP BY t.family ORDER BY created_at DESC",
    )?;
    let rows = statement.query_map([now], |r| {
        Ok(Grant {
            family: r.get(0)?,
            client_id: r.get(1)?,
            email: r.get(2)?,
            created_at: iso(r.get(3)?),
            expires_at: iso(r.get(4)?),
            client_name: r.get(5)?,
        })
    })?;
    rows.collect()
}
