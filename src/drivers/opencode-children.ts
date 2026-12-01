import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, dirname, join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import type { SubagentStatus } from "../types.js";
import type { DriverEvent } from "./driver.js";

type SubagentEvent = Extract<DriverEvent, { type: "subagent" }>;

export interface OpenCodeWatchOptions {
  /** Location of OpenCode's SQLite database; by default where OpenCode itself keeps it. */
  dbPath?: string;
  /** Poll interval while subagents are running. */
  pollMs?: number;
  /** How long a launch tool call waits for its child session to show up before it is trusted on its own. */
  graceMs?: number;
}

const DEFAULT_POLL_MS = 2_500;
const DEFAULT_GRACE_MS = 15_000;
const MAX_READ_FAILURES = 10;
const REQUIRED_COLUMNS = [
  "id",
  "parent_id",
  "title",
  "agent",
  "model",
  "time_created",
  "time_busy",
  "time_idle",
  "idle_outcome",
  "time_archived",
];
const SUCCESS = /^(succeeded|success|completed|ok)$/i;

interface ChildRow {
  id: string;
  parent_id: string | null;
  title: string | null;
  agent: string | null;
  model: string | null;
  time_created: number;
  time_busy: number | null;
  time_idle: number | null;
  idle_outcome: string | null;
  time_archived: number | null;
}

interface Launch {
  at: number;
  link: () => void;
  fallback: () => void;
}

type Known = { state: "running" | "done" | "ignored"; details: string };

export function isOpenCode(agentName: string | undefined, command: string[]): boolean {
  return /opencode/i.test(agentName ?? "") || basename(command[0] ?? "") === "opencode";
}

export function openCodeDbPath(env: Record<string, string | undefined>, runAs?: string): string {
  const data = env.XDG_DATA_HOME || join(unixHome(runAs), ".local", "share");
  return join(data, "opencode", "opencode.db");
}

function unixHome(user?: string): string {
  if (!user) return homedir();
  try {
    for (const line of readFileSync("/etc/passwd", "utf8").split("\n")) {
      const f = line.split(":");
      if (f[0] === user && f[5]) return f[5];
    }
  } catch {}
  return join(dirname(homedir()), user);
}

function readChildren(dbPath: string, rootId: string, since: number): ChildRow[] {
  const db = new DatabaseSync(dbPath, { readOnly: true });
  try {
    db.exec("PRAGMA busy_timeout = 500");
    return db
      .prepare(
        `WITH RECURSIVE tree(id) AS (
           SELECT id FROM session_v2 WHERE parent_id = ?
           UNION
           SELECT s.id FROM session_v2 s JOIN tree t ON s.parent_id = t.id
         )
         SELECT ${REQUIRED_COLUMNS.map((c) => `s.${c}`).join(", ")}
         FROM session_v2 s JOIN tree ON tree.id = s.id
         WHERE s.time_created >= ?`,
      )
      .all(rootId, since) as unknown as ChildRow[];
  } finally {
    db.close();
  }
}

function schemaMatches(dbPath: string): boolean {
  const db = new DatabaseSync(dbPath, { readOnly: true });
  try {
    db.exec("PRAGMA busy_timeout = 500");
    const have = new Set(
      (db.prepare("PRAGMA table_info(session_v2)").all() as { name: string }[]).map((c) => c.name),
    );
    return REQUIRED_COLUMNS.every((c) => have.has(c));
  } finally {
    db.close();
  }
}

function modelId(raw: string | null): string | undefined {
  if (!raw) return undefined;
  try {
    const parsed = JSON.parse(raw) as { id?: unknown };
    return typeof parsed.id === "string" ? parsed.id : undefined;
  } catch {
    return raw;
  }
}

function describe(row: ChildRow): Pick<SubagentEvent, "description" | "agentType" | "model"> {
  const model = modelId(row.model);
  return {
    ...(row.title && { description: row.title }),
    ...(row.agent && { agentType: row.agent }),
    ...(model && { model }),
  };
}

/**
 * OpenCode runs subagents in the background: its `task` tool call completes the moment the child
 * session is launched. Each subagent is a child session in OpenCode's own SQLite database, which
 * records when it became busy and when it went idle again, so that is where the real lifetime is
 * read from (read-only, never written). It is polled only while something is expected or running.
 * Any surprise (missing file, other schema, repeated read errors) makes the watcher unavailable
 * and callers fall back to the tool call's own lifecycle; nothing here throws.
 */
export class OpenCodeChildWatcher {
  private readonly dbPath: string;
  private readonly pollMs: number;
  private readonly graceMs: number;
  private readonly since = Date.now();
  private known = new Map<string, Known>();
  private launches: Launch[] = [];
  private timer: NodeJS.Timeout | undefined;
  private state: "unprobed" | "ok" | "unavailable" = "unprobed";
  private failures = 0;
  private stopped = false;

  constructor(
    opts: OpenCodeWatchOptions & { env: Record<string, string | undefined>; runAs?: string | undefined },
    private readonly rootId: () => string | null,
    private readonly emit: (event: SubagentEvent) => void,
  ) {
    this.dbPath = opts.dbPath ?? openCodeDbPath(opts.env, opts.runAs);
    this.pollMs = opts.pollMs ?? DEFAULT_POLL_MS;
    this.graceMs = opts.graceMs ?? DEFAULT_GRACE_MS;
  }

