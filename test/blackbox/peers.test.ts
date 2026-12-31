import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { request } from "node:https";
import { join } from "node:path";
import { describe, expect } from "vitest";
import { type Box, call, freePort, type Server, test, until } from "./harness.js";

const openssl = (...args: string[]) => execFileSync("openssl", args, { stdio: "pipe" });
const EC = [
  "-newkey",
  "ec",
  "-pkeyopt",
  "ec_paramgen_curve:prime256v1",
  "-pkeyopt",
  "ec_param_enc:named_curve",
  "-nodes",
];

function authority(dir: string, name: string) {
  const ca = { cert: join(dir, `${name}.crt`), key: join(dir, `${name}.key`) };
  openssl("req", "-x509", "-sha256", ...EC, "-keyout", ca.key, "-out", ca.cert, "-subj", `/CN=${name}`);
  return ca;
}

function issue(dir: string, name: string, ca: { cert: string; key: string }, usage: string) {
  const file = (ext: string) => join(dir, `${name}.${ext}`);
  writeFileSync(
    file("ext"),
    `subjectAltName=IP:127.0.0.1\nextendedKeyUsage=${usage}\nbasicConstraints=CA:FALSE\n`,
  );
  openssl("req", "-new", ...EC, "-keyout", file("key"), "-out", file("csr"), "-subj", `/CN=${name}`);
  openssl(
    ...["x509", "-req", "-sha256", "-days", "3", "-in", file("csr"), "-CA", ca.cert, "-CAkey", ca.key],
    ...["-CAcreateserial", "-out", file("crt"), "-extfile", file("ext")],
  );
  return { cert: file("crt"), key: file("key") };
}

function pki(box: Box) {
  const dir = box.dir("pki");
  const ca = authority(dir, "peer-ca");
  return {
    ca: ca.cert,
    server: issue(dir, "server", ca, "serverAuth"),
    client: issue(dir, "client", ca, "clientAuth"),
    rogue: issue(dir, "rogue", authority(dir, "other-ca"), "clientAuth"),
  };
}

type Pki = ReturnType<typeof pki>;

async function startPeer(box: Box, certs: Pki, id: string) {
  const port = await freePort();
  const server = await box.server({
    state_dir: box.dir(`${id}-state`),
    http: { enabled: false },
    agents: { [`${id}-agent`]: { driver: "claude", description: `runs on ${id}`, default: true } },
    workspaces: { [`${id}-ws`]: box.dir(`${id}-ws`) },
    peer_server: {
      listen: `127.0.0.1:${port}`,
      cert: certs.server.cert,
      key: certs.server.key,
      client_ca: certs.ca,
    },
  });
  return { id, port, server };
}

const frontSettings = (certs: Pki, peers: { id: string; port: number }[], identity = certs.client) => ({
  peers: peers.map((p) => ({
    id: p.id,
    url: `https://127.0.0.1:${p.port}`,
    ca: certs.ca,
    cert: identity.cert,
    key: identity.key,
    timeout: "2s",
  })),
});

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
});
