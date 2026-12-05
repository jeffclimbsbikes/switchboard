import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { afterEach, describe, expect, it } from "vitest";
import { parseConfig } from "../../src/config.js";
import { SessionManager } from "../../src/core/sessions.js";
import { SessionStore } from "../../src/core/store.js";
import { type Db, openDb } from "../../src/db.js";
import { FakeDriver } from "../../src/drivers/fake.js";
import { createMcpServer } from "../../src/mcp/server.js";

function setup(db: Db = openDb(":memory:"), driver = new FakeDriver(), extra: Record<string, unknown> = {}) {
  const config = parseConfig({
    agents: { fake: { driver: "fake" } },
    workspaces: { main: "/tmp" },
    max_wait: 200,
    ...extra,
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

const subs = (db: Db) =>
  db
    .prepare(
      "SELECT id, session_id, description, agent_type, model, status, started_at, ended_at FROM subagents",
    )
    .all() as Record<string, string | null>[];

describe("subagent tracking", () => {
  it("records a foreground subagent from start to completion", async () => {
    const { manager, db } = setup();
    const view = await manager.start({ prompt: "subagent 150" });
    await until(() => manager.list()[0]?.subagents?.running === 1);
    expect(manager.list()[0]?.subagents).toEqual({ running: 1, total: 1 });
    expect(manager.list()[0]?.state).toBe("working");
    const running = manager.detail(view.session).subagents;
    expect(running).toMatchObject([
      { description: "survey the repo", agentType: "Explore", model: "fake-small", status: "running" },
    ]);
    expect(running[0]?.endedAt).toBeUndefined();

    await manager.wait(view.session, { maxWaitMs: 2000 });
    expect(manager.list()[0]?.subagents).toEqual({ running: 0, total: 1 });
    const done = manager.detail(view.session).subagents[0];
    expect(done?.status).toBe("completed");
    expect(done?.endedAt).toBeTruthy();
    const [row] = subs(db);
    expect(row).toMatchObject({
      session_id: view.session,
      description: "survey the repo",
      agent_type: "Explore",
      model: "fake-small",
      status: "completed",
    });
    expect(row?.ended_at).toBeTruthy();
  });

  it("keeps a background subagent running after its turn ends, and the session counts as executing", async () => {
    const { manager } = setup();
    const view = await manager.start({ prompt: "bgsubagent 250" });
    await manager.wait(view.session, { maxWaitMs: 2000 });
    expect(manager.list()[0]).toMatchObject({ state: "idle", subagents: { running: 1, total: 1 } });
    const snap = manager.snapshot();
    expect(snap.counts).toMatchObject({ executing: 1, subagentsRunning: 1 });
    expect(snap.counts.byState.working).toBe(0);
    expect(snap.sessions[0]?.subagents).toEqual({ running: 1, total: 1 });
    expect(snap.sessions[0]?.runningSubagents).toHaveLength(1);
    expect(snap.sessions[0]?.runningSubagents?.[0]).toMatchObject({ status: "running" });

    await until(() => manager.list()[0]?.subagents?.running === 0);
    expect(manager.detail(view.session).subagents[0]?.status).toBe("completed");
    expect(manager.snapshot().counts).toMatchObject({ executing: 0, subagentsRunning: 0 });
    expect(manager.snapshot().sessions[0]?.runningSubagents).toBeUndefined();
  });

  it("records a failed subagent", async () => {
    const { manager } = setup();
    const view = await manager.start({ prompt: "bgsubagent 20 failed" });
    await manager.wait(view.session, { maxWaitMs: 2000 });
    await until(() => manager.list()[0]?.subagents?.running === 0);
    expect(manager.detail(view.session).subagents[0]?.status).toBe("failed");
  });

  it("stops running subagents when the turn is interrupted", async () => {
    const { manager } = setup();
    const view = await manager.start({ prompt: "subagent 60000" });
    await until(() => manager.list()[0]?.subagents?.running === 1);
    await manager.stop(view.session, "interrupt");
    await manager.wait(view.session, { maxWaitMs: 2000 });
    expect(manager.list()[0]?.subagents).toEqual({ running: 0, total: 1 });
    expect(manager.detail(view.session).subagents[0]).toMatchObject({ status: "stopped" });
  });

  it("stops background subagents when the session is closed", async () => {
    const { manager } = setup();
    const view = await manager.start({ prompt: "bgsubagent 60000" });
    await manager.wait(view.session, { maxWaitMs: 2000 });
    expect(manager.list()[0]?.subagents?.running).toBe(1);
    await manager.stop(view.session, "close");
    expect(manager.detail(view.session).subagents[0]?.status).toBe("stopped");
    expect(manager.snapshot().counts.subagentsRunning).toBe(0);
  });

  it("stops subagents when the agent process dies", async () => {
    const { manager } = setup();
    const view = await manager.start({ prompt: "bgsubagent 60000" });
    await manager.wait(view.session, { maxWaitMs: 2000 });
    await manager.send(view.session, "crash", undefined, { now: true });
    await manager.wait(view.session, { maxWaitMs: 2000 });
    expect(manager.list()[0]?.state).toBe("failed");
    expect(manager.detail(view.session).subagents[0]?.status).toBe("stopped");
  });

  it("does not park an idle session while a subagent is still running", async () => {
    const { manager } = setup(openDb(":memory:"), new FakeDriver(), { idle_park_after: "50ms" });
    const view = await manager.start({ prompt: "bgsubagent 400" });
    await manager.wait(view.session, { maxWaitMs: 2000 });
    await sleep(200);
    expect(manager.list()[0]).toMatchObject({ state: "idle", subagents: { running: 1 } });
    await until(() => manager.list()[0]?.state === "parked");
    expect(manager.detail(view.session).subagents[0]?.status).toBe("completed");
  });

  it("refuses to refresh a session with a subagent running", async () => {
    const { manager } = setup();
    const view = await manager.start({ prompt: "bgsubagent 60000" });
    await manager.wait(view.session, { maxWaitMs: 2000 });
    await expect(manager.refresh(view.session)).rejects.toMatchObject({ code: "busy" });
  });

  it("marks leftover running subagents stopped on startup", async () => {
    const db = openDb(":memory:");
    const first = setup(db);
    const view = await first.manager.start({ prompt: "bgsubagent 60000" });
    await first.manager.wait(view.session, { maxWaitMs: 2000 });
    expect(subs(db)[0]?.status).toBe("running");

    const second = setup(db);
    expect(subs(db)[0]).toMatchObject({ status: "stopped" });
    expect(subs(db)[0]?.ended_at).toBeTruthy();
    expect(second.manager.list()[0]?.subagents).toEqual({ running: 0, total: 1 });
  });

  it("shows running subagents first, then the latest finished ones", async () => {
    const { manager } = setup();
    const view = await manager.start({ prompt: "bgsubagent 10" });
    await manager.wait(view.session, { maxWaitMs: 2000 });
    await until(() => manager.list()[0]?.subagents?.running === 0);
    await manager.send(view.session, "bgsubagent 60000");
    await manager.wait(view.session, { maxWaitMs: 2000 });
    const list = manager.detail(view.session).subagents;
    expect(list.map((s) => s.status)).toEqual(["running", "completed"]);
  });

  it("scopes subagent counts to the sessions a user may see", async () => {
    const { manager } = setup(openDb(":memory:"), new FakeDriver(), {
      users: { "alice@example.com": { agents: ["fake"], workspaces: ["main"] } },
    });
    const mine = await manager.start({ prompt: "bgsubagent 60000" }, { email: "alice@example.com" });
    await manager.wait(mine.session, { maxWaitMs: 2000 }, { email: "alice@example.com" });
    const theirs = await manager.start({ prompt: "bgsubagent 60000" });
    await manager.wait(theirs.session, { maxWaitMs: 2000 });
    expect(manager.snapshot().counts.subagentsRunning).toBe(2);
    expect(manager.snapshot({ email: "alice@example.com" }).counts.subagentsRunning).toBe(1);
  });

  it("deletes a session's subagents with the session", () => {
    const db = openDb(":memory:");
    const store = new SessionStore(db);
    store.create({
      name: "otter",
      agent: "fake",
      workspace: "w",
      cwd: "/tmp",
      title: "t",
      state: "idle",
      createdAt: "2026-01-01T00:00:00.000Z",
      updatedAt: "2026-01-01T00:00:00.000Z",
    });
    store.startSubagent({ id: "otter:a", session: "otter", at: "2026-01-01T00:00:01.000Z" });
    store.remove("otter");
    expect(subs(db)).toEqual([]);
  });
});

describe("subagent migration", () => {
  it("adds the table to a database that predates it, keeping existing rows", () => {
    const db = openDb(":memory:");
    db.exec(`
      CREATE TABLE sessions (name TEXT PRIMARY KEY, agent TEXT NOT NULL, workspace TEXT NOT NULL, cwd TEXT NOT NULL,
        model TEXT, title TEXT NOT NULL, state TEXT NOT NULL, agent_session_id TEXT, pending TEXT,
        created_at TEXT NOT NULL, updated_at TEXT NOT NULL, last_activity TEXT, owner TEXT);
      CREATE TABLE events (session TEXT NOT NULL, seq INTEGER NOT NULL, at TEXT NOT NULL, kind TEXT NOT NULL,
        data TEXT NOT NULL, PRIMARY KEY (session, seq));
      INSERT INTO sessions VALUES ('old', 'fake', 'w', '/tmp', NULL, 'old one', 'parked', NULL, NULL, 't', 't', NULL, NULL);
    `);
    const store = new SessionStore(db);
    new SessionStore(db);
    expect(store.get("old")?.title).toBe("old one");
    const columns = db
      .prepare("PRAGMA table_info(subagents)")
      .all()
      .map((c) => c.name);
    expect(columns).toEqual([
      "id",
      "session_id",
      "description",
      "agent_type",
      "model",
      "status",
      "started_at",
      "ended_at",
    ]);
  });
});

describe("sessions tool", () => {
  it("says how many subagents are running, briefly", async () => {
    const { manager } = setup();
    const view = await manager.start({ prompt: "bgsubagent 60000" });
    await manager.wait(view.session, { maxWaitMs: 2000 });
    const server = createMcpServer(manager, { maxWaitMs: 100 });
    const [a, b] = InMemoryTransport.createLinkedPair();
    const client = new Client({ name: "test", version: "0" });
    await Promise.all([server.connect(a), client.connect(b)]);
    const res = (await client.callTool({ name: "sessions", arguments: {} })) as unknown as {
      content: { text: string }[];
      structuredContent: { sessions: { subagents: { running: number; total: number } }[] };
    };
    expect(res.content[0]?.text.split("\n")[0]).toContain("1 subagent running");
    expect(res.structuredContent.sessions[0]?.subagents).toEqual({ running: 1, total: 1 });
    await manager.send(view.session, "count", undefined, { now: true });
    await manager.wait(view.session, { maxWaitMs: 2000 });
    await manager.stop(view.session, "close");
    const after = (await client.callTool({ name: "sessions", arguments: {} })) as unknown as {
      content: { text: string }[];
    };
    expect(after.content[0]?.text.split("\n")[0]).not.toContain("running");
  });
});
