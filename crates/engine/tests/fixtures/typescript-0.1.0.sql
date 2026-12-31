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
INSERT INTO sessions VALUES('idle','fake','main','/tmp','b','count','idle','144f0a84-1ff0-4b5c-b42b-09fbd35c9d30',NULL,'2026-12-31T22:06:18.064Z','2026-12-31T22:06:18.066Z','turn 1','sam@example.com',0,'2026-12-31T22:06:18.066Z',1,0.0,0,0,0,0);
INSERT INTO sessions VALUES('paid','paid','main','/tmp',NULL,'do it','idle','cc544281-e681-48f1-8737-830fde8c191b',NULL,'2026-12-31T22:06:18.067Z','2026-12-31T22:06:18.069Z',NULL,'sam@example.com',0,'2026-12-31T22:06:18.069Z',1,0.5,100,20,50,10);
INSERT INTO sessions VALUES('working','fake','main','/tmp','b','slow 600000','working','028de034-4d6d-4c00-954f-a8dd76cead70',NULL,'2026-12-31T22:06:18.070Z','2026-12-31T22:06:18.071Z','running: sleeping','sam@example.com',0,'2026-12-31T22:06:18.070Z',0,0.0,0,0,0,0);
INSERT INTO sessions VALUES('asked','fake','main','/tmp','b','ask which colour? | red |','waiting','3844ce14-cce2-4ec0-8ba7-ae7db12458ef','{"id":"2e788f07-4f02-42e1-b33c-eb028b58d85d","kind":"question","questions":[{"question":"which colour?","options":[{"label":"red"},{"label":"blue"}],"multiSelect":false}]}','2026-12-31T22:06:18.134Z','2026-12-31T22:06:18.135Z','asked: which colour?','sam@example.com',0,'2026-12-31T22:06:18.135Z',0,0.0,0,0,0,0);
INSERT INTO sessions VALUES('approving','fake','main','/tmp','b','approve deploy','waiting','5c1fefa5-27be-4cc7-98fc-19af87622063','{"id":"86a3977e-8d43-4f35-ab4c-d1f3185dbc68","kind":"approval","tool":"deploy","summary":"run deploy","options":[{"id":"allow","label":"Allow","kind":"allow_once"},{"id":"always","label":"Always allow","kind":"allow_always"},{"id":"deny","label":"Deny","kind":"reject_once"}]}','2026-12-31T22:06:18.136Z','2026-12-31T22:06:18.137Z','wants approval: deploy — run deploy','sam@example.com',0,'2026-12-31T22:06:18.137Z',0,0.0,0,0,0,0);
INSERT INTO sessions VALUES('answered','fake','main','/tmp','b','approve deploy','idle','93f56328-f9fd-4326-8af6-b2b61f1954a0',NULL,'2026-12-31T22:06:18.137Z','2026-12-31T22:06:18.140Z','denied deploy','sam@example.com',0,'2026-12-31T22:06:18.140Z',1,0.0,0,0,0,0);
INSERT INTO sessions VALUES('held','fake','main','/tmp','b','slow 600000','idle','5029588a-c103-4e38-9c78-a53e1ed5a6d0',NULL,'2026-12-31T22:06:18.140Z','2026-12-31T22:06:18.203Z','stopped','sam@example.com',0,'2026-12-31T22:06:18.203Z',1,0.0,0,0,0,0);
INSERT INTO sessions VALUES('background','fake','main','/tmp','b','bgsubagent 600000','idle','f8307f28-dcf4-4501-a46d-8d899803f40b',NULL,'2026-12-31T22:06:18.204Z','2026-12-31T22:06:18.205Z','launched','sam@example.com',0,'2026-12-31T22:06:18.205Z',1,0.0,0,0,0,0);
INSERT INTO sessions VALUES('failed','fake','main','/tmp','b','crash','failed','fe718536-3f38-4bc7-923b-2672d1dfbee0',NULL,'2026-12-31T22:06:18.206Z','2026-12-31T22:06:18.207Z','error: fake agent crashed','sam@example.com',0,'2026-12-31T22:06:18.207Z',0,0.0,0,0,0,0);
INSERT INTO sessions VALUES('closed','fake','main','/tmp','b','count','closed','23fcbd22-ebcc-4432-bcc7-894d25931290',NULL,'2026-12-31T22:06:18.208Z','2026-12-31T22:06:18.210Z','turn 1','sam@example.com',0,'2026-12-31T22:06:18.210Z',1,0.0,0,0,0,0);
CREATE TABLE events (
      session TEXT NOT NULL,
      seq INTEGER NOT NULL,
      at TEXT NOT NULL,
      kind TEXT NOT NULL,
      data TEXT NOT NULL,
      PRIMARY KEY (session, seq)
    );
