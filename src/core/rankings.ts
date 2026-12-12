import type { Db } from "../db.js";
import type { ModelBench, ModelBenchEntry, ModelInfo } from "../types.js";
import { migrate } from "./store.js";
import type { TerminalBenchBoard, TerminalMatch } from "./terminal-bench.js";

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

export type RankAxis = BenchAxis | "terminal" | "intelligence" | "speed";

export interface BoardMeta {
  /** Set on LMArena boards, which hold one axis each. */
  axis?: BenchAxis;
  axes: RankAxis[];
  label: string;
  url: string;
  published?: string;
  fetchedAt: string;
}

export interface AaMatch {
  intelligence?: NonNullable<ModelBench["intelligence"]>;
  speed?: NonNullable<ModelBench["speed"]>;
}

export interface BenchLookup {
  match(axis: BenchAxis, refs: readonly string[]): ModelBenchEntry | undefined;
  matchAa?(slug: string): AaMatch | undefined;
  matchTerminal?(name: string): TerminalMatch | undefined;
  boards(): BoardMeta[];
}

export interface BenchSource extends BenchLookup {
  readonly isEmpty: boolean;
  start(): void;
  stop(): void;
}

interface Stored<Row = BoardRow> {
  published?: string;
  fetchedAt: string;
  rows: Row[];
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
              axes: [b.axis],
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

export const AA_URL = "https://artificialanalysis.ai";

const AA_API = `${AA_URL}/api/v2/language/models/free`;
const AA_BOARD = "aa";
const AA_LABEL = "Artificial Analysis";
const AA_PAGE_GAP_MS = 1_000;
const AA_BACKOFF_MS = [2_000, 5_000];
const AA_FRESH_MS = 20 * 3_600_000;
const AA_MIN_REMAINING = 10;
const AA_MAX_PAGES = 20;

export interface AaRow {
  slug: string;
  name: string;
  intelligence?: number;
  speed?: number;
}

/** Rows of one Artificial Analysis page; null scores and a missing `performance_v3` become undefined. */
export function parseAaPage(body: unknown): { rows: AaRow[]; totalPages: number } {
  const page = body as {
    data?: unknown;
    pagination?: { total_pages?: unknown };
  } | null;
  const totalPages = num(page?.pagination?.total_pages);
  if (!page || !Array.isArray(page.data) || totalPages === undefined)
    throw new Error("unexpected response shape");
  const rows: AaRow[] = [];
  for (const item of page.data as Record<string, unknown>[]) {
    if (typeof item?.slug !== "string" || typeof item.name !== "string") continue;
    const evaluations = item.evaluations as Record<string, unknown> | null | undefined;
    const performance = item.performance_v3 as Record<string, unknown> | null | undefined;
    const intelligence = num(evaluations?.artificial_analysis_intelligence_index);
    const speed = num(performance?.mean_output_tokens_per_second);
    rows.push({
      slug: item.slug,
      name: item.name,
      ...(intelligence !== undefined && { intelligence }),
      ...(speed !== undefined && { speed }),
    });
  }
  return { rows, totalPages };
}

export interface ArtificialAnalysisOptions extends ArenaBoardsOptions {
  freshMs?: number;
}

/**
 * The Artificial Analysis free-tier board (intelligence index and output speed) for the `aa` slugs in config.
 * The free tier allows 100 requests per day, so a fresh stored board is reused across restarts.
 */
export class ArtificialAnalysisBoard {
  private readonly apiKey: string;
  private readonly db: Db;
  private readonly fetchFn: typeof fetch;
  private readonly sleep: (ms: number) => Promise<void>;
  private readonly now: () => Date;
  private readonly log: (line: string) => void;
  private readonly intervalMs: number;
  private readonly timeoutMs: number;
  private readonly freshMs: number;
  private stored?: Stored<AaRow>;
  private timer?: NodeJS.Timeout;
  private stopped = false;
  private refreshing?: Promise<void>;

  constructor(apiKey: string, db: Db, options: ArtificialAnalysisOptions = {}) {
    this.apiKey = apiKey;
    this.db = db;
    this.fetchFn = options.fetch ?? globalThis.fetch;
    this.sleep = options.sleep ?? ((ms) => new Promise((r) => setTimeout(r, ms)));
    this.now = options.now ?? (() => new Date());
    this.log = options.log ?? ((line) => console.error("[switchboard]", line));
    this.intervalMs = options.intervalMs ?? REFRESH_MS;
    this.timeoutMs = options.timeoutMs ?? FETCH_TIMEOUT_MS;
    this.freshMs = options.freshMs ?? AA_FRESH_MS;
    migrate(db);
    this.load();
  }