  /** True when OpenCode's record can be read and has the shape this watcher knows. */
  available(): boolean {
    if (this.stopped) return false;
    if (this.state === "unprobed") {
      try {
        if (schemaMatches(this.dbPath)) this.state = "ok";
        else this.giveUp("its session table does not have the expected columns");
      } catch (err) {
        if (isBusy(err)) return false;
        this.state = "unavailable";
        if (!isUnreadable(err)) this.report(err);
      }
    }
    return this.state === "ok";
  }

  /** A launch tool call was seen: expect a child session. `link` fires when one appears, `fallback` if none does; the returned function withdraws the expectation. */
  expect(link: () => void, fallback: () => void): () => void {
    const launch = { at: Date.now(), link, fallback };
    this.launches.push(launch);
    this.schedule(Math.min(250, this.pollMs));
    return () => {
      this.launches = this.launches.filter((l) => l !== launch);
    };
  }

  /** The turn was interrupted: running children count as stopped (the manager records that) and stay ignored. */
  abandon(): void {
    for (const [id, k] of this.known)
      if (k.state === "running") this.known.set(id, { ...k, state: "ignored" });
    for (const l of this.launches.splice(0)) l.link();
  }

  stop(): void {
    this.stopped = true;
    clearTimeout(this.timer);
    this.launches = [];
  }

  private schedule(ms: number): void {
    if (this.stopped || this.timer) return;
    this.timer = setTimeout(() => {
      this.timer = undefined;
      this.poll();
    }, ms);
    this.timer.unref();
  }

  private active(): boolean {
    return this.launches.length > 0 || [...this.known.values()].some((k) => k.state === "running");
  }

  private poll(): void {
    if (this.stopped || this.state !== "ok") return;
    const root = this.rootId();
    try {
      if (root) this.apply(readChildren(this.dbPath, root, this.since), root);
      this.failures = 0;
    } catch (err) {
      if (isSchemaError(err) || ++this.failures >= MAX_READ_FAILURES) {
        this.giveUp(err instanceof Error ? err.message : String(err));
        return;
      }
    }
    this.expire();
    if (this.active()) this.schedule(this.pollMs);
  }

  private apply(rows: ChildRow[], root: string): void {
    const seen = new Set<string>();
    for (const row of rows) {
      seen.add(row.id);
      const known = this.known.get(row.id);
      if (known?.state === "done" || known?.state === "ignored") continue;
      if (row.time_busy == null) continue;
      const running = !row.time_archived && (row.time_idle == null || row.time_idle < row.time_busy);
      const details = describe(row);
      const detailKey = JSON.stringify(details);
      if (!known) {
        if (row.parent_id === root) this.launches.shift()?.link();
        this.send({ type: "subagent", id: row.id, status: "running", ...details });
        this.known.set(row.id, { state: running ? "running" : "done", details: detailKey });
      } else if (running && known.details !== detailKey) {
        this.send({ type: "subagent", id: row.id, status: "running", ...details });
        this.known.set(row.id, { state: "running", details: detailKey });
      }
      if (!running) {
        this.send({ type: "subagent", id: row.id, status: outcome(row) });
        this.known.set(row.id, { state: "done", details: detailKey });
      }
    }
    for (const [id, k] of this.known) {
      if (k.state === "running" && !seen.has(id)) {
        this.send({ type: "subagent", id, status: "stopped" });
        this.known.set(id, { ...k, state: "done" });
      }
    }
  }

  private expire(): void {
    const now = Date.now();
    const late = this.launches.filter((l) => now - l.at >= this.graceMs);
    if (late.length === 0) return;
    this.launches = this.launches.filter((l) => !late.includes(l));
    for (const l of late) l.fallback();
  }

  private giveUp(why: string): void {
    this.report(why);
    this.state = "unavailable";
    clearTimeout(this.timer);
    this.timer = undefined;
    for (const [id, k] of this.known) {
      if (k.state !== "running") continue;
      this.send({ type: "subagent", id, status: "stopped" });
      this.known.set(id, { ...k, state: "done" });
    }
    for (const l of this.launches.splice(0)) l.fallback();
  }

  private report(why: unknown): void {
    console.error(
      `[switchboard] OpenCode subagent watcher disabled (${why instanceof Error ? why.message : String(why)}); using tool calls instead`,
    );
  }

  private send(event: SubagentEvent): void {
    try {
      this.emit(event);
    } catch {}
  }
}

function outcome(row: ChildRow): Exclude<SubagentStatus, "running"> {
  if (row.idle_outcome && SUCCESS.test(row.idle_outcome)) return "completed";
  if (!row.idle_outcome && row.time_archived) return "stopped";
  return "failed";
}

function errorText(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

const isBusy = (err: unknown) => /database is locked|SQLITE_BUSY/i.test(errorText(err));
const isSchemaError = (err: unknown) => /no such (table|column)/i.test(errorText(err));
const isUnreadable = (err: unknown) =>
  /unable to open|ENOENT|EACCES|EPERM|permission denied|readonly database/i.test(errorText(err));
