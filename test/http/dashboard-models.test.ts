import type { AddressInfo } from "node:net";
import { type HTMLElement, Window } from "happy-dom";
import { afterEach, describe, expect, it } from "vitest";
import { SessionManager } from "../../src/core/sessions.js";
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

async function boot() {
  const config = baseConfig({
    agents: {
      fake: {
        driver: "fake",
        default: true,
        models: [
          { id: "m1", label: "First", default: true, input_price: 1, output_price: 2 },
          { id: "m2", label: "Second" },
        ],
      },
    },
    workspaces: { w: "/tmp" },
    auth: { login: "none" },
  });
  const db = openDb(":memory:");
  const manager = new SessionManager({ config, db, drivers: { fake: new FakeDriver() } });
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
