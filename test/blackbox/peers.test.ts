import { readFileSync } from "node:fs";
import { request } from "node:https";
import { connect } from "node:net";
import { describe, expect } from "vitest";
import { call, type Server, test, until } from "./harness.js";
import { frontSettings, type Pki, pki, startPeer } from "./pki.js";

interface Agent {
  id: string;
  unreachable?: boolean;
}

async function agents(front: Server) {
  const client = await front.client();
  const res = await call(client, "agents");
  const listed = res.structuredContent?.agents as Agent[];
  return Object.fromEntries(listed.map((a) => [a.id, !a.unreachable]));
}

const hello = (certs: Pki, port: number, identity?: { cert: string; key: string }) =>
  new Promise<number>((done, fail) => {
    const req = request(
      {
        host: "127.0.0.1",
        port,
        path: "/peer/v1/hello",
        agent: false,
        ca: readFileSync(certs.ca),
        ...(identity && { cert: readFileSync(identity.cert), key: readFileSync(identity.key) }),
      },
      (res) => {
        res.resume();
        done(res.statusCode ?? 0);
      },
    );
    req.on("error", fail);
    req.end();
  });

const ALL = { claude: true, "a-agent": true, "b-agent": true };

describe.concurrent("peers", () => {
  test("the front door lists its own and both peers' agents and workspaces", async ({ box }) => {
    const certs = pki(box);
    const peers = [await startPeer(box, certs, "a"), await startPeer(box, certs, "b")];
    const front = await box.server(frontSettings(certs, peers));
    expect(await agents(front)).toEqual(ALL);
    const res = await call(await front.client(), "agents");
    const workspaces = res.structuredContent?.workspaces as { id: string }[];
    expect(workspaces.map((w) => w.id).sort()).toEqual(["a-ws", "b-ws", "ws"]);
    const check = await box.cli(["check", "--config", front.config]);
    expect(check.stdout).toContain("peer a: ✓");
    expect(check.stdout).toContain("peer b: ✓");
  });

  test("the peer API takes only a client certificate from the trusted CA", async ({ box }) => {
    const certs = pki(box);
    const peer = await startPeer(box, certs, "a");
    expect(await hello(certs, peer.port, certs.client)).toBe(200);
    await expect(hello(certs, peer.port, certs.rogue)).rejects.toThrow();
    await expect(hello(certs, peer.port)).rejects.toThrow();

    const front = await box.server(frontSettings(certs, [peer], certs.rogue));
    expect(await agents(front)).toEqual({ claude: true });
    const check = await box.cli(["check", "--config", front.config]);
    expect(check.code).toBe(1);
    expect(check.stdout).toContain("peer a: ✗ TLS refused");
  });

  test("a killed peer shows as unreachable, the front door stays quick, and it comes back", async ({
    box,
  }) => {
    const certs = pki(box);
    const peers = [await startPeer(box, certs, "a"), await startPeer(box, certs, "b")];
    const front = await box.server(frontSettings(certs, peers));
    await peers[0]?.server.kill9();
    await until("a to show as unreachable", async () => (await agents(front))["a-agent"] === false);

    const client = await front.client();
    const began = Date.now();
    expect(await agents(front)).toEqual({ ...ALL, "a-agent": false });
    await call(client, "sessions");
    const refused = await call(client, "start", { prompt: "hi", agent: "a-agent" });
    expect(Date.now() - began).toBeLessThan(2_000);
    expect(refused.structuredContent?.error).toBe("unreachable");

    await peers[0]?.server.start();
    await until("a to come back", async () => (await agents(front))["a-agent"], 20_000);
    expect(await agents(front)).toEqual(ALL);
  });

  test("a front door restarted while a peer is down still lists it, as unreachable", async ({ box }) => {
    const certs = pki(box);
    const peers = [await startPeer(box, certs, "a"), await startPeer(box, certs, "b")];
    const front = await box.server(frontSettings(certs, peers));
    await peers[0]?.server.kill9();
    await front.restart("SIGKILL");
    expect(await agents(front)).toEqual({ ...ALL, "a-agent": false });
    await peers[0]?.server.start();
    await until("a to come back", async () => (await agents(front))["a-agent"], 20_000);
  });

  test("SIGTERM stops a front door with peers, and a peer with a front door attached", async ({ box }) => {
    const certs = pki(box);
    const peer = await startPeer(box, certs, "a");
    const front = await box.server(frontSettings(certs, [peer]));
    expect(await peer.server.stop()).toEqual({ code: 0, signal: null });
    expect(await front.stop()).toEqual({ code: 0, signal: null });
  });

  test("SIGTERM stops a peer while a connection to it is still in its TLS handshake", async ({ box }) => {
    const certs = pki(box);
    const peer = await startPeer(box, certs, "a");
    const socket = connect(peer.port, "127.0.0.1");
    socket.on("error", () => {});
    await new Promise((resolve) => socket.once("connect", resolve));
    expect(await hello(certs, peer.port, certs.client)).toBe(200);
    expect(await peer.server.stop()).toEqual({ code: 0, signal: null });
    socket.destroy();
  });
});
