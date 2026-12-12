import { readFileSync } from "node:fs";
import type { AddressInfo } from "node:net";
import { type HTMLElement, Window } from "happy-dom";
import { afterEach, describe, expect, it } from "vitest";
import { ArenaBoards, ArtificialAnalysisBoard, BenchBoards } from "../../src/core/rankings.js";
import { SessionManager } from "../../src/core/sessions.js";
import { TerminalBenchBoard } from "../../src/core/terminal-bench.js";
import { openDb } from "../../src/db.js";
import { FakeDriver } from "../../src/drivers/fake.js";
import { createHttpApp } from "../../src/http/server.js";
import { createMcpServer } from "../../src/mcp/server.js";
import { baseConfig } from "./harness.js";

const closers: (() => Promise<unknown>)[] = [];
afterEach(async () => {
  for (const c of closers.splice(0).reverse()) await c();
});

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function until(check: () => boolean, what: string) {
  for (let i = 0; i < 250; i++) {
    if (check()) return;
    await sleep(20);
  }
  throw new Error(`timed out waiting for ${what}`);
}

const arenaFixture = (name: string) =>
  readFileSync(new URL(`../fixtures/arena/${name}.json`, import.meta.url), "utf8");

const arenaFetch = (async (url: string | URL) =>
  new Response(arenaFixture(new URL(String(url)).searchParams.get("config") as string))) as typeof fetch;

const aaPages = ["page1", "page2"].map((n) =>
  readFileSync(new URL(`../fixtures/aa/${n}.json`, import.meta.url), "utf8"),
);

const aaFetch = (async (url: string | URL) =>
  new Response(aaPages[Number(new URL(String(url)).searchParams.get("page")) - 1])) as typeof fetch;

const tbenchPage = readFileSync(new URL("../fixtures/tbench/leaderboard.html", import.meta.url), "utf8");
const tbenchFetch = (async () => new Response(tbenchPage)) as typeof fetch;

async function boot(withArena = false, withAa = false, withTbench = false) {
  const config = baseConfig({
    agents: {
      fake: {
        driver: "fake",
        default: true,
        models: [
          {
            id: "m1",
            label: "First",
            default: true,
            input_price: 1,
            output_price: 2,
            ...(withArena && { arena: "Claude Opus 5.5" }),
            ...(withAa && { aa: "claude-opus-5-5" }),
            ...(withTbench && { tbench: "Opus 5.5" }),
          },
          {
            id: "m2",
            label: "Second",
            ...(withArena && { arena: "GLM-5.3" }),
            ...(withAa && { aa: "kimi-k3" }),
            ...(withTbench && { tbench: "Sonnet 5.5" }),
          },
        ],
      },
    },
    workspaces: { w: "/tmp" },
    auth: { login: "none" },
  });
  const db = openDb(":memory:");
  const arena = new ArenaBoards(withArena ? ["Claude Opus 5.5", "GLM-5.3"] : [], db, {
    fetch: arenaFetch,
    sleep: async () => {},
  });
  const aa = withAa
    ? new ArtificialAnalysisBoard("k", db, { fetch: aaFetch, sleep: async () => {}, log: () => {} })
    : undefined;
  const tbench = withTbench
    ? new TerminalBenchBoard(["Opus 5.5", "Sonnet 5.5"], db, {
        fetch: tbenchFetch,
        sleep: async () => {},
        log: () => {},
      })
    : undefined;
  const bench = withArena || withAa || withTbench ? new BenchBoards(arena, aa, tbench) : undefined;
  await tbench?.refresh();
  await aa?.refresh();
  await arena.refresh();
  const manager = new SessionManager({
    config,
    db,
    drivers: { fake: new FakeDriver() },
    ...(bench && { bench }),
  });
  const app = createHttpApp({
    config,
    db,
    createMcpServer: () => createMcpServer(manager, { maxWaitMs: config.max_wait }),
    dashboard: manager,
  });
  const listener = app.listen(0, "127.0.0.1");
  await new Promise((r) => listener.once("listening", r));
  closers.push(
    () => new Promise((r) => listener.close(r)),
    () => manager.shutdown(),
  );
  return { manager, base: `http://127.0.0.1:${(listener.address() as AddressInfo).port}` };
}

