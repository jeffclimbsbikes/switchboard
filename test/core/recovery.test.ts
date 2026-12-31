import { type ChildProcess, spawn } from "node:child_process";
import { afterEach, describe, expect, it } from "vitest";
import { parseConfig } from "../../src/config.js";
import { SessionManager } from "../../src/core/sessions.js";
import { SessionStore } from "../../src/core/store.js";
import { type Db, openDb } from "../../src/db.js";
import type { AgentSession, DriverStartOptions } from "../../src/drivers/driver.js";
import { FakeDriver } from "../../src/drivers/fake.js";

/** Counts the agents it starts, and holds each start until the gate opens. */
class GatedDriver extends FakeDriver {
  open: () => void = () => {};
  gate: Promise<void> = Promise.resolve();
  starts = 0;
  closed = 0;

  hold() {
    this.gate = new Promise((resolve) => {
      this.open = resolve;
    });
  }

  override async start(options: DriverStartOptions): Promise<AgentSession> {
    this.starts++;
    await this.gate;
    const session = await super.start(options);
    const close = session.close.bind(session);
    session.close = async () => {
      this.closed++;
      await close();
    };
    return session;
  }
}

const managers: SessionManager[] = [];
const processes: ChildProcess[] = [];

function boot(db: Db, driver: FakeDriver) {
  const config = parseConfig({ agents: { fake: { driver: "fake" } }, workspaces: { main: "/tmp" } });
  const manager = new SessionManager({ config, db, drivers: { fake: driver } });
  managers.push(manager);
  return manager;
}

afterEach(async () => {
  for (const m of managers.splice(0)) await m.shutdown();
  for (const p of processes.splice(0)) {
    try {
      process.kill(-(p.pid as number), "SIGKILL");
    } catch {}
  }
});

async function until(check: () => boolean, ms = 8000) {
  const deadline = Date.now() + ms;
  while (!check()) {
    if (Date.now() > deadline) throw new Error("timed out");
    await new Promise((r) => setTimeout(r, 10));
  }
}

const state = (m: SessionManager, name: string) => m.list().find((s) => s.session === name)?.state;
const prompts = (m: SessionManager, name: string) =>
  m
    .detail(name)
    .events.map((e) => e.event as { type: string; text?: string })
    .filter((e) => e.type === "prompt")
    .map((e) => e.text as string);

/** A shell that prints the pid of the "agent" it starts and, unless it is to die, stays as its server. */
async function agentOf(server: "running" | "gone"): Promise<{ agent: number; server: number }> {
  const agent = `sh -c 'trap "" TERM; while :; do sleep 1; done' >/dev/null 2>&1 & echo $!`;
  const p = spawn("sh", ["-c", server === "running" ? `${agent}; wait` : agent], { detached: true });
  processes.push(p);
  const line = await new Promise<string>((resolve) => p.stdout.once("data", (d) => resolve(String(d))));
  if (server === "gone") await new Promise((resolve) => p.once("exit", resolve));
  return { agent: Number(line), server: p.pid as number };
}

const note = (db: Db, session: string, p: { agent: number; server: number }) =>
  new SessionStore(db).noteProcess({
    session,
    pid: p.agent,
    server: p.server,
    startedAt: new Date().toISOString(),
  });

describe("while a restart is being recovered from", () => {
  it("a message to a session being continued waits and reaches its one agent once", async () => {
    const db = openDb(":memory:");
    const driver = new GatedDriver();
    const { session } = await boot(db, driver).start({ prompt: "slow 60000" });
    note(db, session, await agentOf("gone"));

    const after = boot(db, driver);
    expect(await after.send(session, "say A")).toMatchObject({ delivery: "queued" });
    await after.whenRecovered();
    expect(driver.starts).toBe(2);
    expect(prompts(after, session)).toHaveLength(2);
    expect(prompts(after, session)[1]?.endsWith("say A")).toBe(true);
  });

  it("two messages to a parked session start one agent", async () => {
    const db = openDb(":memory:");
    const driver = new GatedDriver();
    const before = boot(db, driver);
    const { session } = await before.start({ prompt: "count" });
    await before.wait(session, { maxWaitMs: 1000 });
    note(db, session, await agentOf("gone"));

    const after = boot(db, driver);
    await Promise.all([after.send(session, "say A"), after.send(session, "say B")]);
    const sent = () => prompts(after, session).slice(1).join("\n");
    await until(() => sent().includes("say A") && sent().includes("say B"));
    expect(driver.starts).toBe(2);
  });

  it("a session closed before its turn comes stays closed", async () => {
    const db = openDb(":memory:");
    const driver = new GatedDriver();
    const { session } = await boot(db, driver).start({ prompt: "slow 60000" });
    note(db, session, await agentOf("gone"));

    const after = boot(db, driver);
    await after.stop(session, "close");
    await after.whenRecovered();
    expect(driver.starts).toBe(1);
    expect(state(after, session)).toBe("closed");
  });

  it("a session closed while its agent starts stays closed, and the agent is ended", async () => {
    const db = openDb(":memory:");
    const driver = new GatedDriver();
    const { session } = await boot(db, driver).start({ prompt: "slow 60000" });

    driver.hold();
    const after = boot(db, driver);
    await until(() => driver.starts === 2);
    await after.stop(session, "close");
    driver.open();
    await after.whenRecovered();
    expect(state(after, session)).toBe("closed");
    expect(driver.closed).toBe(1);
  });

  it("stopping again before a session was continued does not lose its work", async () => {
    const db = openDb(":memory:");
    const driver = new GatedDriver();
    const before = boot(db, driver);
    const { session } = await before.start({ prompt: "slow 60000" });
    note(db, session, await agentOf("gone"));

    const stopped = boot(db, driver);
    expect(await stopped.drain(0)).toEqual([]);
    await stopped.whenRecovered();
    expect(driver.starts).toBe(1);

    const after = boot(db, driver);
    await after.whenRecovered();
    expect(driver.starts).toBe(2);
    expect(prompts(after, session)[1]).toMatch(/Carry on where you left off/);
  });
});

describe("another process on the same state", () => {
  it("keeps its running turns and the record of its agents", async () => {
    const db = openDb(":memory:");
    const driver = new GatedDriver();
    const { session } = await boot(db, driver).start({ prompt: "slow 60000" });
    note(db, session, await agentOf("running"));

    const second = boot(db, driver);
    await second.whenRecovered();
    expect(state(second, session)).toBe("working");
    expect(driver.starts).toBe(1);
    expect(prompts(second, session)).toEqual(["slow 60000"]);
    expect(new SessionStore(db).processes()).toHaveLength(1);
  });
});
