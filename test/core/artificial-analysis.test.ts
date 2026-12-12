import { readFileSync } from "node:fs";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { describe, expect, it } from "vitest";
import { aaRefs, agentModels, parseConfig } from "../../src/config.js";
import {
  ArenaBoards,
  ArtificialAnalysisBoard,
  BenchBoards,
  parseAaPage,
  withRanks,
} from "../../src/core/rankings.js";
import { SessionManager } from "../../src/core/sessions.js";
import { openDb } from "../../src/db.js";
import { FakeDriver } from "../../src/drivers/fake.js";
import { createMcpServer } from "../../src/mcp/server.js";
import type { ModelInfo } from "../../src/types.js";

const fixture = (name: string) =>
  JSON.parse(readFileSync(new URL(`../fixtures/aa/${name}.json`, import.meta.url), "utf8"));
const PAGES = [fixture("page1"), fixture("page2")];
const KEY = "test-key-123";
const quiet = () => {};

interface Call {
  url: string;
  headers: Record<string, string>;
}

interface FakeOptions {
  fail?: (page: number, n: number) => Response | undefined;
  remaining?: string;
  pages?: unknown[];
}

function fakeAa(options: FakeOptions = {}) {
  const calls: Call[] = [];
  const pages = options.pages ?? PAGES;
  const fetchFn = (async (url: string | URL, init?: RequestInit) => {
    calls.push({ url: String(url), headers: { ...(init?.headers as Record<string, string>) } });
    const page = Number(new URL(String(url)).searchParams.get("page"));
    const failure = options.fail?.(page, calls.length);
    if (failure) return failure;
    return new Response(JSON.stringify(pages[page - 1]), {
      status: 200,
      headers: { "x-ratelimit-remaining": options.remaining ?? "90" },
    });
  }) as typeof fetch;
  const sleeps: number[] = [];
  const sleep = async (ms: number) => {
    sleeps.push(ms);
  };
  return { calls, sleeps, fetchFn, sleep };
}

function board(fake = fakeAa(), db = openDb(":memory:"), now = () => new Date("2026-12-12T08:00:00Z")) {
  const logs: string[] = [];
  const aa = new ArtificialAnalysisBoard(KEY, db, {
    fetch: fake.fetchFn,
    sleep: fake.sleep,
    now,
    log: (l) => logs.push(l),
  });
  return { aa, db, fake, logs };
}

describe("artificial analysis page parser", () => {
  it("reads intelligence and speed, leaving null and missing values undefined", () => {
    const rows = [...parseAaPage(PAGES[0]).rows, ...parseAaPage(PAGES[1]).rows];
    const bySlug = Object.fromEntries(rows.map((r) => [r.slug, r]));
    expect(bySlug["claude-opus-5-5"]).toEqual({
      slug: "claude-opus-5-5",
      name: "Claude Opus 5.5 (Max, Default Fallback)",
      intelligence: 59,
      speed: 116,
    });
    expect(bySlug["kimi-k3"]).toEqual({ slug: "kimi-k3", name: "Kimi K3 (Max)", speed: 47 });
    expect(bySlug["glm-4-5v"]).toEqual({ slug: "glm-4-5v", name: "GLM-4.5V (Non-reasoning)" });
    expect(parseAaPage(PAGES[0]).totalPages).toBe(2);
  });

  it("treats a row without performance_v3 as having no speed", () => {
    const page = {
      pagination: { total_pages: 1 },
      data: [
        {
          slug: "x",
          name: "X",
          evaluations: { artificial_analysis_intelligence_index: 40 },
          performance: { median_output_tokens_per_second: 99 },
        },
      ],
    };
    expect(parseAaPage(page).rows).toEqual([{ slug: "x", name: "X", intelligence: 40 }]);
  });

  it("rejects other shapes", () => {
    expect(() => parseAaPage({ error: "nope" })).toThrow();
    expect(() => parseAaPage(null)).toThrow();
  });
});

