import { describe, expect } from "vitest";
import { freePort, test } from "./harness.js";

const COMMANDS = ["serve", "stdio", "check", "setup", "add", "control", "machines", "grants", "archive"];
const installed = { claude: { driver: "claude", executable: process.execPath } };

describe.concurrent("command line", () => {
  test.for([["--help"], ["-h"], []])("%j prints usage and succeeds", async (args, { box, expect }) => {
    const res = await box.cli(args);
    expect(res.code).toBe(0);
    for (const command of COMMANDS) expect(res.stdout).toContain(command);
  });

  test("an unknown command exits 2 with usage", async ({ box }) => {
    const config = box.writeConfig(box.settings(await freePort()));
    const res = await box.cli(["frobnicate", "--config", config]);
    expect(res.code).toBe(2);
    expect(res.stderr).toContain("usage: switchboard");
  });

  test("an unknown option fails and names it", async ({ box }) => {
    const res = await box.cli(["check", "--frobnicate"]);
    expect(res.code).toBe(1);
    expect(res.stderr).toContain("--frobnicate");
  });

  test.for(["serve", "check", "grants"])(
    "%s with a missing config names the file",
    async (command, { box, expect }) => {
      const res = await box.cli([command, "--config", `${box.root}/nowhere.toml`]);
      expect(res.code).toBe(1);
      expect(res.stderr).toContain(`${box.root}/nowhere.toml`);
    },
  );

  test("a config that is not TOML fails", async ({ box }) => {
    const res = await box.cli(["serve", "--config", box.file("bad.toml", "listen = [")]);
    expect(res.code).toBe(1);
    expect(res.stderr).toMatch(/TOML/i);
  });

  test("an invalid config names every bad setting", async ({ box }) => {
    const config = box.writeConfig(box.settings(1, { max_wait: "soon", agents: {} }));
    const res = await box.cli(["serve", "--config", config]);
    expect(res.code).toBe(1);
    expect(res.stderr).toContain("max_wait");
    expect(res.stderr).toContain("agents");
  });

  test("refuses to serve without sign-in on a public address", async ({ box }) => {
    const port = await freePort();
    const config = box.writeConfig(box.settings(port, { listen: `0.0.0.0:${port}` }));
    const res = await box.cli(["serve", "--config", config]);
    expect(res.code).toBe(1);
    expect(res.stderr).toContain("loopback");
  });

  test("finds its config through SWITCHBOARD_CONFIG and in HOME", async ({ box }) => {
    const config = box.writeConfig(box.settings(await freePort(), { agents: installed }));
    expect((await box.cli(["check"], { SWITCHBOARD_CONFIG: config })).code).toBe(0);
    box.dir("home/.config/switchboard");
    box.file("home/.config/switchboard/config.toml", "nonsense = [");
    const res = await box.cli(["check"]);
    expect(res.code).toBe(1);
    expect(res.stderr).toMatch(/TOML/i);
  });

  test("check passes when the executable and workspace exist", async ({ box }) => {
    const config = box.writeConfig(box.settings(await freePort(), { agents: installed }));
    const res = await box.cli(["check", "--config", config]);
    expect(res.code).toBe(0);
    expect(res.stdout).toMatch(/agent claude: .*✓/);
    expect(res.stdout).toMatch(/workspace ws: .*✓/);
  });

  test("check fails and says which executable is missing", async ({ box }) => {
    const agents = {
      ...installed,
      other: { driver: "acp", command: ["switchboard-no-such-agent", "acp"] },
    };
    const config = box.writeConfig(box.settings(await freePort(), { agents }));
    const res = await box.cli(["check", "--config", config]);
    expect(res.code).toBe(1);
    expect(res.stdout).toMatch(/agent other: .*switchboard-no-such-agent ✗/);
    expect(res.stdout).toMatch(/agent claude: .*✓/);
  });

  test("check fails and says which workspace is missing", async ({ box }) => {
    const workspaces = { gone: `${box.root}/gone` };
    const config = box.writeConfig(box.settings(await freePort(), { agents: installed, workspaces }));
    const res = await box.cli(["check", "--config", config]);
    expect(res.code).toBe(1);
    expect(res.stdout).toMatch(/workspace gone: .*✗/);
  });

  test("grants on a fresh install lists nothing and revokes nothing", async ({ box }) => {
    const config = box.writeConfig(box.settings(await freePort()));
    const list = await box.cli(["grants", "--config", config]);
    expect(list).toMatchObject({ code: 0, stdout: "no active grants\n" });
    const revoke = await box.cli(["grants", "--revoke", "--config", config]);
    expect(revoke).toMatchObject({ code: 0, stdout: "revoked 0 token(s)\n" });
  });

  const machine = { token_file: "/tmp/token", agents: ["claude"], workspaces: ["ws"] };
  const link = { ca: "ca", cert: "cert", key: "key" };
  test.for([
    ["run_as", { agents: { claude: { driver: "claude", run_as: "nobody" } } }],
    ["host", { agents: { claude: { driver: "claude", host: "build-box" } } }],
    ["host", { workspaces: { ws: { path: "/srv/code", host: "build-box" } } }],
    ["users", { users: { "sam@example.com": { agents: ["claude"] } } }],
    ["peers", { peers: [{ id: "a", url: "https://127.0.0.1:1", ...link }] }],
    ["peer_server", { peer_server: { listen: "127.0.0.1:1", client_ca: "ca", cert: "c", key: "k" } }],
    ["user", { machine_clients: { bot: { ...machine, user: "sam@example.com" } } }],
  ] as const)("a config with the removed setting %s is refused", async ([name, over], { box, expect }) => {
    const config = box.writeConfig(box.settings(await freePort(), over));
    for (const command of ["serve", "check"]) {
      const res = await box.cli([command, "--config", config]);
      expect(res.code).toBe(1);
      expect(res.stderr).toContain(name);
    }
  });
});
