import { readFileSync } from "node:fs";
import { request } from "node:https";
import { createServer } from "node:net";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { deprecations, parseConfig } from "../../src/config.js";
import { AccountsService } from "../../src/core/accounts.js";
import { SessionManager } from "../../src/core/sessions.js";
import { openDb } from "../../src/db.js";
import { FakeDriver } from "../../src/drivers/fake.js";
import { certWarnings, checkPeers } from "../../src/peer/check.js";
import { PeerClient, PeerNetworkError } from "../../src/peer/client.js";
import { PeerEvents } from "../../src/peer/events.js";
import { importSessions } from "../../src/peer/import.js";
import { createPeerServer } from "../../src/peer/server.js";
import { openListeners } from "../../src/serve.js";
import {
  dropPki,
  frontConfig,
  HAS_OPENSSL,
  makePki,
  type Peer,
  type Pki,
  startPeer,
  until,
} from "./harness.js";

let pki: Pki;
const peers: Peer[] = [];
beforeAll(() => {
  if (HAS_OPENSSL) pki = makePki();
});
afterAll(() => {
  if (pki) dropPki(pki);
});
afterEach(async () => {
  for (const p of peers.splice(0)) await p.close();
});

async function peer(opts: Parameters<typeof startPeer>[1] = {}) {
  const p = await startPeer(pki, opts);
  peers.push(p);
  return p;
}

interface Raw {
  status: number;
  body: string;
}

function raw(
  p: Peer,
  path: string,
  o: { method?: string; body?: unknown; tls?: { cert: string; key: string; ca?: string } | "none" } = {},
): Promise<Raw> {
  const tls = o.tls ?? pki.client;
  return new Promise((resolve, reject) => {
    const req = request(
      {
        host: "127.0.0.1",
        port: p.port,
        path,
        method: o.method ?? "GET",
        ca: readFileSync(pki.ca),
        minVersion: "TLSv1.3",
        ...(tls !== "none" && { cert: readFileSync(tls.cert), key: readFileSync(tls.key) }),
        headers: { "content-type": "application/json" },
      },
      (res) => {
        const chunks: Buffer[] = [];
        res.on("data", (c: Buffer) => chunks.push(c));
        res.on("end", () => resolve({ status: res.statusCode ?? 0, body: Buffer.concat(chunks).toString() }));
      },
    );
    req.on("error", reject);
    req.end(o.body === undefined ? undefined : JSON.stringify(o.body));
  });
}

