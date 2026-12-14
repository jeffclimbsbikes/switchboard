import { afterEach, describe, expect, it } from "vitest";
import { parseConfig } from "../../src/config.js";
import { SessionManager } from "../../src/core/sessions.js";
import { openDb } from "../../src/db.js";
import { FakeDriver } from "../../src/drivers/fake.js";

const GUEST = { email: "guest@example.com" };

function setup() {
  const config = parseConfig({
    agents: {
      plain: { driver: "fake", default: true },
      pinned: { driver: "fake", workspace: "side" },
      far: { driver: "claude", host: "build-box", workspace: "far2" },
    },
    workspaces: {
      main: { path: "/srv/main", default: true },
      side: "/srv/side",
      far1: { path: "/srv/one", host: "build-box", default: true },
      far2: { path: "/srv/two", host: "build-box" },
    },
    users: { [GUEST.email]: { workspaces: ["main", "far1"] } },
  });
  const fake = new FakeDriver();
  const manager = new SessionManager({
    config,
    db: openDb(":memory:"),
    drivers: { plain: fake, pinned: fake, far: fake },
  });
  managers.push(manager);
  return manager;
}

const managers: SessionManager[] = [];
afterEach(async () => {
  for (const m of managers.splice(0)) await m.shutdown();
});

const workspaceOf = async (
  m: SessionManager,
  input: Parameters<SessionManager["start"]>[0],
  caller?: object,
) => {
  const view = await m.start(input, caller);
  return m.snapshot().sessions.find((s) => s.name === view.session)?.workspace;
};

describe("an agent's default workspace", () => {
  it("is listed on the agent, only when set and allowed", () => {
    const m = setup();
    expect(m.agents().map((a) => [a.id, a.workspace])).toEqual([
      ["plain", undefined],
      ["pinned", "side"],
      ["far", "far2"],
    ]);
    expect(m.snapshot().agents.find((a) => a.id === "pinned")?.workspace).toBe("side");
    expect(m.agents(GUEST).map((a) => [a.id, a.workspace])).toEqual([
      ["plain", undefined],
      ["pinned", undefined],
      ["far", undefined],
    ]);
  });

  it("is used when no workspace is named", async () => {
    const m = setup();
    expect(await workspaceOf(m, { prompt: "reply a", agent: "pinned" })).toBe("side");
    expect(await workspaceOf(m, { prompt: "reply a", agent: "far" })).toBe("far2");
    expect(await workspaceOf(m, { prompt: "reply a", agent: "plain" })).toBe("main");
  });

  it("loses to an explicitly named workspace", async () => {
    const m = setup();
    expect(await workspaceOf(m, { prompt: "reply a", agent: "pinned", workspace: "main" })).toBe("main");
    expect(await workspaceOf(m, { prompt: "reply a", agent: "far", workspace: "far1" })).toBe("far1");
  });

  it("falls back silently for a user who may not use it", async () => {
    const m = setup();
    expect(await workspaceOf(m, { prompt: "reply a", agent: "pinned" }, GUEST)).toBe("main");
    expect(await workspaceOf(m, { prompt: "reply a", agent: "far" }, GUEST)).toBe("far1");
  });
});
