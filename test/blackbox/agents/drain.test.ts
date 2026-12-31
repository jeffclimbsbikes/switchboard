import { describe } from "vitest";
import { call, gate, until } from "../harness.js";
import { Agent, configured, distinct, occurrences, RESTARTED, run, test } from "./agent.js";

const tools = (activity: string[]) => activity.filter((line) => /^(running|done|failed):/.test(line));

describe.skipIf(!configured)("a graceful restart", () => {
  test("SIGTERM waits for the turn; what arrives meanwhile is delivered after the restart", async ({
    box,
    expect,
  }) => {
    const agent = await Agent.create(box, "bypassPermissions");
    const step = gate(agent.ws);
    const session = await agent.startAtGate(step);

    agent.server.proc.signal("SIGTERM");
    await until("the drain to begin", () => agent.server.proc.output.includes("draining"));
    const sent = await agent.send(session, run("echo later | tee -a later.txt"));
    expect(sent).toMatchObject({ delivery: "queued", position: 1 });
    const refused = await call(await agent.server.client(), "start", { prompt: "Reply OK." });
    expect(refused.isError).toBe(true);
    await new Promise((r) => setTimeout(r, 2_000));
    expect(agent.server.proc.result).toBeUndefined();
    expect(step.passed()).toBe(0);
    expect(agent.file("later.txt")).toBe("");

    step.open();
    expect(await agent.server.proc.exited(150_000)).toEqual({ code: 0, signal: null });
    expect(step.passed()).toBe(1);
    expect(step.reached()).toBe(1);
    expect(agent.file("later.txt")).toBe("");

    await agent.boot();
    await agent.ran("later.txt", ["later"]);
    await agent.finished(session);
    expect(distinct(agent.file("later.txt"))).toEqual(["later"]);
    expect((await agent.read(session)).activity.join("\n")).not.toContain(RESTARTED);
    expect(occurrences(agent.conversation(), "echo later | tee -a later.txt")).toBe(1);
    expect(agent.conversation().told.join("\n")).not.toContain("Switchboard restarted");
  });

  test("wait cursors have no gap and no duplicate across restarts", async ({ box, expect }) => {
    const agent = await Agent.create(box, "bypassPermissions");
    const session = await agent.start(run("echo apple | tee -a turns.txt"));
    await agent.ran("turns.txt", ["apple"]);
    await agent.finished(session);
    const first = await agent.read(session);

    await agent.server.stop();
    await agent.boot();
    expect(await agent.read(session)).toMatchObject({ cursor: first.cursor, activity: first.activity });
    expect(await agent.read(session, first.cursor)).toMatchObject({ cursor: first.cursor, activity: [] });

    await agent.send(session, run("echo river | tee -a turns.txt"));
    await agent.ran("turns.txt", ["river"]);
    await agent.finished(session);
    const second = await agent.read(session, first.cursor);
    expect(second.cursor).toBeGreaterThan(first.cursor);
    expect(second.activity.join("\n")).toContain("echo river");
    expect(second.activity.join("\n")).not.toContain("echo apple");

    await agent.kill9();
    await agent.boot();
    const all = await agent.read(session);
    expect(all.cursor).toBe(second.cursor);
    const kept = tools(all.activity);
    expect(kept.length).toBeGreaterThan(0);
    expect(kept).toEqual(tools([...first.activity, ...second.activity]).slice(-kept.length));
    expect(await agent.read(session, second.cursor)).toMatchObject({ cursor: second.cursor, activity: [] });
  });
});