describe.skipIf(!HAS_OPENSSL)("peer server", () => {
  it("answers hello to the front door's certificate", async () => {
    const p = await peer();
    const res = await raw(p, "/peer/v1/hello");
    expect(res.status).toBe(200);
    expect(JSON.parse(res.body)).toMatchObject({ protocol: 1, capabilities: [] });
  });

  it("fails the TLS handshake for a client from another CA, and for one with no certificate", async () => {
    const p = await peer();
    await expect(raw(p, "/peer/v1/hello", { tls: pki.rogue })).rejects.toBeInstanceOf(Error);
    await expect(raw(p, "/peer/v1/hello", { tls: "none" })).rejects.toBeInstanceOf(Error);
    await expect(raw(p, "/peer/v1/agents", { tls: "none" })).rejects.toMatchObject({
      message: expect.not.stringMatching(/HTTP|404|200/),
    });

    const rogue = new PeerClient({
      id: "lab-box",
      url: p.url,
      ca: pki.ca,
      cert: pki.rogue.cert,
      key: pki.rogue.key,
      timeout: 3000,
    });
    const err = await rogue.call("GET", "hello").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(PeerNetworkError);
    expect((err as PeerNetworkError).kind).toBe("tls");
    rogue.close();
  });

  it("refuses a server whose certificate the front door does not trust", async () => {
    const p = await peer();
    const wary = new PeerClient({
      id: "lab-box",
      url: p.url,
      ca: pki.rogue.ca,
      cert: pki.client.cert,
      key: pki.client.key,
      timeout: 3000,
    });
    const err = await wary.call("GET", "hello").catch((e: unknown) => e);
    expect((err as PeerNetworkError).kind).toBe("tls");
    wary.close();
  });

  it("serves nothing outside /peer/v1 and has no route that takes a path or a command", async () => {
    const p = await peer();
    for (const path of [
      "/",
      "/mcp",
      "/dashboard",
      "/peer/v2/hello",
      "/peer/v1",
      "/peer/v1/exec",
      "/peer/v1/files",
      "/peer/v1/sessions/x/exec",
      "/peer/v1/../etc/passwd",
    ]) {
      const res = await raw(p, path);
      expect(res.status, path).toBe(404);
    }
    for (const path of ["/peer/v1/exec", "/peer/v1/run", "/peer/v1/files", "/peer/v1/sessions/x/shell"]) {
      expect(
        (await raw(p, path, { method: "POST", body: { command: "id", path: "/etc" } })).status,
        path,
      ).toBe(404);
    }
    const asPath = await raw(p, "/peer/v1/start", {
      method: "POST",
      body: { prompt: "count", agent: "remote", workspace: "/etc", cwd: "/etc" },
    });
    expect(asPath.status).toBe(404);
    expect(JSON.parse(asPath.body)).toMatchObject({ code: "not_found" });
    expect(p.manager.dashboardSessions()).toEqual([]);
    const ok = await raw(p, "/peer/v1/start", {
      method: "POST",
      body: { prompt: "count", agent: "remote", cwd: "/etc" },
    });
    expect(ok.status).toBe(200);
    expect(p.manager.dashboardSessions()[0]?.cwd).toBe(p.workspace);
  });

  it("returns {error, code} for failures", async () => {
    const p = await peer();
    const res = await raw(p, "/peer/v1/sessions/nope/send", { method: "POST", body: { message: "hi" } });
    expect(res.status).toBe(404);
    expect(JSON.parse(res.body)).toMatchObject({ code: "not_found", error: expect.stringContaining("nope") });
    const bad = await raw(p, "/peer/v1/start", { method: "POST", body: { prompt: "" } });
    expect(bad.status).toBe(400);
    expect(JSON.parse(bad.body).code).toBe("bad_input");
  });

  it("refuses imports unless allow_import is set", async () => {
    const p = await peer();
    const res = await raw(p, "/peer/v1/import", { method: "POST", body: {} });
    expect(res.status).toBe(403);
    expect(JSON.parse(res.body).code).toBe("forbidden");
  });
});

describe.skipIf(!HAS_OPENSSL)("event stream", () => {
  function client(p: Peer) {
    return new PeerClient({
      id: "lab-box",
      url: p.url,
      ca: pki.ca,
      cert: pki.client.cert,
      key: pki.client.key,
      timeout: 3000,
    });
  }

  function collect(c: PeerClient, lastId?: string) {
    const events: { id?: string; type: string; data: string }[] = [];
    const handle = c.stream(lastId, { onOpen() {}, onEvent: (e) => events.push(e), onClose() {} });
    return { events, close: () => handle.close() };
  }

  it("carries session changes with increasing ids, and attention on done", async () => {
    const p = await peer();
    const c = client(p);
    const s = collect(c);
    await until(() => true);
    await new Promise((r) => setTimeout(r, 100));
    const view = await p.manager.start({ prompt: "count" }, { email: "guest@example.com" });
    await until(() => s.events.some((e) => e.data.includes('"attention"')));
    const changes = s.events.filter((e) => e.type === "session").map((e) => JSON.parse(e.data));
    expect(changes[0]).toMatchObject({ name: view.session, owner: "guest@example.com" });
    expect(changes.find((x) => x.attention)).toMatchObject({
      state: "idle",
      attention: { kind: "done", text: "turn 1" },
    });
    const ids = s.events.filter((e) => e.id).map((e) => Number(e.id?.split(".")[1]));
    expect(ids).toEqual([...ids].sort((a, b) => a - b));
    expect(new Set(ids).size).toBe(ids.length);
    s.close();
    c.close();
  });

  it("replays what a reconnecting client missed and says resync when the gap is too big", async () => {
    const events = new PeerEvents(3);
    const workspace = (await peer()).workspace;
    const config = parseConfig({
      agents: { remote: { driver: "fake" } },
      workspaces: { work: workspace },
      peer_server: { listen: "127.0.0.1:0", cert: pki.server.cert, key: pki.server.key, client_ca: pki.ca },
    });
    const manager = new SessionManager({
      config,
      db: openDb(":memory:"),
      drivers: { remote: new FakeDriver() },
    });
    const server = createPeerServer({ config, manager, accounts: new AccountsService({ config }), events });
    const { port } = await server.listen();
    const c = new PeerClient({
      id: "x",
      url: `https://127.0.0.1:${port}`,
      ca: pki.ca,
      cert: pki.client.cert,
      key: pki.client.key,
      timeout: 3000,
    });
    try {
      const boot = events.boot;
      for (let i = 0; i < 5; i++) {
        events.push({
          name: `s${i}`,
          state: "idle",
          updatedAt: "2026-01-01T00:00:00Z",
          attention: { kind: "done", text: "x" },
        });
      }
      const caughtUp = collect(c, `${boot}.3`);
      await until(() => caughtUp.events.length >= 2);
      expect(caughtUp.events.map((e) => e.id)).toEqual([`${boot}.4`, `${boot}.5`]);
      caughtUp.close();

      const gap = collect(c, `${boot}.1`);
      await until(() => gap.events.length >= 1);
      expect(gap.events[0]?.type).toBe("resync");
      gap.close();

      const stranger = collect(c, "00000000-0000-0000-0000-000000000000.2");
      await until(() => stranger.events.length >= 1);
      expect(stranger.events[0]?.type).toBe("resync");
      stranger.close();
    } finally {
      c.close();
      await server.close();
      await manager.shutdown();
    }
  });
});

