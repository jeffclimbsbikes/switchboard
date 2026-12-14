import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { afterEach, describe, expect, it } from "vitest";
import { parseConfig } from "../../src/config.js";
import { SwitchboardError } from "../../src/core/api.js";
import { SessionManager } from "../../src/core/sessions.js";
import { openDb } from "../../src/db.js";
import { FakeDriver } from "../../src/drivers/fake.js";
import { createMcpServer } from "../../src/mcp/server.js";

const GUEST = { email: "guest@example.com" };

function setup(over: Record<string, unknown> = {}) {
  const config = parseConfig({
    agents: {
      local: { driver: "claude", default: true },
      box: { driver: "claude", host: "build-box" },
      lab: { driver: "acp", command: ["agent"], host: "me@lab.example" },
    },
    workspaces: {
      far1: { path: "~/one", host: "build-box" },
      here: "/tmp",
      far2: { path: "/srv/two", host: "build-box", default: true },
      lab1: { path: "/lab", host: "me@lab.example", description: "Lab tree" },
    },
    max_wait: 200,
    users: { [GUEST.email]: { workspaces: ["far1", "here", "lab1"] } },
    ...over,
  });
  const fake = new FakeDriver();
  const manager = new SessionManager({
    config,
    db: openDb(":memory:"),
    drivers: { local: fake, box: fake, lab: fake },
  });
  managers.push(manager);
  return manager;
}

const managers: SessionManager[] = [];
afterEach(async () => {
  for (const m of managers.splice(0)) await m.shutdown();
});

const workspaceOf = async (p: Promise<{ session: string }>, m: SessionManager) => {
  const view = await p;
  return m.snapshot().sessions.find((s) => s.name === view.session);
};

describe("agents and workspaces on hosts", () => {
  it("expose host, with one default workspace per host", () => {
    const m = setup();
    expect(m.agents().map((a) => [a.id, a.host])).toEqual([
      ["local", undefined],
      ["box", "build-box"],
      ["lab", "me@lab.example"],
    ]);
    expect(m.workspaces()).toEqual([
      { id: "far1", path: "~/one", host: "build-box", default: false },
      { id: "here", path: "/tmp", default: true },
      { id: "far2", path: "/srv/two", host: "build-box", default: true },
      { id: "lab1", path: "/lab", host: "me@lab.example", description: "Lab tree", default: true },
    ]);
    expect(m.snapshot().agents.find((a) => a.id === "box")?.host).toBe("build-box");
    expect(m.snapshot().workspaces.find((w) => w.id === "lab1")?.host).toBe("me@lab.example");
  });

  it("keeps a per-host default for a restricted user", () => {
    const m = setup();
    expect(m.workspaces(GUEST).map((w) => [w.id, w.default])).toEqual([
      ["far1", true],
      ["here", true],
      ["lab1", true],
    ]);
  });
});

describe("starting a session on a host", () => {
  it("uses the agent host's default workspace, else its first, and keeps local agents local", async () => {
    const m = setup();
    expect((await workspaceOf(m.start({ prompt: "reply a", agent: "box" }), m))?.workspace).toBe("far2");
    expect((await workspaceOf(m.start({ prompt: "reply a", agent: "lab" }), m))?.workspace).toBe("lab1");
    expect((await workspaceOf(m.start({ prompt: "reply a" }), m))?.workspace).toBe("here");
    const far = await workspaceOf(m.start({ prompt: "reply a", agent: "box", workspace: "far1" }), m);
    expect([far?.workspace, far?.cwd]).toEqual(["far1", "~/one"]);
  });

  it("uses the host's first workspace when none is flagged", async () => {
    const m = setup({
      workspaces: {
        here: "/tmp",
        far1: { path: "/one", host: "build-box" },
        far2: { path: "/two", host: "build-box" },
      },
      users: {},
    });
    expect((await workspaceOf(m.start({ prompt: "reply a", agent: "box" }), m))?.workspace).toBe("far1");
  });

  it("refuses a workspace on another host and names the valid ones", async () => {
    const m = setup();
    const err = (await m.start({ prompt: "x", agent: "box", workspace: "here" }).catch((e) => e)) as Error;
    expect(err).toBeInstanceOf(SwitchboardError);
    expect(err.message).toContain("runs on build-box");
    expect(err.message).toContain("workspace here is on this machine");
    expect(err.message).toContain("Workspaces for box: far1, far2");
    const local = (await m.start({ prompt: "x", workspace: "far1" }).catch((e) => e)) as Error;
    expect(local.message).toContain("The local agent runs on this machine");
    expect(local.message).toContain("workspace far1 is on build-box");
    expect(local.message).toContain("Workspaces for local: here");
    const lab = (await m.start({ prompt: "x", agent: "lab", workspace: "far2" }).catch((e) => e)) as Error;
    expect(lab.message).toContain("Workspaces for lab: lab1");
  });

  it("explains when a host has no workspace", async () => {
    const m = setup({ workspaces: { here: "/tmp" }, users: {} });
    const err = (await m.start({ prompt: "x", agent: "box" }).catch((e) => e)) as Error;
    expect(err).toBeInstanceOf(SwitchboardError);
    expect(err.message).toContain("no workspace on build-box");
  });

  it("scopes a restricted user to the host workspaces they may use", async () => {
    const m = setup();
    expect((await workspaceOf(m.start({ prompt: "reply a", agent: "box" }, GUEST), m))?.workspace).toBe(
      "far1",
    );
    const err = (await m
      .start({ prompt: "x", agent: "box", workspace: "far2" }, GUEST)
      .catch((e) => e)) as Error;
    expect(err.message).toContain("There is no workspace called far2");
  });
});

describe("the MCP surface", () => {
  it("tells the client where each agent runs and that workspaces must match", async () => {
    const manager = setup();
    const server = createMcpServer(manager, { maxWaitMs: 200 });
    const [c, s] = InMemoryTransport.createLinkedPair();
    await server.connect(s);
    const client = new Client({ name: "t", version: "0" });
    await client.connect(c);
    expect(client.getInstructions()).toMatch(/agent with a host runs on that other machine/);
    const res = (await client.callTool({ name: "agents", arguments: {} })) as unknown as {
      content: { text: string }[];
      structuredContent: {
        agents: { id: string; host?: string }[];
        workspaces: { id: string; host?: string }[];
      };
    };
    expect(res.content[0]?.text).toContain("box");
    expect(res.content[0]?.text).toContain("runs on build-box");
    expect(res.content[0]?.text).toContain("far2 (default) · /srv/two on build-box");
    expect(res.structuredContent.agents.find((a) => a.id === "lab")?.host).toBe("me@lab.example");
    expect(res.structuredContent.workspaces.find((w) => w.id === "far1")?.host).toBe("build-box");
    const tools = (await client.listTools()).tools;
    expect(tools.find((t) => t.name === "agents")?.description).toContain("host");
    await client.close();
  });
});
