import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import {
  type AgentConfig,
  agentDefaultModel,
  agentModels,
  parseConfig,
  priceRefs,
} from "../../src/config.js";
import {
  PriceBook,
  parseAnthropicPricing,
  parseOllamaPricing,
  parsePriceRef,
} from "../../src/core/pricing.js";

const fixture = (name: string) =>
  readFileSync(new URL(`../fixtures/pricing/${name}`, import.meta.url), "utf8");
const OLLAMA = fixture("ollama.html");
const ANTHROPIC = fixture("anthropic.md");

describe("ollama pricing parser", () => {
  const table = parseOllamaPricing(OLLAMA);

  it("reads input and output from the exact model row", () => {
    expect(table.get("glm-5.3")).toEqual({ input: 1.4, output: 4.4 });
    expect(table.get("kimi-k3.1-pro")).toEqual({ input: 2, output: 10 });
    expect(table.get("beam")).toEqual({ input: 0.125, output: 0.4 });
  });

  it("keeps Off-Peak rows apart from the base model", () => {
    expect(table.get("deepseek-v4.1-flash")).toEqual({ input: 0.3, output: 1.2 });
    expect(table.get("deepseek-v4.1-flash (Off-Peak)")).toEqual({ input: 0.15, output: 0.6 });
    expect(table.has("deepseek-v4.1")).toBe(false);
  });

  it("treats a dash as not published", () => {
    expect(table.get("clef")).toEqual({ input: 0.24 });
  });

  it("decodes entities and strips tags in cells", () => {
    const html = "<tr><td><a>a&amp;b</a></td><td>$1.50</td><td>-</td><td>$&#50;.00</td></tr>";
    expect(parseOllamaPricing(html).get("a&b")).toEqual({ input: 1.5, output: 2 });
  });
});

describe("anthropic pricing parser", () => {
  const table = parseAnthropicPricing(ANTHROPIC);

  it("takes input from the second column and output from the last", () => {
    expect(table.get("Claude Opus 5.5")).toEqual({ input: 4, output: 20 });
    expect(table.get("Claude Opus 5")).toEqual({ input: 5, output: 25 });
    expect(table.get("Claude Sonnet 5")).toEqual({ input: 2, output: 10 });
  });

  it("only reads the first model table", () => {
    expect(table.get("Claude Opus 5.5")?.input).toBe(4);
  });

  it("keeps the first of several rows for one model", () => {
    const book = new PriceBook(["anthropic:Claude Haiku 5.5", "anthropic:Claude Haiku 4.5"], {
      fetch: async () => new Response(ANTHROPIC),
    });
    return book.refresh().then(() => {
      expect(book.lookup("anthropic:Claude Haiku 5.5")).toMatchObject({ input: 0.1, output: 0.5 });
      expect(book.lookup("anthropic:Claude Haiku 4.5")).toMatchObject({ input: 1, output: 5 });
    });
  });
});

describe("price refs", () => {
  it("splits at the first colon and rejects unknown sources", () => {
    expect(parsePriceRef("ollama:glm-5.3")).toEqual({ source: "ollama", name: "glm-5.3" });
    expect(parsePriceRef("anthropic:Claude Opus 5.5")).toEqual({
      source: "anthropic",
      name: "Claude Opus 5.5",
    });
    expect(parsePriceRef("other:x")).toBeUndefined();
    expect(() =>
      parseConfig({
        agents: { a: { driver: "fake", models: [{ id: "m", price_ref: "nope" }] } },
        workspaces: { w: "/tmp" },
      }),
    ).toThrow(/price_ref/);
  });
});

function fakeFetch(pages: Record<string, () => Response | Promise<Response>>) {
  const calls: string[] = [];
  const impl = (async (url: string | URL | Request) => {
    const u = String(url);
    calls.push(u);
    const page = Object.entries(pages).find(([prefix]) => u.startsWith(prefix));
    if (!page) throw new Error(`unexpected fetch ${u}`);
    return page[1]();
  }) as typeof fetch;
  return { impl, calls };
}

