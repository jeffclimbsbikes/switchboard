import { describe } from "vitest";
import { gate } from "../harness.js";
import { Agent, configured, processes, test } from "./agent.js";

describe.skipIf(!configured)("a second server on the same state", () => {
  test("refuses to start and leaves the running session alone", async ({ box, expect }) => {
    const agent = await Agent.create(box, "bypassPermissions");
    const step = gate(agent.ws);
    const session = await agent.startAtGate(step);
    const before = await agent.read(session);

    const second = box.spawn(["serve", "--config", agent.server.config]);
    const exit = await second.exited();
    expect(exit.code).toBe(1);

    expect(await agent.info(session)).toMatchObject({ state: "working" });
    expect((await agent.read(session, before.cursor)).activity).toEqual([]);
    const conversation = agent.conversation().id;
    expect(processes().filter((p) => p.args.includes(conversation))).toEqual([]);
    expect(second.stderr).toContain("already running");
    step.open();
    await agent.finished(session);
    expect(step.passed()).toBe(1);
    agent.conversation();
  });
});
