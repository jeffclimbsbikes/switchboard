import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, afterEach, describe, expect, it } from "vitest";
import { AcpDriver } from "../../src/drivers/acp.js";
import type { AgentSession, DriverEvent } from "../../src/drivers/driver.js";
import { Recorder, runDriverContract } from "../contract/driver-contract.js";

const agentPath = fileURLToPath(new URL("../fixtures/fake-acp-agent.mjs", import.meta.url));

function makeDriver(
  mode: "resume" | "load",
  stateDir: string,
  extra: Record<string, string> = {},
  model?: string,
) {
  return new AcpDriver({
    command: [process.execPath, agentPath],
    env: { FAKE_ACP_STATE_DIR: stateDir, FAKE_ACP_RESUME_MODE: mode, ...extra },
    ...(model ? { model } : {}),
  });
}

for (const mode of ["resume", "load"] as const) {
  const stateDir = mkdtempSync(join(tmpdir(), "fake-acp-state-"));
  afterAll(() => rmSync(stateDir, { recursive: true, force: true }));
  runDriverContract(`acp (${mode})`, async () => {
    const dir = mkdtempSync(join(tmpdir(), "fake-acp-"));
    return {
      driver: makeDriver(mode, stateDir),
      cwd: dir,
      cleanup: async () => rmSync(dir, { recursive: true, force: true }),
    };
  });
}

type TurnEnd = Extract<DriverEvent, { type: "turn_end" }>;
type Request = Extract<DriverEvent, { type: "request" }>;
const isTurnEnd = (e: DriverEvent): e is TurnEnd => e.type === "turn_end";
const isRequest = (e: DriverEvent): e is Request => e.type === "request";

