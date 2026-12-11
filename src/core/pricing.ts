export type PriceSourceId = "ollama" | "anthropic";

export const PRICE_REF = /^(ollama|anthropic):(.+)$/;

export interface ListPrice {
  /** USD per million tokens. */
  input?: number;
  output?: number;
  source: string;
  fetchedAt: string;
}

export interface PriceLookup {
  lookup(ref: string): ListPrice | undefined;
}

type Prices = { input?: number; output?: number };
type Table = Map<string, Prices>;

const SOURCES: Record<PriceSourceId, { url: string; label: string; parse: (body: string) => Table }> = {
  ollama: { url: "https://ollama.com/pricing", label: "ollama.com/pricing", parse: parseOllamaPricing },
  anthropic: {
    url: "https://platform.claude.com/docs/en/about-claude/pricing.md",
    label: "anthropic pricing",
    parse: parseAnthropicPricing,
  },
};

const ENTITIES: Record<string, string> = { amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " " };

function decode(text: string): string {
  return text.replace(/&(#x[0-9a-f]+|#\d+|[a-z]+);/gi, (whole, body: string) => {
    if (body.startsWith("#")) {
      const code =
        body[1]?.toLowerCase() === "x" ? Number.parseInt(body.slice(2), 16) : Number(body.slice(1));
      return Number.isFinite(code) && code > 0 && code < 0x110000 ? String.fromCodePoint(code) : whole;
    }
    return ENTITIES[body.toLowerCase()] ?? whole;
  });
}

function dollars(text: string): number | undefined {
  const m = /^\$\s*(\d[\d,]*(?:\.\d+)?)/.exec(text.trim());
  if (!m) return undefined;
  const n = Number((m[1] as string).replace(/,/g, ""));
  return Number.isFinite(n) ? n : undefined;
}

function withPrices(input: number | undefined, output: number | undefined): Prices {
  return { ...(input !== undefined && { input }), ...(output !== undefined && { output }) };
}

/** Rows of the ollama.com/pricing table, keyed by the exact text of the Model cell. */
export function parseOllamaPricing(html: string): Table {
  const table: Table = new Map();
  for (const row of html.matchAll(/<tr\b[^>]*>([\s\S]*?)<\/tr>/gi)) {
    const cells = [...(row[1] as string).matchAll(/<td\b[^>]*>([\s\S]*?)<\/td>/gi)].map((c) =>
      decode((c[1] as string).replace(/<[^>]*>/g, "")).trim(),
    );
    const [name, input, , output] = cells;
    if (cells.length < 4 || !name || table.has(name)) continue;
    table.set(name, withPrices(dollars(input as string), dollars(output as string)));
  }
  return table;
}

function markdownCell(cell: string): string {
  return cell
    .replace(/<sup>[\s\S]*?<\/sup>/gi, "")
    .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/[*_`]/g, "")
    .trim();
}

/**
 * Rows of the first model table on the pricing page, keyed by model cell, first row wins per key.
 * Input is the second column and output the last. Keys include the parenthetical suffix; lookups match
 * on the bare name too (see `findAnthropic`).
 */
export function parseAnthropicPricing(markdown: string): Table {
  const table: Table = new Map();
  const lines = markdown.split("\n");
  const start = lines.findIndex((l) => /^\|\s*Model\s*\|\s*Base input tokens/i.test(l));
  if (start < 0) return table;
  for (const line of lines.slice(start + 2)) {
    if (!line.trim().startsWith("|")) break;
    const cells = line
      .trim()
      .replace(/^\||\|$/g, "")
      .split("|")
      .map(markdownCell);
    const [name, input] = cells;
    if (cells.length < 3 || !name || table.has(name)) continue;
    table.set(name, withPrices(dollars(input as string), dollars(cells[cells.length - 1] as string)));
  }
  return table;
}

function find(source: PriceSourceId, table: Table, name: string): Prices | undefined {
  if (source === "ollama") return table.get(name);
  const exact = table.get(name);
  if (exact) return exact;
  for (const [key, prices] of table) if (key.startsWith(`${name} (`)) return prices;
  return undefined;
}

export interface PriceBookOptions {
  fetch?: typeof fetch;
  now?: () => Date;
  log?: (line: string) => void;
  intervalMs?: number;
  timeoutMs?: number;
}

const REFRESH_MS = 12 * 3_600_000;
const FETCH_TIMEOUT_MS = 15_000;

export function parsePriceRef(ref: string): { source: PriceSourceId; name: string } | undefined {
  const m = PRICE_REF.exec(ref);
  return m ? { source: m[1] as PriceSourceId, name: (m[2] as string).trim() } : undefined;
}

/**
 * List prices scraped from the providers' pricing pages for the `price_ref`s found in config.
 * Fetches only the sources actually referenced; a failed fetch or parse keeps the last good values.
 */
export class PriceBook implements PriceLookup {
  private readonly refs: { ref: string; source: PriceSourceId; name: string }[];
  private readonly fetchFn: typeof fetch;
  private readonly now: () => Date;
  private readonly log: (line: string) => void;
  private readonly intervalMs: number;
  private readonly timeoutMs: number;
  private readonly tables = new Map<PriceSourceId, { table: Table; fetchedAt: string }>();
  private timer?: NodeJS.Timeout;

  constructor(refs: Iterable<string>, options: PriceBookOptions = {}) {
    this.refs = [...new Set(refs)].flatMap((ref) => {
      const p = parsePriceRef(ref);
      return p ? [{ ref, ...p }] : [];
    });
    this.fetchFn = options.fetch ?? globalThis.fetch;
    this.now = options.now ?? (() => new Date());
    this.log = options.log ?? ((line) => console.error("[switchboard]", line));
    this.intervalMs = options.intervalMs ?? REFRESH_MS;
    this.timeoutMs = options.timeoutMs ?? FETCH_TIMEOUT_MS;
  }

  get isEmpty(): boolean {
    return this.refs.length === 0;
  }

  /** Fetches now in the background and then every 12 hours. Never throws and never blocks the caller. */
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

  async refresh(): Promise<void> {
    const sources = [...new Set(this.refs.map((r) => r.source))];
    await Promise.all(sources.map((s) => this.fetchSource(s)));
  }

  private async fetchSource(id: PriceSourceId): Promise<void> {
    const source = SOURCES[id];
    try {
      const res = await this.fetchFn(source.url, { signal: AbortSignal.timeout(this.timeoutMs) });
      if (!res.ok) throw new Error(`HTTP ${res.status}`);
      const table = source.parse(await res.text());
      if (table.size === 0) throw new Error("no price table found");
      this.tables.set(id, { table, fetchedAt: this.now().toISOString() });
    } catch (err) {
      this.log(
        `price refresh failed for ${source.label}: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  }

  lookup(ref: string): ListPrice | undefined {
    const p = parsePriceRef(ref);
    const have = p && this.tables.get(p.source);
    if (!p || !have) return undefined;
    const prices = find(p.source, have.table, p.name);
    if (!prices || (prices.input === undefined && prices.output === undefined)) return undefined;
    return { ...prices, source: SOURCES[p.source].label, fetchedAt: have.fetchedAt };
  }
}
