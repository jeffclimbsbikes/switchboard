import type { Server } from "node:http";
import type { Config } from "./config.js";
import type { AccountsService } from "./core/accounts.js";
import type { SessionManager } from "./core/sessions.js";
import type { Db } from "./db.js";
import { createHttpApp } from "./http/server.js";
import { createMcpServer } from "./mcp/server.js";
import { splitListen } from "./net.js";
import { FederatedAccounts } from "./peer/accounts.js";
import type { Federation } from "./peer/federation.js";
import { createPeerServer, type PeerServer } from "./peer/server.js";

export interface Listeners {
  /** The MCP, OAuth and dashboard listener; absent when `[http] enabled = false`. */
  http?: Server;
  /** The mutual-TLS peer API; present when `[peer_server]` is configured. */
  peer?: PeerServer;
  peerPort?: number;
  close(): Promise<void>;
}

/** Opens what the config asks for: the HTTP listener (unless disabled) and the peer listener. */
export async function openListeners(opts: {
  config: Config;
  db: Db;
  manager: SessionManager;
  federation?: Federation | undefined;
  accounts: AccountsService;
  log?: (line: string) => void;
}): Promise<Listeners> {
  const { config, db, manager, federation, accounts } = opts;
  const log = opts.log ?? (() => {});
  const core = federation ?? manager;
  let peer: PeerServer | undefined;
  let peerPort: number | undefined;
  if (config.peer_server) {
    peer = createPeerServer({ config, manager, accounts });
    peerPort = (await peer.listen()).port;
    log(`peer API on https://${config.peer_server.listen} (mutual TLS)`);
  }
  let http: Server | undefined;
  if (config.http.enabled) {
    const app = createHttpApp({
      config,
      db,
      createMcpServer: () => createMcpServer(core, { maxWaitMs: config.max_wait }),
      dashboard: core,
      accounts: federation ? new FederatedAccounts(accounts, federation) : accounts,
    });
    const { host, port } = splitListen(config.listen);
    http = await new Promise<Server>((resolve, reject) => {
      const server = app.listen(port, host, () => resolve(server));
      server.once("error", reject);
    });
    log(`listening on http://${config.listen} (auth: ${config.auth.login})`);
  } else {
    log("http disabled: only the peer API is listening");
  }
  return {
    ...(http && { http }),
    ...(peer && { peer }),
    ...(peerPort !== undefined && { peerPort }),
    async close() {
      http?.close();
      await peer?.close();
    },
  };
}
