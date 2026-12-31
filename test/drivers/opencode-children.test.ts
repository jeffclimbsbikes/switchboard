import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { parseConfig } from "../../src/config.js";
import { SessionManager } from "../../src/core/sessions.js";
import { openDb } from "../../src/db.js";
import { AcpDriver } from "../../src/drivers/acp.js";
import { FAKE_SSH, fakeRemote } from "../fixtures/fake-remote.js";

const agentPath = fileURLToPath(new URL("../fixtures/fake-acp-agent.mjs", import.meta.url));
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function until(check: () => boolean, ms = 5000) {
  const deadline = Date.now() + ms;
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out");
    await sleep(10);
  }
}

interface Row {
  id: string;
  session_id: string;
  description: string | null;
  agent_type: string | null;
  model: string | null;
  status: string;
  started_at: string;
  ended_at: string | null;
}

describe("OpenCode subagents follow their child session", () => {
  let dir: string;
  let managers: SessionManager[];
  let errors: ReturnType<typeof vi.spyOn>;

  beforeEach(() => {
    dir = mkdtempSync(join(tmpdir(), "opencode-children-"));
    managers = [];
    errors = vi.spyOn(console, "error").mockImplementation(() => {});
  });

  afterEach(async () => {
    for (const m of managers) await m.shutdown();
    errors.mockRestore();
    rmSync(dir, { recursive: true, force: true });
  });

  function setup(
    opts: { dbPath?: string; schema?: "old"; graceMs?: number; name?: string; host?: boolean } = {},
  ) {
    const fakeDb = join(dir, "fake-opencode.db");
    const driver = new AcpDriver({
      command: [process.execPath, agentPath],
      env: {
        FAKE_ACP_STATE_DIR: join(dir, "state"),
        FAKE_ACP_AGENT_NAME: opts.name ?? "opencode",
        FAKE_OPENCODE_DB: fakeDb,
        ...(opts.schema ? { FAKE_OPENCODE_SCHEMA: opts.schema } : {}),
      },
      ...(opts.host ? { host: "build-box", sshPath: FAKE_SSH } : {}),
      openCode: {
        dbPath: opts.dbPath ?? fakeDb,
        pollMs: 40,
        ...(opts.graceMs ? { graceMs: opts.graceMs } : {}),
      },
    });
    const db = openDb(":memory:");
    const config = parseConfig({
      agents: { oc: { driver: "acp", command: ["opencode", "acp"] } },
      workspaces: { main: dir },
      max_wait: 200,
    });
    const manager = new SessionManager({ config, db, drivers: { oc: driver } });
    managers.push(manager);
    const rows = () =>
      db
        .prepare(
          "SELECT id, session_id, description, agent_type, model, status, started_at, ended_at FROM subagents ORDER BY started_at, id",
        )
        .all() as unknown as Row[];
    return { manager, rows, fakeDb };
  }

  const statuses = (rows: Row[]) => rows.map((r) => r.status);

  it("keeps a subagent running for its child session's real lifetime, then completes it", async () => {
    const { manager, rows } = setup();
    const view = await manager.start({ prompt: "bg-subagent 2000" });
    await manager.wait(view.session, { maxWaitMs: 2000 });
    await until(() => rows().length === 1);
    expect(statuses(rows())).toEqual(["running"]);
    expect(manager.list()[0]?.subagents).toEqual({ running: 1, total: 1 });
    expect(manager.list()[0]?.state).toBe("idle");
    expect(rows()[0]).toMatchObject({
      description: "Background job",
      agent_type: "general",
      model: "fake-bg-model",
    });

    await until(() => rows()[0]?.status === "completed");
    const [row] = rows();
    expect(rows()).toHaveLength(1);
    const lived = Date.parse(row?.ended_at as string) - Date.parse(row?.started_at as string);
    expect(lived).toBeGreaterThanOrEqual(1000);
    expect(manager.list()[0]?.subagents).toEqual({ running: 0, total: 1 });
  });

  it("does not read a local OpenCode database for an agent running on an SSH host", async () => {
    const remote = fakeRemote();
    try {
      const { manager, rows } = setup({ host: true });
      const view = await manager.start({ prompt: "bg-subagent 300" });
      await manager.wait(view.session, { maxWaitMs: 2000 });
      await sleep(600);
      expect(remote.calls()).not.toHaveLength(0);
      expect(rows().map((r) => r.model)).not.toContain("fake-bg-model");
      expect(errors).not.toHaveBeenCalled();
    } finally {
      remote.cleanup();
    }
  });

  it("marks a child that did not succeed as failed", async () => {
    const { manager, rows } = setup();
    await manager.start({ prompt: "bg-subagent 150 failed" });
    await until(() => rows()[0]?.status === "failed");
    expect(rows()).toHaveLength(1);
  });

  it("tracks nested subagents as their own rows", async () => {
    const { manager, rows } = setup();
    await manager.start({ prompt: "bg-subagent 2400 nested" });
    await until(() => rows().length === 2 && rows().every((r) => r.status === "running"));
    expect(rows().map((r) => r.description)).toEqual(["Background job", "Nested job"]);
    await until(() => rows().every((r) => r.status === "completed"));
    expect(rows()).toHaveLength(2);
  });

  it("stops running subagents when the session is closed", async () => {
    const { manager, rows } = setup();
    const view = await manager.start({ prompt: "bg-subagent 60000" });
    await until(() => rows().length === 1);
    await manager.stop(view.session, "close");
    expect(statuses(rows())).toEqual(["stopped"]);
    await sleep(200);
    expect(statuses(rows())).toEqual(["stopped"]);
  });

  it("stops them on an interrupted turn and does not revive them", async () => {
    const { manager, rows } = setup();
    const view = await manager.start({ prompt: "bg-subagent 60000" });
    await manager.wait(view.session, { maxWaitMs: 2000 });
    await until(() => rows().length === 1);
    await manager.send(view.session, "slow 60000", undefined, { now: true });
    await until(() => manager.list()[0]?.state === "working");
    await manager.stop(view.session, "interrupt");
    await until(() => manager.list()[0]?.state === "idle");
    expect(statuses(rows())).toEqual(["stopped"]);
    await sleep(250);
    expect(statuses(rows())).toEqual(["stopped"]);
  });

  it("does not let a launch that failed steal the child of the next one", async () => {
    const { manager, rows } = setup({ graceMs: 200 });
    await manager.start({ prompt: "failed-then-bg-subagent 300" });
    await until(() => rows().length === 2 && rows().every((r) => r.status !== "running"));
    await sleep(400);
    expect(rows().map((r) => [r.description, r.status])).toEqual([
      ["bad launch", "failed"],
      ["Background job", "completed"],
    ]);
  });

  it("falls back to the tool call, once and loudly, when the schema is not the expected one", async () => {
    const { manager, rows } = setup({ schema: "old" });
    await manager.start({ prompt: "bg-subagent 100" });
    await until(() => rows().length === 1 && rows()[0]?.status === "completed");
    expect(rows()[0]).toMatchObject({ description: "background job", agent_type: "general" });
    await sleep(150);
    expect(rows()).toHaveLength(1);
    expect(errors).toHaveBeenCalledTimes(1);
    expect(String(errors.mock.calls[0]?.[0])).toContain("OpenCode subagent watcher disabled");
  });

  it("falls back silently when the database cannot be read", async () => {
    const { manager, rows } = setup({ dbPath: join(dir, "missing", "opencode.db") });
    await manager.start({ prompt: "bg-subagent 100" });
    await until(() => rows().length === 1 && rows()[0]?.status === "completed");
    expect(rows()[0]?.description).toBe("background job");
    expect(errors).not.toHaveBeenCalled();
  });

  it("trusts the tool call when no child session ever shows up", async () => {
    const dbPath = join(dir, "empty.db");
    const db = new DatabaseSync(dbPath);
    db.exec(
      `CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, title TEXT, agent TEXT, model TEXT,
       time_created INTEGER NOT NULL, time_busy INTEGER, time_idle INTEGER, idle_outcome TEXT, time_archived INTEGER)`,
    );
    db.close();
    const { manager, rows } = setup({ dbPath, graceMs: 150 });
    await manager.start({ prompt: "instant-subagent" });
    await until(() => rows().length === 1 && rows()[0]?.status === "completed");
    expect(rows()[0]?.description).toBe("check the docs");
  });

  it("leaves other ACP agents on the tool call lifecycle", async () => {
    const { manager, rows } = setup({ name: "some-other-agent" });
    await manager.start({ prompt: "bg-subagent 100" });
    await until(() => rows().length === 1 && rows()[0]?.status === "completed");
    expect(rows()[0]?.description).toBe("background job");
  });
});
