import type { Config } from "../config.js";
import { SwitchboardError } from "../core/api.js";
import { SessionStore } from "../core/store.js";
import type { Db } from "../db.js";
import type { AgentInfo, SessionState } from "../types.js";
import { PeerClient } from "./client.js";
import type { PeerHello } from "./protocol.js";

const MOVABLE: SessionState[] = ["parked", "idle", "failed", "closed"];

export interface ImportReport {
  moved: string[];
  skipped: { name: string; state: SessionState; reason: string }[];
  failed: { name: string; error: string }[];
}

/**
 * Moves this machine's sessions of agents a peer now serves (rows, events, queued messages) to that peer, then
 * deletes them here once the peer confirms. Only parked, idle, failed and closed sessions move. Run it with the
 * service stopped: it writes the service's database directly.
 */
export async function importSessions(opts: {
  config: Config;
  db: Db;
  peerId: string;
  dryRun: boolean;
}): Promise<ImportReport> {
  const peer = opts.config.peers.find((p) => p.id === opts.peerId);
  if (!peer) {
    throw new Error(
      `no peer called ${opts.peerId}; configured: ${opts.config.peers.map((p) => p.id).join(", ") || "none"}`,
    );
  }
  const client = new PeerClient(peer);
  try {
    const hello = await client.call<PeerHello>("GET", "hello");
    if (!opts.dryRun && !hello.capabilities.includes("import")) {
      throw new Error(
        `${peer.id} does not accept imports; set allow_import = true in its [peer_server] and restart it`,
      );
    }
    const served = new Set((await client.call<AgentInfo[]>("GET", "agents")).map((a) => a.id));
    const store = new SessionStore(opts.db);
    const report: ImportReport = { moved: [], skipped: [], failed: [] };
    for (const row of store.list().filter((r) => served.has(r.agent))) {
      if (!MOVABLE.includes(row.state) || store.runningSubagents(row.name) > 0) {
        report.skipped.push({
          name: row.name,
          state: row.state,
          reason: `${row.state}; try again when it is done`,
        });
        continue;
      }
      if (opts.dryRun) {
        report.moved.push(row.name);
        continue;
      }
      try {
        const bundle = store.bundle(row.name);
        await client.call("POST", "import", { body: bundle, timeoutMs: 60_000 });
        store.remove(row.name);
        report.moved.push(row.name);
      } catch (err) {
        report.failed.push({
          name: row.name,
          error: `${err instanceof Error ? err.message : err}${err instanceof SwitchboardError ? ` (${err.code})` : ""}`,
        });
      }
    }
    return report;
  } finally {
    client.close();
  }
}