INSERT INTO events VALUES('idle',1,'2026-12-31T22:06:18.065Z','session','{"type":"session","agentSessionId":"144f0a84-1ff0-4b5c-b42b-09fbd35c9d30"}');
INSERT INTO events VALUES('idle',2,'2026-12-31T22:06:18.065Z','prompt','{"type":"prompt","text":"count"}');
INSERT INTO events VALUES('idle',3,'2026-12-31T22:06:18.066Z','text','{"type":"text","text":"turn 1"}');
INSERT INTO events VALUES('idle',4,'2026-12-31T22:06:18.067Z','turn_end','{"type":"turn_end","stopReason":"end_turn","result":"turn 1"}');
INSERT INTO events VALUES('paid',1,'2026-12-31T22:06:18.068Z','session','{"type":"session","agentSessionId":"cc544281-e681-48f1-8737-830fde8c191b"}');
INSERT INTO events VALUES('paid',2,'2026-12-31T22:06:18.068Z','prompt','{"type":"prompt","text":"do it"}');
INSERT INTO events VALUES('paid',3,'2026-12-31T22:06:18.069Z','turn_end','{"type":"turn_end","stopReason":"end_turn","result":"done","costUsd":0.5,"tokens":{"input":100,"output":20,"cacheRead":50,"cacheWrite":10}}');
INSERT INTO events VALUES('working',1,'2026-12-31T22:06:18.070Z','session','{"type":"session","agentSessionId":"028de034-4d6d-4c00-954f-a8dd76cead70"}');
INSERT INTO events VALUES('working',2,'2026-12-31T22:06:18.070Z','prompt','{"type":"prompt","text":"slow 600000"}');
INSERT INTO events VALUES('working',3,'2026-12-31T22:06:18.071Z','tool','{"type":"tool","id":"slow-1","title":"sleeping","status":"running"}');
INSERT INTO events VALUES('asked',1,'2026-12-31T22:06:18.134Z','session','{"type":"session","agentSessionId":"3844ce14-cce2-4ec0-8ba7-ae7db12458ef"}');
INSERT INTO events VALUES('asked',2,'2026-12-31T22:06:18.134Z','prompt','{"type":"prompt","text":"ask which colour? | red | blue"}');
INSERT INTO events VALUES('asked',3,'2026-12-31T22:06:18.135Z','request','{"type":"request","request":{"id":"2e788f07-4f02-42e1-b33c-eb028b58d85d","kind":"question","questions":[{"question":"which colour?","options":[{"label":"red"},{"label":"blue"}],"multiSelect":false}]}}');
INSERT INTO events VALUES('approving',1,'2026-12-31T22:06:18.136Z','session','{"type":"session","agentSessionId":"5c1fefa5-27be-4cc7-98fc-19af87622063"}');
INSERT INTO events VALUES('approving',2,'2026-12-31T22:06:18.136Z','prompt','{"type":"prompt","text":"approve deploy"}');
INSERT INTO events VALUES('approving',3,'2026-12-31T22:06:18.137Z','request','{"type":"request","request":{"id":"86a3977e-8d43-4f35-ab4c-d1f3185dbc68","kind":"approval","tool":"deploy","summary":"run deploy","options":[{"id":"allow","label":"Allow","kind":"allow_once"},{"id":"always","label":"Always allow","kind":"allow_always"},{"id":"deny","label":"Deny","kind":"reject_once"}]}}');
INSERT INTO events VALUES('answered',1,'2026-12-31T22:06:18.137Z','session','{"type":"session","agentSessionId":"93f56328-f9fd-4326-8af6-b2b61f1954a0"}');
INSERT INTO events VALUES('answered',2,'2026-12-31T22:06:18.138Z','prompt','{"type":"prompt","text":"approve deploy"}');
INSERT INTO events VALUES('answered',3,'2026-12-31T22:06:18.138Z','request','{"type":"request","request":{"id":"c398f420-3030-486c-8365-9748020f4b9d","kind":"approval","tool":"deploy","summary":"run deploy","options":[{"id":"allow","label":"Allow","kind":"allow_once"},{"id":"always","label":"Always allow","kind":"allow_always"},{"id":"deny","label":"Deny","kind":"reject_once"}]}}');
INSERT INTO events VALUES('answered',4,'2026-12-31T22:06:18.139Z','answer','{"type":"answer","requestId":"c398f420-3030-486c-8365-9748020f4b9d","text":"no, too risky"}');
INSERT INTO events VALUES('answered',5,'2026-12-31T22:06:18.139Z','text','{"type":"text","text":"denied deploy"}');
INSERT INTO events VALUES('answered',6,'2026-12-31T22:06:18.140Z','turn_end','{"type":"turn_end","stopReason":"end_turn","result":"denied deploy"}');
INSERT INTO events VALUES('held',1,'2026-12-31T22:06:18.140Z','session','{"type":"session","agentSessionId":"5029588a-c103-4e38-9c78-a53e1ed5a6d0"}');
INSERT INTO events VALUES('held',2,'2026-12-31T22:06:18.141Z','prompt','{"type":"prompt","text":"slow 600000"}');
INSERT INTO events VALUES('held',3,'2026-12-31T22:06:18.141Z','tool','{"type":"tool","id":"slow-1","title":"sleeping","status":"running"}');
INSERT INTO events VALUES('held',4,'2026-12-31T22:06:18.204Z','turn_end','{"type":"turn_end","stopReason":"cancelled"}');
INSERT INTO events VALUES('background',1,'2026-12-31T22:06:18.204Z','session','{"type":"session","agentSessionId":"f8307f28-dcf4-4501-a46d-8d899803f40b"}');
INSERT INTO events VALUES('background',2,'2026-12-31T22:06:18.204Z','prompt','{"type":"prompt","text":"bgsubagent 600000"}');
INSERT INTO events VALUES('background',3,'2026-12-31T22:06:18.205Z','text','{"type":"text","text":"launched"}');
INSERT INTO events VALUES('background',4,'2026-12-31T22:06:18.206Z','turn_end','{"type":"turn_end","stopReason":"end_turn","result":"launched"}');
INSERT INTO events VALUES('failed',1,'2026-12-31T22:06:18.207Z','session','{"type":"session","agentSessionId":"fe718536-3f38-4bc7-923b-2672d1dfbee0"}');
INSERT INTO events VALUES('failed',2,'2026-12-31T22:06:18.207Z','prompt','{"type":"prompt","text":"crash"}');
INSERT INTO events VALUES('failed',3,'2026-12-31T22:06:18.208Z','error','{"type":"error","message":"fake agent crashed","fatal":true}');
INSERT INTO events VALUES('closed',1,'2026-12-31T22:06:18.208Z','session','{"type":"session","agentSessionId":"23fcbd22-ebcc-4432-bcc7-894d25931290"}');
INSERT INTO events VALUES('closed',2,'2026-12-31T22:06:18.209Z','prompt','{"type":"prompt","text":"count"}');
INSERT INTO events VALUES('closed',3,'2026-12-31T22:06:18.209Z','text','{"type":"text","text":"turn 1"}');
INSERT INTO events VALUES('closed',4,'2026-12-31T22:06:18.209Z','turn_end','{"type":"turn_end","stopReason":"end_turn","result":"turn 1"}');
INSERT INTO events VALUES('closed',5,'2026-12-31T22:06:18.210Z','note','{"type":"note","text":"session closed"}');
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
INSERT INTO subagents VALUES('background:bg-1','background','survey the repo','Explore','fake-small','running','2026-12-31T22:06:18.205Z',NULL);
CREATE TABLE queued_messages (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      session TEXT NOT NULL,
      text TEXT NOT NULL,
      at TEXT NOT NULL
    );
INSERT INTO queued_messages VALUES(1,'working','reply first','2026-12-31T22:06:18.133Z');
INSERT INTO queued_messages VALUES(2,'working','reply second','2026-12-31T22:06:18.133Z');
INSERT INTO queued_messages VALUES(3,'held','reply held back','2026-12-31T22:06:18.202Z');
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
INSERT INTO agent_defaults VALUES('fake','b','2026-12-31T22:06:18.063Z','sam@example.com');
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
INSERT INTO usage_turns VALUES('paid','paid','2026-12-31T22:06:18.069Z',0.5,100,20,50,10);
CREATE TABLE usage_state (key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT INTO usage_state VALUES('claude_plan','{"windows":{"five_hour":{"status":"allowed","seenAt":"2026-12-31T22:06:18.068Z","source":"session","utilization":0.34,"resetsAt":"2026-11-14T13:00:00.000Z"}},"lastEventAt":"2026-12-31T22:06:18.068Z","unavailable":false}');
INSERT INTO sqlite_sequence VALUES('queued_messages',3);
CREATE INDEX subagents_session ON subagents (session_id, status);
CREATE INDEX queued_messages_session ON queued_messages (session, id);
CREATE INDEX usage_turns_at ON usage_turns (at);
COMMIT;
