import { execFileSync, spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { ClaudeDriver, type ClaudeDriverOptions } from "../../src/drivers/claude.js";
import { driverBinary } from "../../src/drivers/claude-executable.js";
import { probeClaudeUsage } from "../../src/drivers/claude-usage.js";
import type { DriverEvent } from "../../src/drivers/driver.js";
import { type ContractHarness, Recorder, runDriverContract } from "../contract/driver-contract.js";

const fake = resolve(import.meta.dirname, "../fixtures/fake-claude.mjs");

function harness(opts: ClaudeDriverOptions = {}) {
  const state = mkdtempSync(join(tmpdir(), "fake-claude-"));
  const cwd = mkdtempSync(join(tmpdir(), "fake-claude-cwd-"));
  const driver = new ClaudeDriver({
    executable: fake,
    ...opts,
    env: { FAKE_CLAUDE_STATE: state, ...opts.env },
  });
  const cleanup = async () => {
    rmSync(state, { recursive: true, force: true });
    rmSync(cwd, { recursive: true, force: true });
  };
  return { driver, cwd, state, cleanup };
}

const stateDirs = new Map<string, string>();
runDriverContract("claude (fake-claude)", async (): Promise<ContractHarness> => {
  const shared = stateDirs.get("contract") ?? mkdtempSync(join(tmpdir(), "fake-claude-"));
  stateDirs.set("contract", shared);
  const h = harness({ env: { FAKE_CLAUDE_STATE: shared } });
  return { driver: h.driver, cwd: h.cwd, cleanup: h.cleanup };
});

const isRequest = (e: DriverEvent): e is Extract<DriverEvent, { type: "request" }> => e.type === "request";
const isTurnEnd = (e: DriverEvent): e is Extract<DriverEvent, { type: "turn_end" }> => e.type === "turn_end";

describe("ClaudeDriver specifics", () => {
  it("still surfaces questions in bypassPermissions mode", async () => {
    const h = harness({ permissionMode: "bypassPermissions" });
    const rec = new Recorder();
    const s = await h.driver.start({ cwd: h.cwd, onEvent: rec.push });
    await s.prompt("ask pick? | a | b");
    const { request } = await rec.waitFor(isRequest);
    expect(request.kind).toBe("question");
    await s.respond(request.id, { kind: "question", answers: { "pick?": "a" } });
    expect((await rec.waitFor(isTurnEnd)).result).toBe("answered: a");
    await s.close();
    await h.cleanup();
  });

  it("does not prompt for tool approval in bypassPermissions mode", async () => {
    const h = harness({ permissionMode: "bypassPermissions" });
    const rec = new Recorder();
    const s = await h.driver.start({ cwd: h.cwd, onEvent: rec.push });
    await s.prompt("approve deploy");
    expect((await rec.waitFor(isTurnEnd)).result).toBe("approved deploy");
    expect(rec.events.some(isRequest)).toBe(false);
    await s.close();
    await h.cleanup();
  });

  it("joins multi-select answers", async () => {
    const h = harness();
    const rec = new Recorder();
    const s = await h.driver.start({ cwd: h.cwd, onEvent: rec.push });
    await s.prompt("ask which? | a | b");
    const { request } = await rec.waitFor(isRequest);
    await s.respond(request.id, { kind: "question", answers: { "which?": ["a", "b"] } });
    expect((await rec.waitFor(isTurnEnd)).result).toBe("answered: a, b");
    await s.close();
    await h.cleanup();
  });

  it("titles tools with a short argument summary and reports completion", async () => {
    const h = harness();
    const rec = new Recorder();
    const s = await h.driver.start({ cwd: h.cwd, onEvent: rec.push });
    await s.prompt("slow 50");
    await rec.waitFor(isTurnEnd);
    const tools = rec.events.filter((e) => e.type === "tool");
    expect(tools).toEqual([
      { type: "tool", id: expect.any(String), title: "Bash: sleep 0.05", status: "running" },
      { type: "tool", id: expect.any(String), title: "Bash: sleep 0.05", status: "done" },
    ]);
    await s.close();
    await h.cleanup();
  });

  it("marks rejected tools failed and passes the rejection message", async () => {
    const h = harness();
    const rec = new Recorder();
    const s = await h.driver.start({ cwd: h.cwd, onEvent: rec.push });
    await s.prompt("approve deploy");
    const { request } = await rec.waitFor(isRequest);
    await s.respond(request.id, { kind: "approval", optionId: "reject", message: "nope" });
    await rec.waitFor(isTurnEnd);
    expect(rec.events.filter((e) => e.type === "tool").map((e) => e.type === "tool" && e.status)).toEqual([
      "running",
      "failed",
    ]);
    const log = readFileSync(join(h.state, "log.jsonl"), "utf8");
    expect(log).toContain('"message":"nope"');
    await s.close();
    await h.cleanup();
  });

  it("allow_always forwards the permission suggestions", async () => {
    const h = harness();
    const rec = new Recorder();
    const s = await h.driver.start({ cwd: h.cwd, onEvent: rec.push });
    await s.prompt("approve deploy");
    const { request } = await rec.waitFor(isRequest);
    if (request.kind !== "approval") throw new Error("expected approval");
    expect(request.options.map((o) => o.kind)).toEqual(["allow_once", "allow_always", "reject_once"]);
    const always = request.options.find((o) => o.kind === "allow_always");
    await s.respond(request.id, { kind: "approval", optionId: always?.id as string });
    expect((await rec.waitFor(isTurnEnd)).result).toBe("approved deploy");
    const entry = readFileSync(join(h.state, "log.jsonl"), "utf8")
      .trim()
      .split("\n")
      .map((l) => JSON.parse(l))
      .find((e) => e.kind === "approve_response");
    expect(entry.response.updatedPermissions).toEqual([
      { type: "addRules", rules: [{ toolName: "deploy" }], behavior: "allow", destination: "localSettings" },
    ]);
    await s.close();
    await h.cleanup();
  });

  it("denies a pending request when the turn is interrupted", async () => {
    const h = harness();
    const rec = new Recorder();
    const s = await h.driver.start({ cwd: h.cwd, onEvent: rec.push });
    await s.prompt("approve deploy");
    await rec.waitFor(isRequest);
    await s.interrupt();
    await rec.waitFor(isTurnEnd);
    await s.close();
    await h.cleanup();
  });
});

describe("ClaudeDriver models and usage", () => {
  const init = (state: string) =>
    readFileSync(join(state, "log.jsonl"), "utf8")
      .trim()
      .split("\n")
      .map((l) => JSON.parse(l))
      .filter((e) => e.kind === "init");

  it("passes the per-session model to Claude Code, overriding the driver default", async () => {
    const h = harness({ model: "sonnet" });
    const rec = new Recorder();
    const s = await h.driver.start({ cwd: h.cwd, model: "opus", onEvent: rec.push });
    await s.prompt("reply hi");
    await rec.waitFor(isTurnEnd);
    expect(init(h.state).map((e) => e.model)).toEqual(["opus"]);
    await s.close();
    const other = await h.driver.start({ cwd: h.cwd, onEvent: rec.push });
    await other.prompt("reply hi");
    await rec.waitFor(() => rec.events.filter(isTurnEnd).length === 2);
    expect(init(h.state).map((e) => e.model)).toEqual(["opus", "sonnet"]);
    await other.close();
    await h.cleanup();
  });

  it("reports each turn's own cost and tokens, not the running total", async () => {
    const h = harness();
    const rec = new Recorder();
    const s = await h.driver.start({ cwd: h.cwd, onEvent: rec.push });
    await s.prompt("reply one");
    await rec.waitFor(isTurnEnd);
    await s.prompt("reply two");
    await rec.waitFor(() => rec.events.filter(isTurnEnd).length === 2);
    const ends = rec.events.filter(isTurnEnd);
    expect(ends.map((e) => e.costUsd)).toEqual([0.25, 0.25]);
    expect(ends[0]?.tokens).toEqual({ input: 100, output: 20, cacheRead: 50, cacheWrite: 10 });
    await s.close();
    await h.cleanup();
  });

  it("subtracts the cost a resumed conversation already carries", async () => {
    const h = harness();
    const rec = new Recorder();
    const first = await h.driver.start({ cwd: h.cwd, onEvent: rec.push });
    await first.prompt("reply one");
    await rec.waitFor(isTurnEnd);
    const sid = rec.events.find((e) => e.type === "session");
    if (sid?.type !== "session") throw new Error("no session event");
    await first.close();

    const again = new Recorder();
    const resumed = await h.driver.start({
      cwd: h.cwd,
      resume: sid.agentSessionId,
      priorCostUsd: 0.25,
      onEvent: again.push,
    });
    await resumed.prompt("reply two");
    expect((await again.waitFor(isTurnEnd)).costUsd).toBe(0.25);
    await resumed.close();
    await h.cleanup();
  });

  it("turns rate limit events into rate_limit events", async () => {
    const h = harness();
    const rec = new Recorder();
    const s = await h.driver.start({ cwd: h.cwd, onEvent: rec.push });
    await s.prompt("reply hi");
    await rec.waitFor(isTurnEnd);
    const limit = rec.events.find((e) => e.type === "rate_limit");
    expect(limit).toMatchObject({
      type: "rate_limit",
      provider: "claude",
      window: "five_hour",
      utilization: 0.42,
      status: "warning",
    });
    if (limit?.type !== "rate_limit") throw new Error("no rate_limit");
    expect(Date.parse(limit.resetsAt ?? "")).toBeGreaterThan(Date.now());
    await s.close();
    await h.cleanup();
  });

  it("probes plan usage through the unstable request without sending a prompt", async () => {
    const h = harness();
    const probe = await probeClaudeUsage({ executable: fake, env: { FAKE_CLAUDE_STATE: h.state } });
    expect(probe).toMatchObject({ available: true, subscriptionType: "max" });
    expect(probe.windows.map((w) => [w.window, w.utilization])).toEqual([
      ["five_hour", 0.34],
      ["seven_day", 0.61],
    ]);
    expect(() => readFileSync(join(h.state, "log.jsonl"), "utf8")).toThrow();
    await h.cleanup();
  });
});

describe("ClaudeDriver subagents", () => {
  type Sub = Extract<DriverEvent, { type: "subagent" }>;
  const subs = (events: DriverEvent[]) => events.filter((e): e is Sub => e.type === "subagent");
  const isEnded = (e: DriverEvent): e is Sub => e.type === "subagent" && e.status !== "running";

  async function run(prompt: string) {
    const h = harness();
    const rec = new Recorder();
    const s = await h.driver.start({ cwd: h.cwd, onEvent: rec.push });
    await s.prompt(prompt);
    return { h, rec, s };
  }

  it("tracks a foreground subagent from start to its end and keeps its chatter out of the transcript", async () => {
    const { h, rec, s } = await run("subagent 50");
    await rec.waitFor(isTurnEnd);
    expect(subs(rec.events)).toMatchObject([
      { status: "running", description: "survey the repo", agentType: "Explore", model: "haiku" },
      { status: "completed" },
    ]);
    const [start, end] = subs(rec.events);
    expect(end?.id).toBe(start?.id);
    expect(rec.events.filter((e) => e.type === "text").map((e) => (e as { text: string }).text)).toEqual([
      "subagent done",
    ]);
    await s.close();
    await h.cleanup();
  });

  it("falls back to the tool call alone when the CLI sends no task messages, for Task and Agent", async () => {
    for (const tool of ["agent", "task"]) {
      const { h, rec, s } = await run(`subagent-old 30 ${tool}`);
      await rec.waitFor(isTurnEnd);
      expect(subs(rec.events).map((e) => e.status)).toEqual(["running", "completed"]);
      expect(subs(rec.events)[0]).toMatchObject({ agentType: "Explore", model: "haiku" });
      await s.close();
      await h.cleanup();
    }
  });

  it("keeps a background subagent running after the turn ends and ends it on its notification", async () => {
    const { h, rec, s } = await run("bgsubagent 300");
    await rec.waitFor(isTurnEnd);
    expect(subs(rec.events).map((e) => e.status)).toEqual(["running"]);
    expect(subs(rec.events)[0]).toMatchObject({
      description: "watch the build",
      agentType: "general-purpose",
    });
    const end = await rec.waitFor(isEnded);
    expect(end.status).toBe("completed");
    expect(subs(rec.events)).toHaveLength(2);
    await s.close();
    await h.cleanup();
  });

  it("reports a failed background subagent", async () => {
    const { h, rec, s } = await run("bgsubagent 20 failed");
    expect((await rec.waitFor(isEnded)).status).toBe("failed");
    await s.close();
    await h.cleanup();
  });

  it("leaves a running subagent open on interrupt; the session manager stops it", async () => {
    const { h, rec, s } = await run("subagent 60000");
    await rec.waitFor((e) => e.type === "subagent");
    await s.interrupt();
    expect((await rec.waitFor(isTurnEnd)).stopReason).toBe("cancelled");
    expect(subs(rec.events).map((e) => e.status)).toEqual(["running"]);
    await s.close();
    await h.cleanup();
  });
});

const alive = (pid: number) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};

