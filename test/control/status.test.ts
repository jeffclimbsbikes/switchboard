import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { afterEach, describe, expect, it } from "vitest";
import { parseConfig } from "../../src/config.js";
import { type Status, statusReader } from "../../src/control/status.js";
import { SessionManager } from "../../src/core/sessions.js";
import { SessionStore } from "../../src/core/store.js";
import { openDb } from "../../src/db.js";
import { sdkExecutable } from "../../src/drivers/claude-executable.js";
import { FakeDriver } from "../../src/drivers/fake.js";
import example from "../fixtures/control/status.json" with { type: "json" };

const managers: SessionManager[] = [];
afterEach(async () => {
  for (const m of managers.splice(0)) await m.shutdown();
});

function engine() {
  const config = parseConfig({ agents: { fake: { driver: "fake" } }, workspaces: { main: "/tmp" } });
  let now = Date.parse("2026-01-05T09:00:00.000Z");
  const manager = new SessionManager({
    config,
    db: openDb(":memory:"),
    drivers: { fake: new FakeDriver() },
    now: () => new Date(now),
  });
  managers.push(manager);
  const read = statusReader(config, {
    service: false,
    rows: () => manager.statusRows(),
    peers: () => [],
    draining: () => manager.isDraining,
  });
  const at = (minute: number) => {
    now = Date.parse("2026-01-05T09:00:00.000Z") + minute * 60_000;
  };
  const start = async (minute: number, prompt: string, state: string) => {
    at(minute);
    const { session } = await manager.start({ prompt });
    await until(() => manager.list().find((s) => s.session === session)?.state === state);
    return session;
  };
  return { manager, read, at, start };
}

async function until(check: () => boolean): Promise<void> {
  const end = Date.now() + 2_000;
  while (!check()) {
    if (Date.now() > end) throw new Error("timed out");
    await new Promise((r) => setTimeout(r, 5));
  }
}

const minute = (s: Status["sessions"][number]) => new Date(s.since).getUTCMinutes();

describe("status", () => {
  it("lists what needs you first, then the longest running, and counts every session", async () => {
    const { read, start } = engine();
    await start(1, "reply done", "idle");
    const older = await start(2, "slow 60000", "working");
    const asking = await start(3, "ask Which database? | sqlite | postgres", "waiting");
    const newer = await start(4, "slow 60000", "working");
    const approving = await start(5, "approve deploy", "waiting");

    const status = read();
    expect(status.counts).toEqual({ working: 2, needsYou: 2, idle: 1 });
    expect(status.sessions.map((s) => s.name)).toEqual([asking, approving, older, newer]);
    expect(status.sessions.map(minute)).toEqual([3, 5, 2, 4]);
    expect(status.sessions.map((s) => s.question)).toEqual([
      "Which database?",
      "run deploy",
      undefined,
      undefined,
    ]);
    expect(Object.keys(status.sessions[0] ?? {}).sort()).toEqual(
      Object.keys(example.sessions[0] ?? {}).sort(),
    );
  });

  it("keeps `since` while a session stays in its state, and restarts it when the state changes", async () => {
    const { manager, read, at, start } = engine();
    const session = await start(1, "ask Which one? | a | b", "waiting");
    at(2);
    await manager.send(session, "and hurry");
    expect(read().sessions.map(minute)).toEqual([1]);

    at(3);
    const pending = manager.list()[0]?.pending?.id as string;
    await manager.respond(session, pending, "a");
    await until(() => read().counts.idle === 1);
    at(9);
    await manager.send(session, "slow 60000");
    expect(read().sessions.map(minute)).toEqual([9]);
  });
});

describe("store", () => {
  it("dates the state of sessions written before it kept that", () => {
    const dir = mkdtempSync(join(tmpdir(), "sb-store-"));
    const db = new DatabaseSync(join(dir, "switchboard.db"));
    try {
      const row = { name: "heron", agent: "fake", workspace: "main", cwd: "/tmp", title: "t" };
      const times = { createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-02T00:00:00.000Z" };
      new SessionStore(db).create({ ...row, ...times, state: "idle" });
      db.exec("ALTER TABLE sessions DROP COLUMN state_since");
      expect(new SessionStore(db).get("heron")?.stateSince).toBe(times.updatedAt);
    } finally {
      db.close();
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("an agent without `executable`", () => {
  it("runs the SDK's own Claude Code where there is one, else `claude` from PATH", () => {
    const path = process.env.PATH;
    const installed = () => "/sdk/claude";
    const none = () => undefined;
    expect(sdkExecutable(undefined, false, installed)).toBeUndefined();
    expect(sdkExecutable("/opt/claude", false, none)).toBe("/opt/claude");
    expect(sdkExecutable(undefined, true, none)).toBe("claude");
    try {
      const dir = mkdtempSync(join(tmpdir(), "sb-path-"));
      writeFileSync(join(dir, "claude"), "", { mode: 0o755 });
      process.env.PATH = dir;
      expect(sdkExecutable(undefined, false, none)).toBe(join(dir, "claude"));
      process.env.PATH = "";
      expect(sdkExecutable(undefined, false, none)).toBeUndefined();
      rmSync(dir, { recursive: true, force: true });
    } finally {
      process.env.PATH = path;
    }
  });
});
