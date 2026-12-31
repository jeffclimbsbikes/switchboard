import type { Db } from "../db.js";
import type { DriverEvent } from "../drivers/driver.js";
import type {
  PendingRequest,
  SessionState,
  SubagentCounts,
  SubagentInfo,
  SubagentStatus,
  TokenUsage,
  UsageTotals,
} from "../types.js";
import type { AgentProcess } from "./leftovers.js";

export type StoredEventData =
  | DriverEvent
  | { type: "prompt"; text: string }
  | { type: "note"; text: string }
  | { type: "answer"; requestId: string; text: string };

export interface SessionRow {
  name: string;
  agent: string;
  workspace: string;
  cwd: string;
  model?: string;
  title: string;
  owner?: string;
  state: SessionState;
  agentSessionId?: string;
  pending?: PendingRequest;
  createdAt: string;
  updatedAt: string;
  /** When the session entered its current `state`. */
  stateSince?: string;
  lastActivity?: string;
  /** Set when a restart cut the session's work short; recovery continues it on the next start. */
  carryOn?: boolean;
  /** Running totals; always set on rows read from the store. */
  usage?: UsageTotals;
}

export interface SessionPatch {
  title?: string;
  state?: SessionState;
  agentSessionId?: string;
  pending?: PendingRequest | null;
  updatedAt?: string;
  lastActivity?: string;
  carryOn?: boolean;
}

export interface QueuedRow {
  id: number;
  session: string;
  text: string;
  at: string;
}

export interface StoredEvent {
  session: string;
  seq: number;
  at: string;
  data: StoredEventData;
}

type Raw = Record<string, unknown>;

export function migrate(db: Db): void {
  db.exec(`
    CREATE TABLE IF NOT EXISTS sessions (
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
    );
    CREATE TABLE IF NOT EXISTS events (
      session TEXT NOT NULL,
      seq INTEGER NOT NULL,
      at TEXT NOT NULL,
      kind TEXT NOT NULL,
      data TEXT NOT NULL,
      PRIMARY KEY (session, seq)
    );
    CREATE TABLE IF NOT EXISTS subagents (
      id TEXT PRIMARY KEY,
      session_id TEXT NOT NULL,
      description TEXT NOT NULL,
      agent_type TEXT,
      model TEXT,
      status TEXT NOT NULL,
      started_at TEXT NOT NULL,
      ended_at TEXT
    );
    CREATE INDEX IF NOT EXISTS subagents_session ON subagents (session_id, status);
    CREATE TABLE IF NOT EXISTS queued_messages (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      session TEXT NOT NULL,
      text TEXT NOT NULL,
      at TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS queued_messages_session ON queued_messages (session, id);
    CREATE TABLE IF NOT EXISTS agent_processes (
      session TEXT PRIMARY KEY,
      pid INTEGER NOT NULL,
      server INTEGER NOT NULL,
      started_at TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS agent_defaults (
      agent TEXT PRIMARY KEY,
      model TEXT NOT NULL,
      updated_at TEXT NOT NULL,
      updated_by TEXT
    );
    CREATE TABLE IF NOT EXISTS bench_boards (
      board TEXT PRIMARY KEY,
      published TEXT,
      fetched_at TEXT NOT NULL,
      rows TEXT NOT NULL
    );
  `);
  const columns = db.prepare("PRAGMA table_info(sessions)").all();
  if (!columns.some((c) => c.name === "owner")) db.exec("ALTER TABLE sessions ADD COLUMN owner TEXT");
  if (!columns.some((c) => c.name === "carry_on")) {
    db.exec("ALTER TABLE sessions ADD COLUMN carry_on INTEGER NOT NULL DEFAULT 0");
  }
  if (!columns.some((c) => c.name === "state_since")) {
    db.exec("ALTER TABLE sessions ADD COLUMN state_since TEXT");
    db.exec("UPDATE sessions SET state_since = updated_at");
  }
  for (const [column, type] of USAGE_COLUMNS) {
    if (!columns.some((c) => c.name === column)) {
      db.exec(`ALTER TABLE sessions ADD COLUMN ${column} ${type} NOT NULL DEFAULT 0`);
    }
  }
}

