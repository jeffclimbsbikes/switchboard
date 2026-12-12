import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { afterEach, describe, expect, it } from "vitest";
import { parseConfig } from "../../src/config.js";
import { SwitchboardError } from "../../src/core/api.js";
import { SessionManager } from "../../src/core/sessions.js";
import { type Db, openDb } from "../../src/db.js";
import { FakeDriver } from "../../src/drivers/fake.js";
import { createMcpServer } from "../../src/mcp/server.js";

const ALICE = { email: "alice@example.com" };
const BOB = { email: "bob@example.com" };

function setup(db: Db = openDb(":memory:"), driver = new FakeDriver()) {
  const config = parseConfig({
    agents: { fake: { driver: "fake" } },
    workspaces: { main: "/tmp" },
    max_wait: 200,
    users: { "alice@example.com": {}, "bob@example.com": {} },
  });
  const manager = new SessionManager({ config, db, drivers: { fake: driver } });
  managers.push(manager);
  return { manager, db, driver };
}

const managers: SessionManager[] = [];
afterEach(async () => {
  for (const m of managers.splice(0)) await m.shutdown();
});

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function until(check: () => boolean, ms = 3000) {
  const deadline = Date.now() + ms;
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out");
    await sleep(10);
  }
}

const state = (m: SessionManager, name: string) => m.list().find((s) => s.session === name)?.state;
const queued = (m: SessionManager, name: string) => m.list().find((s) => s.session === name)?.queued ?? 0;

function prompts(m: SessionManager, name: string): string[] {
  return m
    .detail(name)
    .events.map((e) => e.event as { type: string; text?: string })
    .filter((e) => e.type === "prompt")
    .map((e) => e.text as string);
}

const AB = "2 messages arrived while you were busy, in order:\n\nsay A\n\nsay B";

describe("queueing", () => {
  it("queues sends while working and delivers them together, in order, when the turn ends", async () => {
    const { manager } = setup();
    const { session } = await manager.start({ prompt: "slow 150" });
    const a = await manager.send(session, "say A");
    expect(a).toMatchObject({ delivery: "queued", position: 1, queued: 1, state: "working" });
    const b = await manager.send(session, "  say B  ");
    expect(b).toMatchObject({ delivery: "queued", position: 2, queued: 2 });
    expect(manager.snapshot().sessions[0]?.queued).toBe(2);
    expect(manager.detail(session).queue.map((q) => q.text)).toEqual(["say A", "say B"]);

    await until(() => prompts(manager, session).length === 2 && state(manager, session) === "idle");
    expect(prompts(manager, session)).toEqual(["slow 150", AB]);
    expect(queued(manager, session)).toBe(0);
    expect((await manager.wait(session, { maxWaitMs: 0 })).reply).toBe(AB);
  });

  it("delivers a single queued message as plain text", async () => {
    const { manager } = setup();
    const { session } = await manager.start({ prompt: "slow 100" });
    await manager.send(session, "reply only me");
    await until(() => prompts(manager, session).length === 2);
    expect(prompts(manager, session)[1]).toBe("reply only me");
  });

  it("queues while the agent waits on a request, then delivers after it is answered", async () => {
    const { manager } = setup();
    const { session } = await manager.start({ prompt: "ask which? | red | blue" });
    const w = await manager.wait(session, { maxWaitMs: 1000 });
    expect(w.state).toBe("waiting");
    expect(await manager.send(session, "say A")).toMatchObject({ delivery: "queued", position: 1 });
    await manager.respond(session, w.pending?.id as string, "red");
    await until(() => prompts(manager, session).length === 2 && state(manager, session) === "idle");
    expect(prompts(manager, session)[1]).toBe("say A");
  });

  it("queues while background subagents run and delivers once they finish", async () => {
    const { manager } = setup();
    const { session } = await manager.start({ prompt: "bgsubagent 150" });
    await manager.wait(session, { maxWaitMs: 1000 });
    expect(state(manager, session)).toBe("idle");
    expect(manager.list()[0]?.subagents?.running).toBe(1);
    expect(await manager.send(session, "say A")).toMatchObject({ delivery: "queued", position: 1 });
    expect(prompts(manager, session)).toEqual(["bgsubagent 150"]);
    await until(() => prompts(manager, session).length === 2);
    expect(prompts(manager, session)[1]).toBe("say A");
  });

  it("sends to an idle session immediately, flushing anything already queued first in the same turn", async () => {
    const { manager } = setup();
    const { session } = await manager.start({ prompt: "slow 60000" });
    await manager.send(session, "say A");
    await manager.stop(session, "interrupt");
    await until(() => state(manager, session) === "idle");
    expect(queued(manager, session)).toBe(1);
    expect(prompts(manager, session)).toEqual(["slow 60000"]);

    const sent = await manager.send(session, "say B");
    expect(sent.delivery).toBe("sent");
    expect(sent.queued).toBeUndefined();
    expect(prompts(manager, session)[1]).toBe(AB);
  });

  it("resumes a parked session and delivers its queue with the send", async () => {
    const { manager } = setup();
    const { session } = await manager.start({ prompt: "slow 60000" });
    await manager.send(session, "say A");
    await manager.stop(session, "interrupt");
    await until(() => state(manager, session) === "idle");
    await manager.refresh(session);
    const sent = await manager.send(session, "say B");
    expect(sent.delivery).toBe("sent");
    expect(prompts(manager, session)[1]).toBe(AB);
  });
});

