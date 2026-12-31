import { describe } from "vitest";
import { gate, until } from "../harness.js";
import { Agent, configured, gone, occurrences, RESTARTED, TURN, test } from "./agent.js";

describe.skipIf(!configured)("a killed server", () => {
  test("kill -9 inside a command: the same session carries on by itself", async ({ box, expect }) => {
    const agent = await Agent.create(box, "bypassPermissions");
    const step = gate(agent.ws);
    const session = await agent.startAtGate(step);
    const conversation = agent.conversation().id;
    expect(agent.agentProcesses()).toHaveLength(1);
    const before = await agent.read(session);

    await agent.kill9();
    await agent.boot();

    await until(
      "the resumed agent to use a tool or finish",
      async () =>
        (await agent.read(session, before.cursor)).activity.some((line) => /^(running|done):/.test(line)) ||
        (await agent.info(session)).state === "idle",
      TURN,
    );
    const resumed = agent.agentProcesses();
    expect(resumed).toHaveLength(1);
    expect(resumed[0]?.args).toContain(conversation);
    const after = await agent.read(session, before.cursor);
    expect(after.cursor).toBeGreaterThan(before.cursor);
    expect(after.activity.join("\n")).toContain(RESTARTED);

    step.open();
    await agent.finished(session);
    expect(agent.conversation().id).toBe(conversation);
    expect(occurrences(agent.conversation(), step.command)).toBe(1);
    expect((await agent.tool<{ sessions: unknown[] }>("sessions", {})).sessions).toHaveLength(1);
  });

  test("kill -9 leaves no old agent behind once the server is back", async ({ box, expect }) => {
    const agent = await Agent.create(box, "bypassPermissions");
    const step = gate(agent.ws);
    await agent.startAtGate(step);
    const old = agent.descendants();

    await agent.kill9();
    await agent.boot();

    await gone(old);
    expect(step.passed()).toBe(0);
  });

  test("a second signal during the drain exits 1 at once and the next start carries on", async ({
    box,
    expect,
  }) => {
    const agent = await Agent.create(box, "bypassPermissions");
    const step = gate(agent.ws);
    const session = await agent.startAtGate(step);
    const old = agent.descendants();

    agent.server.proc.signal("SIGTERM");
    await until("the drain to begin", () => agent.server.proc.output.includes("draining"));
    agent.server.proc.signal("SIGINT");
    expect(await agent.server.proc.exited(5_000)).toEqual({ code: 1, signal: null });
    expect(step.passed()).toBe(0);

    await agent.boot();
    await gone(old);
    expect((await agent.read(session)).activity.join("\n")).toContain(RESTARTED);
    step.open();
    await agent.finished(session);
    agent.conversation();
    expect(agent.agentProcesses()).toHaveLength(1);
  });
});
