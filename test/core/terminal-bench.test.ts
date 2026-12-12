import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { agentModels, parseConfig, tbenchRefs } from "../../src/config.js";
import { ArenaBoards, BenchBoards, withRanks } from "../../src/core/rankings.js";
import { SessionManager } from "../../src/core/sessions.js";
import { parseTbenchPage, TBENCH_URL, TerminalBenchBoard } from "../../src/core/terminal-bench.js";
import { openDb } from "../../src/db.js";
import { FakeDriver } from "../../src/drivers/fake.js";
import type { ModelInfo } from "../../src/types.js";

const PAGE = readFileSync(new URL("../fixtures/tbench/leaderboard.html", import.meta.url), "utf8");
const NOW = () => new Date("2026-12-12T08:00:00Z");

function fakeTbench(respond: (n: number) => Response = () => new Response(PAGE)) {
  const urls: string[] = [];
  const fetchFn = (async (url: string | URL) => {
    urls.push(String(url));
    return respond(urls.length);
  }) as typeof fetch;
  return { urls, fetchFn };
}

function board(refs: string[], fake = fakeTbench(), db = openDb(":memory:")) {
  const logs: string[] = [];
  const tb = new TerminalBenchBoard(refs, db, {
    fetch: fake.fetchFn,
    sleep: async () => {},
    now: NOW,
    log: (l) => logs.push(l),
  });
  return { tb, logs, db };
}

describe("terminal-bench page parser", () => {
  it("reads the leaderboard record from the page's flight data", () => {
    const page = parseTbenchPage(PAGE);
    expect(page.label).toBe("Terminal-Bench 4.1");
    expect(page.published).toBe("2026-12-12");
    expect(page.rows).toHaveLength(7);
    expect(page.rows[0]).toEqual({
      model: "Opus 5.5",
      agent: "Claude Code",
      effort: "max",
      accuracy: 65.76,
      rank: 3,
    });
  });

  it("drops rows without an accuracy and rejects a page without the record", () => {
    expect(parseTbenchPage(PAGE).rows.filter((r) => r.model === "Opus 5.5")).toHaveLength(1);
    expect(() => parseTbenchPage("<html><body>maintenance</body></html>")).toThrow(/no leaderboard record/);
  });
});

describe("terminal-bench board", () => {
  it("fetches the public leaderboard page", async () => {
    const fake = fakeTbench();
    const { tb } = board(["Opus 5.5"], fake);
    await tb.refresh();
    expect(fake.urls).toEqual([TBENCH_URL]);
    expect(tb.board()).toMatchObject({
      axes: ["terminal"],
      label: "Terminal-Bench 4.1",
      published: "2026-12-12",
    });
  });

  it("matches the exact model name only and takes its best run", async () => {
    const { tb } = board(["GLM-5.3"]);
    await tb.refresh();
    expect(tb.matchTerminal("GLM-5.3")).toEqual({
      accuracy: 41.21,
      boardRank: 35,
      name: "GLM-5.3",
      agent: "Claude Code",
      effort: "max",
    });
    expect(tb.matchTerminal("GLM-5.3-Flash")?.accuracy).toBe(36.97);
    expect(tb.matchTerminal("GLM 5.3")).toBeUndefined();
    expect(tb.matchTerminal("Sonnet 5.5")).toBeUndefined();
    expect(tb.matchTerminal("MiniMax M3")).toMatchObject({ agent: "mini-swe-agent", effort: "none" });
  });

  it("keeps the last good board when the page fails or comes back empty", async () => {
    const empty = PAGE.replace(/"rows\\?":\[.*\]\}/s, (m) => m.replace(/\[.*\]/s, "[]"));
    let mode: "ok" | "down" | "empty" = "ok";
    const fake = fakeTbench(() =>
      mode === "ok"
        ? new Response(PAGE)
        : mode === "down"
          ? new Response("", { status: 503 })
          : new Response(empty),
    );
    const { tb, logs } = board(["Opus 5.5"], fake);
    await tb.refresh();
    mode = "down";
    await tb.refresh();
    mode = "empty";
    await tb.refresh();
    expect(tb.matchTerminal("Opus 5.5")?.accuracy).toBe(65.76);
    expect(logs).toHaveLength(2);
    expect(logs[0]).toMatch(/keeping the stored board: HTTP 503/);
  });

  it("persists the board for a new instance", async () => {
    const db = openDb(":memory:");
    await board(["Kimi K3"], fakeTbench(), db).tb.refresh();
    const fake = fakeTbench();
    const { tb } = board(["Kimi K3"], fake, db);
    expect(tb.matchTerminal("Kimi K3")?.accuracy).toBe(23.03);
    expect(tb.board()?.fetchedAt).toBe("2026-12-12T08:00:00.000Z");
    expect(fake.urls).toHaveLength(0);
  });

  it("does nothing without tbench names", () => {
    const fake = fakeTbench();
    const { tb } = board([], fake);
    tb.start();
    tb.stop();
    expect(fake.urls).toHaveLength(0);
    expect(tb.board()).toBeUndefined();
  });
});

describe("terminal-bench ranks and config", () => {
  it("ranks terminal accuracy within the list, apart from the WebDev coding rank", () => {
    const m = (id: string, coding?: number, accuracy?: number): ModelInfo => ({
      id,
      default: false,
      bench: {
        ...(coding && { coding: { rating: coding, arenaRank: 1, arenaName: id } }),
        ...(accuracy && { terminal: { accuracy, boardRank: 1, name: id, agent: "Claude Code" } }),
      },
    });
    const ranked = withRanks([m("a", 1660, 23), m("b", 1620, 41), m("c", 1600)]);
    expect(ranked.map((x) => x.ranks)).toEqual([
      { coding: 1, terminal: 2 },
      { coding: 2, terminal: 1 },
      { coding: 3 },
    ]);
  });

  it("collects tbench names and adds the board to the catalog and snapshot", async () => {
    const config = parseConfig({
      agents: {
        fake: {
          driver: "fake",
          models: [{ id: "glm", tbench: "GLM-5.3" }, { id: "sonnet", tbench: "Sonnet 5.5" }, { id: "plain" }],
        },
      },
      workspaces: { w: "/tmp" },
    });
    expect(tbenchRefs(config)).toEqual(["GLM-5.3", "Sonnet 5.5"]);
    const db = openDb(":memory:");
    const { tb } = board(tbenchRefs(config), fakeTbench(), db);
    await tb.refresh();
    const bench = new BenchBoards(new ArenaBoards([], db), undefined, tb);
    const models = agentModels(config.agents.fake as never, { bench });
    expect(models[0]?.bench?.terminal?.accuracy).toBe(41.21);
    expect(models[0]?.ranks).toEqual({ terminal: 1 });
    expect(models[1]?.bench).toBeUndefined();
    const manager = new SessionManager({ config, db, drivers: { fake: new FakeDriver() }, bench });
    expect(manager.snapshot().benchmarks?.boards).toEqual([
      expect.objectContaining({ axes: ["terminal"], label: "Terminal-Bench 4.1", url: TBENCH_URL }),
    ]);
  });
});
