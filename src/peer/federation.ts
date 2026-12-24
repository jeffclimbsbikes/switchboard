import { mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { Config } from "../config.js";
import { withHostDefaults } from "../config.js";
import type { Account } from "../core/accounts.js";
import {
  type Caller,
  type DashboardApi,
  type SessionManagerApi,
  type StartInput,
  type StopMode,
  SwitchboardError,
} from "../core/api.js";
import { pickName } from "../core/names.js";
import { type Notifier, nullNotifier } from "../core/notifier.js";
import { canSee, normalizeEmail, resolveAccess } from "../core/policy.js";
import type { SessionManager } from "../core/sessions.js";
import type {
  AgentInfo,
  DashboardAgent,
  DashboardSession,
  DashboardSessionDetail,
  DashboardSnapshot,
  HistoryEntry,
  HistoryQuery,
  HistoryResult,
  ModelInfo,
  RefreshReport,
  SendResult,
  SessionState,
  SessionSummary,
  SessionView,
  SubagentCounts,
  UsageSnapshot,
  WaitResult,
  WorkspaceInfo,
} from "../types.js";
import { type NetworkFailure, PeerClient, PeerNetworkError } from "./client.js";
import { parseEventId } from "./events.js";
import { PEER_PROTOCOL, type PeerHello } from "./protocol.js";

const enc = encodeURIComponent;
const PEER_GRANT = "peer:";
const REFRESH_MS = 30_000;
const SESSIONS_DEBOUNCE_MS = 1_000;
const PROBE_EVERY_MS = 3_000;
const PROBE_TIMEOUT_MS = 2_000;
const HISTORY_BUDGET_MS = 2_000;
const WAIT_SLACK_MS = 5_000;
const START_ATTEMPTS = 6;
const RECONNECT_MIN_MS = 1_000;
const RECONNECT_MAX_MS = 15_000;
const NO_SUBAGENTS: SubagentCounts = { running: 0, total: 0 };

export interface FederationOptions {
  config: Config;
  local: SessionManager;
  notifier?: Notifier;
  refreshMs?: number;
  /** Where each peer's last good view is kept, so its agents still list after a restart while it is down. */
  cacheDir?: string;
}

interface PeerUsage {
  usage: UsageSnapshot;
  hint?: string;
}

interface PeerCache {
  agents: AgentInfo[];
  workspaces: WorkspaceInfo[];
  sessions: DashboardSession[];
  accounts: Account[];
}

class PeerState {
  reachable = false;
  failure?: NetworkFailure | "version";
  reason?: string;
  agents: AgentInfo[] = [];
  workspaces: WorkspaceInfo[] = [];
  sessions: DashboardSession[] = [];
  accounts: Account[] = [];
  usage?: PeerUsage;
  hello?: PeerHello;
  lastEventId?: string;
  lastN = 0;
  probedAt = 0;
  backoff = RECONNECT_MIN_MS;
  stream?: { close(): void };
  reconnect?: NodeJS.Timeout;
  sessionsTimer?: NodeJS.Timeout;
  sessionsDue = 0;
  constructor(readonly client: PeerClient) {}
  get id(): string {
    return this.client.id;
  }
}

function isExecuting(state: SessionState, subagents: SubagentCounts): boolean {
  return state === "working" || state === "starting" || subagents.running > 0;
}

function unreachable(id: string): SwitchboardError {
  return new SwitchboardError(
    `${id} is not answering; its sessions keep running there and come back when it does.`,
    "unreachable",
  );
}

/**
 * The front door: lists the agents, workspaces and sessions of this machine and of its peers as one, and routes
 * each call to the local manager or to the peer that owns the agent or session. Per-user rules are applied
 * here, before anything is forwarded. Peer data is cached (kept fresh by each peer's event stream and a
 * periodic full refresh) so the listing methods stay synchronous.
 */
export class Federation implements SessionManagerApi, DashboardApi {
  readonly history?: (input: HistoryQuery, caller?: Caller) => Promise<HistoryResult>;
  private readonly config: Config;
  private readonly local: SessionManager;
  private readonly notifier: Notifier;
  private readonly peers: PeerState[];
  private readonly refreshMs: number;
  private readonly cacheDir: string | undefined;
  private timer: NodeJS.Timeout | undefined;
  private stopped = false;

  constructor(options: FederationOptions) {
    this.config = options.config;
    this.local = options.local;
    this.notifier = options.notifier ?? nullNotifier;
    this.refreshMs = options.refreshMs ?? REFRESH_MS;
    this.cacheDir = options.cacheDir;
    this.peers = options.config.peers.map((p) => new PeerState(new PeerClient(p)));
    for (const peer of this.peers) this.loadCache(peer);
    if (this.local.history || this.peers.length > 0) {
      this.history = (input, caller) => this.searchHistory(input, caller);
    }
  }

  /** Reaches every peer once (each bounded by its timeout), then keeps them fresh. */
  async connectPeers(): Promise<void> {
    await Promise.all(this.peers.map((p) => this.pull(p)));
    for (const peer of this.peers) this.connect(peer);
    this.timer = setInterval(() => {
      for (const peer of this.peers) void this.pull(peer);
    }, this.refreshMs);
    this.timer.unref();
  }

  /** Refreshes every peer's cached view now. */
  async refreshPeers(): Promise<void> {
    await Promise.all(this.peers.map((p) => this.pull(p)));
  }

  halt(): void {
    this.stopped = true;
    clearInterval(this.timer);
    for (const peer of this.peers) {
      clearTimeout(peer.reconnect);
      clearTimeout(peer.sessionsTimer);
      peer.stream?.close();
      peer.client.close();
    }
  }

  async shutdown(): Promise<void> {
    this.halt();
    await this.local.shutdown();
  }

  /** Peers with whether each is answering; for diagnostics. */
  status(): { id: string; reachable: boolean; reason?: string }[] {
    return this.peers.map((p) => ({
      id: p.id,
      reachable: p.reachable,
      ...(p.reason && { reason: p.reason }),
    }));
  }

  /** Agents and workspaces dropped because another machine already serves that id. */
  problems(): string[] {
    const out: string[] = [];
    for (const peer of this.peers) {
      const view = this.view(peer);
      for (const a of view.droppedAgents)
        out.push(`agent "${a}" of ${peer.id} is dropped: that id is already served elsewhere`);
      for (const w of view.droppedWorkspaces) {
        out.push(`workspace "${w}" of ${peer.id} is dropped: that id is already used elsewhere`);
      }
    }
    return [...out, ...this.scopeProblems()];
  }

  // ---- cache ---------------------------------------------------------------------------------------------

  private cacheFile(peer: PeerState): string | undefined {
    return this.cacheDir ? join(this.cacheDir, `${peer.id}.json`) : undefined;
  }

  private loadCache(peer: PeerState): void {
    const file = this.cacheFile(peer);
    if (!file) return;
    try {
      const cache = JSON.parse(readFileSync(file, "utf8")) as Partial<PeerCache>;
      peer.agents = cache.agents ?? [];
      peer.workspaces = cache.workspaces ?? [];
      peer.sessions = cache.sessions ?? [];
      peer.accounts = cache.accounts ?? [];
    } catch {}
  }

  private saveCache(peer: PeerState): void {
    const file = this.cacheFile(peer);
    if (!file || !this.cacheDir) return;
    try {
      mkdirSync(this.cacheDir, { recursive: true });
      const cache: PeerCache = {
        agents: peer.agents,
        workspaces: peer.workspaces,
        sessions: peer.sessions,
        accounts: peer.accounts,
      };
      writeFileSync(`${file}.tmp`, JSON.stringify(cache), { mode: 0o600 });
      renameSync(`${file}.tmp`, file);
    } catch {}
  }

  private markDown(peer: PeerState, err: unknown): void {
    const kind = err instanceof PeerNetworkError ? err.kind : "other";
    const reason = err instanceof Error ? err.message : String(err);
    if (peer.reachable || peer.reason !== reason) {
      console.error(`switchboard: peer ${peer.id} is not answering (${kind}): ${reason}`);
    }
    peer.reachable = false;
    peer.failure = kind;
    peer.reason = reason;
  }

  private markUp(peer: PeerState): void {
    if (peer.reachable) return;
    peer.reachable = true;
    delete peer.failure;
    delete peer.reason;
    void this.pull(peer);
  }

  /** Full refresh of one peer's cached view. */
  private async pull(peer: PeerState): Promise<void> {
    try {
      const hello = await peer.client.call<PeerHello>("GET", "hello");
      if (hello.protocol !== PEER_PROTOCOL) {
        peer.reachable = false;
        peer.failure = "version";
        peer.reason = `speaks peer protocol ${hello.protocol}, this side ${PEER_PROTOCOL}`;
        return;
      }
      const [agents, workspaces, sessions, usage, accounts] = await Promise.all([
        peer.client.call<AgentInfo[]>("GET", "agents"),
        peer.client.call<WorkspaceInfo[]>("GET", "workspaces"),
        peer.client.call<DashboardSession[]>("GET", "sessions"),
        peer.client.call<PeerUsage>("GET", "usage"),
        peer.client.call<Account[]>("GET", "accounts"),
      ]);
      peer.hello = hello;
      peer.agents = agents;
      peer.workspaces = workspaces;
      peer.sessions = sessions;
      peer.usage = usage;
      peer.accounts = accounts;
      peer.reachable = true;
      delete peer.failure;
      delete peer.reason;
      this.saveCache(peer);
    } catch (err) {
      this.markDown(peer, err);
    }
  }

  private async refreshSessions(peer: PeerState): Promise<void> {
    try {
      peer.sessions = await peer.client.call<DashboardSession[]>("GET", "sessions");
      peer.reachable = true;
    } catch (err) {
      this.markDown(peer, err);
    }
  }

  private scheduleSessions(peer: PeerState, delay = SESSIONS_DEBOUNCE_MS): void {
    if (this.stopped) return;
    const due = Date.now() + delay;
    if (peer.sessionsTimer && peer.sessionsDue <= due) return;
    clearTimeout(peer.sessionsTimer);
    peer.sessionsDue = due;
    peer.sessionsTimer = setTimeout(() => {
      peer.sessionsTimer = undefined;
      void this.refreshSessions(peer);
    }, delay);
    peer.sessionsTimer.unref();
  }

  private connect(peer: PeerState): void {
    if (this.stopped) return;
    peer.stream = peer.client.stream(peer.lastEventId, {
      onOpen: () => {
        peer.backoff = RECONNECT_MIN_MS;
        void this.pull(peer);
      },
      onEvent: (e) => this.onStreamEvent(peer, e),
      onClose: (err) => {
        peer.stream = undefined;
        if (err) this.markDown(peer, err);
        if (this.stopped) return;
        peer.reconnect = setTimeout(() => this.connect(peer), peer.backoff);
        peer.reconnect.unref();
        peer.backoff = Math.min(peer.backoff * 2, RECONNECT_MAX_MS);
      },
    });
  }

  private onStreamEvent(peer: PeerState, e: { id?: string; type: string; data: string }): void {
    if (e.type === "resync") {
      void this.pull(peer);
      return;
    }
    if (e.type !== "session") return;
    if (e.id) {
      const next = parseEventId(e.id);
      const prev = peer.lastEventId ? parseEventId(peer.lastEventId) : undefined;
      if (next && prev && next.boot === prev.boot && next.n <= prev.n) return;
      peer.lastEventId = e.id;
    }
    let change: {
      name: string;
      state: SessionState;
      updatedAt: string;
      owner?: string;
      attention?: { kind: "done" | "waiting" | "failed"; text: string };
    };
    try {
      change = JSON.parse(e.data);
    } catch {
      return;
    }
    peer.reachable = true;
    const row = peer.sessions.find((s) => s.name === change.name);
    if (row) {
      row.state = change.state;
      row.updatedAt = change.updatedAt;
      if (change.owner) row.owner = change.owner;
    }
    this.scheduleSessions(peer, change.attention ? 0 : SESSIONS_DEBOUNCE_MS);
    if (change.attention) {
      const owner = change.owner ?? row?.owner;
      const chat =
        owner && Object.hasOwn(this.config.users, owner) ? this.config.users[owner]?.notify_chat : undefined;
      this.notifier
        .notify({
          session: this.displayName(peer, change.name),
          kind: change.attention.kind,
          text: change.attention.text,
          ...(chat && { chat }),
        })
        .catch(() => {});
    }
  }

  // ---- views ---------------------------------------------------------------------------------------------

  private peerById(id: string): PeerState | undefined {
    return this.peers.find((p) => p.id === id);
  }

  /** What a peer serves, minus ids that another machine (this one, or an earlier peer) already serves. */
  private view(peer: PeerState) {
    const takenAgents = new Set(Object.keys(this.config.agents));
    const takenWorkspaces = new Set(Object.keys(this.config.workspaces));
    for (const other of this.peers) {
      if (other === peer) break;
      for (const a of this.view(other).agents) takenAgents.add(a.id);
      for (const w of this.view(other).workspaces) takenWorkspaces.add(w.id);
    }
    return {
      agents: peer.agents.filter((a) => !takenAgents.has(a.id)),
      workspaces: peer.workspaces.filter((w) => !takenWorkspaces.has(w.id)),
      droppedAgents: peer.agents.filter((a) => takenAgents.has(a.id)).map((a) => a.id),
      droppedWorkspaces: peer.workspaces.filter((w) => takenWorkspaces.has(w.id)).map((w) => w.id),
    };
  }

  private rules(caller: Caller | undefined) {
    const access = resolveAccess(this.config, caller);
    const email = normalizeEmail(caller?.email);
    const user = email && Object.hasOwn(this.config.users, email) ? this.config.users[email] : undefined;
    const taken = {
      agents: this.itemIds("agents"),
      workspaces: this.itemIds("workspaces"),
    };
    const allows = (list: string[] | undefined, kind: keyof typeof taken, peer: PeerState, id: string) =>
      !user ||
      list === undefined ||
      list.includes(id) ||
      list.includes(`${PEER_GRANT}${peer.id}`) ||
      (list.includes(peer.id) && !taken[kind].has(peer.id));
    return {
      access,
      agent: (peer: PeerState, id: string) => allows(user?.agents, "agents", peer, id),
      workspace: (peer: PeerState, id: string) => allows(user?.workspaces, "workspaces", peer, id),
    };
  }

  /** Every agent or workspace id served by this machine or any peer, whether or not it is listed. */
  private itemIds(kind: "agents" | "workspaces"): Set<string> {
    const ids = new Set(Object.keys(this.config[kind]));
    for (const peer of this.peers) for (const item of peer[kind]) ids.add(item.id);
    return ids;
  }

  /** Per-user list entries that name a peer ambiguously or wrongly. */
  private scopeProblems(): string[] {
    const out: string[] = [];
    const peerIds = new Set(this.peers.map((p) => p.id));
    for (const [email, user] of Object.entries(this.config.users)) {
      for (const kind of ["agents", "workspaces"] as const) {
        const taken = this.itemIds(kind);
        const noun = kind === "agents" ? "agent" : "workspace";
        for (const entry of user[kind] ?? []) {
          if (entry.startsWith(PEER_GRANT)) {
            if (!peerIds.has(entry.slice(PEER_GRANT.length)))
              out.push(`users."${email}".${kind}: "${entry}" names no configured peer`);
          } else if (peerIds.has(entry)) {
            out.push(
              taken.has(entry)
                ? `users."${email}".${kind}: "${entry}" is both a peer id and a ${noun} id; it grants only the ${noun}. Use "${PEER_GRANT}${entry}" to grant everything on the peer`
                : `users."${email}".${kind}: bare peer id "${entry}" is deprecated; use "${PEER_GRANT}${entry}"`,
            );
          }
        }
      }
    }
    return out;
  }

  private localNames(): Set<string> {
    return new Set(this.local.list(undefined, {}).map((s) => s.session));
  }

  private displayName(peer: PeerState, name: string, local = this.localNames()): string {
    if (local.has(name)) return `${name}@${peer.id}`;
    for (const other of this.peers) {
      if (other === peer) break;
      if (other.sessions.some((s) => s.name === name)) return `${name}@${peer.id}`;
    }
    return name;
  }

  private peerAgents(peer: PeerState, caller: Caller | undefined): AgentInfo[] {
    const rules = this.rules(caller);
    const workspaces = new Set(this.peerWorkspaces(peer, caller).map((w) => w.id));
    return this.view(peer)
      .agents.filter((a) => rules.agent(peer, a.id))
      .map(({ workspace, ...a }) => ({
        ...a,
        host: peer.id,
        ...(workspace && workspaces.has(workspace) && { workspace }),
        ...(!peer.reachable && { unreachable: true as const }),
        default: a.id === rules.access.defaultAgent,
      }));
  }

  private peerWorkspaces(peer: PeerState, caller: Caller | undefined): WorkspaceInfo[] {
    const rules = this.rules(caller);
    return withHostDefaults(
      this.view(peer)
        .workspaces.filter((w) => rules.workspace(peer, w.id))
        .map((w) => ({
          ...w,
          host: peer.id,
          ...(!peer.reachable && { unreachable: true as const }),
        })),
    );
  }

  private visibleSessions(peer: PeerState, caller: Caller | undefined): DashboardSession[] {
    const { access } = this.rules(caller);
    return peer.sessions.filter((s) => canSee(access, s.owner));
  }

  agents(caller?: Caller): AgentInfo[] {
    return [...this.local.agents(caller), ...this.peers.flatMap((p) => this.peerAgents(p, caller))];
  }

  workspaces(caller?: Caller): WorkspaceInfo[] {
    return [...this.local.workspaces(caller), ...this.peers.flatMap((p) => this.peerWorkspaces(p, caller))];
  }

  private summary(peer: PeerState, row: DashboardSession, local: Set<string>): SessionSummary {
    const { name, owner: _owner, ...view } = row;
    return {
      session: this.displayName(peer, name, local),
      agent: view.agent,
      workspace: view.workspace,
      title: view.title,
      state: view.state,
      createdAt: view.createdAt,
      updatedAt: view.updatedAt,
      ...(view.queued && { queued: view.queued }),
      ...(row.lastActivity && { lastActivity: row.lastActivity }),
      ...(row.pending && { pending: row.pending }),
      subagents: row.subagents ?? NO_SUBAGENTS,
      ...(!peer.reachable && { unreachable: true as const }),
    };
  }

  list(filter: { state?: SessionState } = {}, caller?: Caller): SessionSummary[] {
    const local = this.localNames();
    const remote = this.peers.flatMap((peer) =>
      this.visibleSessions(peer, caller)
        .filter((s) => !filter.state || s.state === filter.state)
        .map((s) => this.summary(peer, s, local)),
    );
    return [...this.local.list(filter, caller), ...remote].sort((a, b) =>
      a.createdAt === b.createdAt ? 0 : a.createdAt < b.createdAt ? -1 : 1,
    );
  }

  usageHint(caller?: Caller): string | undefined {
    const lines = [
      this.local.usageHint(caller),
      ...this.peers.flatMap((peer) => {
        const hint = peer.usage?.hint;
        const used = this.peerAgents(peer, caller).length > 0;
        return hint && used && peer.reachable ? [`${peer.id}: ${hint}`] : [];
      }),
    ].filter(Boolean);
    return lines.length ? lines.join(" ") : undefined;
  }

  touchUsage(): void {
    this.local.touchUsage();
  }

  snapshot(caller?: Caller): DashboardSnapshot {
    const snap = this.local.snapshot(caller);
    const { access } = this.rules(caller);
    const local = this.localNames();
    const agents: DashboardAgent[] = [...snap.agents];
    const catalog: Record<string, ModelInfo[]> = { ...snap.catalog };
    const workspaces = [...snap.workspaces];
    const sessions = [...snap.sessions];
    const counts = { ...snap.counts, byState: { ...snap.counts.byState } };
    const usage: UsageSnapshot = {
      ...snap.usage,
      agents: [...snap.usage.agents],
      sessions: [...snap.usage.sessions],
    };
    for (const peer of this.peers) {
      const visible = this.visibleSessions(peer, caller);
      const names = new Map(visible.map((s) => [s.name, this.displayName(peer, s.name, local)]));
      const shown = visible.map((s) => {
        const { owner, ...rest } = s;
        return {
          ...rest,
          name: names.get(s.name) as string,
          ...(!access.restricted && owner && { owner }),
          ...(!peer.reachable && { unreachable: true as const }),
        };
      });
      for (const a of this.peerAgents(peer, caller)) {
        const { models, ...info } = a;
        if (models) catalog[a.id] = models;
        const liveSessions = shown.filter((s) => s.live && s.agent === a.id).map((s) => s.name);
        agents.push({ ...info, defaultOverridden: false, live: liveSessions.length, liveSessions });
      }
      workspaces.push(...this.peerWorkspaces(peer, caller));
      sessions.push(...shown);
      for (const s of visible) {
        counts.total++;
        counts.byState[s.state]++;
        if (s.live) counts.live++;
        if (isExecuting(s.state, s.subagents)) counts.executing++;
        counts.subagentsRunning += s.subagents.running;
      }
      const remote = peer.usage?.usage;
      if (remote) {
        const ids = new Set(this.peerAgents(peer, caller).map((a) => a.id));
        usage.agents.push(...remote.agents.filter((a) => ids.has(a.agent)));
        usage.sessions.push(
          ...remote.sessions
            .filter((s) => names.has(s.name))
            .map((s) => ({ ...s, name: names.get(s.name) as string })),
        );
        if (!usage.claude && remote.claude && ids.size > 0) usage.claude = remote.claude;
        if (!usage.ollama && remote.ollama && ids.size > 0) usage.ollama = remote.ollama;
      }
    }
    return { ...snap, agents, catalog, workspaces, sessions, counts, usage };
  }

  setDefaultModel(agent: string, model: string | null, caller?: Caller): AgentInfo {
    if (
      !(agent in this.config.agents) &&
      this.peers.some((p) => this.view(p).agents.some((a) => a.id === agent))
    ) {
      throw new SwitchboardError(
        `The ${agent} agent runs on another machine; change its default model there.`,
        "bad_input",
      );
    }
    return this.local.setDefaultModel(agent, model, caller);
  }

  // ---- routing -------------------------------------------------------------------------------------------

  /** The peer a session lives on, or undefined for a local one (or one the caller may not see). */
  private resolve(
    session: string,
    caller: Caller | undefined,
  ): { peer: PeerState; name: string; row?: DashboardSession } | undefined {
    const { access } = this.rules(caller);
    let peer: PeerState | undefined;
    let name = session;
    const at = session.lastIndexOf("@");
    if (at > 0) {
      peer = this.peerById(session.slice(at + 1));
      if (peer) name = session.slice(0, at);
    }
    if (!peer) {
      if (this.localNames().has(session)) return undefined;
      peer = this.peers.find((p) => p.sessions.some((s) => s.name === session));
    }
    if (!peer) return undefined;
    const row = peer.sessions.find((s) => s.name === name);
    if (row ? !canSee(access, row.owner) : access.restricted) return undefined;
    return { peer, name, ...(row && { row }) };
  }

  private async ensureUp(peer: PeerState): Promise<void> {
    if (peer.reachable) return;
    if (Date.now() - peer.probedAt >= PROBE_EVERY_MS) {
      peer.probedAt = Date.now();
      try {
        await peer.client.call("GET", "hello", { timeoutMs: PROBE_TIMEOUT_MS });
        this.markUp(peer);
        return;
      } catch (err) {
        this.markDown(peer, err);
      }
    }
    throw unreachable(peer.id);
  }

  private async forward<T>(peer: PeerState, call: () => Promise<T>): Promise<T> {
    await this.ensureUp(peer);
    try {
      return await call();
    } catch (err) {
      if (err instanceof PeerNetworkError) {
        this.markDown(peer, err);
        throw unreachable(peer.id);
      }
      throw err;
    }
  }

  /** Remember what a peer just told us about a session, and show it under its display name. */
  private adopt<T extends SessionView>(peer: PeerState, view: T): T {
    const row = peer.sessions.find((s) => s.name === view.session);
    if (row) {
      row.state = view.state;
      row.updatedAt = view.updatedAt;
      row.title = view.title;
      if (view.queued) row.queued = view.queued;
      else delete row.queued;
    }
    return { ...view, session: this.displayName(peer, view.session) };
  }

  // ---- calls ---------------------------------------------------------------------------------------------

  async start(input: StartInput, caller?: Caller): Promise<SessionView> {
    const rules = this.rules(caller);
    const agentId = input.agent ?? rules.access.defaultAgent;
    const workspaces = this.workspaces(caller);
    if (agentId in this.config.agents) {
      const named = input.workspace ? workspaces.find((w) => w.id === input.workspace) : undefined;
      if (named?.host && this.peerById(named.host)) {
        throw new SwitchboardError(
          `The ${agentId} agent runs on this machine, but workspace ${named.id} is on ${named.host}.`,
          "bad_input",
        );
      }
      return this.local.start(input, caller);
    }
    const found = this.peers
      .map((peer) => ({ peer, agent: this.peerAgents(peer, caller).find((a) => a.id === agentId) }))
      .find((f) => f.agent);
    if (!found?.agent) {
      throw new SwitchboardError(
        `There is no agent called ${agentId}. Available: ${this.agents(caller)
          .map((a) => a.id)
          .join(", ")}.`,
        "not_found",
      );
    }
    const { peer, agent } = found;
    const where = `on ${peer.id}`;
    const usable = workspaces.filter((w) => w.host === peer.id);
    const named = input.workspace ? workspaces.find((w) => w.id === input.workspace) : undefined;
    if (input.workspace && !named) {
      throw new SwitchboardError(
        `There is no workspace called ${input.workspace}. Available: ${workspaces.map((w) => w.id).join(", ")}.`,
        "not_found",
      );
    }
    if (named && named.host !== peer.id) {
      throw new SwitchboardError(
        `The ${agentId} agent runs ${where}, but workspace ${named.id} is ${named.host ? `on ${named.host}` : "on this machine"}. Workspaces for ${agentId}: ${usable.map((w) => w.id).join(", ") || "none"}.`,
        "bad_input",
      );
    }
    const agentDefault = agent.workspace ? usable.find((w) => w.id === agent.workspace) : undefined;
    const workspace = named ?? agentDefault ?? usable.find((w) => w.default) ?? usable[0];
    if (!workspace) {
      throw new SwitchboardError(
        `The ${agentId} agent runs ${where}, and there is no workspace ${where}. Available: ${workspaces.map((w) => w.id).join(", ")}.`,
        "not_found",
      );
    }
    const email = normalizeEmail(caller?.email);
    const tried = new Set<string>();
    for (let attempt = 0; attempt < START_ATTEMPTS; attempt++) {
      const known = new Set([
        ...this.localNames(),
        ...this.peers.flatMap((p) => p.sessions.map((s) => s.name)),
        ...tried,
      ]);
      const name = pickName(known);
      try {
        const view = await this.forward(peer, () =>
          peer.client.call<SessionView>("POST", "start", {
            body: {
              prompt: input.prompt,
              agent: agentId,
              workspace: workspace.id,
              name,
              ...(input.attachments?.length && { attachments: input.attachments }),
              ...(input.model && { model: input.model }),
              ...(input.title && { title: input.title }),
              ...(email && { on_behalf_of: email }),
            },
          }),
        );
        peer.sessions.push({
          ...view,
          name: view.session,
          cwd: workspace.path,
          live: true,
          activity: [],
          subagents: NO_SUBAGENTS,
          ...(email && { owner: email }),
        } as DashboardSession);
        return { ...view, session: this.displayName(peer, view.session) };
      } catch (err) {
        if (err instanceof SwitchboardError && err.code === "name_taken") {
          tried.add(name);
          this.scheduleSessions(peer);
          continue;
        }
        throw err;
      }
    }
    throw new SwitchboardError(`Could not find a free session name on ${peer.id}; try again.`, "busy");
  }

  async send(
    session: string,
    message: string,
    caller?: Caller,
    opts: { now?: boolean; attachments?: SessionManagerSendOptions["attachments"] } = {},
  ): Promise<SendResult> {
    const t = this.resolve(session, caller);
    if (!t) return this.local.send(session, message, caller, opts);
    const result = await this.forward(t.peer, () =>
      t.peer.client.call<SendResult>("POST", `sessions/${enc(t.name)}/send`, {
        body: {
          message,
          ...(opts.now && { now: true }),
          ...(opts.attachments?.length && { attachments: opts.attachments }),
        },
      }),
    );
    return this.adopt(t.peer, result);
  }

  async respond(session: string, requestId: string, answer: string, caller?: Caller): Promise<SessionView> {
    const t = this.resolve(session, caller);
    if (!t) return this.local.respond(session, requestId, answer, caller);
    const view = await this.forward(t.peer, () =>
      t.peer.client.call<SessionView>("POST", `sessions/${enc(t.name)}/respond`, {
        body: { request: requestId, answer },
      }),
    );
    return this.adopt(t.peer, view);
  }

  async wait(
    session: string,
    opts: { cursor?: number; maxWaitMs?: number } = {},
    caller?: Caller,
  ): Promise<WaitResult> {
    const t = this.resolve(session, caller);
    if (!t) return this.local.wait(session, opts, caller);
    const maxWaitMs = opts.maxWaitMs ?? this.config.max_wait;
    const result = await this.forward(t.peer, () =>
      t.peer.client.call<WaitResult>("GET", `sessions/${enc(t.name)}/wait`, {
        query: { cursor: opts.cursor, max_wait_ms: maxWaitMs },
        timeoutMs: maxWaitMs + WAIT_SLACK_MS,
      }),
    );
    const row = t.peer.sessions.find((s) => s.name === t.name);
    if (row) row.state = result.state;
    return { ...result, session: this.displayName(t.peer, t.name) };
  }

  async stop(session: string, mode: StopMode, caller?: Caller): Promise<SessionView> {
    const t = this.resolve(session, caller);
    if (!t) return this.local.stop(session, mode, caller);
    const view = await this.forward(t.peer, () =>
      t.peer.client.call<SessionView>("POST", `sessions/${enc(t.name)}/stop`, { body: { mode } }),
    );
    return this.adopt(t.peer, view);
  }

  async refresh(session: string, caller?: Caller): Promise<SessionView> {
    const t = this.resolve(session, caller);
    if (!t) return this.local.refresh(session, caller);
    const view = await this.forward(t.peer, () =>
      t.peer.client.call<SessionView>("POST", `sessions/${enc(t.name)}/refresh`, { body: {} }),
    );
    return this.adopt(t.peer, view);
  }

  async refreshAll(caller?: Caller): Promise<RefreshReport> {
    const report = await this.local.refreshAll(caller);
    const { access } = this.rules(caller);
    const local = this.localNames();
    for (const peer of this.peers) {
      if (this.visibleSessions(peer, caller).length === 0) continue;
      const display = (name: string) => this.displayName(peer, name, local);
      if (!peer.reachable) {
        for (const s of this.visibleSessions(peer, caller).filter((s) => s.state !== "closed")) {
          report.skipped.push({
            session: display(s.name),
            state: s.state,
            reason: `${peer.id} is not answering`,
          });
        }
        continue;
      }
      if (!access.restricted) {
        try {
          const remote = await this.forward(peer, () =>
            peer.client.call<RefreshReport>("POST", "refresh-all", { body: {} }),
          );
          report.refreshed.push(...remote.refreshed.map((v) => ({ ...v, session: display(v.session) })));
          report.skipped.push(...remote.skipped.map((s) => ({ ...s, session: display(s.session) })));
        } catch (err) {
          report.skipped.push({
            session: peer.id,
            state: "idle",
            reason: err instanceof Error ? err.message : String(err),
          });
        }
        continue;
      }
      for (const s of this.visibleSessions(peer, caller)) {
        if (s.state === "closed") continue;
        const skip = (reason: string) =>
          report.skipped.push({ session: display(s.name), state: s.state, reason });
        if (s.state !== "idle") {
          skip(s.state === "parked" ? "no process running; it starts fresh on the next send" : "busy");
          continue;
        }
        try {
          report.refreshed.push(await this.refresh(display(s.name), caller));
        } catch (err) {
          skip(err instanceof Error ? err.message : String(err));
        }
      }
    }
    return report;
  }

  async detail(
    session: string,
    opts: { since?: number; limit?: number } = {},
    caller?: Caller,
  ): Promise<DashboardSessionDetail> {
    const t = this.resolve(session, caller);
    if (!t) return this.local.detail(session, opts, caller);
    const { access } = this.rules(caller);
    const detail = await this.forward(t.peer, () =>
      t.peer.client.call<DashboardSessionDetail>("GET", `sessions/${enc(t.name)}/detail`, {
        query: { since: opts.since, limit: opts.limit },
      }),
    );
    if (!canSee(access, detail.session.owner)) {
      return this.local.detail(session, opts, caller);
    }
    const { owner, ...rest } = detail.session;
    return {
      ...detail,
      session: {
        ...rest,
        name: this.displayName(t.peer, t.name),
        ...(!access.restricted && owner && { owner }),
      },
    };
  }

  // ---- history -------------------------------------------------------------------------------------------

  private async searchHistory(input: HistoryQuery, caller?: Caller): Promise<HistoryResult> {
    const rules = this.rules(caller);
    const limit = Math.min(Math.max(1, Math.trunc(input.limit ?? 10)), 50);
    const asked = input.session ? this.resolve(input.session, caller) : undefined;
    if (input.session && !asked && this.localNames().has(input.session))
      return this.localHistory(input, caller);
    const targets = asked ? [asked.peer] : this.peers;
    const local = this.localNames();
    const body = {
      ...(input.query && { query: input.query }),
      ...(input.session && { session: asked ? asked.name : input.session }),
      limit,
      ...(rules.access.restricted && rules.access.email && { restrict_to: rules.access.email }),
    };
    const down: string[] = [];
    const answers = await Promise.all(
      targets.map(async (peer) => {
        if (!peer.reachable) {
          down.push(peer.id);
          return undefined;
        }
        try {
          return {
            peer,
            result: await peer.client.call<HistoryResult>("POST", "history", {
              body,
              timeoutMs: HISTORY_BUDGET_MS,
            }),
          };
        } catch (err) {
          if (err instanceof PeerNetworkError) {
            this.markDown(peer, err);
            down.push(peer.id);
          }
          return undefined;
        }
      }),
    );
    if (asked) {
      const answer = answers[0];
      if (!answer) throw unreachable(asked.peer.id);
      const entries = answer.result.entries.map((e) => this.remoteEntry(answer.peer, e, local));
      return { ...answer.result, entries };
    }
    const own = await this.localHistory(input, caller).catch((err: unknown) => {
      if (input.session && err instanceof SwitchboardError && err.code === "not_found") return undefined;
      throw err;
    });
    const found = answers.flatMap((a) => (a ? [a] : []));
    if (input.session) {
      const hit = found.find((a) => a.result.summary !== undefined || a.result.entries.length > 0);
      if (own) return own;
      if (hit)
        return {
          ...hit.result,
          entries: hit.result.entries.map((e) => this.remoteEntry(hit.peer, e, local)),
        };
      if (down.length) throw unreachable(down[0] as string);
      throw new SwitchboardError(`There is no past session called ${input.session}.`, "not_found");
    }
    const entries = [
      ...(own?.entries ?? []),
      ...found.flatMap((a) => a.result.entries.map((e) => this.remoteEntry(a.peer, e, local))),
    ]
      .sort((a, b) => (a.updated < b.updated ? 1 : a.updated > b.updated ? -1 : 0))
      .slice(0, limit);
    return { entries, ...(down.length && { unreachable: down.sort() }) };
  }

  private localHistory(input: HistoryQuery, caller?: Caller): Promise<HistoryResult> {
    return this.local.history
      ? this.local.history(input, caller)
      : this.local.historyFor(
          input,
          this.rules(caller).access.restricted ? this.rules(caller).access.email : undefined,
        );
  }

  private remoteEntry(peer: PeerState, e: HistoryEntry, local: Set<string>): HistoryEntry {
    const { path: _path, ...rest } = e;
    return e.state === "live" ? { ...rest, session: this.displayName(peer, e.session, local) } : rest;
  }

  // ---- accounts ------------------------------------------------------------------------------------------

  /** Every peer's login accounts as `<peer>:<id>`. */
  peerAccounts(): Account[] {
    return this.peers.flatMap((peer) =>
      peer.accounts.map((a) => ({
        ...a,
        id: `${peer.id}:${a.id}`,
        peer: peer.id,
        agents: a.agents.filter((id) => this.view(peer).agents.some((x) => x.id === id)),
      })),
    );
  }

  client(peerId: string): PeerClient {
    const peer = this.peerById(peerId);
    if (!peer) throw new SwitchboardError(`There is no peer called ${peerId}.`, "not_found");
    return peer.client;
  }

  /** Runs `call` against the peer's client, mapping network failures to `unreachable`. */
  async onPeer<T>(peerId: string, call: (client: PeerClient) => Promise<T>): Promise<T> {
    const peer = this.peerById(peerId);
    if (!peer) throw new SwitchboardError(`There is no peer called ${peerId}.`, "not_found");
    return this.forward(peer, () => call(peer.client));
  }
}

type SessionManagerSendOptions = NonNullable<Parameters<SessionManagerApi["send"]>[3]>;