describe.skipIf(!HAS_OPENSSL)("import", () => {
  async function frontWithSession(p: Peer, prompt = "count") {
    const config = frontConfig(pki, [{ id: "lab-box", url: p.url }], {
      agents: { local: { driver: "fake", default: true }, remote: { driver: "fake" } },
      workspaces: { work: "/tmp" },
    });
    const db = openDb(":memory:");
    const manager = new SessionManager({
      config,
      db,
      drivers: { local: new FakeDriver(), remote: new FakeDriver() },
    });
    const view = await manager.start({ prompt, agent: "remote" }, { email: "guest@example.com" });
    return { config, db, manager, name: view.session };
  }

  it("moves a parked session to the peer, where it resumes with the same conversation", async () => {
    const p = await peer({ allowImport: true });
    const { config, db, manager, name } = await frontWithSession(p);
    await manager.wait(name, { maxWaitMs: 2000 });
    const slow = await manager.start({ prompt: "slow 30000", agent: "remote" });
    await manager.shutdown();
    // a restart leaves sessions parked; the busy one is cut off and is not moved
    const reopened = new SessionManager({
      config,
      db,
      drivers: { local: new FakeDriver(), remote: new FakeDriver() },
    });
    await reopened.whenRecovered();
    await reopened.shutdown();

    const dry = await importSessions({ config, db, peerId: "lab-box", dryRun: true });
    expect(dry.moved.sort()).toEqual([name, slow.session].sort());
    expect(p.manager.dashboardSessions()).toEqual([]);

    const report = await importSessions({ config, db, peerId: "lab-box", dryRun: false });
    expect(report.failed).toEqual([]);
    expect(report.moved).toContain(name);
    const moved = p.manager.dashboardSessions().find((s) => s.name === name);
    expect(moved).toMatchObject({
      agent: "remote",
      state: "parked",
      owner: "guest@example.com",
      workspace: "work",
    });
    expect(moved?.cwd).toBe(p.workspace);
    expect(db.prepare("SELECT COUNT(*) AS n FROM sessions WHERE name = ?").get(name)?.n).toBe(0);

    await p.manager.send(name, "count");
    expect((await p.manager.wait(name, { maxWaitMs: 2000 })).reply).toBe("turn 2");
    expect(p.manager.detail(name).events.some((e) => (e.event as { type: string }).type === "prompt")).toBe(
      true,
    );
  });

  it("skips sessions that are working and lists them", async () => {
    const p = await peer({ allowImport: true });
    const { config, db, manager, name } = await frontWithSession(p, "slow 30000");
    const report = await importSessions({ config, db, peerId: "lab-box", dryRun: false });
    expect(report.moved).toEqual([]);
    expect(report.skipped).toEqual([expect.objectContaining({ name, state: "working" })]);
    expect(p.manager.dashboardSessions()).toEqual([]);
    await manager.shutdown();
  });

  it("refuses when the peer does not allow imports, and leaves the sessions alone", async () => {
    const p = await peer();
    const { config, db, manager, name } = await frontWithSession(p);
    await manager.wait(name, { maxWaitMs: 2000 });
    await expect(importSessions({ config, db, peerId: "lab-box", dryRun: false })).rejects.toThrow(
      /allow_import/,
    );
    expect(db.prepare("SELECT COUNT(*) AS n FROM sessions WHERE name = ?").get(name)?.n).toBe(1);
    await manager.shutdown();
  });
});