const USAGE_COLUMNS = [
  ["turns", "INTEGER"],
  ["cost_usd", "REAL"],
  ["tokens_input", "INTEGER"],
  ["tokens_output", "INTEGER"],
  ["tokens_cache_read", "INTEGER"],
  ["tokens_cache_write", "INTEGER"],
] as const;

function toRow(r: Raw): SessionRow {
  return {
    name: r.name as string,
    agent: r.agent as string,
    workspace: r.workspace as string,
    cwd: r.cwd as string,
    ...(r.model != null && { model: r.model as string }),
    title: r.title as string,
    ...(r.owner != null && { owner: r.owner as string }),
    state: r.state as SessionState,
    ...(r.agent_session_id != null && { agentSessionId: r.agent_session_id as string }),
    ...(r.pending != null && { pending: JSON.parse(r.pending as string) as PendingRequest }),
    createdAt: r.created_at as string,
    updatedAt: r.updated_at as string,
    ...(r.state_since != null && { stateSince: r.state_since as string }),
    ...(r.last_activity != null && { lastActivity: r.last_activity as string }),
    ...(r.carry_on === 1 && { carryOn: true }),
    usage: {
      turns: r.turns as number,
      costUsd: r.cost_usd as number,
      input: r.tokens_input as number,
      output: r.tokens_output as number,
      cacheRead: r.tokens_cache_read as number,
      cacheWrite: r.tokens_cache_write as number,
    },
  };
}

const COLUMNS = {
  title: "title",
  state: "state",
  agentSessionId: "agent_session_id",
  pending: "pending",
  updatedAt: "updated_at",
  lastActivity: "last_activity",
  carryOn: "carry_on",
} as const;

function toQueued(r: Raw): QueuedRow {
  return { id: Number(r.id), session: r.session as string, text: r.text as string, at: r.at as string };
}

function toEvent(session: string, r: Raw): StoredEvent {
  return {
    session,
    seq: r.seq as number,
    at: r.at as string,
    data: JSON.parse(r.data as string) as StoredEventData,
  };
}

/** Everything that makes a session resumable on another machine: its row, event log and queued messages. */
export interface SessionBundle {
  row: SessionRow;
  events: { seq: number; at: string; data: StoredEventData }[];
  queue: { at: string; text: string }[];
}

export class SessionStore {
  /** Called with the session name after a row is created or updated. */
  onWrite?: (name: string) => void;

  constructor(private readonly db: Db) {
    migrate(db);
  }

  bundle(name: string): SessionBundle | undefined {
    const row = this.get(name);
    if (!row) return undefined;
    return {
      row,
      events: this.eventsAfter(name, 0).map((e) => ({ seq: e.seq, at: e.at, data: e.data })),
      queue: this.queue(name).map((q) => ({ at: q.at, text: q.text })),
    };
  }

  /** Inserts a session moved from another store, keeping event seqs, usage totals and timestamps. */
  insertBundle(bundle: SessionBundle): void {
    const { row, events, queue } = bundle;
    this.db.exec("BEGIN");
    try {
      this.create(row);
      this.db
        .prepare(
          `UPDATE sessions SET turns = ?, cost_usd = ?, tokens_input = ?, tokens_output = ?,
           tokens_cache_read = ?, tokens_cache_write = ? WHERE name = ?`,
        )
        .run(
          row.usage?.turns ?? 0,
          row.usage?.costUsd ?? 0,
          row.usage?.input ?? 0,
          row.usage?.output ?? 0,
          row.usage?.cacheRead ?? 0,
          row.usage?.cacheWrite ?? 0,
          row.name,
        );
      const insert = this.db.prepare(
        "INSERT INTO events (session, seq, at, kind, data) VALUES (?, ?, ?, ?, ?)",
      );
      for (const e of events) insert.run(row.name, e.seq, e.at, e.data.type, JSON.stringify(e.data));
      for (const q of queue) this.enqueue(row.name, q.text, q.at);
      this.db.exec("COMMIT");
    } catch (err) {
      this.db.exec("ROLLBACK");
      throw err;
    }
  }

