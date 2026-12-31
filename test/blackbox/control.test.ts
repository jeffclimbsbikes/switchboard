import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import { describe, expect } from "vitest";
import { type Box, call, freePort, type Server, test, until } from "./harness.js";
import { frontSettings, pair, startMachine } from "./pairing.js";
import { ask, events, listening, socketOf, status } from "./socket.js";

const fixture = (name: string) =>
  JSON.parse(readFileSync(resolve(import.meta.dirname, "../fixtures/control", name), "utf8"));

/** Every field of `actual` is one the fixture has, of the same type; `null` stands for any of them. */
function shaped(actual: unknown, example: unknown, at = "body"): void {
  if (actual === null || example === null) return;
  expect(Array.isArray(actual), at).toBe(Array.isArray(example));
  expect(typeof actual, at).toBe(typeof example);
  if (Array.isArray(actual)) {
    const items = example as unknown[];
    if (items.length === 0) return;
    const merged = typeof items[0] === "object" ? Object.assign({}, ...(items as object[])) : items[0];
    for (const [i, item] of actual.entries()) shaped(item, merged, `${at}[${i}]`);
  } else if (typeof actual === "object") {
    for (const [key, value] of Object.entries(actual as object)) {
      const sample = (example as Record<string, unknown>)[key];
      expect(sample, `${at}.${key} is in the fixture`).not.toBeUndefined();
      shaped(value, sample, `${at}.${key}`);
    }
  }
}

function script(box: Box, name: string, body: string): string {
  const path = join(box.dir(dirname(name)), name.split("/").at(-1) as string);
  writeFileSync(path, `#!/bin/sh\n${body}\n`);
  chmodSync(path, 0o755);
  return path;
}

const claude = (box: Box, name: string, loggedIn: boolean) =>
  script(box, `bin/${name}`, `echo '{"loggedIn": ${loggedIn}}'`);

/** An ACP agent that never says hello, so its session stays `starting` until `release()`. */
function silentAgent(box: Box) {
  const open = join(box.root, "release");
  const command = script(box, "bin/silent", `while [ ! -f '${open}' ]; do sleep 0.1; done`);
  return {
    agents: { silent: { driver: "acp", command: [command] } },
    release: () => writeFileSync(open, ""),
  };
}

async function occupy(server: Server, prompt: string) {
  const client = await server.client();
  void call(client, "start", { prompt }).catch(() => {});
}