describe("acp driver specifics", () => {
  const sessions: AgentSession[] = [];
  const dirs: string[] = [];

  afterEach(async () => {
    for (const s of sessions.splice(0)) await s.close().catch(() => {});
    for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
  });

  async function open(
    opts: {
      mode?: "resume" | "load";
      model?: string;
      env?: Record<string, string>;
      resume?: string;
      dir?: string;
    } = {},
  ) {
    const dir = opts.dir ?? mkdtempSync(join(tmpdir(), "fake-acp-"));
    if (!opts.dir) dirs.push(dir);
    const rec = new Recorder();
    const driver = makeDriver(opts.mode ?? "resume", join(dir, "state"), opts.env, opts.model);
    const session = await driver.start({
      cwd: dir,
      onEvent: rec.push,
      ...(opts.resume ? { resume: opts.resume } : {}),
    });
    sessions.push(session);
    return { session, rec, dir };
  }

  it("applies the configured model through the model config option", async () => {
    const dir = mkdtempSync(join(tmpdir(), "fake-acp-"));
    dirs.push(dir);
    const log = join(dir, "models.log");
    await open({ dir, model: "fake-large", env: { FAKE_ACP_MODEL_LOG: log } });
    expect(JSON.parse(readFileSync(log, "utf8").trim())).toEqual({ configId: "model", value: "fake-large" });
  });

  it("applies a provider/model id the way opencode names its model values", async () => {
    const dir = mkdtempSync(join(tmpdir(), "fake-acp-"));
    dirs.push(dir);
    const log = join(dir, "models.log");
    const { session, rec } = await open({
      dir,
      env: { FAKE_ACP_MODEL_LOG: log },
    });
    await session.close();
    const again = new Recorder();
    const driver = makeDriver("resume", join(dir, "state"), { FAKE_ACP_MODEL_LOG: log });
    const chosen = await driver.start({ cwd: dir, model: "fake-cloud/kimi-k3.1-pro", onEvent: again.push });
    sessions.push(chosen);
    expect(
      readFileSync(log, "utf8")
        .trim()
        .split("\n")
        .map((l) => JSON.parse(l)),
    ).toEqual([{ configId: "model", value: "fake-cloud/kimi-k3.1-pro" }]);
    expect(rec.events.some((e) => e.type === "error")).toBe(false);
    expect(again.events.some((e) => e.type === "error")).toBe(false);
  });

  it("says so when the requested model is not offered", async () => {
    const { rec } = await open({ model: "fake-cloud/nope" });
    expect(rec.events.find((e) => e.type === "error")).toEqual({
      type: "error",
      message: "model fake-cloud/nope was not applied: the agent does not offer it",
      fatal: false,
    });
  });

  it("reports each turn's USD cost from cumulative usage updates", async () => {
    const { session, rec } = await open();
    await session.prompt("spend 0.5");
    await rec.waitFor(isTurnEnd);
    await session.prompt("spend 0.25");
    await rec.waitFor(() => rec.events.filter(isTurnEnd).length === 2);
    await session.prompt("reply free");
    await rec.waitFor(() => rec.events.filter(isTurnEnd).length === 3);
    expect(rec.events.filter(isTurnEnd).map((e) => e.costUsd)).toEqual([0.5, 0.25, undefined]);
  });

  it("ignores a model the agent does not offer", async () => {
    const dir = mkdtempSync(join(tmpdir(), "fake-acp-"));
    dirs.push(dir);
    const log = join(dir, "models.log");
    const { session, rec } = await open({ dir, model: "nope", env: { FAKE_ACP_MODEL_LOG: log } });
    await session.prompt("reply ok");
    expect((await rec.waitFor(isTurnEnd)).result).toBe("ok");
    expect(() => readFileSync(log, "utf8")).toThrow();
  });

  it("does not emit the history replayed by session/load", async () => {
    const first = await open({ mode: "load" });
    await first.session.prompt("count");
    await first.rec.waitFor(isTurnEnd);
    const sid = first.rec.events.find((e) => e.type === "session");
    if (sid?.type !== "session") throw new Error("no session event");
    await first.session.close();

    const second = await open({ mode: "load", dir: first.dir, resume: sid.agentSessionId });
    await second.session.prompt("count");
    const end = await second.rec.waitFor(isTurnEnd);
    expect(end.result).toBe("turn 2");
    expect(JSON.stringify(second.rec.events)).not.toContain("REPLAYED");
  });

  it("fails clearly when resuming an unknown conversation", async () => {
    await expect(open({ resume: "fake-missing" })).rejects.toThrow();
  });

  it("maps tool call lifecycle and flushes text at the tool boundary", async () => {
    const { session, rec } = await open();
    await session.prompt("tools");
    const end = await rec.waitFor(isTurnEnd);
    expect(end.result).toBe("before\n\nafter");
    const kinds = rec.events.map((e) => (e.type === "tool" ? `tool:${e.status}` : e.type));
    expect(kinds.filter((k) => k !== "session")).toEqual([
      "text",
      "tool:pending",
      "tool:running",
      "tool:done",
      "text",
      "turn_end",
    ]);
    const titles = rec.events.filter((e) => e.type === "tool").map((e) => (e.type === "tool" ? e.title : ""));
    expect(new Set(titles)).toEqual(new Set(["read file"]));
  });

  it("records a subagent titled `subagent` that is first seen already completed", async () => {
    const { session, rec } = await open();
    await session.prompt("instant-subagent");
    await rec.waitFor(isTurnEnd);
    const subs = rec.events.filter((e) => e.type === "subagent");
    expect(subs).toMatchObject([
      { status: "running", description: "check the docs", agentType: "general" },
      { status: "completed" },
    ]);
  });

  it("derives subagent start and end from the task tool call, and still reports it as a tool", async () => {
    const { session, rec } = await open();
    await session.prompt("subagent 30");
    await rec.waitFor(isTurnEnd);
    const subs = rec.events.filter((e) => e.type === "subagent");
    expect(subs).toMatchObject([
      { status: "running", description: "survey the repo", agentType: "explore" },
      { status: "completed" },
    ]);
    expect(subs[1]?.id).toBe(subs[0]?.id);
    expect(rec.events.some((e) => e.type === "tool" && e.title === "task")).toBe(true);
  });

  it("reports a failed task call and an interrupted one stays open for the manager", async () => {
    const failed = await open();
    await failed.session.prompt("subagent 20 failed");
    await failed.rec.waitFor(isTurnEnd);
    expect(
      failed.rec.events.filter((e) => e.type === "subagent").map((e) => (e as { status: string }).status),
    ).toEqual(["running", "failed"]);

    const cut = await open();
    await cut.session.prompt("subagent 60000");
    await cut.rec.waitFor((e) => e.type === "subagent");
    await cut.session.interrupt();
    expect((await cut.rec.waitFor(isTurnEnd)).stopReason).toBe("cancelled");
    expect(cut.rec.events.filter((e) => e.type === "subagent")).toHaveLength(1);
  });

  it("does not mistake ordinary tools for subagents", async () => {
    const { session, rec } = await open();
    await session.prompt("tools");
    await rec.waitFor(isTurnEnd);
    expect(rec.events.some((e) => e.type === "subagent")).toBe(false);
  });

  it("maps boolean, free text and number form fields and converts answers back", async () => {
    const { session, rec } = await open();
    await session.prompt("askform");
    const { request } = await rec.waitFor(isRequest);
    if (request.kind !== "question") throw new Error("expected question");
    expect(request.questions.map((q) => [q.question, q.options.map((o) => o.label)])).toEqual([
      ["Proceed?", ["yes", "no"]],
      ["Name", []],
      ["Count", []],
    ]);
    await session.respond(request.id, {
      kind: "question",
      answers: { "Proceed?": "yes", Name: "Ada", Count: "3" },
    });
    const end = await rec.waitFor(isTurnEnd);
    expect(JSON.parse((end.result ?? "").replace(/^form: /, ""))).toEqual({
      proceed: true,
      name: "Ada",
      count: 3,
    });
  });

  it("maps every permission option 1:1", async () => {
    const { session, rec } = await open();
    await session.prompt("approve deploy");
    const { request } = await rec.waitFor(isRequest);
    if (request.kind !== "approval") throw new Error("expected approval");
    expect(request.options).toEqual([
      { id: "allow_once", label: "Allow once", kind: "allow_once" },
      { id: "allow_always", label: "Always allow", kind: "allow_always" },
      { id: "reject_once", label: "Reject", kind: "reject_once" },
      { id: "reject_always", label: "Always reject", kind: "reject_always" },
    ]);
    await session.respond(request.id, { kind: "approval", optionId: "reject_always" });
    expect((await rec.waitFor(isTurnEnd)).result).toBe("denied deploy");
  });

  it("cancels a pending permission on interrupt", async () => {
    const { session, rec } = await open();
    await session.prompt("approve deploy");
    await rec.waitFor(isRequest);
    await session.interrupt();
    expect((await rec.waitFor(isTurnEnd)).stopReason).toBe("cancelled");
  });

  it("rejects a second prompt while a turn is running", async () => {
    const { session, rec } = await open();
    await session.prompt("slow 5000");
    await expect(session.prompt("reply hi")).rejects.toThrow(/already running/);
    await session.interrupt();
    await rec.waitFor(isTurnEnd);
  });

  it("reports a missing executable from start()", async () => {
    const driver = new AcpDriver({ command: ["/nonexistent/acp-agent"] });
    await expect(driver.start({ cwd: tmpdir(), onEvent: () => {} })).rejects.toThrow(/cannot start/);
  });
});

