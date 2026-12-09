import type { AddressInfo } from "node:net";
import { type HTMLElement, Window } from "happy-dom";
import { afterEach, describe, expect, it } from "vitest";
import { SessionManager } from "../../src/core/sessions.js";
import { openDb } from "../../src/db.js";
import { FakeDriver } from "../../src/drivers/fake.js";
import { createHttpApp } from "../../src/http/server.js";
import { createMcpServer } from "../../src/mcp/server.js";
import type { PendingRequest } from "../../src/types.js";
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
  return { manager, base };
}

type Manager = Awaited<ReturnType<typeof boot>>["manager"];

async function session(manager: Manager, prompts: string[]) {
  const v = await manager.start({ prompt: prompts[0] as string });
  await manager.wait(v.session, { maxWaitMs: 2000 });
  for (const p of prompts.slice(1)) {
    await manager.send(v.session, p);
    await manager.wait(v.session, { maxWaitMs: 2000 });
  }
  return v.session;
}

function pendingOf(manager: Manager, name: string): PendingRequest {
  const row = manager.list().find((s) => s.session === name);
  if (!row?.pending) throw new Error(`${name} has no pending request`);
  return row.pending;
}

async function open(base: string) {
  const html = await (await fetch(`${base}/dashboard`)).text();
  const window = new Window({
    url: `${base}/dashboard`,
    settings: { disableComputedStyleRendering: true, enableJavaScriptEvaluation: true },
  });
  const posts: { url: string; body: string }[] = [];
  window.fetch = ((u: string, init?: RequestInit) => {
    if (init?.method === "POST") posts.push({ url: String(u), body: String(init.body) });
    return fetch(new URL(u, base), init);
  }) as never;
  closers.push(async () => window.happyDOM.abort());
  window.document.write(html);
  await until(() => !!window.document.querySelector(".scard"), "the board");
  return { window, posts };
}

/** Every place a live pending request is rendered, and whether it can be answered right there. */
function instances(w: Window, root: string, liveIds: string[]) {
  const all = [...w.document.querySelectorAll(`${root} .pending[data-req-id]`)] as HTMLElement[];
  return all
    .filter((el) => liveIds.includes(el.getAttribute("data-req-id") as string))
    .map((el) => {
      const id = el.getAttribute("data-req-id") as string;
      const ui = el.querySelector(`.answers[data-answers="${id}"]`);
      const controls = ui ? ([...ui.querySelectorAll("button, input")] as HTMLElement[]) : [];
      return {
        id,
        where: el.closest("#timeline")
          ? "timeline"
          : el.closest("#dpending")
            ? "drawer"
            : el.closest(".nrow")
              ? "now"
              : el.closest(".scard")
                ? "card"
                : "other",
        actionable:
          controls.length > 0 && controls.every((c) => !(c as unknown as { disabled: boolean }).disabled),
        chips: el.querySelectorAll(".opt").length,
      };
    });
}

describe("answering pending requests from every place they are shown", () => {
  it("makes every rendered copy actionable, on the board and in a long session's drawer", async () => {
    const { manager, base } = await boot();
    const long = await session(manager, [...Array.from({ length: 180 }, () => "count"), "approve Bash"]);
    const pick = await session(manager, ["ask Pick one | Red | Blue"]);
    const free = await session(manager, ["ask What is the code?"]);
    const ids = [long, pick, free].map((n) => pendingOf(manager, n).id);
    const detail = (await (await fetch(`${base}/dashboard/api/sessions/${long}`)).json()) as {
      truncated: boolean;
    };
    expect(detail.truncated).toBe(true);

    const { window, posts } = await open(base);
    const board = instances(window, "#main", ids);
    for (const id of ids) {
      expect(
        board
          .filter((i) => i.id === id)
          .map((i) => i.where)
          .sort(),
      ).toEqual(["card", "now"]);
    }
    expect(board.every((i) => i.actionable && i.chips === 0)).toBe(true);

    for (const sel of [".summary .k-waiting button", ".now button.big"]) {
      expect(window.document.querySelector(sel)?.textContent).toContain("waiting on you");
    }

    const card = window.document.querySelector(
      `.scard .answers[data-answers="${ids[0]}"] button`,
    ) as HTMLElement;
    card.click();
    expect(window.location.hash).toBe("");
    expect(posts).toHaveLength(0);
    expect(card.textContent).toBe("Tap again to confirm: Allow");

    window.location.hash = `#session/${long}`;
    await until(
      () => !!window.document.querySelector(`#timeline .answers[data-answers="${ids[0]}"]`),
      "the drawer",
    );
    const drawer = instances(window, "#drawer", ids);
    expect(drawer.map((i) => i.where).sort()).toEqual(["drawer", "timeline"]);
    expect(drawer.every((i) => i.actionable && i.chips === 0)).toBe(true);

    const onScreen = window.document.querySelector(
      `#timeline .answers[data-answers="${ids[0]}"] button`,
    ) as HTMLElement;
    expect(onScreen.textContent).toBe("Tap again to confirm: Allow");
    onScreen.click();
    await until(
      () => manager.list().find((s) => s.session === long)?.state === "idle",
      "the approval to land",
    );
    expect(posts).toHaveLength(1);
    expect(JSON.parse(posts[0]?.body as string)).toEqual({ request: ids[0], answer: "allow" });

    window.location.hash = `#session/${pick}`;
    await until(
      () => !!window.document.querySelector(`#dpending .answers[data-answers="${ids[1]}"]`),
      "pick's drawer",
    );
    const blue = [
      ...window.document.querySelectorAll(`#dpending .answers[data-answers="${ids[1]}"] button`),
    ].find((b) => b.textContent === "Blue") as HTMLElement;
    blue.click();
    expect(posts).toHaveLength(1);
    blue.click();
    await until(
      () => manager.list().find((s) => s.session === pick)?.state === "idle",
      "pick's answer to land",
    );
    expect(JSON.parse(posts[1]?.body as string)).toEqual({ request: ids[1], answer: "Blue" });
  }, 60_000);

  it("answers free-text questions from the board card", async () => {
    const { manager, base } = await boot();
    const free = await session(manager, ["ask What is the code?"]);
    const id = pendingOf(manager, free).id;
    const { window } = await open(base);
    const ui = window.document.querySelector(`.scard .answers[data-answers="${id}"]`) as HTMLElement;
    const input = ui.querySelector("input.ans-text") as unknown as {
      value: string;
      dispatchEvent(e: unknown): void;
    };
    input.value = "123456";
    input.dispatchEvent(new window.Event("input"));
    (ui.querySelector("button.ans-send") as HTMLElement).click();
    expect(window.location.hash).toBe("");
    await until(() => manager.list().find((s) => s.session === free)?.state === "idle", "the answer to land");
  });
});
