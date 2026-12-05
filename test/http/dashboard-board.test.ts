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
  for (const c of closers.splice(0)) await c();
});

async function boardWith(idle: number, closedCount = 0) {
  const config = baseConfig({
    agents: { fake: { driver: "fake", default: true } },
    workspaces: { w: "/tmp" },
    max_live_sessions: 50,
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
  const base = `http://127.0.0.1:${(listener.address() as AddressInfo).port}`;
  for (let i = 0; i < idle + closedCount; i++) {
    const v = await manager.start({ prompt: "count" });
    await manager.wait(v.session, { maxWaitMs: 2000 });
    if (i < closedCount) await manager.stop(v.session, "close");
  }
  const html = await (await fetch(`${base}/dashboard`)).text();
  const window = new Window({
    url: `${base}/dashboard`,
    settings: { disableComputedStyleRendering: true, enableJavaScriptEvaluation: true },
  });
  window.fetch = ((u: string, init?: RequestInit) => fetch(new URL(u, base), init)) as never;
  closers.push(async () => window.happyDOM.abort());
  return { window, html, base };
}

async function load(w: Window, html: string) {
  w.document.write(html);
  for (let i = 0; i < 100 && !w.document.querySelector(".scard"); i++)
    await new Promise((r) => setTimeout(r, 20));
  await new Promise((r) => setTimeout(r, 20));
}

const cards = (w: Window) => w.document.querySelectorAll(".scard").length;
const button = (w: Window) => w.document.getElementById("inactive-toggle");

describe("dashboard session board: inactive sessions", () => {
  it("shows five inactive sessions and a button with the rest, then expands and collapses", async () => {
    const { window, html } = await boardWith(8);
    await load(window, html);
    expect(cards(window)).toBe(5);
    const btn = button(window);
    expect(btn?.tagName).toBe("BUTTON");
    expect(btn?.textContent).toBe("Show 3 more");
    expect(btn?.getAttribute("aria-expanded")).toBe("false");
    expect(btn?.getAttribute("aria-controls")).toBe("inactive-groups");
    expect(window.document.getElementById("inactive-groups")).not.toBeNull();
    expect(window.document.querySelector(".board-group .count")?.textContent).toBe("8");

    (btn as HTMLElement).click();
    expect(cards(window)).toBe(8);
    expect(button(window)?.textContent).toBe("Show less");
    expect(button(window)?.getAttribute("aria-expanded")).toBe("true");
    expect(window.localStorage.getItem("switchboard.inactiveOpen")).toBe("1");

    (button(window) as HTMLElement).click();
    expect(cards(window)).toBe(5);
    expect(window.localStorage.getItem("switchboard.inactiveOpen")).toBe("0");
  });

  it("remembers the expanded choice", async () => {
    const { window, html } = await boardWith(7);
    window.localStorage.setItem("switchboard.inactiveOpen", "1");
    await load(window, html);
    expect(cards(window)).toBe(7);
    expect(button(window)?.textContent).toBe("Show less");
  });

  it("has no button when five or fewer are inactive", async () => {
    const { window, html } = await boardWith(5);
    await load(window, html);
    expect(cards(window)).toBe(5);
    expect(button(window)).toBeNull();
  });

  it("counts closed sessions in the inactive total", async () => {
    const { window, html } = await boardWith(4, 4);
    await load(window, html);
    expect(cards(window)).toBe(5);
    expect(button(window)?.textContent).toBe("Show 3 more");
    (button(window) as HTMLElement).click();
    expect(cards(window)).toBe(8);
    expect(window.document.querySelector("details.closed summary")?.textContent).toBe("Closed (4)");
  });
});