  create(row: SessionRow): void {
    this.db
      .prepare(
        `INSERT INTO sessions (name, agent, workspace, cwd, model, title, state, agent_session_id, pending, created_at, updated_at, last_activity, owner, state_since)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        row.name,
        row.agent,
        row.workspace,
        row.cwd,
        row.model ?? null,
        row.title,
        row.state,
        row.agentSessionId ?? null,
        row.pending ? JSON.stringify(row.pending) : null,
        row.createdAt,
        row.updatedAt,
        row.lastActivity ?? null,
        row.owner ?? null,
        row.stateSince ?? row.updatedAt,
      );
    this.onWrite?.(row.name);
  }

  get(name: string): SessionRow | undefined {
    const r = this.db.prepare("SELECT * FROM sessions WHERE name = ?").get(name);
    return r ? toRow(r) : undefined;
  }

  list(state?: SessionState): SessionRow[] {
    const rows = state
      ? this.db.prepare("SELECT * FROM sessions WHERE state = ? ORDER BY created_at, name").all(state)
      : this.db.prepare("SELECT * FROM sessions ORDER BY created_at, name").all();
    return rows.map(toRow);
  }

  names(): string[] {
    return this.db
      .prepare("SELECT name FROM sessions")
      .all()
      .map((r) => r.name as string);
  }

  update(name: string, patch: SessionPatch): SessionRow {
    const sets: string[] = [];
    const values: (string | number | null)[] = [];
    for (const key of Object.keys(COLUMNS) as (keyof typeof COLUMNS)[]) {
      const value = patch[key];
      if (value === undefined) continue;
      sets.push(`${COLUMNS[key]} = ?`);
      if (key === "pending") values.push(value ? JSON.stringify(value) : null);
      else if (key === "carryOn") values.push(value ? 1 : 0);
      else values.push(value as string);
    }
    if (patch.state !== undefined) {
      sets.push("state_since = CASE WHEN state = ? THEN state_since ELSE ? END");
      values.push(patch.state, patch.updatedAt ?? new Date().toISOString());
    }
    if (sets.length > 0) {
      this.db.prepare(`UPDATE sessions SET ${sets.join(", ")} WHERE name = ?`).run(...values, name);
    }
    const row = this.get(name);
    if (!row) throw new Error(`no such session: ${name}`);
    if (sets.length > 0) this.onWrite?.(name);
    return row;
  }

  noteProcess(p: AgentProcess): void {
    this.db
      .prepare(
        "INSERT OR REPLACE INTO agent_processes (session, pid, server, started_at) VALUES (?, ?, ?, ?)",
      )
      .run(p.session, p.pid, p.server, p.startedAt);
  }

  processes(): AgentProcess[] {
    return this.db
      .prepare("SELECT * FROM agent_processes")
      .all()
      .map((r) => ({
        session: r.session as string,
        pid: r.pid as number,
        server: r.server as number,
        startedAt: r.started_at as string,
      }));
  }

  forgetProcess(p: AgentProcess): void {
    this.db.prepare("DELETE FROM agent_processes WHERE session = ? AND pid = ?").run(p.session, p.pid);
  }

  /** The last prompt when nothing shows that the agent acted on it. */
  unansweredPrompt(session: string): string | undefined {
    const seq = this.lastSeqOfKind(session, "prompt");
    if (seq === undefined) return undefined;
    const [prompt, ...after] = this.eventsAfter(session, seq - 1);
    if (prompt?.data.type !== "prompt") return undefined;
    const silent = after.every((e) => ["session", "note", "error"].includes(e.data.type));
    return silent ? prompt.data.text : undefined;
  }

  /** Deletes the session with its events and usage rows. */
  remove(name: string): void {
    this.db.exec("BEGIN");
    try {
      this.db.prepare("DELETE FROM events WHERE session = ?").run(name);
      this.db.prepare("DELETE FROM subagents WHERE session_id = ?").run(name);
      this.db.prepare("DELETE FROM queued_messages WHERE session = ?").run(name);
      this.db.prepare("DELETE FROM agent_processes WHERE session = ?").run(name);
      const usage = this.db
        .prepare("SELECT 1 AS ok FROM sqlite_master WHERE type = 'table' AND name = 'usage_turns'")
        .get();
      if (usage) this.db.prepare("DELETE FROM usage_turns WHERE session = ?").run(name);
      this.db.prepare("DELETE FROM sessions WHERE name = ?").run(name);
      this.db.exec("COMMIT");
    } catch (err) {
      this.db.exec("ROLLBACK");
      throw err;
    }
  }

  /** Counts one finished turn and adds whatever cost and tokens the agent reported for it. */
  addTurn(name: string, spent: { costUsd?: number; tokens?: TokenUsage }): void {
    const t = spent.tokens;
    this.db
      .prepare(
        `UPDATE sessions SET turns = turns + 1, cost_usd = cost_usd + ?, tokens_input = tokens_input + ?,
         tokens_output = tokens_output + ?, tokens_cache_read = tokens_cache_read + ?,
         tokens_cache_write = tokens_cache_write + ? WHERE name = ?`,
      )
      .run(spent.costUsd ?? 0, t?.input ?? 0, t?.output ?? 0, t?.cacheRead ?? 0, t?.cacheWrite ?? 0, name);
  }

  /** Starts a subagent, or refreshes the details of one already running. Ids are unique across sessions. */
  startSubagent(sub: {
    id: string;
    session: string;
    description?: string;
    agentType?: string;
    model?: string;
    at: string;
  }): void {
    this.db
      .prepare(
        `INSERT INTO subagents (id, session_id, description, agent_type, model, status, started_at, ended_at)
         VALUES (?, ?, ?, ?, ?, 'running', ?, NULL)
         ON CONFLICT(id) DO UPDATE SET
           description = CASE WHEN excluded.description <> '' THEN excluded.description ELSE description END,
           agent_type = COALESCE(excluded.agent_type, agent_type),
           model = COALESCE(excluded.model, model),
           started_at = CASE WHEN status = 'running' THEN started_at ELSE excluded.started_at END,
           ended_at = NULL,
           status = 'running'`,
      )
      .run(sub.id, sub.session, sub.description ?? "", sub.agentType ?? null, sub.model ?? null, sub.at);
  }

  /** Ends a running subagent; no-op when it is unknown or already ended. */
  endSubagent(id: string, status: Exclude<SubagentStatus, "running">, at: string): void {
    this.db
      .prepare("UPDATE subagents SET status = ?, ended_at = ? WHERE id = ? AND status = 'running'")
      .run(status, at, id);
  }

  /** Marks every running subagent of one session, or of all sessions, as stopped. */
  stopSubagents(at: string, session?: string): number {
    const r = session
      ? this.db
          .prepare(
            "UPDATE subagents SET status = 'stopped', ended_at = ? WHERE status = 'running' AND session_id = ?",
          )
          .run(at, session)
      : this.db
          .prepare("UPDATE subagents SET status = 'stopped', ended_at = ? WHERE status = 'running'")
          .run(at);
    return Number(r.changes);
  }

  subagentCounts(): Map<string, SubagentCounts> {
    const rows = this.db
      .prepare(
        "SELECT session_id, COUNT(*) AS total, SUM(status = 'running') AS running FROM subagents GROUP BY session_id",
      )
      .all();
    return new Map(
      rows.map((r) => [r.session_id as string, { running: Number(r.running), total: Number(r.total) }]),
    );
  }

  /** Running ones first (oldest start first), then the most recently finished, at most `finished` of those. */
  subagents(session: string, finished = 20): SubagentInfo[] {
    const toInfo = (r: Raw): SubagentInfo => ({
      id: r.id as string,
      description: r.description as string,
      ...(r.agent_type != null && { agentType: r.agent_type as string }),
      ...(r.model != null && { model: r.model as string }),
      status: r.status as SubagentStatus,
      startedAt: r.started_at as string,
      ...(r.ended_at != null && { endedAt: r.ended_at as string }),
    });
    const running = this.db
      .prepare("SELECT * FROM subagents WHERE session_id = ? AND status = 'running' ORDER BY started_at, id")
      .all(session);
    const done = this.db
      .prepare(
        "SELECT * FROM subagents WHERE session_id = ? AND status <> 'running' ORDER BY ended_at DESC, id LIMIT ?",
      )
      .all(session, finished);
    return [...running, ...done].map(toInfo);
  }

  /** Adds a message to the session's queue and returns its 1-based place. */
  enqueue(session: string, text: string, at: string): number {
    this.db
      .prepare("INSERT INTO queued_messages (session, text, at) VALUES (?, ?, ?)")
      .run(session, text, at);
    return this.queueCount(session);
  }

  queue(session: string): QueuedRow[] {
    return this.db
      .prepare("SELECT id, session, text, at FROM queued_messages WHERE session = ? ORDER BY id")
      .all(session)
      .map(toQueued);
  }

  queueCount(session: string): number {
    const r = this.db.prepare("SELECT COUNT(*) AS n FROM queued_messages WHERE session = ?").get(session);
    return Number(r?.n ?? 0);
  }

  queueCounts(): Map<string, number> {
    const rows = this.db.prepare("SELECT session, COUNT(*) AS n FROM queued_messages GROUP BY session").all();
    return new Map(rows.map((r) => [r.session as string, Number(r.n)]));
  }

  agentDefaults(): Map<string, string> {
    const rows = this.db.prepare("SELECT agent, model FROM agent_defaults").all();
    return new Map(rows.map((r) => [r.agent as string, r.model as string]));
  }

  setAgentDefault(agent: string, model: string, at: string, by?: string): void {
    this.db
      .prepare(
        "INSERT INTO agent_defaults (agent, model, updated_at, updated_by) VALUES (?, ?, ?, ?) ON CONFLICT(agent) DO UPDATE SET model = excluded.model, updated_at = excluded.updated_at, updated_by = excluded.updated_by",
      )
      .run(agent, model, at, by ?? null);
  }

  clearAgentDefault(agent: string): void {
    this.db.prepare("DELETE FROM agent_defaults WHERE agent = ?").run(agent);
  }

  /** Removes and returns the whole queue, oldest first. */
  takeQueue(session: string): QueuedRow[] {
    const rows = this.queue(session);
    if (rows.length) this.db.prepare("DELETE FROM queued_messages WHERE session = ?").run(session);
    return rows;
  }

  /** Puts rows taken with `takeQueue` back with their original ids, so the order is kept. */
  restoreQueue(rows: QueuedRow[]): void {
    const insert = this.db.prepare(
      "INSERT OR REPLACE INTO queued_messages (id, session, text, at) VALUES (?, ?, ?, ?)",
    );
    for (const r of rows) insert.run(r.id, r.session, r.text, r.at);
  }

  clearQueue(session: string): number {
    return Number(this.db.prepare("DELETE FROM queued_messages WHERE session = ?").run(session).changes);
  }

  runningSubagents(session: string): number {
    const r = this.db
      .prepare("SELECT COUNT(*) AS n FROM subagents WHERE session_id = ? AND status = 'running'")
      .get(session);
    return Number(r?.n ?? 0);
  }

  /** Names of sessions with at least one running subagent. */
  sessionsWithRunningSubagents(): string[] {
    return this.db
      .prepare("SELECT DISTINCT session_id FROM subagents WHERE status = 'running'")
      .all()
      .map((r) => r.session_id as string);
  }

  appendEvent(session: string, at: string, data: StoredEventData): number {
    const seq = this.lastSeq(session) + 1;
    this.db
      .prepare("INSERT INTO events (session, seq, at, kind, data) VALUES (?, ?, ?, ?, ?)")
      .run(session, seq, at, data.type, JSON.stringify(data));
    return seq;
  }

  lastSeq(session: string): number {
    const r = this.db.prepare("SELECT MAX(seq) AS seq FROM events WHERE session = ?").get(session);
    return (r?.seq as number | null) ?? 0;
  }

  lastSeqOfKind(session: string, kind: StoredEventData["type"]): number | undefined {
    const r = this.db
      .prepare("SELECT MAX(seq) AS seq FROM events WHERE session = ? AND kind = ?")
      .get(session, kind);
    return (r?.seq as number | null) ?? undefined;
  }

  eventsAfter(session: string, seq: number): StoredEvent[] {
    return this.db
      .prepare("SELECT seq, at, data FROM events WHERE session = ? AND seq > ? ORDER BY seq")
      .all(session, seq)
      .map((r) => toEvent(session, r));
  }

  eventsPage(session: string, since: number, limit: number): StoredEvent[] {
    return this.db
      .prepare("SELECT seq, at, data FROM events WHERE session = ? AND seq > ? ORDER BY seq LIMIT ?")
      .all(session, since, limit)
      .map((r) => toEvent(session, r));
  }

  lastEvents(session: string, limit: number): StoredEvent[] {
    return this.db
      .prepare("SELECT seq, at, data FROM events WHERE session = ? ORDER BY seq DESC LIMIT ?")
      .all(session, limit)
      .map((r) => toEvent(session, r))
      .reverse();
  }
}
