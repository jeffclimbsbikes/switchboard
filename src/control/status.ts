import type { Config } from "../config.js";
import { oneLine } from "../core/activity.js";
import { VERSION } from "../mcp/server.js";
import type { PendingRequest, SessionState, StatusRow } from "../types.js";

export interface StatusSource {
  /** Whether a service manager runs this engine (`SWITCHBOARD_SERVICE=1`). */
  service: boolean;
  rows(): StatusRow[];
  peers(): { id: string; reachable: boolean; reason?: string }[];
  draining(): boolean;
}

export interface StatusSession extends Omit<StatusRow, "pending"> {
  question?: string;
}

export interface Status {
  api: 1;
  version: string;
  pid: number;
  startedAt: string;
  service: boolean;
  state: "running" | "finishing";
  dashboardUrl: string | null;
  counts: { working: number; needsYou: number; idle: number };
  sessions: StatusSession[];
  peers: { id: string; reachable: boolean; reason?: string }[];
}

const ACTIVE: SessionState[] = ["starting", "working", "waiting"];

function question(pending: PendingRequest): string {
  return oneLine(pending.kind === "question" ? (pending.questions[0]?.question ?? "") : pending.summary);
}

function dashboardUrl(config: Config): string | null {
  if (!config.http.enabled) return null;
  return `${(config.public_url ?? `http://${config.listen}`).replace(/\/+$/, "")}/dashboard`;
}

export function statusReader(config: Config, source: StatusSource): () => Status {
  const startedAt = new Date(Date.now() - process.uptime() * 1000).toISOString();
  return () => {
    const rows = source.rows();
    const count = (...states: SessionState[]) => rows.filter((r) => states.includes(r.state)).length;
    const rank = (r: StatusRow) => (r.state === "waiting" ? 0 : 1);
    const sessions = rows
      .filter((r) => ACTIVE.includes(r.state))
      .sort((a, b) => rank(a) - rank(b) || a.since.localeCompare(b.since) || a.name.localeCompare(b.name))
      .map(({ pending, ...r }) => ({
        ...r,
        ...(r.state === "waiting" && pending && { question: question(pending) }),
      }));
    return {
      api: 1,
      version: VERSION,
      pid: process.pid,
      startedAt,
      service: source.service,
      state: source.draining() ? "finishing" : "running",
      dashboardUrl: dashboardUrl(config),
      counts: {
        working: count("starting", "working"),
        needsYou: count("waiting"),
        idle: count("idle"),
      },
      sessions,
      peers: source.peers().map(({ id, reachable, reason }) => ({
        id,
        reachable,
        ...(!reachable && { reason: reason ?? "not answering" }),
      })),
    };
  };
}

export function describeStatus(s: Status): string {
  const lines = [
    `switchboard ${s.version} ${s.state} (pid ${s.pid})${s.dashboardUrl ? ` · ${s.dashboardUrl}` : ""}`,
    `${s.counts.needsYou} need you · ${s.counts.working} working · ${s.counts.idle} idle`,
  ];
  for (const x of s.sessions) {
    const where = x.host ? ` on ${x.host}` : "";
    lines.push(
      `  ${x.name}  ${x.state}  ${x.agent}${where}  ${x.title}${x.question ? ` — ${x.question}` : ""}`,
    );
  }
  for (const p of s.peers) {
    lines.push(`peer ${p.id}: ${p.reachable ? "answering" : `not answering (${p.reason})`}`);
  }
  return lines.join("\n");
}
