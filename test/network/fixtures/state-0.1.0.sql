PRAGMA foreign_keys=OFF;
BEGIN TRANSACTION;
CREATE TABLE sessions (
      name TEXT PRIMARY KEY,
      agent TEXT NOT NULL,
      workspace TEXT NOT NULL,
      cwd TEXT NOT NULL,
      model TEXT,
      title TEXT NOT NULL,
      state TEXT NOT NULL,
      agent_session_id TEXT,
      pending TEXT,
      created_at TEXT NOT NULL,
      updated_at TEXT NOT NULL,
      last_activity TEXT,
      owner TEXT
    , carry_on INTEGER NOT NULL DEFAULT 0, state_since TEXT, turns INTEGER NOT NULL DEFAULT 0, cost_usd REAL NOT NULL DEFAULT 0, tokens_input INTEGER NOT NULL DEFAULT 0, tokens_output INTEGER NOT NULL DEFAULT 0, tokens_cache_read INTEGER NOT NULL DEFAULT 0, tokens_cache_write INTEGER NOT NULL DEFAULT 0);
INSERT INTO sessions VALUES('prairie','claude','ws','/home/alex/ws',NULL,'Plain','idle','355569e5-4266-4486-aec7-cfa3f0794cf0',NULL,'2026-12-31T22:08:50.097Z','2026-12-31T22:08:50.156Z','turn 2','alex@example.com',0,'2026-12-31T22:08:50.156Z',2,0.0,0,0,0,0);
INSERT INTO sessions VALUES('coral','claude','ws','/home/alex/ws',NULL,'Asking','waiting','f1457854-7658-4463-8936-5c00361ab92f','{"id":"2833ee9a-2514-4e22-a21a-1c80f56584ea","kind":"question","questions":[{"question":"Which one?","options":[{"label":"A"},{"label":"B"}],"multiSelect":false}]}','2026-12-31T22:08:50.183Z','2026-12-31T22:08:50.200Z','asked: Which one?','alex@example.com',0,'2026-12-31T22:08:50.200Z',0,0.0,0,0,0,0);
INSERT INTO sessions VALUES('alder','claude','ws','/home/alex/ws',NULL,'Closed','closed','cf384c08-a275-49c8-9d6c-1c56d22cbc1d',NULL,'2026-12-31T22:08:50.216Z','2026-12-31T22:08:50.254Z','old work Attached files (saved in inbox/ in your workspace): - inbox/20261231-220850-note.txt (unknown type, 5 B, uploaded)','alex@example.com',0,'2026-12-31T22:08:50.254Z',1,0.0,0,0,0,0);
CREATE TABLE events (
      session TEXT NOT NULL,
      seq INTEGER NOT NULL,
      at TEXT NOT NULL,
      kind TEXT NOT NULL,
      data TEXT NOT NULL,
      PRIMARY KEY (session, seq)
    );
INSERT INTO events VALUES('prairie',1,'2026-12-31T22:08:50.104Z','session','{"type":"session","agentSessionId":"355569e5-4266-4486-aec7-cfa3f0794cf0"}');
INSERT INTO events VALUES('prairie',2,'2026-12-31T22:08:50.107Z','prompt','{"type":"prompt","text":"reply kept across the upgrade"}');
INSERT INTO events VALUES('prairie',3,'2026-12-31T22:08:50.118Z','text','{"type":"text","text":"kept across the upgrade"}');
INSERT INTO events VALUES('prairie',4,'2026-12-31T22:08:50.127Z','turn_end','{"type":"turn_end","stopReason":"end_turn","result":"kept across the upgrade"}');
INSERT INTO events VALUES('prairie',5,'2026-12-31T22:08:50.141Z','prompt','{"type":"prompt","text":"count"}');
INSERT INTO events VALUES('prairie',6,'2026-12-31T22:08:50.151Z','text','{"type":"text","text":"turn 2"}');
INSERT INTO events VALUES('prairie',7,'2026-12-31T22:08:50.170Z','turn_end','{"type":"turn_end","stopReason":"end_turn","result":"turn 2"}');
INSERT INTO events VALUES('coral',1,'2026-12-31T22:08:50.192Z','session','{"type":"session","agentSessionId":"f1457854-7658-4463-8936-5c00361ab92f"}');
INSERT INTO events VALUES('coral',2,'2026-12-31T22:08:50.196Z','prompt','{"type":"prompt","text":"ask Which one? | A | B"}');
INSERT INTO events VALUES('coral',3,'2026-12-31T22:08:50.203Z','request','{"type":"request","request":{"id":"2833ee9a-2514-4e22-a21a-1c80f56584ea","kind":"question","questions":[{"question":"Which one?","options":[{"label":"A"},{"label":"B"}],"multiSelect":false}]}}');
INSERT INTO events VALUES('alder',1,'2026-12-31T22:08:50.221Z','session','{"type":"session","agentSessionId":"cf384c08-a275-49c8-9d6c-1c56d22cbc1d"}');
INSERT INTO events VALUES('alder',2,'2026-12-31T22:08:50.224Z','prompt','{"type":"prompt","text":"reply old work\n\nAttached files (saved in inbox/ in your workspace):\n- inbox/20261231-220850-note.txt (unknown type, 5 B, uploaded)"}');
INSERT INTO events VALUES('alder',3,'2026-12-31T22:08:50.232Z','text','{"type":"text","text":"old work\n\nAttached files (saved in inbox/ in your workspace):\n- inbox/20261231-220850-note.txt (unknown type, 5 B, uploaded)"}');
INSERT INTO events VALUES('alder',4,'2026-12-31T22:08:50.241Z','turn_end','{"type":"turn_end","stopReason":"end_turn","result":"old work\n\nAttached files (saved in inbox/ in your workspace):\n- inbox/20261231-220850-note.txt (unknown type, 5 B, uploaded)"}');
INSERT INTO events VALUES('alder',5,'2026-12-31T22:08:50.258Z','note','{"type":"note","text":"session closed"}');
CREATE TABLE subagents (
      id TEXT PRIMARY KEY,
      session_id TEXT NOT NULL,
      description TEXT NOT NULL,
      agent_type TEXT,
      model TEXT,
      status TEXT NOT NULL,
      started_at TEXT NOT NULL,
      ended_at TEXT
    );