describe.skipIf(!HAS_OPENSSL)("listeners and check", () => {
  async function freePort(): Promise<number> {
    return new Promise((resolve) => {
      const s = createServer();
      s.listen(0, "127.0.0.1", () => {
        const { port } = s.address() as { port: number };
        s.close(() => resolve(port));
      });
    });
  }

  async function open(httpEnabled: boolean) {
    const httpPort = await freePort();
    const config = parseConfig({
      listen: `127.0.0.1:${httpPort}`,
      agents: { remote: { driver: "fake" } },
      workspaces: { work: "/tmp" },
      http: { enabled: httpEnabled },
      peer_server: { listen: "127.0.0.1:0", cert: pki.server.cert, key: pki.server.key, client_ca: pki.ca },
    });
    const db = openDb(":memory:");
    const manager = new SessionManager({ config, db, drivers: { remote: new FakeDriver() } });
    const listeners = await openListeners({ config, db, manager, accounts: new AccountsService({ config }) });
    return { httpPort, listeners, manager };
  }

  it("serves no MCP, OAuth or dashboard when [http] is disabled, only the peer API", async () => {
    const { httpPort, listeners, manager } = await open(false);
    try {
      expect(listeners.http).toBeUndefined();
      await expect(fetch(`http://127.0.0.1:${httpPort}/mcp`, { method: "POST" })).rejects.toThrow();
      const res = await fetch(`http://127.0.0.1:${listeners.peerPort}/peer/v1/hello`).catch(
        (e: unknown) => e,
      );
      expect(res).toBeInstanceOf(Error);
    } finally {
      await listeners.close();
      await manager.shutdown();
    }
  });

  it("serves the MCP listener when [http] is enabled", async () => {
    const { httpPort, listeners, manager } = await open(true);
    try {
      expect((await fetch(`http://127.0.0.1:${httpPort}/mcp`)).status).toBe(405);
    } finally {
      await listeners.close();
      await manager.shutdown();
    }
  });

  it("needs a peer_server to turn http off", () => {
    expect(() =>
      parseConfig({ agents: { a: { driver: "fake" } }, workspaces: { w: "/tmp" }, http: { enabled: false } }),
    ).toThrow(/peer_server/);
  });

  it("reports an answering peer, a TLS refusal and a version mismatch", async () => {
    const p = await peer();
    const ok = await checkPeers(frontConfig(pki, [{ id: "lab-box", url: p.url }]));
    expect(ok.ok).toBe(true);
    expect(ok.lines[0]).toMatch(/peer lab-box: ✓ .*1 agent\(s\), 2 workspace\(s\)/);

    const refused = await checkPeers(
      parseConfig({
        agents: { local: { driver: "fake" } },
        workspaces: { main: "/tmp" },
        peers: [{ id: "lab-box", url: p.url, ca: pki.ca, cert: pki.rogue.cert, key: pki.rogue.key }],
      }),
    );
    expect(refused.ok).toBe(false);
    expect(refused.lines[0]).toMatch(/peer lab-box: ✗ TLS refused/);
  });

  it("warns about certificates that expire within 30 days, and about host agents being deprecated", () => {
    const config = parseConfig({
      agents: { a: { driver: "fake" }, b: { driver: "claude", host: "build-box" } },
      workspaces: { w: "/tmp", r: { path: "/srv", host: "build-box" } },
      peers: [
        { id: "lab-box", url: "https://192.0.2.7:8443", ca: pki.ca, cert: pki.soon.cert, key: pki.soon.key },
      ],
      peer_server: { listen: "127.0.0.1:0", cert: pki.server.cert, key: pki.server.key, client_ca: pki.ca },
    });
    const warnings = certWarnings(config);
    expect(warnings).toHaveLength(2);
    expect(warnings[0]).toMatch(/^peer_server: certificate .* expires in [23] day/);
    expect(warnings[1]).toMatch(/^peer lab-box: certificate .* expires in \d+ day/);
    expect(certWarnings(config, new Date(Date.now() + 5 * 86_400_000)).join("\n")).toMatch(
      /expires in [45] day/,
    );
    expect(certWarnings(config, new Date(Date.now() + 400 * 86_400_000))).toHaveLength(2);
    expect(deprecations(config)).toEqual([expect.stringMatching(/2027-03-31.*\[\[peers\]\]/)]);
    expect(
      deprecations(parseConfig({ agents: { a: { driver: "fake" } }, workspaces: { w: "/tmp" } })),
    ).toEqual([]);
  });
});