describe("send now", () => {
  it("interrupts the turn and delivers everything queued plus the message as one turn", async () => {
    const { manager } = setup();
    const { session } = await manager.start({ prompt: "slow 60000" });
    await manager.send(session, "say A");
    const sent = await manager.send(session, "say B", undefined, { now: true });
    expect(sent.delivery).toBe("sent");
    await until(() => prompts(manager, session).length === 2 && state(manager, session) === "idle");
    expect(prompts(manager, session)[1]).toBe(AB);
    expect(queued(manager, session)).toBe(0);
    const events = manager.detail(session).events.map((e) => e.event);
    expect(events).toContainEqual({ type: "turn_end", stopReason: "cancelled" });
  });

  it("cancels a pending request", async () => {
    const { manager } = setup();
    const { session } = await manager.start({ prompt: "approve deploy" });
    expect((await manager.wait(session, { maxWaitMs: 1000 })).state).toBe("waiting");
    await manager.send(session, "do it differently", undefined, { now: true });
    await until(() => prompts(manager, session).length === 2);
    expect(prompts(manager, session)[1]).toBe("do it differently");
    expect(manager.list()[0]?.pending).toBeUndefined();
  });

  it("is a plain send on an idle session", async () => {
    const { manager } = setup();
    const { session } = await manager.start({ prompt: "count" });
    await manager.wait(session, { maxWaitMs: 1000 });
    const sent = await manager.send(session, "count", undefined, { now: true });
    expect(sent.delivery).toBe("sent");
    expect((await manager.wait(session, { maxWaitMs: 1000 })).reply).toBe("turn 2");
  });

  it("is a plain send on an idle session whose background subagents are still running", async () => {
    const { manager } = setup();
    const { session } = await manager.start({ prompt: "bgsubagent 60000" });
    await manager.wait(session, { maxWaitMs: 1000 });
    const sent = await manager.send(session, "count", undefined, { now: true });
    expect(sent.delivery).toBe("sent");
  });
});

