import { mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { AcpDriver } from "../../src/drivers/acp.js";
import { ClaudeDriver } from "../../src/drivers/claude.js";
import type { Driver, DriverEvent } from "../../src/drivers/driver.js";
import { Recorder } from "../contract/driver-contract.js";
import { FAKE_SSH, fakeRemote } from "../fixtures/fake-remote.js";

const fixtures = resolve(import.meta.dirname, "../fixtures");
const fakeClaude = join(fixtures, "fake-claude.mjs");
const fakeAcp = join(fixtures, "fake-acp-agent.mjs");
const fakeSudo = join(fixtures, "fake-sudo.sh");

const remote = fakeRemote();
beforeAll(() => remote.install("claude", fakeClaude));
afterAll(() => remote.cleanup());

const dirs: string[] = [];
afterEach(() => {
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
});
const tmp = () => {
  const d = mkdtempSync(join(tmpdir(), "session-env-"));
  dirs.push(d);
  return d;
};

const isTurnEnd = (e: DriverEvent): e is Extract<DriverEvent, { type: "turn_end" }> => e.type === "turn_end";
const isSession = (e: DriverEvent): e is Extract<DriverEvent, { type: "session" }> => e.type === "session";

const env = { SWITCHBOARD_SESSION: "otter" };

type Make = (log: string, dir: string) => Driver;
const launches: [string, Make][] = [
  [
    "claude local",
    (log, dir) =>
      new ClaudeDriver({ executable: fakeClaude, env: { FAKE_CLAUDE_STATE: dir, FAKE_ENV_LOG: log } }),
  ],
  [
    "claude run_as",
    (log, dir) =>
      new ClaudeDriver({
        executable: fakeClaude,
        runAs: "alice",
        sudoPath: fakeSudo,
        env: { FAKE_CLAUDE_STATE: dir, FAKE_ENV_LOG: log },
      }),
  ],
  [
    "claude ssh",
    (log, dir) =>
      new ClaudeDriver({
        host: "build-box",
        sshPath: FAKE_SSH,
        executable: "~/bin/claude",
        env: { FAKE_CLAUDE_STATE: dir, FAKE_ENV_LOG: log },
      }),
  ],
  [
    "acp local",
    (log, dir) =>
      new AcpDriver({
        command: [process.execPath, fakeAcp],
        env: { FAKE_ACP_STATE_DIR: dir, FAKE_ACP_RESUME_MODE: "resume", FAKE_ENV_LOG: log },
      }),
  ],
  [
    "acp run_as",
    (log, dir) =>
      new AcpDriver({
        command: [process.execPath, fakeAcp],
        runAs: "alice",
        sudoPath: fakeSudo,
        env: { FAKE_ACP_STATE_DIR: dir, FAKE_ACP_RESUME_MODE: "resume", FAKE_ENV_LOG: log },
      }),
  ],
  [
    "acp ssh",
    (log, dir) =>
      new AcpDriver({
        command: [process.execPath, fakeAcp],
        host: "build-box",
        sshPath: FAKE_SSH,
        env: { FAKE_ACP_STATE_DIR: dir, FAKE_ACP_RESUME_MODE: "resume", FAKE_ENV_LOG: log },
      }),
  ],
];

describe.each(launches)("session env reaches the agent: %s", (_name, make) => {
  it("sets SWITCHBOARD_SESSION on start and on resume", async () => {
    const dir = tmp();
    const cwd = join(dir, "cwd");
    mkdirSync(cwd);
    const log = join(dir, "env.log");
    const driver = make(log, join(dir, "state"));

    const rec = new Recorder();
    const first = await driver.start({ cwd, env, onEvent: rec.push });
    await first.prompt("reply hi");
    await rec.waitFor(isTurnEnd);
    const { agentSessionId } = await rec.waitFor(isSession);
    await first.close();

    const rec2 = new Recorder();
    const second = await driver.start({
      cwd,
      env: { ...env, SWITCHBOARD_SESSION: "otter" },
      resume: agentSessionId,
      onEvent: rec2.push,
    });
    await second.prompt("reply again");
    await rec2.waitFor(isTurnEnd);
    await second.close();

    const seen = readFileSync(log, "utf8")
      .trim()
      .split("\n")
      .map((l) => JSON.parse(l));
    expect(seen.length).toBeGreaterThanOrEqual(2);
    for (const entry of seen) expect(entry).toEqual(env);
  });

  it("sets nothing when the caller passes no env", async () => {
    const dir = tmp();
    const cwd = join(dir, "cwd");
    mkdirSync(cwd);
    const log = join(dir, "env.log");
    const rec = new Recorder();
    const session = await make(log, join(dir, "state")).start({ cwd, onEvent: rec.push });
    await session.prompt("reply hi");
    await rec.waitFor(isTurnEnd);
    await session.close();
    for (const line of readFileSync(log, "utf8").trim().split("\n")) expect(JSON.parse(line)).toEqual({});
  });
});