describe.concurrent("control socket", () => {
  test("only its owner can reach it, and it goes away with the engine", async ({ box }) => {
    const server = await box.server();
    await listening(socketOf(box));
    expect(statSync(socketOf(box)).mode & 0o777).toBe(0o600);
    await server.stop();
    expect(existsSync(socketOf(box))).toBe(false);
  });

  test("status has the fixture's shape and counts nothing on a fresh engine", async ({ box }) => {
    const server = await box.server();
    await listening(socketOf(box));
    const res = await ask(socketOf(box), "/v1/status");
    expect(res.status).toBe(200);
    shaped(res.body, fixture("status.json"));
    // Nobody controls this one and nobody asks to, so those two are left out.
    const optional = ["upstream", "request"];
    expect(Object.keys(res.body).sort()).toEqual(
      Object.keys(fixture("status.json"))
        .filter((k) => !optional.includes(k))
        .sort(),
    );
    expect(res.body).toMatchObject({
      api: 1,
      pid: expect.any(Number),
      service: false,
      state: "running",
      dashboardUrl: `${server.url}/dashboard`,
      counts: { working: 0, needsYou: 0, idle: 0 },
      sessions: [],
      machines: [],
    });
    expect(await ask(socketOf(box), "/v1/nothing")).toMatchObject({
      status: 404,
      body: { error: "not_found", message: expect.any(String) },
    });
  });

  test("the dashboard link uses public_url when there is one", async ({ box }) => {
    await box.signInServer({ public_url: "https://switchboard.example.com/" });
    await listening(socketOf(box));
    expect((await status(socketOf(box))).dashboardUrl).toBe("https://switchboard.example.com/dashboard");
  });

  test("status says when a machine stops answering, and who controls a machine", async ({ box }) => {
    const machine = await startMachine(box, "a");
    const main = await box.server(await frontSettings());
    await pair(box, main, machine);
    await listening(socketOf(box));
    await until("the machine to answer", async () => (await status(socketOf(box))).machines[0]?.reachable);
    expect((await status(socketOf(box))).machines).toEqual([{ name: "a", reachable: true }]);
    const below = await status(machine.socket);
    expect(below.upstream).toMatchObject({ name: "main" });
    shaped(below, fixture("status.json"));
    const stream = events(socketOf(box));
    await machine.server.kill9();
    const down = await stream.next(
      "an event for the lost machine",
      (s) => s.machines[0]?.reachable === false,
      20_000,
    );
    expect(down.machines).toEqual([{ name: "a", reachable: false, reason: expect.any(String) }]);
    shaped(down, fixture("status.json"));
    stream.close();
  });

  test("is served with the web listener off", async ({ box }) => {
    const machine = await startMachine(box, "a");
    expect((await status(machine.socket)).dashboardUrl).toBeNull();
  });

  test("replaces the socket a killed engine left behind", async ({ box }) => {
    const server = await box.server();
    await listening(socketOf(box));
    await server.kill9();
    expect(existsSync(socketOf(box))).toBe(true);
    await server.start();
    await listening(socketOf(box));
    await server.stop();
    writeFileSync(socketOf(box), "left over");
    await server.start();
    await listening(socketOf(box));
  });

  test("a session being worked on shows in status and on the event stream", async ({ box }) => {
    const silent = silentAgent(box);
    const server = await box.server({ agents: silent.agents });
    await listening(socketOf(box));
    const stream = events(socketOf(box));
    await stream.next("the first event", () => true, 1_000);
    expect(stream.type()).toContain("text/event-stream");
    expect(stream.seen[0]?.sessions).toEqual([]);

    const before = Date.now();
    await occupy(server, "tidy the garden shed");
    const busy = await stream.next("an event with the session", (s) => s.sessions.length > 0, 4_000);
    shaped(busy, fixture("status.json"));
    expect(busy.counts).toEqual({ working: 1, needsYou: 0, idle: 0 });
    expect(busy.sessions[0]).toMatchObject({
      title: "tidy the garden shed",
      agent: "silent",
      state: "starting",
    });
    expect(Date.parse(busy.sessions[0]?.since ?? "")).toBeGreaterThanOrEqual(before - 1_000);
    silent.release();
    await stream.next(
      "the session to leave the list",
      (s) => s.sessions.length === 0 && s !== stream.seen[0],
      4_000,
    );
    stream.close();
  });

  test("restart drains like SIGTERM, can be asked twice, and exits 0", async ({ box }) => {
    const silent = silentAgent(box);
    const server = await box.server({ agents: silent.agents });
    await listening(socketOf(box));
    await occupy(server, "something slow");
    await until("the session", async () => (await status(socketOf(box))).counts.working === 1);
    const stream = events(socketOf(box));

    for (let i = 0; i < 2; i++) {
      expect(await ask(socketOf(box), "/v1/restart", "POST")).toEqual({
        status: 202,
        body: { state: "finishing" },
      });
    }
    await stream.next("finishing", (s) => s.state === "finishing", 4_000);
    expect((await status(socketOf(box))).state).toBe("finishing");
    expect(server.proc.result).toBeUndefined();

    silent.release();
    expect(await server.proc.exited()).toEqual({ code: 0, signal: null });
    await until("the stream to end", () => stream.ended());
    expect(existsSync(socketOf(box))).toBe(false);
  });

  test("SIGTERM joins a restart's drain, and only a second signal cuts it short", async ({ box }) => {
    const silent = silentAgent(box);
    const server = await box.server({ agents: silent.agents });
    await listening(socketOf(box));
    await occupy(server, "something slow");
    await until("the session", async () => (await status(socketOf(box))).counts.working === 1);
    expect((await ask(socketOf(box), "/v1/restart", "POST")).status).toBe(202);

    server.proc.signal("SIGTERM");
    await new Promise((r) => setTimeout(r, 750));
    expect(server.proc.result).toBeUndefined();
    expect((await status(socketOf(box))).state).toBe("finishing");

    server.proc.signal("SIGTERM");
    expect((await server.proc.exited()).code).toBe(1);
    silent.release();
  });

  test("leaves out the sessions of a machine that stops answering", async ({ box }) => {
    const silent = silentAgent(box);
    const machine = await startMachine(box, "a", { agents: silent.agents });
    const main = await box.server(await frontSettings());
    await pair(box, main, machine);
    await listening(socketOf(box));
    const client = await main.client();
    await until("the machine to answer", async () => (await status(socketOf(box))).machines[0]?.reachable);
    void call(client, "start", { prompt: "far away", agent: "a/silent", workspace: "a/ws" }).catch(() => {});
    const stream = events(socketOf(box));
    const there = await stream.next("the machine's session", (s) => s.sessions.length === 1, 20_000);
    expect(there.sessions[0]).toMatchObject({ host: "a", state: "starting" });
    expect(there.counts.working).toBe(1);

    await machine.server.kill9();
    await stream.next(
      "it to go",
      (s) => s.machines[0]?.reachable === false && s.sessions.length === 0,
      20_000,
    );
    expect((await status(socketOf(box))).counts).toEqual({ working: 0, needsYou: 0, idle: 0 });
    silent.release();
    stream.close();
  });

  test("restart with nothing running exits 0", async ({ box }) => {
    const server = await box.server();
    await listening(socketOf(box));
    expect((await ask(socketOf(box), "/v1/restart", "POST")).status).toBe(202);
    expect(await server.proc.exited()).toEqual({ code: 0, signal: null });
  });
});

