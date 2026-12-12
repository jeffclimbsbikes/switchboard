import { readFileSync } from "node:fs";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { describe, expect, it } from "vitest";
import { agentModels, arenaRefs, parseConfig } from "../../src/config.js";
import { ArenaBoards, arenaMatches, parseArenaPage, valueScore, withRanks } from "../../src/core/rankings.js";
import { SessionManager } from "../../src/core/sessions.js";
import { openDb } from "../../src/db.js";
import { FakeDriver } from "../../src/drivers/fake.js";
import { createMcpServer } from "../../src/mcp/server.js";
import type { ModelInfo } from "../../src/types.js";

const fixture = (name: string) =>
  JSON.parse(readFileSync(new URL(`../fixtures/arena/${name}.json`, import.meta.url), "utf8"));
const WEBDEV = fixture("webdev");
const TEXT = fixture("text");

function pageOf(source: typeof WEBDEV, offset: number, total = source.rows.length) {
  return { ...source, rows: source.rows.slice(offset, offset + 100), num_rows_total: total };
}

interface Call {
  config: string;
  offset: number;
}

function fakeArena(options: { fail?: (call: Call, n: number) => Response | undefined } = {}) {
  const calls: Call[] = [];
  const fetchFn = (async (url: string | URL) => {
    const u = new URL(String(url));
    const call = {
      config: u.searchParams.get("config") as string,
      offset: Number(u.searchParams.get("offset")),
    };
    calls.push(call);
    const failure = options.fail?.(call, calls.length);
    if (failure) return failure;
    const source = call.config === "webdev" ? WEBDEV : TEXT;
    return new Response(JSON.stringify(pageOf(source, call.offset)), { status: 200 });
  }) as typeof fetch;
  const sleeps: number[] = [];
  const sleep = async (ms: number) => {
    sleeps.push(ms);
  };
  return { calls, sleeps, fetchFn, sleep };
}

const REFS = ["Claude Opus 5.5", "GLM-5.3", "GLM-5.3-Flash"];
const quiet = () => {};

function boards(refs: string[], fake = fakeArena(), db = openDb(":memory:")) {
  return {
    db,
    fake,
    arena: new ArenaBoards(refs, db, { fetch: fake.fetchFn, sleep: fake.sleep, log: quiet }),
  };
}

describe("arena page parser", () => {
  it("reads the real row layout", () => {
    const page = parseArenaPage(WEBDEV);
    expect(page.total).toBe(8);
    expect(page.published).toBe("2026-12-10");
    expect(page.rows[0]).toMatchObject({ name: "Claude Opus 5.5 (Max)", rank: 1, votes: 6167 });
    expect(page.rows[0]?.rating).toBeCloseTo(1817.36, 2);
  });

  it("drops rows without a name or a rating and rejects other shapes", () => {
    const page = parseArenaPage({
      num_rows_total: 2,
      rows: [
        { row: { model_name: "A", rating: 1500, rank: 3, vote_count: 10 } },
        { row: { model_name: "B" } },
      ],
    });
    expect(page.rows.map((r) => r.name)).toEqual(["A"]);
    expect(() => parseArenaPage({ error: "rate limited" })).toThrow();
  });
});

describe("arena matching", () => {
  it("matches the exact name or the name followed by a parenthesis", () => {
    expect(arenaMatches("GLM-5.3 (Max)", "GLM-5.3")).toBe(true);
    expect(arenaMatches("GLM-5.3", "GLM-5.3")).toBe(true);
    expect(arenaMatches("GLM-5.3-Flash", "GLM-5.3")).toBe(false);
    expect(arenaMatches("DeepSeek-V4-Pro Preview (High)", "DeepSeek-V4-Pro")).toBe(false);
  });

  it("uses the highest rating among matching rows, per board", async () => {
    const { arena } = boards(REFS);
    await arena.refresh();
    expect(arena.match("coding", ["Claude Opus 5.5"])).toMatchObject({
      arenaName: "Claude Opus 5.5 (Max)",
      arenaRank: 1,
    });
    expect(arena.match("reasoning", ["Claude Opus 5.5"])).toMatchObject({
      arenaName: "Claude Opus 5.5 (High)",
      arenaRank: 4,
    });
    expect(arena.match("coding", ["GLM-5.3"])?.arenaName).toBe("GLM-5.3 (Max)");
    expect(arena.match("coding", ["GLM-5.3-Flash"])?.arenaName).toBe("GLM-5.3-Flash");
    expect(arena.match("coding", ["GLM-5.3", "GLM-5.3-Flash"])?.arenaName).toBe("GLM-5.3 (Max)");
  });

  it("matches a dated DeepSeek snapshot exactly and never fuzzily", async () => {
    const { arena } = boards(["x"]);
    await arena.refresh();
    expect(arena.match("coding", ["DeepSeek-V4-Pro (High, 20260813)"])?.arenaName).toBe(
      "DeepSeek-V4-Pro (High, 20260813)",
    );
    expect(arena.match("coding", ["DeepSeek-V4.1-Flash-20261017"])?.arenaName).toBe(
      "DeepSeek-V4.1-Flash-20261017 (Max)",
    );
    expect(arena.match("reasoning", ["DeepSeek-V4.1-Flash-20261017"])).toBeUndefined();
    expect(arena.match("coding", ["Gemini"])).toBeUndefined();
  });
});

