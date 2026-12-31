import { describe, expect } from "vitest";
import { call, until } from "../harness.js";
import { Agent, configured, RESTARTED, run, test, type View } from "./agent.js";

async function approval(agent: Agent, session: string, prompt: string, command: string): Promise<View> {
  for (let attempt = 1; ; attempt++) {
    const view = await agent.askedOrEnded(session);
    if (view.state === "waiting") {
      expect(view.pending).toMatchObject({ kind: "approval", tool: "Bash" });
      const [program, file] = command.split(" ") as [string, string];
      expect(view.pending?.input?.command).toMatch(new RegExp(`^${program} .*${file.replace(".", "\\.")}`));
      return view;
    }
    if (attempt === 3) throw new Error(`the model never ran ${command}`);
    console.log(`model ended its turn without running ${command}; asking again (${attempt})`);
    await agent.send(session, prompt);
  }
}

describe.skipIf(!configured)("approvals", () => {
  test("allow runs the command, deny does not, and kill -9 while waiting cancels the request", async ({
    box,
    expect: check,
  }) => {
    const agent = await Agent.create(box, "default");
    const allow = run("touch allowed.txt");
    const session = await agent.start(allow);
    const first = await approval(agent, session, allow, "touch allowed.txt");
    check(agent.file("allowed.txt")).toBe("");
    check(
      await call(await agent.server.client(), "respond", {
        session,
        request: "not-the-request",
        answer: "allow",
      }),
    ).toMatchObject({ isError: true });
    check(await agent.info(session)).toMatchObject({ state: "waiting" });
    await agent.tool("respond", { session, request: first.pending?.id, answer: "allow" });
    await until("the approved command to run", () => agent.exists("allowed.txt"), 30_000);
    await agent.finished(session);

    const deny = run("touch denied.txt", "If it is rejected, do not try again.");
    await agent.send(session, deny);
    let denied = await approval(agent, session, deny, "touch denied.txt");
    for (let asked = 1; denied.state === "waiting"; asked++) {
      if (asked === 4) {
        console.log("the model keeps asking for the denied command; interrupting it");
        await agent.tool("stop", { session, mode: "interrupt" });
        await agent.state(session, "idle");
        break;
      }
      await agent.tool("respond", { session, request: denied.pending?.id, answer: "deny" });
      denied = await agent.askedOrEnded(session);
    }
    check(agent.exists("denied.txt")).toBe(false);

    const wait = run("touch waited.txt");
    await agent.send(session, wait);
    const before = await approval(agent, session, wait, "touch waited.txt");
    await agent.kill9();
    await agent.boot();
    await until("the old request to be cancelled", async () => {
      const view = await agent.info(session);
      return view.pending?.id !== before.pending?.id;
    });
    check((await agent.read(session)).activity.join("\n")).toContain(RESTARTED);
    await check(
      agent.tool("respond", { session, request: before.pending?.id, answer: "allow" }),
    ).rejects.toThrow("pending request");
    check(agent.exists("waited.txt")).toBe(false);

    const next = await agent.askedOrEnded(session);
    if (next.state === "waiting") {
      check(agent.exists("waited.txt")).toBe(false);
      await agent.tool("respond", { session, request: next.pending?.id, answer: "allow" });
      await until("the approved command to run", () => agent.exists("waited.txt"), 30_000);
      await agent.finished(session);
      check(agent.exists("waited.txt")).toBe(true);
    } else {
      console.log("the resumed model ended its turn without asking again");
    }
    agent.conversation();
  });
});