interface Checks {
  config: { path: string; warnings: string[] };
  agents: { id: string; driver: string; executable: string | null; signedIn: boolean | null }[];
  workspaces: { id: string; path: string; state: string }[];
  fullDiskAccess: string | null;
}

async function checks(box: Box): Promise<Checks> {
  await listening(socketOf(box));
  const res = await ask(socketOf(box), "/v1/checks");
  expect(res.status).toBe(200);
  shaped(res.body, fixture("checks.json"));
  return res.body as unknown as Checks;
}

describe.concurrent("checks", () => {
  test("report what is really on disk", async ({ box }) => {
    const signedIn = claude(box, "claude-in", true);
    const signedOut = claude(box, "claude-out", false);
    const stale = script(box, "bin/claude-stale", `echo '{"loggedIn": false, "storedClaudeAiLogin": true}'`);
    const locked = box.dir("locked");
    const onPath = script(box, "path/claude", `echo '{"loggedIn": true}'`);
    box.path = `${dirname(onPath)}:${box.path}`;
    mkdirSync(join(locked, "inside"));
    const server = await box.server({
      agents: {
        in: { driver: "claude", executable: signedIn },
        out: { driver: "claude", executable: signedOut },
        stale: { driver: "claude", executable: stale },
        gone: { driver: "claude", executable: join(box.root, "no-claude") },
        bundled: { driver: "claude" },
        acp: { driver: "acp", command: ["sh", "acp"] },
        missing: { driver: "acp", command: ["switchboard-no-such-agent"] },
      },
      workspaces: {
        here: box.dir("here"),
        old: join(box.root, "old"),
        file: box.file("plain", ""),
        locked: join(locked, "inside"),
      },
    });
    chmodSync(locked, 0o000);
    try {
      const body = await checks(box);
      expect(body.config).toEqual({
        path: server.config,
        warnings: [expect.stringMatching(/^agent gone: Claude Code was not found/)],
      });
      const agents = Object.fromEntries(body.agents.map((a) => [a.id, a]));
      expect(agents.in).toMatchObject({ driver: "claude", executable: signedIn, signedIn: true });
      expect(agents.out).toMatchObject({ executable: signedOut, signedIn: false });
      expect(agents.stale).toMatchObject({ executable: stale, signedIn: null });
      expect(agents.gone).toMatchObject({ executable: null, signedIn: null });
      expect(agents.bundled).toMatchObject({ executable: onPath, signedIn: true });
      expect(agents.acp).toMatchObject({ executable: expect.stringMatching(/^\/.*sh$/), signedIn: null });
      expect(agents.missing).toMatchObject({ executable: null, signedIn: null });
      expect(Object.fromEntries(body.workspaces.map((w) => [w.id, w.state]))).toEqual({
        here: "ok",
        old: "missing",
        file: "missing",
        locked: "unreadable",
      });
    } finally {
      chmodSync(locked, 0o700);
    }
  });

  test.runIf(process.platform === "darwin")(
    "Full Disk Access is whether the privacy database opens",
    async ({ box }) => {
      await box.server();
      expect((await checks(box)).fullDiskAccess).toBeNull();
      const file = join(box.dir("home/Library/Application Support/com.apple.TCC"), "TCC.db");
      writeFileSync(file, "");
      expect((await checks(box)).fullDiskAccess).toBe("granted");
      chmodSync(file, 0o000);
      expect((await checks(box)).fullDiskAccess).toBe("missing");
    },
  );

  test.skipIf(process.platform === "darwin")("Full Disk Access does not apply off macOS", async ({ box }) => {
    await box.server();
    expect((await checks(box)).fullDiskAccess).toBeNull();
  });
});