describe("stop and the queue", () => {
  it("keeps the queue on interrupt and drops it on clear_queue", async () => {
    const { manager } = setup();
    const { session } = await manager.start({ prompt: "slow 60000" });
    await manager.send(session, "say A");
    await manager.send(session, "say B");
    await manager.stop(session, "interrupt");
    await until(() => state(manager, session) === "idle");
    expect(queued(manager, session)).toBe(2);
    await sleep(50);
    expect(prompts(manager, session)).toEqual(["slow 60000"]);

    const cleared = await manager.stop(session, "clear_queue");
    expect(cleared.queued).toBeUndefined();
    expect(manager.detail(session).queue).toEqual([]);
    await manager.send(session, "count");
    expect(prompts(manager, session)[1]).toBe("count");
  });

  it("clear_queue leaves the running turn alone", async () => {
    const { manager } = setup();
    const { session } = await manager.start({ prompt: "slow 100" });
    await manager.send(session, "say A");
    await manager.stop(session, "clear_queue");
    await until(() => state(manager, session) === "idle");
    await sleep(50);
    expect(prompts(manager, session)).toEqual(["slow 100"]);
  });

  it("drops the queue when the session is closed", async () => {
    const { manager, db } = setup();
    const { session } = await manager.start({ prompt: "slow 60000" });
    await manager.send(session, "say A");
    await manager.stop(session, "close");
    expect(db.prepare("SELECT COUNT(*) AS n FROM queued_messages").get()?.n).toBe(0);
  });
});

describe("access policy", () => {
  it("lets only users who can see a session queue to it", async () => {
    const { manager } = setup();
    const mine = await manager.start({ prompt: "slow 60000" }, ALICE);
    const err = await manager.send(mine.session, "hi", BOB).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(SwitchboardError);
    expect((err as SwitchboardError).code).toBe("not_found");
    const err2 = await manager.stop(mine.session, "clear_queue", BOB).catch((e: unknown) => e);
    expect((err2 as SwitchboardError).code).toBe("not_found");
    expect(await manager.send(mine.session, "hi", ALICE)).toMatchObject({ delivery: "queued" });
    expect(manager.list({}, BOB)).toEqual([]);
    expect(manager.list({}, ALICE)[0]?.queued).toBe(1);
  });
});

describe("restarts", () => {
  it("persists the queue across a restart and delivers it to a session that was only idle", async () => {
    const db = openDb(":memory:");
    const driver = new FakeDriver();
    const first = setup(db, driver);
    const { session } = await first.manager.start({ prompt: "slow 60000" });
    await first.manager.send(session, "say A");
    await first.manager.stop(session, "interrupt");
    await until(() => state(first.manager, session) === "idle");
    expect(queued(first.manager, session)).toBe(1);

    const second = setup(db, driver);
    await second.manager.whenRecovered();
    expect(prompts(second.manager, session)).toEqual(["slow 60000", "say A"]);
    expect(queued(second.manager, session)).toBe(0);
    expect(state(second.manager, session)).not.toBe("failed");
  });

  it("continues a session that was working when the server died, telling it so, with its queue", async () => {
    const db = openDb(":memory:");
    const driver = new FakeDriver();
    const first = setup(db, driver);
    const { session } = await first.manager.start({ prompt: "slow 60000" });
    await first.manager.send(session, "say A");
    await first.manager.send(session, "say B");

    const second = setup(db, driver);
    expect(state(second.manager, session)).toBe("parked");
    await second.manager.whenRecovered();
    const [, resumed] = prompts(second.manager, session);
    expect(resumed).toMatch(/^Switchboard restarted while you were working/);
    expect(resumed).toContain("Carry on where you left off");
    expect(resumed?.endsWith("say A\n\nsay B")).toBe(true);
    expect(queued(second.manager, session)).toBe(0);
    await until(() => state(second.manager, session) === "idle");
  });

  it("continues a session that was waiting on a request", async () => {
    const db = openDb(":memory:");
    const driver = new FakeDriver();
    const first = setup(db, driver);
    const { session } = await first.manager.start({ prompt: "ask which? | a | b" });
    await first.manager.wait(session, { maxWaitMs: 1000 });
    const second = setup(db, driver);
    await second.manager.whenRecovered();
    expect(prompts(second.manager, session)[1]).toMatch(/cut off/);
  });

  it("continues an idle session whose background subagents died with the server", async () => {
    const db = openDb(":memory:");
    const driver = new FakeDriver();
    const first = setup(db, driver);
    const { session } = await first.manager.start({ prompt: "bgsubagent 60000" });
    await first.manager.wait(session, { maxWaitMs: 1000 });
    const second = setup(db, driver);
    await second.manager.whenRecovered();
    expect(prompts(second.manager, session)[1]).toMatch(/cut off/);
    expect(second.manager.detail(session).subagents[0]?.status).toBe("stopped");
  });

  it("leaves idle sessions parked and does not message them", async () => {
    const db = openDb(":memory:");
    const driver = new FakeDriver();
    const first = setup(db, driver);
    const { session } = await first.manager.start({ prompt: "count" });
    await first.manager.wait(session, { maxWaitMs: 1000 });
    const second = setup(db, driver);
    await second.manager.whenRecovered();
    expect(state(second.manager, session)).toBe("parked");
    expect(prompts(second.manager, session)).toEqual(["count"]);
  });
});

