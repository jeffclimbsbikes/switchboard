import { describe } from "vitest";
import { until } from "../harness.js";
import { Agent, configured, run, TURN, test } from "./agent.js";

const AT_ONCE = { max_wait: "1ms" };
const MESSAGE = "echo hello | tee -a kept.txt";

async function recovered(agent: Agent, session: string) {
  const gaveUp = await until(
    "the restart to take up the cut turn or give up",
    async () => {
      if ((await agent.read(session)).activity.join("\n").includes("could not continue")) return "yes";
      const { state } = await agent.info(session);
      return state === "working" || state === "idle" ? "no" : undefined;
    },
    TURN,
  );
  if (gaveUp !== "no") return;
  await until(
    "the message to be acted on or the turn to end",
    async () => agent.file("kept.txt") !== "" || (await agent.info(session)).state === "idle",
    TURN,
  );
  await agent.finished(session);
}

describe.skipIf(!configured)("an acknowledged message", () => {
  test("is not lost by kill -9 right after send on an idle session", async ({ box, expect }) => {
    const agent = await Agent.create(box, "bypassPermissions", AT_ONCE);
    const session = await agent.start("Reply with the single word OK.");
    await agent.finished(session);

    expect(await agent.send(session, run(MESSAGE))).toMatchObject({ state: "working" });
    await agent.kill9();
    await agent.boot();
    await recovered(agent, session);

    const told = agent.conversation().told.filter((text) => !text.startsWith("[Request interrupted"));
    expect(told.at(-1)).toContain(MESSAGE);
    expect(agent.file("kept.txt")).toContain("hello");
  });

  test("is not lost by kill -9 right after send to a parked session", async ({ box, expect }) => {
    const agent = await Agent.create(box, "bypassPermissions", AT_ONCE);
    const session = await agent.start("Reply with the single word OK.");
    await agent.finished(session);
    await agent.server.stop();
    await agent.boot();
    expect(await agent.info(session)).toMatchObject({ state: "parked" });

    expect(await agent.send(session, run(MESSAGE))).toMatchObject({ state: "working" });
    await agent.kill9();
    await agent.boot();
    await recovered(agent, session);

    const told = agent.conversation().told.filter((text) => !text.startsWith("[Request interrupted"));
    expect(told.at(-1)).toContain(MESSAGE);
    expect(agent.file("kept.txt")).toContain("hello");
  });

  test("is not lost by kill -9 right after start", async ({ box, expect }) => {
    const agent = await Agent.create(box, "bypassPermissions", AT_ONCE);
    const session = await agent.start(run(MESSAGE));
    await agent.kill9();
    await agent.boot();
    await recovered(agent, session);

    expect((await agent.read(session)).activity.join("\n")).not.toContain("could not continue");
    expect(agent.file("kept.txt")).toContain("hello");
  });
});