CREATE TABLE queued_messages (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      session TEXT NOT NULL,
      text TEXT NOT NULL,
      at TEXT NOT NULL
    );
CREATE TABLE agent_processes (
      session TEXT PRIMARY KEY,
      pid INTEGER NOT NULL,
      server INTEGER NOT NULL,
      started_at TEXT NOT NULL
    );
CREATE TABLE agent_defaults (
      agent TEXT PRIMARY KEY,
      model TEXT NOT NULL,
      updated_at TEXT NOT NULL,
      updated_by TEXT
    );
CREATE TABLE bench_boards (
      board TEXT PRIMARY KEY,
      published TEXT,
      fetched_at TEXT NOT NULL,
      rows TEXT NOT NULL
    );
CREATE TABLE usage_turns (
        session TEXT NOT NULL,
        agent TEXT NOT NULL,
        at TEXT NOT NULL,
        cost_usd REAL NOT NULL,
        input INTEGER NOT NULL,
        output INTEGER NOT NULL,
        cache_read INTEGER NOT NULL,
        cache_write INTEGER NOT NULL
      );
CREATE TABLE usage_state (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE oauth_clients (
      client_id TEXT PRIMARY KEY, name TEXT NOT NULL, redirect_uris TEXT NOT NULL, created_at INTEGER NOT NULL
    );
INSERT INTO oauth_clients VALUES('KTzYMnT8LYA8Noe6zezbdQ','Claude','["https://claude.ai/api/mcp/auth_callback"]',1798754930017);
CREATE TABLE oauth_pending (
      id TEXT PRIMARY KEY, client_id TEXT NOT NULL, redirect_uri TEXT NOT NULL, state TEXT, challenge TEXT NOT NULL,
      resource TEXT NOT NULL, scope TEXT NOT NULL, email TEXT NOT NULL, csrf TEXT NOT NULL, expires_at INTEGER NOT NULL
    );
CREATE TABLE oauth_codes (
      hash TEXT PRIMARY KEY, client_id TEXT NOT NULL, redirect_uri TEXT NOT NULL, challenge TEXT NOT NULL,
      resource TEXT NOT NULL, scope TEXT NOT NULL, email TEXT NOT NULL, family TEXT NOT NULL,
      used INTEGER NOT NULL DEFAULT 0, expires_at INTEGER NOT NULL
    );
INSERT INTO oauth_codes VALUES('fe56b5bdaf623e35d3a0e92de08efa4b2735d294d0881dbef6309cd0cd9df522','KTzYMnT8LYA8Noe6zezbdQ','https://claude.ai/api/mcp/auth_callback','y7lB5AL-IQ8whs5XKQO-x3NOX_AtZqi_LfM7QPFtBV4','http://127.0.0.1:8787/mcp','mcp offline_access','alex@example.com','QCiuKV7PQqTBTcZ9',1,1798754990030);
CREATE TABLE oauth_tokens (
      hash TEXT PRIMARY KEY, kind TEXT NOT NULL, family TEXT NOT NULL, client_id TEXT NOT NULL, email TEXT NOT NULL,
      resource TEXT NOT NULL, scope TEXT NOT NULL, used INTEGER NOT NULL DEFAULT 0, revoked INTEGER NOT NULL DEFAULT 0,
      created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL
    );
INSERT INTO oauth_tokens VALUES('94ac4334bd9d1f89bf380787837d60f2a9370233331b7e43c1f2465eb0fb6a1a','access','QCiuKV7PQqTBTcZ9','KTzYMnT8LYA8Noe6zezbdQ','alex@example.com','http://127.0.0.1:8787/mcp','mcp offline_access',0,0,1798754930035,1798758530035);
INSERT INTO oauth_tokens VALUES('3fda2f3429ba3ca9ecbc2d51a6f13612deae66f6284aef1a6ea015a38c648179','refresh','QCiuKV7PQqTBTcZ9','KTzYMnT8LYA8Noe6zezbdQ','alex@example.com','http://127.0.0.1:8787/mcp','mcp offline_access',0,0,1798754930035,1801346930035);
DELETE FROM sqlite_sequence;
CREATE INDEX subagents_session ON subagents (session_id, status);
CREATE INDEX queued_messages_session ON queued_messages (session, id);
CREATE INDEX usage_turns_at ON usage_turns (at);
CREATE INDEX oauth_tokens_family ON oauth_tokens (family);
COMMIT;