describe("drain", () => {
  it("waits for a running turn, queues new sends, refuses new sessions, and the queue goes out after restart", async () => {
    const db = openDb(":memory:");
    const driver = new FakeDriver();
    const first = setup(db, driver);
    const busy = await first.manager.start({ prompt: "slow 300" });
    const idle = await first.manager.start({ prompt: "count" });
    await first.manager.wait(idle.session, { maxWaitMs: 1000 });

    const started = Date.now();
    let drained = false;
    const drain = first.manager.drain(5000).then((left) => {
      drained = true;
      return left;
    });
    await sleep(50);
    expect(first.manager.snapshot().draining).toBe(true);
    expect(drained).toBe(false);
    const refused = await first.manager.start({ prompt: "count" }).catch((e: unknown) => e);
    expect((refused as SwitchboardError).code).toBe("busy");
    expect(await first.manager.send(idle.session, "say A")).toMatchObject({ delivery: "queued" });
    expect(await first.manager.send(busy.session, "say B")).toMatchObject({ delivery: "queued" });

    expect(await drain).toEqual([]);
    expect(Date.now() - started).toBeGreaterThanOrEqual(250);
    expect(state(first.manager, busy.session)).toBe("idle");
    expect(prompts(first.manager, busy.session)).toEqual(["slow 300"]);
    expect(prompts(first.manager, idle.session)).toEqual(["count"]);
    await first.manager.shutdown();

    const second = setup(db, driver);
    await second.manager.whenRecovered();
    expect(prompts(second.manager, busy.session)).toEqual(["slow 300", "say B"]);
    expect(prompts(second.manager, idle.session)).toEqual(["count", "say A"]);
  });

  it("interrupts what is still running at the limit and continues it after restart with its queue", async () => {
    const db = openDb(":memory:");
    const driver = new FakeDriver();
    const first = setup(db, driver);
    const { session } = await first.manager.start({ prompt: "slow 60000" });
    await first.manager.send(session, "say A");
    const left = await first.manager.drain(100);
    expect(left).toEqual([session]);
    expect(db.prepare("SELECT carry_on FROM sessions WHERE name = ?").get(session)?.carry_on).toBe(1);
    await first.manager.shutdown();

    const second = setup(db, driver);
    await second.manager.whenRecovered();
    const [, resumed] = prompts(second.manager, session);
    expect(resumed).toMatch(/^Switchboard restarted while you were working/);
    expect(resumed?.endsWith("say A")).toBe(true);
    expect(db.prepare("SELECT carry_on FROM sessions WHERE name = ?").get(session)?.carry_on).toBe(0);
    expect(queued(second.manager, session)).toBe(0);
  });

  it("waits for a turn the agent started on its own after going idle", async () => {
    const db = openDb(":memory:");
    const first = setup(db, new FakeDriver());
    const { session } = await first.manager.start({ prompt: "selfwake 50 300" });
    await first.manager.wait(session, { maxWaitMs: 1000 });
    expect(state(first.manager, session)).toBe("idle");
    await until(() => state(first.manager, session) === "working");

    const started = Date.now();
    expect(await first.manager.drain(5000)).toEqual([]);
    expect(Date.now() - started).toBeGreaterThanOrEqual(200);
    expect(state(first.manager, session)).toBe("idle");
    await first.manager.shutdown();
  });

  it("leaves sessions that are only waiting on a person for the next start to continue", async () => {
    const db = openDb(":memory:");
    const driver = new FakeDriver();
    const first = setup(db, driver);
    const { session } = await first.manager.start({ prompt: "ask which? | a | b" });
    await first.manager.wait(session, { maxWaitMs: 1000 });
    expect(await first.manager.drain(5000)).toEqual([]);
    await first.manager.shutdown();
    const second = setup(db, driver);
    await second.manager.whenRecovered();
    expect(prompts(second.manager, session)[1]).toMatch(/cut off/);
  });
});