describe("arena fetching", () => {
  it("fetches the two boards sequentially, pausing between requests", async () => {
    const { arena, fake } = boards(REFS);
    await arena.refresh();
    expect(fake.calls).toEqual([
      { config: "webdev", offset: 0 },
      { config: "text", offset: 0 },
    ]);
    expect(fake.sleeps).toEqual([1500]);
    expect(arena.boards()).toEqual([
      expect.objectContaining({ axis: "coding", label: "LMArena WebDev", published: "2026-12-10" }),
      expect.objectContaining({
        axis: "reasoning",
        label: "LMArena Text · Hard Prompts",
        published: "2026-11-22",
      }),
    ]);
  });

  it("pages with offset until the reported total", async () => {
    const many = {
      ...WEBDEV,
      rows: Array.from({ length: 230 }, (_, i) => ({
        row: {
          model_name: `M${i}`,
          rating: 1000 + i,
          rank: i + 1,
          vote_count: 1,
          leaderboard_publish_date: "2026-12-10",
        },
      })),
    };
    const calls: number[] = [];
    const fetchFn = (async (url: string | URL) => {
      const offset = Number(new URL(String(url)).searchParams.get("offset"));
      if (new URL(String(url)).searchParams.get("config") === "text")
        return new Response("{}", { status: 500 });
      calls.push(offset);
      return new Response(JSON.stringify(pageOf(many, offset)));
    }) as typeof fetch;
    const arena = new ArenaBoards(["M229"], openDb(":memory:"), {
      fetch: fetchFn,
      sleep: async () => {},
      log: quiet,
    });
    await arena.refresh();
    expect(calls).toEqual([0, 100, 200]);
    expect(arena.match("coding", ["M229"])?.rating).toBe(1229);
  });

  it("retries an empty body with backoff", async () => {
    const fake = fakeArena({ fail: (_c, n) => (n <= 2 ? new Response("", { status: 200 }) : undefined) });
    const { arena } = boards(REFS, fake);
    await arena.refresh();
    expect(fake.sleeps.slice(0, 2)).toEqual([2000, 5000]);
    expect(arena.match("coding", ["GLM-5.3"])).toBeDefined();
  });

  it("keeps the last good board when a page keeps failing", async () => {
    let broken = false;
    const fake = fakeArena({
      fail: (c) => (broken && c.config === "webdev" ? new Response("not json", { status: 200 }) : undefined),
    });
    const { arena } = boards(REFS, fake);
    await arena.refresh();
    const before = arena.match("coding", ["GLM-5.3"]);
    broken = true;
    const webdevBefore = fake.calls.filter((c) => c.config === "webdev").length;
    await arena.refresh();
    expect(fake.sleeps).toContain(10000);
    expect(fake.calls.filter((c) => c.config === "webdev").length - webdevBefore).toBe(4);
    expect(arena.match("coding", ["GLM-5.3"])).toEqual(before);
    expect(arena.boards().map((b) => b.axis)).toEqual(["coding", "reasoning"]);
  });

  it("persists the board so a new instance has it without fetching", async () => {
    const { arena, db } = boards(REFS);
    await arena.refresh();
    const fake = fakeArena();
    const again = new ArenaBoards(REFS, db, { fetch: fake.fetchFn, sleep: fake.sleep, log: quiet });
    expect(fake.calls).toEqual([]);
    expect(again.match("coding", ["Claude Opus 5.5"])?.arenaName).toBe("Claude Opus 5.5 (Max)");
    expect(again.boards()).toEqual(arena.boards());
  });

  it("does nothing without arena references", async () => {
    const { arena, fake } = boards([]);
    arena.start();
    arena.stop();
    expect(fake.calls).toEqual([]);
    expect(arena.boards()).toEqual([]);
  });
});

const model = (id: string, extra: Partial<ModelInfo> = {}): ModelInfo => ({ id, default: false, ...extra });
const bench = (coding?: number, reasoning?: number): Pick<ModelInfo, "bench"> => ({
  bench: {
    ...(coding !== undefined && { coding: { rating: coding, arenaRank: 1, arenaName: "x" } }),
    ...(reasoning !== undefined && { reasoning: { rating: reasoning, arenaRank: 1, arenaName: "x" } }),
  },
});