describe("artificial analysis fetching", () => {
  it("pages up to total_pages one second apart, with the key only in a header", async () => {
    const { aa, fake } = board();
    await aa.refresh();
    expect(fake.calls.map((c) => c.url)).toEqual([
      "https://artificialanalysis.ai/api/v2/language/models/free?page=1",
      "https://artificialanalysis.ai/api/v2/language/models/free?page=2",
    ]);
    expect(fake.sleeps).toEqual([1000]);
    for (const c of fake.calls) {
      expect(c.headers["x-api-key"]).toBe(KEY);
      expect(c.url).not.toContain(KEY);
    }
    expect(aa.matchAa("glm-5-3")?.speed?.tokensPerSecond).toBe(86);
    expect(aa.board()).toEqual({
      axes: ["intelligence", "speed"],
      label: "Artificial Analysis",
      url: "https://artificialanalysis.ai",
      published: "2026-12-12",
      fetchedAt: "2026-12-12T08:00:00.000Z",
    });
  });

  it("matches slugs exactly and reports no data for null or missing values", async () => {
    const { aa } = board();
    await aa.refresh();
    expect(aa.matchAa("claude-opus-5-5")).toEqual({
      intelligence: { score: 59, name: "Claude Opus 5.5 (Max, Default Fallback)" },
      speed: { tokensPerSecond: 116, name: "Claude Opus 5.5 (Max, Default Fallback)" },
    });
    expect(aa.matchAa("kimi-k3")?.intelligence).toBeUndefined();
    expect(aa.matchAa("kimi-k3")?.speed?.tokensPerSecond).toBe(47);
    expect(aa.matchAa("glm-4-5v")).toBeUndefined();
    expect(aa.matchAa("claude-opus")).toBeUndefined();
  });

  it("retries a page twice with backoff", async () => {
    const fake = fakeAa({ fail: (_p, n) => (n <= 2 ? new Response("", { status: 200 }) : undefined) });
    const { aa } = board(fake);
    await aa.refresh();
    expect(fake.sleeps.slice(0, 2)).toEqual([2000, 5000]);
    expect(aa.matchAa("glm-5-3")).toBeDefined();
  });

  it("keeps the last good board when a page keeps failing", async () => {
    let broken = false;
    const fake = fakeAa({
      fail: (p) => (broken && p === 2 ? new Response("oops", { status: 500 }) : undefined),
    });
    let t = Date.parse("2026-12-12T08:00:00Z");
    const { aa, logs } = board(fake, openDb(":memory:"), () => new Date(t));
    await aa.refresh();
    const before = aa.board();
    broken = true;
    t += 25 * 3_600_000;
    const calls = fake.calls.length;
    await aa.refresh();
    expect(fake.calls.length - calls).toBe(1 + 3);
    expect(aa.board()).toEqual(before);
    expect(aa.matchAa("glm-5-3")).toBeDefined();
    expect(logs).toHaveLength(1);
    expect(logs[0]).not.toContain(KEY);
  });

  it("skips and logs one line when the daily quota is nearly used", async () => {
    const fake = fakeAa({ remaining: "9" });
    const { aa, logs } = board(fake);
    await aa.refresh();
    expect(fake.calls).toHaveLength(1);
    expect(aa.board()).toBeUndefined();
    expect(logs).toHaveLength(1);
  });

  it("does not fetch at startup when the stored board is under 20 hours old", async () => {
    const first = board();
    await first.aa.refresh();
    const fake = fakeAa();
    const hours = (n: number) => () => new Date(Date.parse("2026-12-12T08:00:00Z") + n * 3_600_000);
    const again = board(fake, first.db, hours(19));
    await again.aa.refresh(true);
    expect(fake.calls).toEqual([]);
    expect(again.aa.matchAa("glm-5-3")).toBeDefined();

    const stale = board(fake, first.db, hours(21));
    await stale.aa.refresh(true);
    expect(fake.calls).toHaveLength(2);
  });

  it("persists the board for a new instance", async () => {
    const first = board();
    await first.aa.refresh();
    const second = board(fakeAa(), first.db);
    expect(second.aa.board()).toEqual(first.aa.board());
    expect(second.aa.matchAa("kimi-k3")?.speed?.tokensPerSecond).toBe(47);
    expect(second.fake.calls).toEqual([]);
  });
});

