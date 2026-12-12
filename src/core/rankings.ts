import type { Db } from "../db.js";
import type { ModelBench, ModelBenchEntry, ModelInfo } from "../types.js";
import { migrate } from "./store.js";

export type BenchAxis = "coding" | "reasoning";

export const LEADERBOARD_URL = "https://lmarena.ai/leaderboard";

const DATASET = "lmarena-ai/leaderboard-dataset";
const API = "https://datasets-server.huggingface.co/filter";

const BOARDS: readonly { axis: BenchAxis; config: string; category: string; label: string }[] = [
  { axis: "coding", config: "webdev", category: "overall", label: "LMArena WebDev" },
  { axis: "reasoning", config: "text", category: "hard_prompts", label: "LMArena Text · Hard Prompts" },
];

export interface BoardRow {
  name: string;
  rating: number;
  rank: number;
  votes: number;
}

export interface BoardMeta {
  axis: BenchAxis;
  label: string;
  url: string;
  published?: string;
  fetchedAt: string;
}

export interface BenchLookup {
  match(axis: BenchAxis, refs: readonly string[]): ModelBenchEntry | undefined;
  boards(): BoardMeta[];
}

interface Stored {
  published?: string;
  fetchedAt: string;
  rows: BoardRow[];
}

export interface ArenaBoardsOptions {
  fetch?: typeof fetch;
  sleep?: (ms: number) => Promise<void>;
  now?: () => Date;
  log?: (line: string) => void;
  intervalMs?: number;
  timeoutMs?: number;
}

const PAGE_SIZE = 100;
const PAGE_GAP_MS = 1_500;
const BACKOFF_MS = [2_000, 5_000, 10_000];
const REFRESH_MS = 24 * 3_600_000;
const FETCH_TIMEOUT_MS = 20_000;
const MAX_PAGES = 50;

function pageUrl(board: { config: string; category: string }, offset: number): string {
  const where = encodeURIComponent(`"category"='${board.category}'`);
  return `${API}?dataset=${DATASET}&config=${board.config}&split=latest&where=${where}&offset=${offset}&length=${PAGE_SIZE}`;
}

function num(v: unknown): number | undefined {
  return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}

/** Rows of one datasets-server page; rows without a name or rating are dropped. */
export function parseArenaPage(body: unknown): { rows: BoardRow[]; total: number; published?: string } {
  const page = body as { rows?: { row?: Record<string, unknown> }[]; num_rows_total?: unknown } | null;
  const total = num(page?.num_rows_total);
  if (!page || !Array.isArray(page.rows) || total === undefined) throw new Error("unexpected response shape");
  const rows: BoardRow[] = [];
  let published: string | undefined;
  for (const { row } of page.rows) {
    const rating = num(row?.rating);
    if (!row || typeof row.model_name !== "string" || rating === undefined) continue;
    rows.push({ name: row.model_name, rating, rank: num(row.rank) ?? 0, votes: num(row.vote_count) ?? 0 });
    const date = row.leaderboard_publish_date;
    if (typeof date === "string" && (!published || date > published)) published = date;
  }
  return { rows, total, ...(published && { published }) };
}

export function arenaMatches(modelName: string, ref: string): boolean {
  return modelName === ref || modelName.startsWith(`${ref} (`);
}

/**
 * LMArena leaderboards for the `arena` references found in config. Fetched at start and then daily,
 * stored in SQLite so a restart or an outage keeps the last good board.
 */
