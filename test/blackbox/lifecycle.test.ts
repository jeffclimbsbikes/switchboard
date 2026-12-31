import { describe, expect } from "vitest";
import { call, EMAIL, freePort, mcpStatus, signIn, test } from "./harness.js";

describe.concurrent("lifecycle", () => {
  test.for(["SIGTERM", "SIGINT"] as const)(
    "%s stops an idle server with exit 0",
    async (signal, { box, expect }) => {
      const server = await box.server();
      await call(await server.client(), "sessions");
      const began = Date.now();
      expect(await server.stop(signal)).toEqual({ code: 0, signal: null });
      expect(Date.now() - began).toBeLessThan(3_000);
      await expect(fetch(`${server.url}/mcp`)).rejects.toThrow();
    },
  );

  test("a port already in use makes serve fail and say so", async ({ box }) => {
    const first = await box.server();
    const config = box.writeConfig(box.settings(first.port, { state_dir: box.dir("second-state") }));
    const second = box.spawn(["serve", "--config", config]);
    const exit = await second.exited();
    expect(exit.code).not.toBe(0);
    expect(second.stderr).toMatch(/EADDRINUSE|Address already in use/);
    expect(second.output).not.toContain("listening on");
  });

  test("a second server on the same state refuses to start, and a killed one leaves no lock", async ({
    box,
  }) => {
    const first = await box.server();
    const config = box.writeConfig(box.settings(await freePort()));
    const second = await box.cli(["serve", "--config", config]);
    expect(second.code).toBe(4);
    expect(second.stderr).toContain("already running");
    expect((await call(await first.client(), "sessions")).isError).toBeFalsy();
    await first.kill9();
    await first.start();
  });

  test("ten restarts on the same state keep the sign-in", async ({ box }) => {
    const server = await box.signInServer();
    const { access } = await signIn(server.url);
    for (let i = 0; i < 10; i++) {
      await server.restart(i % 2 ? "SIGKILL" : "SIGTERM");
      expect(await mcpStatus(server.url, access)).toBe(200);
    }
  });

  test("kill -9 at several points of startup leaves state the next start can use", async ({ box }) => {
    const port = await freePort();
    const url = `http://127.0.0.1:${port}`;
    const config = box.writeConfig(
      box.settings(port, { public_url: url, auth: { login: "dev", email: EMAIL } }),
    );
    for (const delay of [0, 40, 80, 120, 160, 200, 250, 300]) {
      const proc = box.spawn(["serve", "--config", config]);
      await new Promise((r) => setTimeout(r, delay));
      proc.signal("SIGKILL");
      await proc.exited();
    }
    const server = await box.signInServer();
    const { access } = await signIn(server.url);
    const client = await server.client(access);
    expect((await call(client, "sessions")).structuredContent).toEqual({ sessions: [] });
  });
});