  private load(): void {
    const r = this.db
      .prepare("SELECT published, fetched_at, rows FROM bench_boards WHERE board = ?")
      .get(AA_BOARD) as { published: string | null; fetched_at: string; rows: string } | undefined;
    if (!r) return;
    try {
      const rows = JSON.parse(r.rows) as AaRow[];
      if (Array.isArray(rows)) {
        this.stored = { ...(r.published && { published: r.published }), fetchedAt: r.fetched_at, rows };
      }
    } catch {
      this.log("ignoring unreadable stored Artificial Analysis board");
    }
  }

  private save(s: Stored<AaRow>): void {
    this.db
      .prepare(
        `INSERT INTO bench_boards (board, published, fetched_at, rows) VALUES (?, ?, ?, ?)
         ON CONFLICT(board) DO UPDATE SET published = excluded.published, fetched_at = excluded.fetched_at, rows = excluded.rows`,
      )
      .run(AA_BOARD, s.published ?? null, s.fetchedAt, JSON.stringify(s.rows));
  }

  private ageMs(): number | undefined {
    if (!this.stored) return undefined;
    const at = Date.parse(this.stored.fetchedAt);
    return Number.isNaN(at) ? undefined : this.now().getTime() - at;
  }

  /** Fetches in the background unless the stored board is fresh, then daily. Never throws. */
  start(): void {
    if (this.timer || this.stopped) return;
    const age = this.ageMs();
    this.arm(age !== undefined && age >= 0 && age < this.freshMs ? Math.max(0, this.intervalMs - age) : 0);
  }

  private arm(delay: number): void {
    this.timer = setTimeout(() => {
      void this.refresh(true).finally(() => {
        if (!this.stopped) this.arm(this.intervalMs);
      });
    }, delay);
    this.timer.unref?.();
  }

  stop(): void {
    this.stopped = true;
    if (this.timer) clearTimeout(this.timer);
    this.timer = undefined;
  }

  /** Fetches the board; with `onlyIfStale`, does nothing while the stored one is under the freshness limit. */
  refresh(onlyIfStale = false): Promise<void> {
    this.refreshing ??= this.refreshOnce(onlyIfStale).finally(() => {
      this.refreshing = undefined;
    });
    return this.refreshing;
  }

  private async refreshOnce(onlyIfStale: boolean): Promise<void> {
    const age = this.ageMs();
    if (onlyIfStale && age !== undefined && age >= 0 && age < this.freshMs) return;
    try {
      const rows: AaRow[] = [];
      let totalPages = 1;
      for (let page = 1; page <= totalPages; page++) {
        if (page > 1) await this.sleep(AA_PAGE_GAP_MS);
        const res = await this.fetchPage(page);
        if (page === 1) {
          if (res.totalPages > AA_MAX_PAGES) throw new Error("too many pages");
          totalPages = res.totalPages;
        }
        rows.push(...res.rows);
        if (page < totalPages && res.remaining !== undefined && res.remaining < AA_MIN_REMAINING) {
          throw new Error(`only ${res.remaining} requests left in the daily quota, keeping the stored board`);
        }
      }
      const stored = {
        published: this.now().toISOString().slice(0, 10),
        fetchedAt: this.now().toISOString(),
        rows,
      };
      this.stored = stored;
      this.save(stored);
    } catch (err) {
      this.log(`artificial analysis refresh skipped: ${err instanceof Error ? err.message : String(err)}`);
    }
  }

  private async fetchPage(page: number): Promise<ReturnType<typeof parseAaPage> & { remaining?: number }> {
    for (let attempt = 0; ; attempt++) {
      try {
        const res = await this.fetchFn(`${AA_API}?page=${page}`, {
          headers: { "x-api-key": this.apiKey },
          signal: AbortSignal.timeout(this.timeoutMs),
        });
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        const text = await res.text();
        if (!text.trim()) throw new Error("empty body");
        const header = res.headers.get("x-ratelimit-remaining");
        const remaining = header === null || header.trim() === "" ? undefined : num(Number(header));
        return { ...parseAaPage(JSON.parse(text)), ...(remaining !== undefined && { remaining }) };
      } catch (err) {
        const wait = AA_BACKOFF_MS[attempt];
        if (wait === undefined) throw err;
        await this.sleep(wait);
      }
    }
  }

