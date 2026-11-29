import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { parseConfig } from "../../src/config.js";
import { type Harness, startApp } from "./harness.js";

const TOKEN = "m".repeat(48);
const init = {
  jsonrpc: "2.0",
  id: 1,
  method: "initialize",
  params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "t", version: "0" } },
};

describe("machine clients", () => {
  let h: Harness;
  let dir: string;
  afterEach(async () => {
    await h?.close();
    rmSync(dir, { recursive: true, force: true });
  });

  const start = async (token = TOKEN) => {
    dir = mkdtempSync(join(tmpdir(), "sb-machine-"));
    const file = join(dir, "token");
    writeFileSync(file, `${token}\n`, { mode: 0o600 });
    h = await startApp({
      users: { "ops@machine.local": { agents: ["fake"], workspaces: ["w"] } },
      machine_clients: { ops: { token_file: file, user: "ops@machine.local" } },
    });
    return file;
  };
  const call = (headers: Record<string, string>) =>
    fetch(`${h.base}/mcp`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        accept: "application/json, text/event-stream",
        ...headers,
      },
      body: JSON.stringify(init),
    });

  it("accepts the token from loopback", async () => {
    await start();
    const res = await call({ authorization: `Bearer ${TOKEN}` });
    expect(res.status).toBe(200);
  });

  it("refuses it through the tunnel (Cloudflare headers present)", async () => {
    await start();
    expect((await call({ authorization: `Bearer ${TOKEN}`, "cf-ray": "abc" })).status).toBe(401);
    expect((await call({ authorization: `Bearer ${TOKEN}`, "cf-connecting-ip": "1.2.3.4" })).status).toBe(
      401,
    );
  });

  it("refuses a wrong token, and is revoked by deleting the file", async () => {
    const file = await start();
    expect((await call({ authorization: `Bearer ${"x".repeat(48)}` })).status).toBe(401);
    rmSync(file);
    expect((await call({ authorization: `Bearer ${TOKEN}` })).status).toBe(401);
  });

  it("ignores short tokens", async () => {
    await start("short");
    expect((await call({ authorization: "Bearer short" })).status).toBe(401);
  });

  it("needs a scoped user in the config", () => {
    expect(() =>
      parseConfig({
        agents: { fake: { driver: "fake" } },
        workspaces: { w: "/tmp" },
        machine_clients: { ops: { token_file: "/tmp/x", user: "ops@machine.local" } },
      }),
    ).toThrow(/needs \[users/);
  });
});
