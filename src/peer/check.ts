import { X509Certificate } from "node:crypto";
import { readFileSync } from "node:fs";
import type { Config } from "../config.js";
import { VERSION } from "../mcp/server.js";
import type { AgentInfo, WorkspaceInfo } from "../types.js";
import { PeerClient, PeerNetworkError } from "./client.js";
import { PEER_PROTOCOL, type PeerHello } from "./protocol.js";

export const CERT_WARN_DAYS = 30;
const DAY_MS = 86_400_000;

/** One warning per configured certificate that is expired or expires within 30 days (or cannot be read). */
export function certWarnings(config: Config, now: Date = new Date()): string[] {
  const certs = [
    ...(config.peer_server ? [{ label: "peer_server", file: config.peer_server.cert }] : []),
    ...config.peers.map((p) => ({ label: `peer ${p.id}`, file: p.cert })),
  ];
  const out: string[] = [];
  for (const { label, file } of certs) {
    let notAfter: Date;
    try {
      notAfter = new Date(new X509Certificate(readFileSync(file)).validTo);
    } catch (err) {
      out.push(`${label}: cannot read certificate ${file}: ${err instanceof Error ? err.message : err}`);
      continue;
    }
    const days = Math.floor((notAfter.getTime() - now.getTime()) / DAY_MS);
    if (days < 0) out.push(`${label}: certificate ${file} expired on ${notAfter.toISOString().slice(0, 10)}`);
    else if (days <= CERT_WARN_DAYS) {
      out.push(
        `${label}: certificate ${file} expires in ${days} day(s) (${notAfter.toISOString().slice(0, 10)})`,
      );
    }
  }
  return out;
}

export interface PeerCheck {
  ok: boolean;
  lines: string[];
}

/** Asks each configured peer for hello, agents and workspaces and reports what it finds. */
export async function checkPeers(config: Config): Promise<PeerCheck> {
  const lines: string[] = [];
  let ok = true;
  const agentIds = new Set(Object.keys(config.agents));
  const workspaceIds = new Set(Object.keys(config.workspaces));
  const known = new Set<string>();
  let complete = true;
  for (const peer of config.peers) {
    known.add(peer.id);
    let client: PeerClient;
    try {
      client = new PeerClient(peer);
    } catch (err) {
      ok = false;
      complete = false;
      lines.push(
        `peer ${peer.id}: ✗ cannot read its certificate files: ${err instanceof Error ? err.message : err}`,
      );
      continue;
    }
    try {
      const hello = await client.call<PeerHello>("GET", "hello", { timeoutMs: 5_000 });
      if (hello.protocol !== PEER_PROTOCOL) {
        ok = false;
        complete = false;
        lines.push(
          `peer ${peer.id}: ✗ version mismatch (it speaks peer protocol ${hello.protocol}, this side ${PEER_PROTOCOL}; switchboard ${hello.version} vs ${VERSION})`,
        );
        continue;
      }
      const [agents, workspaces] = await Promise.all([
        client.call<AgentInfo[]>("GET", "agents", { timeoutMs: 5_000 }),
        client.call<WorkspaceInfo[]>("GET", "workspaces", { timeoutMs: 5_000 }),
      ]);
      const dropped: string[] = [];
      for (const a of agents) {
        if (agentIds.has(a.id)) dropped.push(`agent ${a.id}`);
        else {
          agentIds.add(a.id);
          known.add(a.id);
        }
      }
      for (const w of workspaces) {
        if (workspaceIds.has(w.id)) dropped.push(`workspace ${w.id}`);
        else workspaceIds.add(w.id);
      }
      lines.push(
        `peer ${peer.id}: ✓ ${peer.url} (switchboard ${hello.version}${hello.version === VERSION ? "" : `, this side ${VERSION}`}; ${agents.length} agent(s), ${workspaces.length} workspace(s))`,
      );
      if (dropped.length) {
        lines.push(`peer ${peer.id}: ! dropped, the id is already served elsewhere: ${dropped.join(", ")}`);
      }
    } catch (err) {
      ok = false;
      complete = false;
      if (err instanceof PeerNetworkError && err.kind === "tls") {
        lines.push(`peer ${peer.id}: ✗ TLS refused (${err.message})`);
      } else {
        lines.push(`peer ${peer.id}: ✗ unreachable (${err instanceof Error ? err.message : err})`);
      }
    } finally {
      client.close();
    }
  }
  if (complete && config.peers.length > 0) {
    for (const [email, u] of Object.entries(config.users)) {
      for (const id of [...(u.agents ?? [])]) {
        if (!agentIds.has(id) && !known.has(id))
          lines.push(`users.${email}: ! agent "${id}" is not served anywhere`);
      }
      for (const id of u.workspaces ?? []) {
        if (!workspaceIds.has(id) && !known.has(id)) {
          lines.push(`users.${email}: ! workspace "${id}" is not served anywhere`);
        }
      }
    }
  }
  return { ok, lines };
}
