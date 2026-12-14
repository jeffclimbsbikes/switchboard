import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, realpathSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { AcpDriver } from "../../src/drivers/acp.js";
import { ClaudeDriver } from "../../src/drivers/claude.js";
import type { DriverEvent } from "../../src/drivers/driver.js";
import {
  hostHasCommand,
  hostHasDirectory,
  hostReachable,
  resolveRemotePath,
  shellQuote,
  sshEnv,
  sshExecInvocation,
  sshInvocation,
} from "../../src/drivers/ssh.js";
import { type ContractHarness, Recorder, runDriverContract } from "../contract/driver-contract.js";
import { FAKE_SSH, fakeRemote } from "../fixtures/fake-remote.js";

const fakeClaude = resolve(import.meta.dirname, "../fixtures/fake-claude.mjs");
const fakeAcp = fileURLToPath(new URL("../fixtures/fake-acp-agent.mjs", import.meta.url));
const ssh = { host: "build-box", sshPath: FAKE_SSH };

const remote = fakeRemote();
afterAll(() => remote.cleanup());
beforeAll(() => remote.install("claude", fakeClaude));

const isTurnEnd = (e: DriverEvent): e is Extract<DriverEvent, { type: "turn_end" }> => e.type === "turn_end";

describe("ssh command construction", () => {
  it("builds one quoted command string after the host and --", () => {
    const inv = sshExecInvocation(
      { host: "me@build-box" },
      { cwd: "~/src", command: "claude", args: ["--flag", "a b"], env: { CLAUDE_X: "it's" } },
    );
    expect(inv.command).toBe("ssh");
    expect(inv.args.slice(0, 8)).toEqual([
      "-T",
      "-o",
      "BatchMode=yes",
      "-o",
      "ServerAliveInterval=30",
      "-o",
      "ServerAliveCountMax=3",
      "me@build-box",
    ]);
    expect(inv.args[8]).toBe("--");
    expect(inv.args).toHaveLength(10);
    expect(inv.args[9]).toMatch(
      /^env CLAUDE_X='it'\\''s' 'bash' '-lc' '.*' '~\/src' 'claude' '--flag' 'a b'$/s,
    );
  });

  it("quotes spaces, quotes, dollars and newlines so the remote shell sees the same words", () => {
    const words = ["a b", `it's "q"`, "$HOME `id` $(id)", "line1\nline2", "", "*", "-x"];
    expect(shellQuote("it's")).toBe(`'it'\\''s'`);
    const inv = sshInvocation({ host: "h", sshPath: FAKE_SSH }, ["printf", "%s\\n", ...words]);
    const out = spawnSync(inv.command, inv.args, { encoding: "utf8", env: { ...process.env } });
    expect(out.stdout).toBe(`${words.join("\n")}\n`);
  });

  it("sets the remote cwd, expanding ~ against the remote home", () => {
    mkdirSync(join(remote.home, "work dir"), { recursive: true });
    const pwd = (cwd: string) => {
      const inv = sshExecInvocation(ssh, { cwd, command: "pwd", args: ["-P"] });
      return spawnSync(inv.command, inv.args, { encoding: "utf8" }).stdout.trim();
    };
    expect(pwd("~/work dir")).toBe(realpathSync(join(remote.home, "work dir")));
    expect(pwd("~")).toBe(realpathSync(remote.home));
    expect(pwd(tmpdir())).toBe(realpathSync(tmpdir()));
    const missing = sshExecInvocation(ssh, { cwd: "~/nope", command: "true", args: [] });
    const run = spawnSync(missing.command, missing.args, { encoding: "utf8" });
    expect(run.status).toBe(1);
    expect(run.stderr).toContain("cannot cd to");
  });

  it("expands a leading ~/ in the command against the remote home", () => {
    const inv = sshExecInvocation(ssh, { cwd: "~", command: "~/bin/claude", args: ["--version"] });
    const out = spawnSync(inv.command, inv.args, { encoding: "utf8", env: { ...process.env } });
    expect(out.status).toBe(0);
  });

  it("forwards CLAUDE_*, ANTHROPIC_*, SWITCHBOARD_* and explicit env, never the local PATH", () => {
    const env = sshEnv(
      {
        PATH: "/local/bin",
        HOME: "/Users/x",
        CLAUDE_A: "1",
        ANTHROPIC_B: "2",
        SWITCHBOARD_C: "3",
        OTHER: "4",
      },
      { MINE: "5" },
    );
    expect(env).toEqual({ CLAUDE_A: "1", ANTHROPIC_B: "2", SWITCHBOARD_C: "3", MINE: "5" });
    expect(sshEnv({ PATH: "/local/bin" }, { PATH: "/explicit" })).toEqual({ PATH: "/explicit" });
    const inv = sshExecInvocation(ssh, { cwd: "/", command: "env", args: [], env });
    expect(inv.args.at(-1)).not.toContain("/local/bin");
    expect(inv.args.at(-1)).not.toMatch(/\bPATH=/);
  });

  it("drops env names that are not shell identifiers", () => {
    const inv = sshInvocation(ssh, ["true"], { "BAD NAME": "x", "A;B": "y", GOOD: "z" });
    expect(inv.args.at(-1)).toBe("env GOOD='z' 'true'");
  });
});