async function open(base: string) {
  const html = await (await fetch(`${base}/dashboard`)).text();
  const window = new Window({
    url: `${base}/dashboard`,
    settings: { disableComputedStyleRendering: true, enableJavaScriptEvaluation: true },
  });
  window.fetch = ((u: string, init?: RequestInit) => fetch(new URL(u, base), init)) as never;
  closers.push(async () => window.happyDOM.abort());
  window.document.write(html);
  await until(() => !!window.document.querySelector(".mdl"), "the model list");
  return window;
}

const rows = (w: Window) => [...w.document.querySelectorAll(".mdl")] as HTMLElement[];

describe("dashboard model list", () => {
  it("offers Make default on non-default rows and resets to the config default", async () => {
    const { manager, base } = await boot();
    const w = await open(base);
    expect(rows(w).map((r) => r.querySelector(".mk")?.textContent ?? null)).toEqual([null, "Make default"]);
    expect(rows(w)[0]?.textContent).toContain("★ default");
    expect(rows(w)[1]?.textContent).toContain("no published price");
    expect(w.document.querySelector(".mreset")).toBeNull();

    (w.document.querySelectorAll(".mk")[0] as HTMLElement).click();
    await until(() => !!w.document.querySelector(".mreset"), "the reset button");
    expect(manager.agents()[0]?.model).toBe("m2");
    expect(rows(w).map((r) => r.querySelector(".mk")?.textContent ?? null)).toEqual(["Make default", null]);
    expect(w.document.querySelector(".mreset")?.textContent).toBe("Reset to config default (First)");

    (w.document.querySelector(".mreset") as HTMLElement).click();
    await until(() => !w.document.querySelector(".mreset"), "the reset");
    expect(manager.agents()[0]?.model).toBe("m1");
  });
});