const model = (id: string, extra: Partial<ModelInfo> = {}): ModelInfo => ({ id, default: false, ...extra });
const aaBench = (intelligence?: number, speed?: number): Pick<ModelInfo, "bench"> => ({
  bench: {
    ...(intelligence !== undefined && { intelligence: { score: intelligence, name: "x" } }),
    ...(speed !== undefined && { speed: { tokensPerSecond: speed, name: "x" } }),
  },
});

describe("ranks for the Artificial Analysis axes", () => {
  it("ranks intelligence and speed within the list, ties sharing, no data left out", () => {
    const out = withRanks([
      model("a", aaBench(50, 100)),
      model("b", aaBench(60)),
      model("c", aaBench(50, 100)),
      model("d", aaBench(undefined, 200)),
      model("e"),
    ]);
    const ranks = Object.fromEntries(out.map((m) => [m.id, m.ranks]));
    expect(ranks.a).toEqual({ intelligence: 2, speed: 2 });
    expect(ranks.b).toEqual({ intelligence: 1 });
    expect(ranks.c).toEqual({ intelligence: 2, speed: 2 });
    expect(ranks.d).toEqual({ speed: 1 });
    expect(ranks.e).toBeUndefined();
  });
});

describe("config, snapshot and MCP", () => {
  const config = parseConfig({
    agents: {
      fake: {
        driver: "fake",
        models: [
          { id: "big", aa: "claude-opus-5-5", default: true },
          { id: "kimi", aa: "kimi-k3" },
          { id: "plain" },
        ],
      },
    },
    workspaces: { w: "/tmp" },
    rankings: { artificial_analysis: {} },
  });

  it("parses the section with its default env var and collects aa slugs", () => {
    expect(config.rankings.artificial_analysis?.api_key_env).toBe("ARTIFICIAL_ANALYSIS_API_KEY");
    expect(parseConfig({ ...config, rankings: undefined }).rankings.artificial_analysis).toBeUndefined();
    expect(aaRefs(config)).toEqual(["claude-opus-5-5", "kimi-k3"]);
    expect(() =>
      parseConfig({ ...config, agents: { fake: { driver: "fake", models: [{ id: "x", aa: "" }] } } }),
    ).toThrow();
  });

  async function loaded() {
    const db = openDb(":memory:");
    const { aa } = board(fakeAa(), db);
    await aa.refresh();
    const arena = new ArenaBoards([], db, { log: quiet });
    return new BenchBoards(arena, aa);
  }

  it("adds bench and ranks to the catalog and the board to the snapshot", async () => {
    const bench = await loaded();
    const agent = config.agents.fake as Parameters<typeof agentModels>[0];
    const models = agentModels(agent, { bench });
    expect(models.find((m) => m.id === "big")?.bench?.intelligence?.score).toBe(59);
    expect(models.find((m) => m.id === "big")?.ranks).toEqual({ intelligence: 1, speed: 1 });
    expect(models.find((m) => m.id === "kimi")?.ranks).toEqual({ speed: 2 });
    expect(models.find((m) => m.id === "plain")?.ranks).toBeUndefined();

    const manager = new SessionManager({
      config,
      db: openDb(":memory:"),
      drivers: { fake: new FakeDriver() },
      bench,
    });
    expect(manager.snapshot().benchmarks?.boards).toEqual([
      {
        axes: ["intelligence", "speed"],
        label: "Artificial Analysis",
        url: "https://artificialanalysis.ai",
        published: "2026-12-12",
        fetchedAt: "2026-12-12T08:00:00.000Z",
      },
    ]);
    await manager.shutdown();
  });

  it("lists the new ranks in the agents tool", async () => {
    const bench = await loaded();
    const manager = new SessionManager({
      config,
      db: openDb(":memory:"),
      drivers: { fake: new FakeDriver() },
      bench,
    });
    const server = createMcpServer(manager, { maxWaitMs: 200 });
    const [a, b] = InMemoryTransport.createLinkedPair();
    const client = new Client({ name: "test", version: "0" });
    await Promise.all([server.connect(a), client.connect(b)]);
    const r = (await client.callTool({ name: "agents", arguments: {} })) as unknown as {
      content: { text: string }[];
    };
    const text = r.content[0]?.text ?? "";
    expect(text).toContain("[#1 intelligence, #1 speed in this list]");
    expect(text).toContain("[#2 speed in this list]");
    await manager.shutdown();
  });
});