describe("migration", () => {
  it("adds the queue to a database that predates it, keeping its sessions", async () => {
    const db = openDb(":memory:");
    db.exec(`
      CREATE TABLE sessions (name TEXT PRIMARY KEY, agent TEXT NOT NULL, workspace TEXT NOT NULL, cwd TEXT NOT NULL,
        model TEXT, title TEXT NOT NULL, state TEXT NOT NULL, agent_session_id TEXT, pending TEXT,
        created_at TEXT NOT NULL, updated_at TEXT NOT NULL, last_activity TEXT, owner TEXT);
      CREATE TABLE events (session TEXT NOT NULL, seq INTEGER NOT NULL, at TEXT NOT NULL, kind TEXT NOT NULL,
        data TEXT NOT NULL, PRIMARY KEY (session, seq));
      INSERT INTO sessions VALUES ('old', 'fake', 'main', '/tmp', NULL, 'old one', 'parked', 'agent-1', NULL, 't', 't', NULL, NULL);
    `);
    const { manager } = setup(db);
    await manager.whenRecovered();
    expect(manager.list()[0]).toMatchObject({ session: "old", state: "parked" });
    const sent = await manager.send("old", "say A");
    expect(sent.delivery).toBe("sent");
    const again = setup(db);
    expect(again.manager.list()[0]?.session).toBe("old");
    const tables = db
      .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'queued_messages'")
      .all();
    expect(tables).toHaveLength(1);
  });
});

describe("tools", () => {
  async function connect(manager: SessionManager) {
    const server = createMcpServer(manager, { maxWaitMs: 200 });
    const [a, b] = InMemoryTransport.createLinkedPair();
    const client = new Client({ name: "t", version: "0" });
    await Promise.all([server.connect(a), client.connect(b)]);
    return client;
  }
  type Out = { content: { text: string }[]; structuredContent?: Record<string, unknown> };
  const call = async (c: Client, name: string, args: Record<string, unknown>) =>
    (await c.callTool({ name, arguments: args })) as unknown as Out;

  it("reports a queued send with its position, shows the count in sessions, and clears it", async () => {
    const { manager } = setup();
    const client = await connect(manager);
    const { session } = await manager.start({ prompt: "slow 60000" });
    const first = await call(client, "send", { session, message: "say A" });
    expect(first.structuredContent).toMatchObject({ delivery: "queued", position: 1, queued: 1 });
    expect(first.content[0]?.text).toContain("queued");
    const second = await call(client, "send", { session, message: "say B" });
    expect(second.structuredContent).toMatchObject({ position: 2 });
    const list = await call(client, "sessions", {});
    expect(list.content[0]?.text).toContain("2 queued");
    const cleared = await call(client, "stop", { session, mode: "clear_queue" });
    expect(cleared.content[0]?.text).toContain("Cleared the queue");
    expect((await call(client, "sessions", {})).content[0]?.text).not.toContain("queued");
  });

  it("send with now interrupts and delivers", async () => {
    const { manager } = setup();
    const client = await connect(manager);
    const { session } = await manager.start({ prompt: "slow 60000" });
    await call(client, "send", { session, message: "say A" });
    const r = await call(client, "send", { session, message: "say B", now: true });
    expect(r.structuredContent?.delivery).toBeUndefined();
    await until(() => prompts(manager, session).length === 2);
    expect(prompts(manager, session)[1]).toBe(AB);
  });
});
