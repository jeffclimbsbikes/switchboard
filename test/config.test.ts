import { homedir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import {
  type AgentConfig,
  agentDefaultModel,
  agentModels,
  defaultAgentId,
  parseConfig,
  parseDuration,
  workspaces,
} from "../src/config.js";

const minimal = {
  agents: { claude: { driver: "claude" } },
  workspaces: { app: "/srv/app" },
};

describe("config", () => {
  it("fills defaults", () => {
    const c = parseConfig(minimal);
    expect(c.listen).toBe("127.0.0.1:8787");
    expect(c.max_wait).toBe(25_000);
    expect(c.auth).toEqual({ login: "none" });
    expect(c.notify.nag_after).toBe(600_000);
    expect(defaultAgentId(c)).toBe("claude");
    expect(workspaces(c)).toEqual([{ id: "app", path: "/srv/app", default: true }]);
  });

  it("accepts descriptions on agents and workspaces", () => {
    const c = parseConfig({
      agents: {
        a: { driver: "claude", description: "Careful" },
        b: { driver: "acp", command: ["x"], description: "Fast" },
        c: { driver: "fake", description: "Test" },
      },
      workspaces: { plain: "/srv/plain", rich: { path: "/srv/rich", description: "The site" } },
    });
    expect(c.agents.a?.description).toBe("Careful");
    expect(c.agents.b?.description).toBe("Fast");
    expect(c.agents.c?.description).toBe("Test");
    expect(workspaces(c)).toEqual([
      { id: "plain", path: "/srv/plain", default: true },
      { id: "rich", path: "/srv/rich", description: "The site", default: false },
    ]);
  });

  it("limits descriptions to 300 characters", () => {
    const long = "x".repeat(301);
    expect(() =>
      parseConfig({ ...minimal, agents: { claude: { driver: "claude", description: long } } }),
    ).toThrow(/description/);
    expect(() => parseConfig({ ...minimal, workspaces: { w: { path: "/a", description: long } } })).toThrow(
      /description/,
    );
    expect(
      parseConfig({ ...minimal, agents: { claude: { driver: "claude", description: "x".repeat(300) } } }),
    ).toBeTruthy();
  });

  it("parses durations", () => {
    expect(parseDuration("25s")).toBe(25_000);
    expect(parseDuration("30m")).toBe(1_800_000);
    expect(parseConfig({ ...minimal, max_wait: "10s" }).max_wait).toBe(10_000);
  });

  it("picks the agent marked default", () => {
    const c = parseConfig({
      ...minimal,
      agents: {
        claude: { driver: "claude" },
        oc: { driver: "acp", command: ["opencode", "acp"], default: true },
      },
    });
    expect(defaultAgentId(c)).toBe("oc");
  });

  it("explains what is wrong", () => {
    expect(() => parseConfig({ agents: {}, workspaces: {} })).toThrow(/agents: configure at least one agent/);
    expect(() =>
      parseConfig({ ...minimal, auth: { login: "cloudflare-access", team: "t", aud: "a", allow: ["nope"] } }),
    ).toThrow(/auth.allow/);
  });
});

describe("model catalog and usage config", () => {
  const withModels = (models: unknown, extra: Record<string, unknown> = {}) =>
    parseConfig({
      ...minimal,
      agents: { oc: { driver: "acp", command: ["opencode", "acp"], models, ...extra } },
    });

  it("parses catalog entries with prices and notes", () => {
    const c = withModels([
      { id: "ollama-cloud/kimi-k3.1-pro", label: "Kimi", input_price: 0.6, output_price: 2.5, default: true },
      { id: "ollama-cloud/glm-5.3", notes: "fast" },
    ]);
    expect(agentModels(c.agents.oc as AgentConfig)).toEqual([
      {
        id: "ollama-cloud/kimi-k3.1-pro",
        label: "Kimi",
        inputPrice: 0.6,
        outputPrice: 2.5,
        priceSource: "config",
        default: true,
      },
      { id: "ollama-cloud/glm-5.3", notes: "fast", default: false },
    ]);
  });

  it("rejects duplicate ids, two defaults and negative prices", () => {
    expect(() => withModels([{ id: "a" }, { id: "a" }])).toThrow(/duplicate model "a"/);
    expect(() =>
      withModels([
        { id: "a", default: true },
        { id: "b", default: true },
      ]),
    ).toThrow(/at most one model/);
    expect(() => withModels([{ id: "a", input_price: -1 }])).toThrow(/input_price/);
  });

  it("lets the agent's own model win over the catalog default", () => {
    const catalog = [{ id: "a" }, { id: "b", default: true }];
    expect(agentDefaultModel(withModels(catalog).agents.oc as AgentConfig)).toBe("b");
    expect(agentDefaultModel(withModels(catalog, { model: "a" }).agents.oc as AgentConfig)).toBe("a");
    expect(agentDefaultModel(withModels(undefined).agents.oc as AgentConfig)).toBeUndefined();
  });

  it("defaults usage to nothing and fills the Ollama key variable", () => {
    expect(parseConfig(minimal).usage).toEqual({});
    const c = parseConfig({ ...minimal, usage: { ollama: {}, claude: { probe: true } } });
    expect(c.usage).toEqual({ ollama: { api_key_env: "OLLAMA_API_KEY" }, claude: { probe: true } });
  });
});

describe("host", () => {
  const withHost = (over: Record<string, unknown> = {}) => ({
    agents: {
      local: { driver: "claude", executable: "~/bin/claude" },
      remote: { driver: "claude", host: "build-box", executable: "~/bin/claude" },
      acp: { driver: "acp", command: ["oc", "acp"], host: "me@build-box.lan" },
    },
    workspaces: {
      here: "~/src",
      there: { path: "~/src/app", host: "build-box" },
      other: { path: "/srv/x", host: "me@build-box.lan", default: true },
    },
    ...over,
  });

  it("keeps host paths as written and still expands local ones", () => {
    const c = parseConfig(withHost());
    const home = homedir();
    expect(workspaces(c)).toEqual([
      { id: "here", path: join(home, "src"), default: true },
      { id: "there", path: "~/src/app", host: "build-box", default: true },
      { id: "other", path: "/srv/x", host: "me@build-box.lan", default: true },
    ]);
    expect((c.agents.local as { executable: string }).executable).toBe(join(home, "bin/claude"));
    expect((c.agents.remote as { executable: string }).executable).toBe("~/bin/claude");
    expect((c.agents.remote as { host: string }).host).toBe("build-box");
  });

  it("makes the first workspace of each host its default unless one is flagged", () => {
    const c = parseConfig(
      withHost({
        workspaces: {
          a: "/a",
          b: { path: "/b", default: true },
          c: { path: "/c", host: "h1" },
          d: { path: "/d", host: "h1" },
          e: { path: "/e", host: "h2" },
        },
      }),
    );
    expect(
      workspaces(c)
        .filter((w) => w.default)
        .map((w) => w.id),
    ).toEqual(["b", "c", "e"]);
  });

  it("rejects host together with run_as", () => {
    expect(() =>
      parseConfig(withHost({ agents: { x: { driver: "claude", host: "h", run_as: "alice" } } })),
    ).toThrow(/agents\.x\.host: agent "x" sets both host and run_as/);
    expect(() =>
      parseConfig(withHost({ agents: { x: { driver: "acp", command: ["a"], host: "h", run_as: "alice" } } })),
    ).toThrow(/both host and run_as/);
  });

  it.each(["-oProxyCommand=x", "a b", "a;b", "h$(id)", "", "h/x", "h:22"])("rejects the host %j", (host) => {
    expect(() => parseConfig(withHost({ agents: { x: { driver: "claude", host } } }))).toThrow(
      /not a valid SSH destination|String must|too_small/,
    );
    expect(() => parseConfig(withHost({ workspaces: { w: { path: "/p", host } } }))).toThrow(/host/);
  });

  it("allows at most one default workspace per host", () => {
    expect(() =>
      parseConfig(
        withHost({
          workspaces: {
            a: { path: "/a", host: "h", default: true },
            b: { path: "/b", host: "h", default: true },
          },
        }),
      ),
    ).toThrow(/at most one default workspace per host; host "h" has a, b/);
  });
});

describe("agent workspace", () => {
  const base = (agents: Record<string, unknown>) => ({
    agents,
    workspaces: {
      here: "/srv/here",
      there: { path: "/srv/there", host: "build-box" },
    },
  });

  it("accepts a workspace on the agent's own host, for every driver", () => {
    const c = parseConfig(
      base({
        a: { driver: "claude", workspace: "here" },
        b: { driver: "acp", command: ["x"], host: "build-box", workspace: "there" },
        c: { driver: "fake", workspace: "here" },
      }),
    );
    expect(c.agents.a?.workspace).toBe("here");
    expect(c.agents.b?.workspace).toBe("there");
  });

  it("rejects an unknown workspace id", () => {
    expect(() => parseConfig(base({ a: { driver: "claude", workspace: "nope" } }))).toThrow(
      /agents\.a\.workspace: unknown workspace "nope"; configured: here, there/,
    );
  });

  it("rejects a workspace on another host than the agent", () => {
    expect(() => parseConfig(base({ a: { driver: "claude", workspace: "there" } }))).toThrow(
      /agent "a" runs on this machine, but workspace "there" is on build-box/,
    );
    expect(() =>
      parseConfig(base({ a: { driver: "claude", host: "build-box", workspace: "here" } })),
    ).toThrow(/agent "a" runs on build-box, but workspace "here" is on this machine/);
    expect(() =>
      parseConfig(base({ a: { driver: "claude", host: "other-box", workspace: "there" } })),
    ).toThrow(/on other-box, but workspace "there" is on build-box/);
  });
});