export class ArenaBoards implements BenchLookup {
  private readonly refs: string[];
  private readonly db: Db;
  private readonly fetchFn: typeof fetch;
  private readonly sleep: (ms: number) => Promise<void>;
  private readonly now: () => Date;
  private readonly log: (line: string) => void;
  private readonly intervalMs: number;
  private readonly timeoutMs: number;
  private readonly data = new Map<BenchAxis, Stored>();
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
    for (const b of BOARDS) {
      const r = this.db
        .prepare("SELECT published, fetched_at, rows FROM bench_boards WHERE board = ?")
        .get(b.axis) as { published: string | null; fetched_at: string; rows: string } | undefined;
      if (!r) continue;
      try {
        const rows = JSON.parse(r.rows) as BoardRow[];
        if (Array.isArray(rows)) {
          this.data.set(b.axis, {
            ...(r.published && { published: r.published }),
            fetchedAt: r.fetched_at,
            rows,
          });
        }
      } catch {
        this.log(`ignoring unreadable stored ${b.axis} board`);
      }
    }
  }

  private save(axis: BenchAxis, s: Stored): void {
    this.db
      .prepare(
        `INSERT INTO bench_boards (board, published, fetched_at, rows) VALUES (?, ?, ?, ?)
         ON CONFLICT(board) DO UPDATE SET published = excluded.published, fetched_at = excluded.fetched_at, rows = excluded.rows`,
      )
      .run(axis, s.published ?? null, s.fetchedAt, JSON.stringify(s.rows));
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
    this.refreshing ??= this.refreshAll().finally(() => {
      this.refreshing = undefined;
    });
    return this.refreshing;
  }

  private async refreshAll(): Promise<void> {
    let first = true;
    for (const board of BOARDS) {
      try {
        const rows: BoardRow[] = [];
        let published: string | undefined;
        let total = Number.POSITIVE_INFINITY;
        for (let offset = 0, pages = 0; offset < total; offset += PAGE_SIZE, pages++) {
          if (pages >= MAX_PAGES) throw new Error("too many pages");
          if (!first) await this.sleep(PAGE_GAP_MS);
          first = false;
          const page = await this.fetchPage(pageUrl(board, offset));
          if (page.rows.length === 0) throw new Error(`empty page at offset ${offset}`);
          total = page.total;
          rows.push(...page.rows);
          if (page.published && (!published || page.published > published)) published = page.published;
        }
        const stored: Stored = { ...(published && { published }), fetchedAt: this.now().toISOString(), rows };
        this.data.set(board.axis, stored);
        this.save(board.axis, stored);
      } catch (err) {
        this.log(
          `arena refresh failed for ${board.label}: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
    }
  }

  private async fetchPage(url: string): Promise<ReturnType<typeof parseArenaPage>> {
    for (let attempt = 0; ; attempt++) {
      try {
        const res = await this.fetchFn(url, { signal: AbortSignal.timeout(this.timeoutMs) });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const text = await res.text();
        if (!text.trim()) throw new Error("empty body");
        return parseArenaPage(JSON.parse(text));
      } catch (err) {
        const wait = BACKOFF_MS[attempt];
        if (wait === undefined) throw err;
        await this.sleep(wait);
      }
    }
  }

  match(axis: BenchAxis, refs: readonly string[]): ModelBenchEntry | undefined {
    let best: BoardRow | undefined;
    for (const row of this.data.get(axis)?.rows ?? []) {
      if (refs.some((ref) => arenaMatches(row.name, ref)) && (!best || row.rating > best.rating)) best = row;
    }
    return best && { rating: best.rating, arenaRank: best.rank, arenaName: best.name };
  }

  boards(): BoardMeta[] {
    if (this.isEmpty) return [];
    return BOARDS.flatMap((b) => {
      const s = this.data.get(b.axis);
      return s
        ? [
            {
              axis: b.axis,
              label: b.label,
              url: LEADERBOARD_URL,
              ...(s.published && { published: s.published }),
              fetchedAt: s.fetchedAt,
            },
          ]
        : [];
    });
  }
}

function competitionRanks(scores: Map<string, number>): Map<string, number> {
  const sorted = [...scores.values()].sort((a, b) => b - a);
  return new Map([...scores].map(([id, s]) => [id, sorted.indexOf(s) + 1]));
}

/** Blended list price in USD per million tokens, input:output 3:1. */
export function blendedPrice(m: Pick<ModelInfo, "inputPrice" | "outputPrice">): number | undefined {
  if (m.inputPrice === undefined || m.outputPrice === undefined) return undefined;
  return (3 * m.inputPrice + m.outputPrice) / 4;
}

/** Rating above 1000 (mean of the available axes) per blended dollar. */
export function valueScore(m: Pick<ModelInfo, "inputPrice" | "outputPrice" | "bench">): number | undefined {
  const price = blendedPrice(m);
  const ratings = [m.bench?.coding?.rating, m.bench?.reasoning?.rating].filter(
    (r): r is number => r !== undefined,
  );
  if (price === undefined || price <= 0 || ratings.length === 0) return undefined;
  const mean = ratings.reduce((a, b) => a + b, 0) / ratings.length;
  return Math.max(0, mean - 1000) / price;
}

/** Adds `ranks` to every model, ranking only against the others in the list. Ties share a rank. */
export function withRanks(models: ModelInfo[]): ModelInfo[] {
  const axes = {
    coding: new Map<string, number>(),
    reasoning: new Map<string, number>(),
    value: new Map<string, number>(),
  };
  for (const m of models) {
    if (m.bench?.coding) axes.coding.set(m.id, m.bench.coding.rating);
    if (m.bench?.reasoning) axes.reasoning.set(m.id, m.bench.reasoning.rating);
    const v = valueScore(m);
    if (v !== undefined) axes.value.set(m.id, Math.round(v * 1e6) / 1e6);
  }
  const ranked = {
    coding: competitionRanks(axes.coding),
    reasoning: competitionRanks(axes.reasoning),
    value: competitionRanks(axes.value),
  };
  return models.map((m) => {
    const ranks: NonNullable<ModelInfo["ranks"]> = {};
    for (const axis of ["coding", "reasoning", "value"] as const) {
      const r = ranked[axis].get(m.id);
      if (r !== undefined) ranks[axis] = r;
    }
    const value = axes.value.get(m.id);
    return Object.keys(ranks).length ? { ...m, ranks, ...(value !== undefined && { valueScore: value }) } : m;
  });
}

export function benchFor(bench: BenchLookup, refs: readonly string[]): ModelBench | undefined {
  const coding = bench.match("coding", refs);
  const reasoning = bench.match("reasoning", refs);
  return coding || reasoning ? { ...(coding && { coding }), ...(reasoning && { reasoning }) } : undefined;
}