async function gone(pid: number, ms: number) {
  const deadline = Date.now() + ms;
  while (alive(pid) && Date.now() < deadline) await new Promise((r) => setTimeout(r, 25));
  return !alive(pid);
}

async function session(opts: ClaudeDriverOptions = {}) {
  const h = harness(opts);
  const rec = new Recorder();
  let pid = 0;
  const s = await h.driver.start({
    cwd: h.cwd,
    onEvent: rec.push,
    onProcess: (p) => {
      pid = p;
    },
  });
  const turn = async (prompt: string) => {
    const before = rec.events.filter(isTurnEnd).length;
    await s.prompt(prompt);
    await rec.waitFor(() => rec.events.filter(isTurnEnd).length > before);
    return rec.events.filter(isTurnEnd).at(-1) as Extract<DriverEvent, { type: "turn_end" }>;
  };
  const log = () => readFileSync(join(h.state, "log.jsonl"), "utf8");
  return { h, rec, s, turn, log, pid: () => pid };
}

const isFatal = (e: DriverEvent): e is Extract<DriverEvent, { type: "error" }> =>
  e.type === "error" && e.fatal;

describe("ClaudeDriver process", () => {
  it("reports claude's pid and resolves close only once claude has exited", async () => {
    const t = await session();
    await t.turn("linger 700");
    expect(alive(t.pid())).toBe(true);
    const began = Date.now();
    await Promise.all([t.s.close(), t.s.close()]);
    expect(Date.now() - began).toBeGreaterThanOrEqual(600);
    expect(alive(t.pid())).toBe(false);
    expect(t.rec.events.some(isFatal)).toBe(false);
    await t.h.cleanup();
  });

  it("sends SIGTERM and then SIGKILL to a claude that will not stop", async () => {
    const t = await session();
    await t.turn("linger 60000 stubborn");
    const began = Date.now();
    await t.s.close();
    expect(Date.now() - began).toBeGreaterThanOrEqual(7_500);
    expect(alive(t.pid())).toBe(false);
    expect(t.log()).toContain('"kind":"sigterm"');
    await t.h.cleanup();
  }, 20_000);

  it("is a fatal error, with claude ended, when the driver is killed", async () => {
    const t = await session();
    await t.turn("linger 60000");
    const driver = Number(execFileSync("ps", ["-o", "ppid=", "-p", String(t.pid())], { encoding: "utf8" }));
    process.kill(driver, "SIGKILL");
    expect((await t.rec.waitFor(isFatal)).type).toBe("error");
    expect(alive(t.pid())).toBe(false);
    await t.s.close();
    await t.h.cleanup();
  });

  for (const [how, end] of [
    ["its stdin ends, as when the engine dies", (c: ReturnType<typeof spawn>) => c.stdin?.end()],
    ["it gets SIGTERM", (c: ReturnType<typeof spawn>) => c.kill("SIGTERM")],
  ] as const) {
    it(`takes claude down when ${how}`, async () => {
      const h = harness();
      const child = spawn(driverBinary(), [], { stdio: ["pipe", "pipe", "inherit"] });
      let out = "";
      child.stdout.on("data", (d) => {
        out += d;
      });
      const exited = new Promise((resolve) => child.on("close", resolve));
      const start = {
        type: "start",
        executable: fake,
        cwd: h.cwd,
        env: { PATH: process.env.PATH, FAKE_CLAUDE_STATE: h.state },
        permissionMode: "default",
      };
      child.stdin.write(`${JSON.stringify(start)}\n{"type":"prompt","text":"slow 60000"}\n`);
      while (!out.includes('"tool"')) await new Promise((r) => setTimeout(r, 25));
      const pid = (JSON.parse(out.split("\n")[0] as string) as { pid: number }).pid;
      end(child);
      expect(await exited).toBe(0);
      expect(await gone(pid, 1_000)).toBe(true);
      await h.cleanup();
    });
  }

  it("says why claude could not start", async () => {
    const t = await session({ executable: "/nonexistent/claude" });
    expect((await t.rec.waitFor(isFatal)).message).toContain("cannot start /nonexistent/claude");
    await t.s.close();
    await t.h.cleanup();
  });

  it("puts the exit code and the end of stderr in the fatal error", async () => {
    const h = harness();
    const script = join(h.state, "claude");
    writeFileSync(script, "#!/bin/sh\necho 'no credentials here' >&2\nexit 7\n", { mode: 0o755 });
    const rec = new Recorder();
    const s = await new ClaudeDriver({ executable: script }).start({ cwd: h.cwd, onEvent: rec.push });
    expect((await rec.waitFor(isFatal)).message).toBe("claude exited with code 7: no credentials here");
    await s.close();
    await h.cleanup();
  });
});