describe("remote paths", () => {
  it("resolves a leading ~ against the remote home and leaves absolute paths alone", async () => {
    expect(await resolveRemotePath(ssh, "~")).toBe(remote.home);
    expect(await resolveRemotePath(ssh, "~/src/app")).toBe(`${remote.home}/src/app`);
    expect(await resolveRemotePath(ssh, "/srv/app")).toBe("/srv/app");
  });

  it("fails clearly when the host is unreachable", async () => {
    await expect(resolveRemotePath({ ...ssh, host: "down-host" }, "~/x")).rejects.toThrow(/down-host/);
  });
});

describe("probing a host", () => {
  it("tells a missing command from an unreachable host", () => {
    mkdirSync(join(remote.home, "repo"), { recursive: true });
    expect(hostReachable(ssh)).toBe(true);
    expect(hostHasCommand(ssh, "bash")).toBe("yes");
    expect(hostHasCommand(ssh, "~/bin/claude")).toBe("yes");
    expect(hostHasCommand(ssh, "no-such-command-xyz")).toBe("no");
    expect(hostHasCommand(ssh, "/no/such/file")).toBe("no");
    expect(hostHasDirectory(ssh, "~/repo")).toBe("yes");
    expect(hostHasDirectory(ssh, "~/nope")).toBe("no");
    const down = { host: "down-host", sshPath: FAKE_SSH };
    expect(hostReachable(down)).toBe(false);
    expect(hostHasCommand(down, "bash")).toBe("unreachable");
    expect(hostHasDirectory(down, "/")).toBe("unreachable");
    expect(hostHasCommand({ host: "h", sshPath: "/nonexistent/ssh" }, "bash")).toBe("unreachable");
  });
});

let state: string;
beforeAll(() => {
  state = mkdtempSync(join(tmpdir(), "fake-claude-ssh-"));
});
afterAll(() => rmSync(state, { recursive: true, force: true }));

runDriverContract("claude over ssh", async (): Promise<ContractHarness> => {
  const cwd = mkdtempSync(join(tmpdir(), "fake-claude-ssh-cwd-"));
  return {
    driver: new ClaudeDriver({
      executable: "~/bin/claude",
      host: "build-box",
      sshPath: FAKE_SSH,
      env: { FAKE_CLAUDE_STATE: state },
    }),
    cwd,
    cleanup: async () => rmSync(cwd, { recursive: true, force: true }),
  };
});

const acpState = mkdtempSync(join(tmpdir(), "fake-acp-ssh-"));
afterAll(() => rmSync(acpState, { recursive: true, force: true }));
runDriverContract("acp over ssh", async (): Promise<ContractHarness> => {
  const cwd = mkdtempSync(join(tmpdir(), "fake-acp-ssh-cwd-"));
  return {
    driver: new AcpDriver({
      command: [process.execPath, fakeAcp],
      env: { FAKE_ACP_STATE_DIR: acpState, FAKE_ACP_RESUME_MODE: "resume" },
      host: "build-box",
      sshPath: FAKE_SSH,
    }),
    cwd,
    cleanup: async () => rmSync(cwd, { recursive: true, force: true }),
  };
});