describe.concurrent("run as a service", () => {
  async function serveWith(box: Box, shell: string) {
    const port = await freePort();
    const settings = box.settings(port, { agents: { tool: { driver: "acp", command: ["mytool"] } } });
    const config = box.writeConfig(settings);
    const proc = box.spawn(["serve", "--config", config], {
      PATH: "/usr/bin:/bin",
      SHELL: shell,
      SWITCHBOARD_SERVICE: "1",
    });
    await until("the server", () => existsSync(socketOf(box)), 15_000);
    return { proc, found: async () => (await checks(box)).agents[0]?.executable };
  }

  test("takes PATH from the login shell, whatever else the shell prints", async ({ box }) => {
    const tool = script(box, "custom/mytool", "exit 0");
    const shell = script(
      box,
      "bin/noisy",
      `echo 'welcome back!'\nsleep 60 &\nPATH='${dirname(tool)}':$PATH; export PATH\neval "$2"\necho bye`,
    );
    expect(await (await serveWith(box, shell)).found()).toBe(tool);
    expect((await status(socketOf(box))).service).toBe(true);
  });

  test("agents are not told that a service manager runs the engine", async ({ box }) => {
    const dump = (name: string) => {
      const file = join(box.root, `${name}.env`);
      return script(box, `bin/${name}`, `env > '${file}.tmp'\nmv '${file}.tmp' '${file}'\nsleep 1`);
    };
    const port = await freePort();
    const agents = {
      claude: { driver: "claude", executable: dump("claude") },
      acp: { driver: "acp", command: [dump("acp")] },
    };
    const config = box.writeConfig(box.settings(port, { agents }));
    box.spawn(["serve", "--config", config], {
      SHELL: script(box, "bin/quiet", 'eval "$2"'),
      SWITCHBOARD_SERVICE: "1",
    });
    await listening(socketOf(box));
    const client = await box.client(`http://127.0.0.1:${port}`);
    for (const agent of Object.keys(agents)) {
      void call(client, "start", { prompt: "hi", agent }).catch(() => {});
      const file = join(box.root, `${agent}.env`);
      await until(`the ${agent} agent to start`, () => existsSync(file), 20_000);
      const env = readFileSync(file, "utf8");
      expect(env).toContain("SWITCHBOARD_SESSION=");
      expect(env).not.toContain("SWITCHBOARD_SERVICE");
    }
  });

  test("does not wait for a shell that hangs, and still looks in the usual places", async ({ box }) => {
    const tool = script(box, "home/.local/bin/mytool", "exit 0");
    const pid = join(box.root, "shell-child");
    const shell = script(box, "bin/hanging", `sleep 60 &\necho $! > '${pid}'\nwait`);
    const began = Date.now();
    const server = await serveWith(box, shell);
    expect(Date.now() - began).toBeLessThan(20_000);
    expect(await server.found()).toBe(tool);
    // The Mac app's launcher sends a service's output to a log file.
    const log = join(box.root, "home/Library/Logs/Switchboard/engine.log");
    expect(existsSync(log) ? readFileSync(log, "utf8") : server.proc.stderr).toContain("login shell");
    const child = Number(readFileSync(pid, "utf8"));
    await until("the shell's own child to be killed", () => {
      try {
        process.kill(child, 0);
        return false;
      } catch {
        return true;
      }
    });
  });
});