describe("ranks within a list", () => {
  it("ranks each axis among the models that have it, with ties sharing a rank", () => {
    const out = withRanks([
      model("a", bench(1500, 1400)),
      model("b", bench(1600)),
      model("c", bench(1500, 1450)),
      model("d"),
    ]);
    const ranks = Object.fromEntries(out.map((m) => [m.id, m.ranks]));
    expect(ranks.b).toEqual({ coding: 1 });
    expect(ranks.a).toEqual({ coding: 2, reasoning: 2 });
    expect(ranks.c).toEqual({ coding: 2, reasoning: 1 });
    expect(ranks.d).toBeUndefined();
  });

  it("computes value as mean rating above 1000 per 3:1 blended price", () => {
    const m = model("a", { inputPrice: 2, outputPrice: 6, ...bench(1600, 1400) });
    expect(valueScore(m)).toBeCloseTo(((1600 + 1400) / 2 - 1000) / ((3 * 2 + 6) / 4));
    expect(valueScore(model("b", { inputPrice: 1, ...bench(1500) }))).toBeUndefined();
    expect(valueScore(model("c", { inputPrice: 1, outputPrice: 1 }))).toBeUndefined();
    expect(valueScore(model("d", { inputPrice: 0, outputPrice: 0, ...bench(1500) }))).toBeUndefined();
    expect(valueScore(model("e", { inputPrice: 1, outputPrice: 1, ...bench(900) }))).toBe(0);
  });

  it("ranks value best first and skips models without price or rating", () => {
    const out = withRanks([
      model("cheap", { inputPrice: 1, outputPrice: 1, ...bench(1500) }),
      model("pricey", { inputPrice: 4, outputPrice: 4, ...bench(1700) }),
      model("tie", { inputPrice: 1, outputPrice: 1, ...bench(1500) }),
      model("free-text", { ...bench(1900) }),
    ]);
    const value = Object.fromEntries(out.map((m) => [m.id, m.ranks?.value]));
    expect(value).toEqual({ cheap: 1, tie: 1, pricey: 3, "free-text": undefined });
  });
});

describe("config and snapshot", () => {
  const config = parseConfig({
    agents: {
      fake: {
        driver: "fake",
        models: [
          { id: "big", arena: "Claude Opus 5.5", input_price: 4, output_price: 20, default: true },
          { id: "glm", arena: ["GLM-5.3", "GLM-5.3-Flash"], input_price: 1, output_price: 4 },
          { id: "plain" },
        ],
      },
    },
    workspaces: { w: "/tmp" },
  });

  it("collects arena references from every model", () => {
    expect(arenaRefs(config)).toEqual(["Claude Opus 5.5", "GLM-5.3", "GLM-5.3-Flash"]);
    expect(() =>
      parseConfig({ ...config, agents: { fake: { driver: "fake", models: [{ id: "x", arena: "" }] } } }),
    ).toThrow();
  });

  it("adds bench and ranks to the catalog and benchmarks to the dashboard snapshot", async () => {
    const { arena } = boards(arenaRefs(config));
    await arena.refresh();
    const agent = config.agents.fake as Parameters<typeof agentModels>[0];
    const models = agentModels(agent, { bench: arena });
    expect(models.find((m) => m.id === "big")?.bench?.coding?.arenaName).toBe("Claude Opus 5.5 (Max)");
    expect(models.find((m) => m.id === "big")?.ranks).toMatchObject({ coding: 1, reasoning: 1 });
    expect(models.find((m) => m.id === "glm")?.ranks?.coding).toBe(2);
    expect(models.find((m) => m.id === "plain")?.ranks).toBeUndefined();
    expect(agentModels(agent).every((m) => !m.bench && !m.ranks)).toBe(true);

    const manager = new SessionManager({
      config,
      db: openDb(":memory:"),
      drivers: { fake: new FakeDriver() },
      bench: arena,
    });
    const snap = manager.snapshot();
    expect(snap.benchmarks?.boards.map((b) => b.axis)).toEqual(["coding", "reasoning"]);
    expect(snap.benchmarks?.boards[0]).toMatchObject({
      url: "https://lmarena.ai/leaderboard",
      published: "2026-12-10",
    });
    expect(snap.catalog.fake?.[0]?.ranks?.coding).toBe(1);
    await manager.shutdown();

    const plain = new SessionManager({ config, db: openDb(":memory:"), drivers: { fake: new FakeDriver() } });
    expect(plain.snapshot().benchmarks).toBeUndefined();
    await plain.shutdown();
  });
});

describe("MCP agents tool", () => {
  it("appends the in-list ranks to model lines that have them", async () => {
    const config = parseConfig({
      agents: {
        fake: {
          driver: "fake",
          models: [
            { id: "big", arena: "Claude Opus 5.5", input_price: 4, output_price: 20 },
            { id: "plain" },
          ],
        },
      },
      workspaces: { w: "/tmp" },
    });
    const { arena } = boards(arenaRefs(config));
    await arena.refresh();
    const manager = new SessionManager({
      config,
      db: openDb(":memory:"),
      drivers: { fake: new FakeDriver() },
      bench: arena,
    });
    const server = createMcpServer(manager, { maxWaitMs: 200 });
    const [a, b] = InMemoryTransport.createLinkedPair();
    const client = new Client({ name: "test", version: "0" });
    await Promise.all([server.connect(a), client.connect(b)]);
    const r = (await client.callTool({ name: "agents", arguments: {} })) as unknown as {
      content: { text: string }[];
    };
    const text = r.content[0]?.text ?? "";
    expect(text).toContain(
      "  · big (in/out $4/$20 per M) [#1 coding (WebDev), #1 reasoning, #1 value in this list]",
    );
    expect(text).toContain("  · plain (no published price)\n");
    await manager.shutdown();
  });
});