describe("agents over ssh", () => {
  const dirs: string[] = [];
  afterEach(() => {
    for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
  });
  const tmp = () => {
    const d = mkdtempSync(join(tmpdir(), "ssh-agent-"));
    dirs.push(d);
    return d;
  };

  it("runs Claude Code through ssh in the remote workspace without needing its executable locally", async () => {
    const cwd = tmp();
    const before = remote.calls().length;
    const driver = new ClaudeDriver({
      host: "build-box",
      sshPath: FAKE_SSH,
      executable: "~/bin/claude",
      env: { FAKE_CLAUDE_STATE: state },
    });
    const rec = new Recorder();
    const session = await driver.start({ cwd, onEvent: rec.push });
    await session.prompt("reply hi");
    expect((await rec.waitFor(isTurnEnd)).result).toBe("hi");
    await session.close();

    const call = remote.calls()[before];
    expect(call?.host).toBe("build-box");
    expect(call?.opts).toEqual(["BatchMode=yes", "ServerAliveInterval=30", "ServerAliveCountMax=3"]);
    expect(call?.cmd).toMatch(/^env /);
    expect(call?.cmd).toContain(`FAKE_CLAUDE_STATE='${state}'`);
    expect(call?.cmd).toContain(`'${cwd}' '~/bin/claude' '--output-format'`);
    expect(call?.cmd).not.toMatch(/\bPATH=/);
  });

  it("defaults the remote command to claude", async () => {
    const cwd = tmp();
    const before = remote.calls().length;
    const driver = new ClaudeDriver({
      host: "build-box",
      sshPath: FAKE_SSH,
      env: { FAKE_CLAUDE_STATE: state },
    });
    const rec = new Recorder();
    const session = await driver.start({ cwd, onEvent: rec.push });
    await session.close();
    expect(remote.calls()[before]?.cmd).toContain(`'${cwd}' 'claude' '--output-format'`);
  });

  it("runs an ACP agent's command on the host, with its env", async () => {
    const cwd = tmp();
    const before = remote.calls().length;
    const driver = new AcpDriver({
      command: [process.execPath, fakeAcp],
      env: { FAKE_ACP_STATE_DIR: acpState, FAKE_ACP_RESUME_MODE: "resume" },
      host: "build-box",
      sshPath: FAKE_SSH,
    });
    const rec = new Recorder();
    const session = await driver.start({ cwd, onEvent: rec.push });
    await session.prompt("reply hello");
    await rec.waitFor(isTurnEnd);
    await session.close();
    const call = remote.calls()[before];
    expect(call?.host).toBe("build-box");
    expect(call?.cmd).toContain(`FAKE_ACP_STATE_DIR='${acpState}'`);
    expect(call?.cmd).toContain(`'${cwd}' '${process.execPath}' '${fakeAcp}'`);
  });

  it("starts an ACP agent in a ~ workspace (ACP needs an absolute cwd)", async () => {
    const driver = new AcpDriver({
      command: [process.execPath, fakeAcp],
      env: { FAKE_ACP_STATE_DIR: acpState, FAKE_ACP_RESUME_MODE: "resume" },
      host: "build-box",
      sshPath: FAKE_SSH,
    });
    const rec = new Recorder();
    const session = await driver.start({ cwd: "~", onEvent: rec.push });
    await session.prompt("reply hello");
    await rec.waitFor(isTurnEnd);
    await session.close();
  });

  it("ends the ssh client when the session closes", async () => {
    const pidFile = join(tmp(), "ssh.pid");
    const driver = new AcpDriver({
      command: [
        "sh",
        "-c",
        `echo $$ > '${pidFile}'; exec ${JSON.stringify(process.execPath)} ${JSON.stringify(fakeAcp)}`,
      ],
      env: { FAKE_ACP_STATE_DIR: acpState, FAKE_ACP_RESUME_MODE: "resume" },
      host: "build-box",
      sshPath: FAKE_SSH,
    });
    const rec = new Recorder();
    const session = await driver.start({ cwd: tmp(), onEvent: rec.push });
    const { readFileSync } = await import("node:fs");
    const pid = Number(readFileSync(pidFile, "utf8"));
    expect(() => process.kill(pid, 0)).not.toThrow();
    await session.close();
    const deadline = Date.now() + 5_000;
    let alive = true;
    while (alive && Date.now() < deadline) {
      try {
        process.kill(pid, 0);
        await new Promise((r) => setTimeout(r, 50));
      } catch {
        alive = false;
      }
    }
    expect(alive).toBe(false);
  });

  it("reports an unreachable host as a failed start", async () => {
    const driver = new AcpDriver({
      command: [process.execPath, fakeAcp],
      host: "down-host",
      sshPath: FAKE_SSH,
    });
    await expect(driver.start({ cwd: tmp(), onEvent: () => {} })).rejects.toThrow();
  });
});