describe("PriceBook", () => {
  const now = () => new Date("2026-01-02T03:04:05Z");

  it("fetches only the sources that are referenced", async () => {
    const { impl, calls } = fakeFetch({ "https://ollama.com": () => new Response(OLLAMA) });
    const book = new PriceBook(["ollama:glm-5.3", "ollama:clef"], { fetch: impl, now });
    await book.refresh();
    expect(calls).toEqual(["https://ollama.com/pricing"]);
    expect(book.lookup("ollama:glm-5.3")).toEqual({
      input: 1.4,
      output: 4.4,
      source: "ollama.com/pricing",
      fetchedAt: "2026-01-02T03:04:05.000Z",
    });
    expect(book.lookup("anthropic:Claude Opus 5.5")).toBeUndefined();
    expect(book.lookup("ollama:missing")).toBeUndefined();
  });

  it("does nothing without refs", () => {
    const impl = vi.fn();
    const book = new PriceBook([], { fetch: impl as never });
    book.start();
    book.stop();
    expect(impl).not.toHaveBeenCalled();
  });

  it("keeps the last good values when a later fetch fails, and logs once", async () => {
    let fail = false;
    const { impl } = fakeFetch({
      "https://ollama.com": () => (fail ? new Response("nope", { status: 503 }) : new Response(OLLAMA)),
    });
    const log = vi.fn();
    const book = new PriceBook(["ollama:glm-5.3"], { fetch: impl, now, log });
    await book.refresh();
    fail = true;
    await book.refresh();
    expect(book.lookup("ollama:glm-5.3")).toMatchObject({ input: 1.4 });
    expect(log).toHaveBeenCalledTimes(1);
    expect(log.mock.calls[0]?.[0]).toMatch(/ollama\.com\/pricing.*503/);
  });

  it("treats a page without a table as a failed parse", async () => {
    const { impl } = fakeFetch({ "https://ollama.com": () => new Response("<html>changed</html>") });
    const log = vi.fn();
    const book = new PriceBook(["ollama:glm-5.3"], { fetch: impl, log });
    await book.refresh();
    expect(book.lookup("ollama:glm-5.3")).toBeUndefined();
    expect(log).toHaveBeenCalledTimes(1);
  });

  it("survives a network error and refreshes on a timer", async () => {
    vi.useFakeTimers();
    try {
      const { impl, calls } = fakeFetch({ "https://ollama.com": () => new Response(OLLAMA) });
      const book = new PriceBook(["ollama:glm-5.3"], { fetch: impl, now, intervalMs: 1000 });
      book.start();
      await vi.advanceTimersByTimeAsync(2500);
      book.stop();
      expect(calls.length).toBe(3);
      await vi.advanceTimersByTimeAsync(5000);
      expect(calls.length).toBe(3);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("price resolution", () => {
  const config = parseConfig({
    agents: {
      a: {
        driver: "fake",
        models: [
          { id: "live", price_ref: "ollama:glm-5.3", input_price: 9, output_price: 9 },
          { id: "fallback", price_ref: "ollama:missing", input_price: 3, output_price: 7 },
          { id: "dashes", price_ref: "ollama:clef", input_price: 5 },
          { id: "none", price_ref: "ollama:missing" },
          { id: "plain", input_price: 1 },
        ],
      },
    },
    workspaces: { w: "/tmp" },
  });
  const agent = config.agents.a as AgentConfig;

  async function book() {
    const b = new PriceBook(priceRefs(config), {
      fetch: (async () => new Response(OLLAMA)) as typeof fetch,
      now: () => new Date("2026-01-02T03:04:05Z"),
    });
    await b.refresh();
    return b;
  }

  it("collects the refs", () => {
    expect(priceRefs(config)).toEqual(["ollama:glm-5.3", "ollama:missing", "ollama:clef", "ollama:missing"]);
  });

  it("prefers a live price, then config, then none", async () => {
    const byId = Object.fromEntries(agentModels(agent, { prices: await book() }).map((m) => [m.id, m]));
    expect(byId.live).toMatchObject({
      inputPrice: 1.4,
      outputPrice: 4.4,
      priceSource: "ollama.com/pricing",
      pricedAt: "2026-01-02T03:04:05.000Z",
    });
    expect(byId.fallback).toMatchObject({ inputPrice: 3, outputPrice: 7, priceSource: "config" });
    expect(byId.fallback?.pricedAt).toBeUndefined();
    expect(byId.dashes).toMatchObject({ inputPrice: 0.24, priceSource: "ollama.com/pricing" });
    expect(byId.dashes?.outputPrice).toBeUndefined();
    expect(byId.none?.priceSource).toBeUndefined();
    expect(byId.plain).toMatchObject({ inputPrice: 1, priceSource: "config" });
  });

  it("uses config prices when there is no price book", () => {
    const byId = Object.fromEntries(agentModels(agent).map((m) => [m.id, m]));
    expect(byId.live).toMatchObject({ inputPrice: 9, outputPrice: 9, priceSource: "config" });
  });

  it("flags exactly the effective default", () => {
    const flagged = (override?: string) =>
      agentModels(agent, override ? { override } : {})
        .filter((m) => m.default)
        .map((m) => m.id);
    expect(flagged()).toEqual([]);
    expect(flagged("plain")).toEqual(["plain"]);
    expect(flagged("gone")).toEqual([]);
    expect(agentDefaultModel(agent, "gone")).toBeUndefined();
  });
});
