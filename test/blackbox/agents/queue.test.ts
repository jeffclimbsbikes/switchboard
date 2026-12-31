import { describe } from "vitest";
import { gate, until } from "../harness.js";
import { Agent, configured, distinct, gone, occurrences, run, test } from "./agent.js";

const append = (word: string) => `Also run this command with the Bash tool: echo ${word} | tee -a log.txt`;

describe.skipIf(!configured)("queued messages", () => {
  test("survive kill -9 and are each delivered once, in order", async ({ box, expect }) => {
    const agent = await Agent.create(box, "bypassPermissions");
    const step = gate(agent.ws);
    const session = await agent.startAtGate(step);
    for (const [i, word] of ["apple", "river", "stone"].entries()) {
      expect(await agent.send(session, append(word))).toMatchObject({ delivery: "queued", position: i + 1 });
    }

    await agent.kill9();
    step.open();
    await agent.boot();
    await agent.ran("log.txt", ["apple", "river", "stone"]);
    await agent.finished(session);

    expect(distinct(agent.file("log.txt"))).toEqual(["apple", "river", "stone"]);
    const conversation = agent.conversation();
    const order = ["apple", "river", "stone"].map((word) => {
      expect(occurrences(conversation, `echo ${word} | tee -a log.txt`)).toBe(1);
      return conversation.told.join("\n").indexOf(`echo ${word} | tee -a log.txt`);
    });
    expect(order).toEqual([...order].sort((a, b) => a - b));
    expect((await agent.info(session)).queued).toBeUndefined();
  });

  test("send with now interrupts the turn and delivers the queue plus the message", async ({
    box,
    expect,
  }) => {
    const agent = await Agent.create(box, "bypassPermissions");
    const step = gate(agent.ws);
    const session = await agent.startAtGate(step);
    expect(await agent.send(session, append("queued"))).toMatchObject({ delivery: "queued" });

    const interrupted = agent.shells(step);
    expect(interrupted).toHaveLength(1);
    const urgent = `I stopped the sh command on purpose, do not run it again. ${append("urgent")}\nRun both echo commands, the earlier one first.`;
    expect(await agent.send(session, urgent, true)).not.toHaveProperty("delivery");
    await gone(interrupted);
    expect(step.passed()).toBe(0);
    step.open();
    await agent.ran("log.txt", ["queued", "urgent"]);
    await agent.finished(session);

    expect(distinct(agent.file("log.txt"))).toEqual(["queued", "urgent"]);
    const conversation = agent.conversation();
    expect(occurrences(conversation, "echo queued | tee -a log.txt")).toBe(1);
    expect(occurrences(conversation, "echo urgent | tee -a log.txt")).toBe(1);
    expect(occurrences(conversation, "2 messages arrived while you were busy, in order:")).toBe(1);
  });

  test("stop: interrupt keeps the queue, clear_queue drops it, close ends the session", async ({
    box,
    expect,
  }) => {
    const agent = await Agent.create(box, "bypassPermissions");
    const step = gate(agent.ws);
    const session = await agent.startAtGate(step);
    await agent.send(session, append("dropped"));

    const interrupted = agent.shells(step);
    expect(interrupted).toHaveLength(1);
    await agent.tool("stop", { session, mode: "interrupt" });
    await agent.state(session, "idle");
    await gone(interrupted);
    await new Promise((r) => setTimeout(r, 2_000));
    expect(await agent.info(session)).toMatchObject({ state: "idle", queued: 1 });
    expect(step.passed()).toBe(0);
    expect(agent.file("log.txt")).toBe("");
    step.open();

    await agent.tool("stop", { session, mode: "clear_queue" });
    expect((await agent.info(session)).queued).toBeUndefined();
    await agent.send(session, `I stopped the sh command on purpose, do not run it again. ${append("kept")}`);
    await agent.ran("log.txt", ["kept"]);
    await agent.finished(session);
    expect(distinct(agent.file("log.txt"))).toEqual(["kept"]);
    expect(occurrences(agent.conversation(), "echo dropped | tee -a log.txt")).toBe(0);

    const again = gate(agent.ws);
    const prompt = run(again.command, "It waits for a while, let it finish.");
    await agent.send(session, prompt);
    await agent.reach(session, again, prompt);
    await agent.send(session, append("never"));
    const running = agent.descendants();
    await agent.tool("stop", { session, mode: "close" });
    await until("the agent process to end", () => agent.agentProcesses().length === 0);
    await gone(running);
    expect(await agent.info(session)).toMatchObject({ state: "closed" });
    expect((await agent.info(session)).queued).toBeUndefined();

    await agent.server.stop();
    await agent.boot();
    expect(await agent.info(session)).toMatchObject({ state: "closed" });
    await expect(agent.send(session, append("never"))).rejects.toThrow("closed");
    await new Promise((r) => setTimeout(r, 2_000));
    expect(agent.agentProcesses()).toHaveLength(0);
    expect(again.passed()).toBe(0);
    expect(distinct(agent.file("log.txt"))).toEqual(["kept"]);
  });
});