describe("ClaudeDriver protocol", () => {
  it("answers a control request it does not know with an error", async () => {
    const t = await session();
    expect((await t.turn("unknown")).result).toBe("answered");
    expect(t.log()).toContain("unsupported control request: something_new");
    await t.s.close();
    await t.h.cleanup();
  });

  it("carries lines of several megabytes both ways", async () => {
    const t = await session();
    const size = 6 * 1024 * 1024;
    const end = await t.turn(`big ${size} ${"x".repeat(size)}`);
    const sent = `${size} `.length + size;
    expect(end.result?.length).toBe(`${sent}:`.length + size);
    await t.s.close();
    await t.h.cleanup();
  }, 20_000);

  it("refuses an answer to a request claude withdrew", async () => {
    const t = await session();
    await t.turn("cancel");
    const { request } = await t.rec.waitFor(isRequest);
    await expect(t.s.respond(request.id, { kind: "approval", optionId: "allow" })).rejects.toThrow(
      `no pending request ${request.id}`,
    );
    await t.s.close();
    await t.h.cleanup();
  });

  it("refuses an unknown option and keeps the request open", async () => {
    const t = await session();
    await t.s.prompt("approve deploy");
    const { request } = await t.rec.waitFor(isRequest);
    await expect(t.s.respond(request.id, { kind: "approval", optionId: "maybe" })).rejects.toThrow(
      "unknown option maybe",
    );
    await t.s.respond(request.id, { kind: "approval", optionId: "allow" });
    expect((await t.rec.waitFor(isTurnEnd)).result).toBe("approved deploy");
    await t.s.close();
    await t.h.cleanup();
  });
});

describe("switchboard-claude lookup", () => {
  it("takes the first directory that has it, and says how to build it", () => {
    const h = harness();
    const file = join(h.state, "switchboard-claude");
    expect(() => driverBinary([h.state])).toThrow("cargo build --release");
    writeFileSync(file, "", { mode: 0o755 });
    expect(driverBinary([h.cwd, h.state])).toBe(file);
    void h.cleanup();
  });
});