describe("AcpDriver with run_as", () => {
  it("starts the agent through the sudo wrapper", async () => {
    const fixtures = fileURLToPath(new URL("../fixtures/", import.meta.url));
    const dir = mkdtempSync(join(tmpdir(), "fake-acp-runas-"));
    const log = join(dir, "sudo.log");
    process.env.FAKE_SUDO_LOG = log;
    try {
      const driver = new AcpDriver({
        command: [process.execPath, agentPath],
        env: { FAKE_ACP_STATE_DIR: dir, FAKE_ACP_RESUME_MODE: "resume" },
        runAs: "alice",
        sudoPath: join(fixtures, "fake-sudo.sh"),
      });
      const rec = new Recorder();
      const session = await driver.start({ cwd: dir, onEvent: rec.push });
      await session.prompt("hello");
      await rec.waitFor(isTurnEnd);
      await session.close();
      const argv = readFileSync(log, "utf8").trim();
      expect(argv).toMatch(
        /^-n -u alice -H -- env FAKE_ACP_STATE_DIR=.* FAKE_ACP_RESUME_MODE=resume bash -c /,
      );
      expect(argv).toContain(` ${dir} ${process.execPath} ${agentPath}`);
    } finally {
      delete process.env.FAKE_SUDO_LOG;
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
