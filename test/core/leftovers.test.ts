import { type ChildProcess, spawn } from "node:child_process";
import { afterEach, describe, expect, it } from "vitest";
import { endLeftovers } from "../../src/core/leftovers.js";

const children: ChildProcess[] = [];
const grandchildren: number[] = [];

const alive = (pid: number) => {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
};

/** An agent that ignores SIGTERM and runs a command, whose own server has already gone. */
async function orphan(): Promise<{ agent: number; command: number }> {
  const server = spawn("sh", [
    "-c",
    `sh -c 'trap "" TERM; sleep 60 >/dev/null 2>&1 & echo $$ $!; exec >/dev/null 2>&1; while :; do sleep 1; done' &`,
  ]);
  const line = await new Promise<string>((resolve) => server.stdout.once("data", (d) => resolve(String(d))));
  const [agent, command] = line.trim().split(" ").map(Number) as [number, number];
  grandchildren.push(agent, command);
  return { agent, command };
}

function child(): number {
  const c = spawn("sleep", ["60"]);
  children.push(c);
  return c.pid as number;
}

const launched = (pid: number, server: number, at = Date.now()) => ({
  session: "otter",
  pid,
  server,
  startedAt: new Date(at).toISOString(),
});

afterEach(() => {
  for (const c of children.splice(0)) c.kill("SIGKILL");
  for (const pid of grandchildren.splice(0)) if (alive(pid)) process.kill(pid, "SIGKILL");
});

describe("agents left behind by a server that died", () => {
  it("ends the agent and what it was running, even when it ignores SIGTERM", async () => {
    const { agent, command } = await orphan();
    expect(await endLeftovers([launched(agent, 999_999)])).toEqual([]);
    expect(alive(agent)).toBe(false);
    expect(alive(command)).toBe(false);
  });

  it("leaves an agent whose server is still running", async () => {
    const pid = child();
    expect(await endLeftovers([launched(pid, process.pid)])).toEqual([]);
    expect(alive(pid)).toBe(true);
  });

  it("leaves a grandchild of a running server, as claude is behind its driver", async () => {
    const driver = spawn("sh", ["-c", "sleep 60 & echo $!; wait"]);
    children.push(driver);
    const pid = Number(await new Promise((resolve) => driver.stdout.once("data", resolve)));
    grandchildren.push(pid);
    expect(await endLeftovers([launched(pid, process.pid)])).toEqual([]);
    expect(alive(pid)).toBe(true);
  });

  it("leaves another process that got the same pid later", async () => {
    const pid = child();
    expect(await endLeftovers([launched(pid, 999_999, Date.now() - 60_000)])).toEqual([]);
    expect(alive(pid)).toBe(true);
  });

  it("spares a server that was started from inside such an agent", async () => {
    const leftovers = new URL("../../src/core/leftovers.ts", import.meta.url).href;
    const inside = `
      const { endLeftovers } = await import(${JSON.stringify(leftovers)});
      const startedAt = new Date().toISOString();
      await endLeftovers([{ session: "otter", pid: process.ppid, server: 999999, startedAt }]);
      console.log("still here");`;
    const agent = spawn("sh", [
      "-c",
      `trap "" TERM; "$0" --experimental-strip-types --input-type=module -e "$1"; :`,
      process.execPath,
      inside,
    ]);
    children.push(agent);
    const said = await new Promise<string>((resolve) => {
      let out = "";
      agent.stdout.on("data", (d) => {
        out += d;
      });
      agent.stdout.on("close", () => resolve(out));
    });
    expect(said.trim()).toBe("still here");
  });
});
