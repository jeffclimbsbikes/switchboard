import { afterEach, describe, expect, it } from "vitest";
import { parseConfig } from "../../src/config.js";
import { SwitchboardError } from "../../src/core/api.js";
import { SessionManager } from "../../src/core/sessions.js";
import { type Db, openDb } from "../../src/db.js";
import { FakeDriver } from "../../src/drivers/fake.js";

const BOSS = "boss@example.com";
const KID = "kid@example.com";

function configFor(models: unknown[] = [{ id: "a", default: true }, { id: "b" }, { id: "c" }]) {
  return parseConfig({
    agents: { fake: { driver: "fake", default: true, models }, plain: { driver: "fake" } },
    workspaces: { w: "/tmp" },
    max_wait: 200,
    users: { [KID]: { agents: ["fake"], workspaces: ["w"] } },
  });
}

const managers: SessionManager[] = [];
function make(db: Db = openDb(":memory:"), config = configFor()) {
  const driver = new FakeDriver();
  const manager = new SessionManager({ config, db, drivers: { fake: driver, plain: driver } });
  managers.push(manager);
  return { manager, db };
}
afterEach(async () => {
  for (const m of managers.splice(0)) await m.shutdown();
});

const agentOf = (m: SessionManager, id = "fake", caller?: { email: string }) =>
  m.agents(caller).find((a) => a.id === id);
const defaults = (m: SessionManager) =>
  agentOf(m)
    ?.models?.filter((x) => x.default)
    .map((x) => x.id);

function expectCode(fn: () => unknown, code: string) {
  try {
    fn();
  } catch (e) {
    expect(e).toBeInstanceOf(SwitchboardError);
    expect((e as SwitchboardError).code).toBe(code);
    return;
  }
  throw new Error("expected an error");
}

describe("setDefaultModel", () => {
  it("changes the default for agents(), the catalog flags and session start", async () => {
    const { manager } = make();
    expect(agentOf(manager)?.model).toBe("a");
    const updated = manager.setDefaultModel("fake", "b", { email: BOSS });
    expect(updated.model).toBe("b");
    expect(defaults(manager)).toEqual(["b"]);
    const view = await manager.start({ prompt: "hi" });
    expect(manager.detail(view.session).session.model).toBe("b");
    const snap = manager.snapshot({ email: BOSS }).agents.find((a) => a.id === "fake");
    expect(snap).toMatchObject({ model: "b", configDefault: "a", defaultOverridden: true });
  });

  it("an explicit model on start still wins", async () => {
    const { manager } = make();
    manager.setDefaultModel("fake", "b");
    const view = await manager.start({ prompt: "hi", model: "c" });
    expect(manager.detail(view.session).session.model).toBe("c");
  });

  it("persists across a new manager on the same database", () => {
    const { manager, db } = make();
    manager.setDefaultModel("fake", "c");
    const again = make(db).manager;
    expect(agentOf(again)?.model).toBe("c");
    expect(defaults(again)).toEqual(["c"]);
  });

  it("null goes back to the config, and so does choosing the config's own default", () => {
    const { manager, db } = make();
    manager.setDefaultModel("fake", "b");
    manager.setDefaultModel("fake", null);
    expect(agentOf(manager)).toMatchObject({ model: "a" });
    expect(manager.snapshot().agents[0]?.defaultOverridden).toBe(false);
    manager.setDefaultModel("fake", "b");
    manager.setDefaultModel("fake", "a");
    expect(db.prepare("SELECT COUNT(*) AS n FROM agent_defaults").get()).toMatchObject({ n: 0 });
  });

  it("refuses restricted callers, unknown models, unknown agents and agents without a catalog", () => {
    const { manager } = make();
    expectCode(() => manager.setDefaultModel("fake", "b", { email: KID }), "forbidden");
    expectCode(() => manager.setDefaultModel("fake", "zzz"), "bad_input");
    expectCode(() => manager.setDefaultModel("nope", "a"), "not_found");
    expectCode(() => manager.setDefaultModel("plain", "a"), "bad_input");
    expect(agentOf(manager)?.model).toBe("a");
  });

  it("ignores an override whose model left the catalog", () => {
    const { manager, db } = make();
    manager.setDefaultModel("fake", "c");
    const trimmed = make(db, configFor([{ id: "a", default: true }, { id: "b" }])).manager;
    expect(agentOf(trimmed)?.model).toBe("a");
    expect(defaults(trimmed)).toEqual(["a"]);
    expect(trimmed.snapshot().agents[0]?.defaultOverridden).toBe(false);
  });

  it("beats the agent's own model but the config model applies again after a reset", () => {
    const config = parseConfig({
      agents: { fake: { driver: "acp", command: ["x"], model: "a", models: [{ id: "a" }, { id: "b" }] } },
      workspaces: { w: "/tmp" },
    });
    const { manager } = make(openDb(":memory:"), config);
    manager.setDefaultModel("fake", "b");
    expect(agentOf(manager)?.model).toBe("b");
    manager.setDefaultModel("fake", null);
    expect(agentOf(manager)?.model).toBe("a");
  });
});
