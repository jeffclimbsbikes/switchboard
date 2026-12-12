import type { Db } from "../db.js";
import type { ModelBench } from "../types.js";
import type { ArenaBoardsOptions, BoardMeta } from "./rankings.js";
import { migrate } from "./store.js";

export const TBENCH_URL = "https://www.tbench.ai/leaderboard";

const TBENCH_BOARD = "tbench";
const BACKOFF_MS = [2_000, 5_000, 10_000];
const REFRESH_MS = 24 * 3_600_000;
const FETCH_TIMEOUT_MS = 30_000;

export interface TbenchRow {
  model: string;
  agent: string;
  effort?: string;
  accuracy: number;
  rank: number;
}

interface StoredTbench {
  label: string;
  published?: string;
  fetchedAt: string;
  rows: TbenchRow[];
}

export type TerminalMatch = NonNullable<ModelBench["terminal"]>;

function num(v: unknown): number | undefined {
  return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}

function label(v: unknown): string | undefined {
  const l = (v as { label?: unknown } | null | undefined)?.label;
  return typeof l === "string" && l.trim() ? l.trim() : undefined;
}

/** The React Server Components payload of a Next.js page, as one string. */
function flightData(html: string): string {
  const parts: string[] = [];
  for (const m of html.matchAll(/self\.__next_f\.push\(\[1,("(?:[^"\\]|\\.)*")\]\)/g)) {
    parts.push(JSON.parse(m[1] as string) as string);
  }
  return parts.join("");
}

/**
 * The leaderboard on tbench.ai, read from the `{"leaderboard":…,"rows":[…]}` record the page renders from.
 * Rows without a model, an agent or an accuracy are dropped.
 */
export function parseTbenchPage(html: string): { label: string; published?: string; rows: TbenchRow[] } {
  for (const line of flightData(html).split("\n")) {
    const at = line.indexOf(':{"leaderboard":');
    if (at < 0) continue;
    const record = JSON.parse(line.slice(at + 1)) as {
      leaderboard?: Record<string, unknown>;
      rows?: unknown;
    };
    const board = record.leaderboard;
    if (!board || !Array.isArray(record.rows)) continue;
    const rows: TbenchRow[] = [];
    for (const item of record.rows as Record<string, unknown>[]) {
      const meta = item?.metadata as Record<string, unknown> | undefined;
      const metrics = item?.metrics as Record<string, unknown> | undefined;
      const model = label(meta?.model_display);
      const agent = label(meta?.agent_display);
      const accuracy = num(metrics?.accuracy);
      if (!model || !agent || accuracy === undefined) continue;
      const effort = typeof meta?.reasoning_effort === "string" ? meta.reasoning_effort : undefined;
      rows.push({ model, agent, ...(effort && { effort }), accuracy, rank: num(item.rank) ?? 0 });
    }
    const title =
      typeof board.title === "string" && board.title.trim() ? board.title.trim() : "Terminal-Bench";
    const updated = typeof board.updated_at === "string" ? board.updated_at.slice(0, 10) : undefined;
    return {
      label: title,
      ...(updated && /^\d{4}-\d{2}-\d{2}$/.test(updated) && { published: updated }),
      rows,
    };
  }
  throw new Error("no leaderboard record in the page");
}

/**
 * The public Terminal-Bench leaderboard for the `tbench` names in config. Fetched at start and then daily;
 * a failed or empty fetch keeps the last good board, which is stored so a restart keeps it too.
 */
export class TerminalBenchBoard {
  private readonly refs: string[];
  private readonly db: Db;
  private readonly fetchFn: typeof fetch;
  private readonly sleep: (ms: number) => Promise<void>;
  private readonly now: () => Date;
  private readonly log: (line: string) => void;
  private readonly intervalMs: number;
  private readonly timeoutMs: number;
  private stored?: StoredTbench;
  private timer?: NodeJS.Timeout;
  private refreshing?: Promise<void>;

  constructor(refs: Iterable<string>, db: Db, options: ArenaBoardsOptions = {}) {
    this.refs = [...new Set(refs)];
    this.db = db;
    this.fetchFn = options.fetch ?? globalThis.fetch;
    this.sleep = options.sleep ?? ((ms) => new Promise((r) => setTimeout(r, ms)));
    this.now = options.now ?? (() => new Date());
    this.log = options.log ?? ((line) => console.error("[switchboard]", line));
    this.intervalMs = options.intervalMs ?? REFRESH_MS;
    this.timeoutMs = options.timeoutMs ?? FETCH_TIMEOUT_MS;
    migrate(db);
    this.load();
  }

  get isEmpty(): boolean {
    return this.refs.length === 0;
  }

  private load(): void {
    const r = this.db
      .prepare("SELECT published, fetched_at, rows FROM bench_boards WHERE board = ?")
      .get(TBENCH_BOARD) as { published: string | null; fetched_at: string; rows: string } | undefined;
    if (!r) return;
    try {
      const data = JSON.parse(r.rows) as { label?: unknown; rows?: unknown };
      if (typeof data.label === "string" && Array.isArray(data.rows)) {
        this.stored = {
          label: data.label,
          ...(r.published && { published: r.published }),
          fetchedAt: r.fetched_at,
          rows: data.rows as TbenchRow[],
        };
      }
    } catch {
      this.log("ignoring unreadable stored Terminal-Bench board");
    }
  }

  private save(s: StoredTbench): void {
    this.db
      .prepare(
        `INSERT INTO bench_boards (board, published, fetched_at, rows) VALUES (?, ?, ?, ?)
         ON CONFLICT(board) DO UPDATE SET published = excluded.published, fetched_at = excluded.fetched_at, rows = excluded.rows`,
      )
      .run(TBENCH_BOARD, s.published ?? null, s.fetchedAt, JSON.stringify({ label: s.label, rows: s.rows }));
  }

  /** Fetches now in the background and then daily. Never throws and never blocks the caller. */
  start(): void {
    if (this.timer || this.isEmpty) return;
    void this.refresh();
    this.timer = setInterval(() => void this.refresh(), this.intervalMs);
    this.timer.unref?.();
  }

  stop(): void {
    if (this.timer) clearInterval(this.timer);
    this.timer = undefined;
  }

  refresh(): Promise<void> {
    this.refreshing ??= this.refreshOnce().finally(() => {
      this.refreshing = undefined;
    });
    return this.refreshing;
  }

  private async refreshOnce(): Promise<void> {
    try {
      const page = await this.fetchPage();
      if (page.rows.length === 0) throw new Error("the leaderboard has no rows");
      const stored: StoredTbench = { ...page, fetchedAt: this.now().toISOString() };
      this.stored = stored;
      this.save(stored);
    } catch (err) {
      this.log(
        `terminal-bench refresh failed, keeping the stored board: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }

  private async fetchPage(): Promise<ReturnType<typeof parseTbenchPage>> {
    for (let attempt = 0; ; attempt++) {
      try {
        const res = await this.fetchFn(TBENCH_URL, { signal: AbortSignal.timeout(this.timeoutMs) });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        return parseTbenchPage(await res.text());
      } catch (err) {
        const wait = BACKOFF_MS[attempt];
        if (wait === undefined) throw err;
        await this.sleep(wait);
      }
    }
  }

  /** The best run of exactly this model name, whatever the agent or effort; no other versions. */
  matchTerminal(name: string): TerminalMatch | undefined {
    let best: TbenchRow | undefined;
    for (const row of this.stored?.rows ?? []) {
      if (row.model === name && (!best || row.accuracy > best.accuracy)) best = row;
    }
    return (
      best && {
        accuracy: best.accuracy,
        boardRank: best.rank,
        name: best.model,
        agent: best.agent,
        ...(best.effort && { effort: best.effort }),
      }
    );
  }

  board(): BoardMeta | undefined {
    if (this.isEmpty || !this.stored) return undefined;
    return {
      axes: ["terminal"],
      label: this.stored.label,
      url: TBENCH_URL,
      ...(this.stored.published && { published: this.stored.published }),
      fetchedAt: this.stored.fetchedAt,
    };
  }
}