describe.concurrent("commands beside it", () => {
  const bare = { PATH: "/usr/bin:/bin", SHELL: "/bin/sh" };

  test("paths answers without a config or an engine", async ({ box }) => {
    const res = await box.cli(["paths", "--json"]);
    expect(res.code).toBe(0);
    const home = join(box.root, "home");
    expect(JSON.parse(res.stdout)).toEqual({
      config: join(home, ".config/switchboard/config.toml"),
      configExists: false,
      stateDir: join(home, ".local/state/switchboard"),
      socket: join(home, ".local/state/switchboard/control.sock"),
    });
  });

  test("paths follows the config's state_dir, also in a config that would not serve", async ({ box }) => {
    box.file("partial.toml", 'state_dir = "~/elsewhere"');
    const res = await box.cli(["paths", "--json", "--config", "partial.toml"]);
    expect(JSON.parse(res.stdout)).toEqual({
      config: join(box.root, "partial.toml"),
      configExists: true,
      stateDir: join(box.root, "home/elsewhere"),
      socket: join(box.root, "home/elsewhere/control.sock"),
    });
  });

  test("a typo in the config does not hide the running engine", async ({ box }) => {
    const settings = box.settings(await freePort());
    const config = box.writeConfig(settings);
    box.spawn(["serve", "--config", config]);
    await listening(socketOf(box));
    writeFileSync(config, `${readFileSync(config, "utf8")}\n[agents.new]\ndriver = "claude\n`);
    const paths = await box.cli(["paths", "--json", "--config", config]);
    expect(paths.code).toBe(0);
    expect(JSON.parse(paths.stdout).socket).toBe(socketOf(box));
    const status = await box.cli(["status", "--config", config]);
    expect(status.code).toBe(0);
  });

  test("status exits 3 when no engine is running, and reports one that is", async ({ box }) => {
    const config = box.writeConfig(box.settings(await freePort()));
    const none = await box.cli(["status", "--config", config]);
    expect(none.code).toBe(3);
    expect(none.stderr).toContain("not running");

    const server = await box.server();
    await listening(socketOf(box));
    const json = await box.cli(["status", "--json", "--config", server.config]);
    expect(json.code).toBe(0);
    expect(JSON.parse(json.stdout)).toEqual(await status(socketOf(box)));
    const text = await box.cli(["status", "--config", server.config]);
    expect(text.stdout).toContain("running");
    expect(text.stdout).toContain("0 working");

    await server.kill9();
    expect((await box.cli(["status", "--config", server.config])).code).toBe(3);
  });

  test("init writes a config that check and serve accept, once", async ({ box }) => {
    // A home short enough for the default state directory's socket, which the box's own is not on macOS.
    const home = mkdtempSync("/tmp/sbh-");
    try {
      const agent = script(box, "installed/claude", "echo '{\"loggedIn\": true}'");
      const opencode = script(box, "installed/opencode", "exit 0");
      const env = { HOME: home, PATH: `${dirname(agent)}:${bare.PATH}`, SHELL: bare.SHELL };
      const ws = box.dir("My Project");
      const other = box.dir("notes");
      const made = await box.cli(["init", "--workspace", ws, "--workspace", other, "--json"], env);
      expect(made.code).toBe(0);
      shaped(JSON.parse(made.stdout), fixture("init.json"));
      const config = join(home, ".config/switchboard/config.toml");
      expect(JSON.parse(made.stdout)).toEqual({
        config,
        agents: [
          { id: "claude", driver: "claude", executable: agent },
          { id: "opencode", driver: "acp", executable: opencode },
        ],
        workspaces: [
          { id: "My-Project", path: ws },
          { id: "notes", path: other },
        ],
      });
      const written = readFileSync(config, "utf8");
      expect(written).toContain('listen = "127.0.0.1:8787"');
      expect((await box.cli(["check"], env)).code).toBe(0);

      const again = await box.cli(["init", "--workspace", other], env);
      expect(again).toMatchObject({ code: 1, stdout: "" });
      expect(again.stderr).toContain("already exists");
      expect(readFileSync(config, "utf8")).toBe(written);

      writeFileSync(config, written.replace("8787", String(await freePort())));
      box.spawn(["serve"], env);
      const socket = join(home, ".local/state/switchboard/control.sock");
      await listening(socket);
      expect((await status(socket)).state).toBe("running");
    } finally {
      rmSync(home, { recursive: true, force: true });
    }
  });

  test("init finds agents in the usual places a bare PATH misses", async ({ box }) => {
    const agent = script(box, "home/.local/bin/claude", "exit 0");
    const res = await box.cli(["init", "--workspace", box.dir("ws"), "--json"], bare);
    expect(JSON.parse(res.stdout).agents).toEqual([{ id: "claude", driver: "claude", executable: agent }]);
  });

  test("init asks the login shell where the agents are, however it was started", async ({ box }) => {
    const agent = script(box, "nvm/claude", "exit 0");
    const shell = script(box, "bin/login", `PATH='${dirname(agent)}':$PATH; export PATH\neval "$2"`);
    const res = await box.cli(["init", "--workspace", box.dir("ws"), "--json"], { ...bare, SHELL: shell });
    expect(JSON.parse(res.stdout).agents).toEqual([{ id: "claude", driver: "claude", executable: agent }]);
  });

  test("init writes nothing without an agent or with a workspace that is not there", async ({ box }) => {
    const config = join(box.root, "new.toml");
    const sentence = /^[A-Z/][^\n]*\.\n$/;
    const none = await box.cli(["init", "--config", config, "--workspace", box.dir("ws"), "--json"], bare);
    expect(none).toMatchObject({ code: 1, stdout: "", stderr: expect.stringMatching(sentence) });
    expect(none.stderr).toContain("Nothing was written");

    script(box, "home/.local/bin/claude", "exit 0");
    const gone = await box.cli(["init", "--config", config, "--workspace", `${box.root}/gone`], bare);
    expect(gone).toMatchObject({ code: 1, stdout: "", stderr: expect.stringMatching(sentence) });
    expect(gone.stderr).toContain(`${box.root}/gone`);
    expect(existsSync(config)).toBe(false);
  });
});
