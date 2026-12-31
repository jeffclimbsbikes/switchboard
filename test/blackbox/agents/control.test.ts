import { join } from "node:path";
import { describe } from "vitest";
import { events, listening } from "../socket.js";
import { Agent, configured, run, test } from "./agent.js";

describe.skipIf(!configured)("control socket", () => {
  test("the event stream follows a turn from working to waiting with a question", async ({ box, expect }) => {
    const agent = await Agent.create(box, "default");
    const socket = join(box.state, "control.sock");
    await listening(socket);
    const stream = events(socket);
    const prompt = run("touch asked.txt");
    const session = await agent.start(prompt);
    const working = await stream.next("working", (s) => s.counts.working === 1);
    expect(working.sessions[0]).toMatchObject({ name: session, state: expect.stringMatching(/ing$/) });

    for (let attempt = 1; (await agent.askedOrEnded(session)).state !== "waiting"; attempt++) {
      if (attempt === 3) throw new Error("the model never ran the command");
      await agent.send(session, prompt);
    }
    const asked = await stream.next("waiting", (s) => s.counts.needsYou === 1);
    expect(asked.sessions[0]).toMatchObject({
      name: session,
      state: "waiting",
      question: (await agent.info(session)).pending?.summary,
    });
    expect(asked.sessions[0]?.question).toBeTruthy();
    stream.close();
  });
});
