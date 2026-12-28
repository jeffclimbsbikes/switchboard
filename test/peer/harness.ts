import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { type Config, parseConfig } from "../../src/config.js";
import { AccountsService } from "../../src/core/accounts.js";
import type { Notification, Notifier } from "../../src/core/notifier.js";
import { SessionManager } from "../../src/core/sessions.js";
import { openDb } from "../../src/db.js";
import { FakeDriver } from "../../src/drivers/fake.js";
import { Federation } from "../../src/peer/federation.js";
import { createPeerServer, type PeerServer } from "../../src/peer/server.js";

export const HAS_OPENSSL = spawnSync("openssl", ["version"]).status === 0;
if (!HAS_OPENSSL) console.warn("peer tests skipped: the openssl CLI is not installed");

export const FAKE_LOGIN = resolve("test/fixtures/fake-claude-login.mjs");

export interface Pki {
  dir: string;
  ca: string;
  server: { cert: string; key: string };
  client: { cert: string; key: string };
  /** A client certificate from a CA the peer does not trust. */
  rogue: { cert: string; key: string; ca: string };
  /** A client certificate that expires in 10 days. */
  soon: { cert: string; key: string };
}

const openssl = (...args: string[]) => execFileSync("openssl", args, { stdio: "pipe" });

function authority(dir: string, name: string) {
  openssl(
    "req",
    "-x509",
    "-sha256",
    "-newkey",
    "ec",
    "-pkeyopt",
    "ec_paramgen_curve:prime256v1",
    "-pkeyopt",
    "ec_param_enc:named_curve",
    "-nodes",
    "-keyout",
    join(dir, `${name}.key`),
    "-out",
    join(dir, `${name}.crt`),
    "-subj",
    `/CN=${name}`,
    "-days",
    "3",
  );
  return { cert: join(dir, `${name}.crt`), key: join(dir, `${name}.key`) };
}

function issue(
  dir: string,
  name: string,
  ca: { cert: string; key: string },
  usage: string,
  san: string,
  days = 3,
) {
  const key = join(dir, `${name}.key`);
  const csr = join(dir, `${name}.csr`);
  const cert = join(dir, `${name}.crt`);
  const ext = join(dir, `${name}.ext`);
  writeFileSync(ext, `subjectAltName=${san}\nextendedKeyUsage=${usage}\nbasicConstraints=CA:FALSE\n`);
  openssl(
    "req",
    "-new",
    "-newkey",
    "ec",
    "-pkeyopt",
    "ec_paramgen_curve:prime256v1",
    "-pkeyopt",
    "ec_param_enc:named_curve",
    "-nodes",
    "-keyout",
    key,
    "-out",
    csr,
    "-subj",
    `/CN=${name}`,
  );
  openssl(
    "x509",
    "-req",
    // LibreSSL (macOS) signs with SHA-1 by default, which Node rejects.
    "-sha256",
    "-in",
    csr,
    "-CA",
    ca.cert,
    "-CAkey",
    ca.key,
    "-CAcreateserial",
    "-out",
    cert,
    "-days",
    String(days),
    "-extfile",
    ext,
  );
  return { cert, key };
}

export function makePki(): Pki {
  const dir = mkdtempSync(join(tmpdir(), "sb-pki-"));
  const ca = authority(dir, "peer-ca");
  const other = authority(dir, "other-ca");
  return {
    dir,
    ca: ca.cert,
    server: issue(dir, "server", ca, "serverAuth", "IP:127.0.0.1"),
    client: issue(dir, "client", ca, "clientAuth", "DNS:front-door"),
    rogue: { ...issue(dir, "rogue", other, "clientAuth", "DNS:rogue"), ca: other.cert },
    soon: issue(dir, "soon", ca, "clientAuth", "DNS:front-door", 10),
  };
}

export const dropPki = (pki: Pki) => rmSync(pki.dir, { recursive: true, force: true });

export interface Peer {
  manager: SessionManager;
  server: PeerServer;
  port: number;
  url: string;
  workspace: string;
  notes: Notification[];
  close(): Promise<void>;
}

export interface PeerOptions {
  allowImport?: boolean;
  http?: boolean;
  agents?: Record<string, unknown>;
  ringSize?: number;
}

/** A real peer server (mutual TLS, ephemeral port on loopback) over a manager with the fake driver. */
export async function startPeer(pki: Pki, opts: PeerOptions = {}): Promise<Peer> {
  const workspace = mkdtempSync(join(tmpdir(), "sb-peer-ws-"));
  mkdirSync(join(workspace, "sub"));
  const config = parseConfig({
    agents: opts.agents ?? { remote: { driver: "fake", description: "runs on the peer", default: true } },
    workspaces: { work: workspace, other: { path: join(workspace, "sub") } },
    max_wait: 500,
    http: { enabled: opts.http ?? true },
    peer_server: {
      listen: "127.0.0.1:0",
      cert: pki.server.cert,
      key: pki.server.key,
      client_ca: pki.ca,
      allow_import: opts.allowImport ?? false,
    },
  });
  const notes: Notification[] = [];
  const notifier: Notifier = {
    async notify(n) {
      notes.push(n);
    },
  };
  const manager = new SessionManager({
    config,
    db: openDb(":memory:"),
    drivers: Object.fromEntries(Object.keys(config.agents).map((id) => [id, new FakeDriver()])),
    notifier,
  });
  const accounts = new AccountsService({
    config,
    env: { ...process.env, CLAUDE_CONFIG_DIR: join(workspace, ".claude-home") },
  });
  const server = createPeerServer({ config, manager, accounts });
  const { port } = await server.listen();
  return {
    manager,
    server,
    port,
    url: `https://127.0.0.1:${port}`,
    workspace,
    notes,
    async close() {
      await server.close();
      await manager.shutdown();
      accounts.close();
      rmSync(workspace, { recursive: true, force: true });
    },
  };
}

export interface FrontDoor {
  config: Config;
  local: SessionManager;
  federation: Federation;
  notes: Notification[];
  close(): Promise<void>;
}

export function frontConfig(
  pki: Pki,
  peers: { id: string; url: string }[],
  extra: Record<string, unknown> = {},
) {
  return parseConfig({
    agents: { local: { driver: "fake", default: true } },
    workspaces: { main: "/tmp" },
    max_wait: 500,
    peers: peers.map((p) => ({
      ...p,
      ca: pki.ca,
      cert: pki.client.cert,
      key: pki.client.key,
    })),
    ...extra,
  });
}

export async function startFrontDoor(
  pki: Pki,
  peers: { id: string; url: string }[],
  extra: Record<string, unknown> = {},
  cacheDir?: string,
): Promise<FrontDoor> {
  const config = frontConfig(pki, peers, extra);
  const notes: Notification[] = [];
  const notifier: Notifier = {
    async notify(n) {
      notes.push(n);
    },
  };
  const local = new SessionManager({
    config,
    db: openDb(":memory:"),
    drivers: { local: new FakeDriver() },
    notifier,
  });
  const federation = new Federation({ config, local, notifier, ...(cacheDir && { cacheDir }) });
  await federation.connectPeers();
  return {
    config,
    local,
    federation,
    notes,
    async close() {
      federation.halt();
      await local.shutdown();
    },
  };
}

export const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

export async function until(check: () => boolean | Promise<boolean>, ms = 5_000): Promise<void> {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await check()) return;
    await sleep(25);
  }
  throw new Error("condition not reached in time");
}