describe("dashboard model comparison card", () => {
  const section = (w: Window) => w.document.querySelector(".mdls") as HTMLElement;

  it("shows ranks on rows and flips to the chart on tap and back", async () => {
    const { base } = await boot(true);
    const w = await open(base);
    expect(rows(w)[0]?.querySelector(".mr")?.textContent).toBe("#1 webdev · #1 reasoning · #1 value");
    expect(rows(w)[1]?.querySelector(".mr")?.textContent).toBe("#2 webdev · #2 reasoning");
    expect(section(w).getAttribute("aria-pressed")).toBe("false");
    expect(section(w).textContent).toContain("tap to compare");

    section(w).click();
    expect(section(w).getAttribute("aria-pressed")).toBe("true");
    expect(section(w).classList.contains("flipped")).toBe(true);
    const back = section(w).querySelector(".face.back") as HTMLElement;
    expect(back.querySelectorAll(".bc-row").length).toBe(2);
    expect(back.querySelectorAll(".bc-bar.c-coding").length).toBe(2);
    expect((back.querySelector(".bc-bar.c-coding") as HTMLElement).style.width).toBe("100.0%");
    expect(back.querySelector(".bc-line.none")?.textContent).toBe("no data");
    expect(back.textContent).toContain("tap to flip back");
    expect(back.textContent).toContain("WebDev (2026-12-10)");
    expect(back.querySelector("a")?.getAttribute("href")).toBe("https://lmarena.ai/leaderboard");

    await sleep(100);
    expect(section(w).getAttribute("aria-pressed")).toBe("true");
    section(w).click();
    expect(section(w).getAttribute("aria-pressed")).toBe("false");
  });

  it("shows intel and speed in the tag and five bars per model on the back", async () => {
    const { base } = await boot(true, true);
    const w = await open(base);
    expect(rows(w)[0]?.querySelector(".mr")?.textContent).toBe(
      "#1 webdev · #1 reasoning · #1 intel · #1 speed · #1 value",
    );
    expect(rows(w)[1]?.querySelector(".mr")?.textContent).toBe(
      "#2 webdev · #2 reasoning · intel: no data · #2 speed",
    );
    section(w).click();
    const back = section(w).querySelector(".face.back") as HTMLElement;
    const chartRows = [...back.querySelectorAll(".bc-row")] as HTMLElement[];
    expect(chartRows.map((r) => r.querySelectorAll(".bc-line").length)).toEqual([5, 5]);
    expect(chartRows[0]?.querySelectorAll(".bc-bar").length).toBe(5);
    expect(chartRows[1]?.querySelectorAll(".bc-bar").length).toBe(3);
    expect(chartRows[1]?.querySelectorAll(".bc-line.none").length).toBe(2);
    expect(chartRows[1]?.querySelector(".bc-line.none")?.textContent).toBe("no data");
    expect(chartRows[0]?.querySelector(".bc-bar.c-intelligence")).not.toBeNull();
    expect(chartRows[0]?.querySelector(".bc-tps")?.textContent).toBe("116 tok/s");
    expect(chartRows[1]?.querySelector(".bc-tps")?.textContent).toBe("47 tok/s");
    expect(back.querySelectorAll(".bc-leg span").length).toBe(5);
    const note = back.querySelector(".bc-note") as HTMLElement;
    expect(note.textContent).toContain("Intelligence & speed: Artificial Analysis (");
    const link = [...note.querySelectorAll("a")].find((a) => a.textContent === "Artificial Analysis");
    expect(link?.getAttribute("href")).toBe("https://artificialanalysis.ai");
    expect(link?.getAttribute("target")).toBe("_blank");
    expect(link?.getAttribute("rel")).toBe("noopener");
  });

  it("shows Terminal-Bench as its own coding rank and bar, no data where the model has no entry", async () => {
    const { base } = await boot(true, false, true);
    const w = await open(base);
    expect(rows(w)[0]?.querySelector(".mr")?.textContent).toBe(
      "#1 webdev · #1 terminal · #1 reasoning · #1 value",
    );
    expect(rows(w)[1]?.querySelector(".mr")?.textContent).toBe(
      "#2 webdev · terminal: no data · #2 reasoning",
    );
    expect(rows(w)[0]?.querySelector(".mr")?.getAttribute("title")).toContain(
      "Coding, Terminal-Bench 65.8% (Claude Code, max)",
    );
    section(w).click();
    const back = section(w).querySelector(".face.back") as HTMLElement;
    const chartRows = [...back.querySelectorAll(".bc-row")] as HTMLElement[];
    expect(chartRows.map((r) => r.querySelectorAll(".bc-line").length)).toEqual([4, 4]);
    expect(chartRows[0]?.querySelector(".bc-bar.c-terminal")).not.toBeNull();
    expect(chartRows[0]?.querySelector(".bc-tps")?.textContent).toBe("66%");
    expect(chartRows[1]?.querySelector(".bc-bar.c-terminal")).toBeNull();
    expect(chartRows[1]?.querySelectorAll(".bc-line.none").length).toBe(2);
    const note = back.querySelector(".bc-note") as HTMLElement;
    expect(note.textContent).toContain(
      "Terminal coding: Terminal-Bench 4.1 (2026-12-12), best agent run of the exact model",
    );
    const link = [...note.querySelectorAll("a")].find((a) => a.textContent === "Terminal-Bench 4.1");
    expect(link?.getAttribute("href")).toBe("https://www.tbench.ai/leaderboard");
  });

  it("works with Artificial Analysis alone and omits LMArena from the footnote", async () => {
    const { base } = await boot(false, true);
    const w = await open(base);
    expect(rows(w)[0]?.querySelector(".mr")?.textContent).toBe("#1 intel · #1 speed");
    section(w).click();
    const note = (section(w).querySelector(".bc-note") as HTMLElement).textContent;
    expect(note).not.toContain("LMArena");
    expect(note).toContain("Artificial Analysis");
  });

  it("flips from the keyboard", async () => {
    const { base } = await boot(true);
    const w = await open(base);
    section(w).dispatchEvent(new w.KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    expect(section(w).getAttribute("aria-pressed")).toBe("true");
  });

  it("does not flip when Make default is tapped", async () => {
    const { manager, base } = await boot(true);
    const w = await open(base);
    (w.document.querySelector(".mk") as HTMLElement).click();
    await until(() => !!w.document.querySelector(".mreset"), "the reset button");
    expect(manager.agents()[0]?.model).toBe("m2");
    expect(section(w).getAttribute("aria-pressed")).toBe("false");
    (w.document.querySelector(".mreset") as HTMLElement).click();
    await until(() => !w.document.querySelector(".mreset"), "the reset");
    expect(section(w).getAttribute("aria-pressed")).toBe("false");
  });

  it("stays a plain list without any arena reference", async () => {
    const { base } = await boot();
    const w = await open(base);
    expect(section(w).getAttribute("role")).toBeNull();
    expect(w.document.querySelector(".mr")).toBeNull();
  });
});