  matchAa(slug: string): AaMatch | undefined {
    const row = this.stored?.rows.find((r) => r.slug === slug);
    if (!row) return undefined;
    const match: AaMatch = {
      ...(row.intelligence !== undefined && { intelligence: { score: row.intelligence, name: row.name } }),
      ...(row.speed !== undefined && { speed: { tokensPerSecond: row.speed, name: row.name } }),
    };
    return match.intelligence || match.speed ? match : undefined;
  }

  board(): BoardMeta | undefined {
    if (!this.stored) return undefined;
    return {
      axes: ["intelligence", "speed"],
      label: AA_LABEL,
      url: AA_URL,
      ...(this.stored.published && { published: this.stored.published }),
      fetchedAt: this.stored.fetchedAt,
    };
  }
}

/** LMArena, Terminal-Bench and, when a key and `aa` slugs are configured, Artificial Analysis, as one lookup. */
export class BenchBoards implements BenchSource {
  constructor(
    private readonly arena: ArenaBoards,
    private readonly aa?: ArtificialAnalysisBoard,
    private readonly tbench?: TerminalBenchBoard,
  ) {}

  get isEmpty(): boolean {
    return this.arena.isEmpty && !this.aa && (this.tbench?.isEmpty ?? true);
  }

  start(): void {
    this.arena.start();
    this.aa?.start();
    this.tbench?.start();
  }

  stop(): void {
    this.arena.stop();
    this.aa?.stop();
    this.tbench?.stop();
  }

  match(axis: BenchAxis, refs: readonly string[]): ModelBenchEntry | undefined {
    return this.arena.match(axis, refs);
  }

  matchAa(slug: string): AaMatch | undefined {
    return this.aa?.matchAa(slug);
  }

  matchTerminal(name: string): TerminalMatch | undefined {
    return this.tbench?.matchTerminal(name);
  }

  boards(): BoardMeta[] {
    const tbench = this.tbench?.board();
    const aa = this.aa?.board();
    return [...this.arena.boards(), ...(tbench ? [tbench] : []), ...(aa ? [aa] : [])];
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

const RANKED_AXES = ["coding", "terminal", "reasoning", "intelligence", "speed", "value"] as const;

function axisScore(m: ModelInfo, axis: (typeof RANKED_AXES)[number]): number | undefined {
  switch (axis) {
    case "coding":
      return m.bench?.coding?.rating;
    case "terminal":
      return m.bench?.terminal?.accuracy;
    case "reasoning":
      return m.bench?.reasoning?.rating;
    case "intelligence":
      return m.bench?.intelligence?.score;
    case "speed":
      return m.bench?.speed?.tokensPerSecond;
    case "value": {
      const v = valueScore(m);
      return v === undefined ? undefined : Math.round(v * 1e6) / 1e6;
    }
  }
}

/** Adds `ranks` to every model, ranking only against the others in the list. Ties share a rank. */
export function withRanks(models: ModelInfo[]): ModelInfo[] {
  const ranked = Object.fromEntries(
    RANKED_AXES.map((axis) => {
      const scores = new Map<string, number>();
      for (const m of models) {
        const v = axisScore(m, axis);
        if (v !== undefined) scores.set(m.id, v);
      }
      return [axis, competitionRanks(scores)];
    }),
  ) as Record<(typeof RANKED_AXES)[number], Map<string, number>>;
  return models.map((m) => {
    const ranks: NonNullable<ModelInfo["ranks"]> = {};
    for (const axis of RANKED_AXES) {
      const r = ranked[axis].get(m.id);
      if (r !== undefined) ranks[axis] = r;
    }
    const value = axisScore(m, "value");
    return Object.keys(ranks).length ? { ...m, ranks, ...(value !== undefined && { valueScore: value }) } : m;
  });
}

export function benchFor(
  bench: BenchLookup,
  refs: readonly string[],
  aaSlug?: string,
  tbenchName?: string,
): ModelBench | undefined {
  const coding = refs.length ? bench.match("coding", refs) : undefined;
  const reasoning = refs.length ? bench.match("reasoning", refs) : undefined;
  const terminal = tbenchName ? bench.matchTerminal?.(tbenchName) : undefined;
  const aa = aaSlug ? bench.matchAa?.(aaSlug) : undefined;
  return coding || reasoning || terminal || aa
    ? { ...(coding && { coding }), ...(terminal && { terminal }), ...(reasoning && { reasoning }), ...aa }
    : undefined;
}
