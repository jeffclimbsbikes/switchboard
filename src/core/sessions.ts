import {
  agentDefaultModel,
  agentModels,
  archiveDir,
  type Config,
  workspaces as configWorkspaces,
  withHostDefaults,
} from "../config.js";
import type { Db } from "../db.js";
import type { AgentSession, Driver, DriverEvent } from "../drivers/driver.js";
import type {
  AgentInfo,
  DashboardAgent,
  DashboardSession,
  DashboardSessionDetail,
  DashboardSnapshot,
  HistoryQuery,
  HistoryResult,
  ModelInfo,
  RefreshReport,
  SendResult,
  SessionState,
  SessionSummary,
  SessionView,
  StatusRow,
  SubagentCounts,
  WaitResult,
  WorkspaceInfo,
} from "../types.js";
import { condenseActivity, describeRequest } from "./activity.js";
import { resolveAnswer } from "./answers.js";
import {
  type Caller,
  type DashboardApi,
  type SessionManagerApi,
  type StartInput,
  type StopMode,
  SwitchboardError,
} from "./api.js";
import { ArchiveService } from "./archive.js";
import {
  type AttachmentInput,
  type AttachmentOptions,
  type AttachmentTarget,
  attachmentNote,
  saveAttachments,
} from "./attachments.js";
import { HistoryService } from "./history.js";
import { type AgentProcess, attended, endLeftovers } from "./leftovers.js";
import { pickName } from "./names.js";
import { type Notifier, nullNotifier } from "./notifier.js";
import { type Access, canSee, resolveAccess } from "./policy.js";
import type { PriceBook } from "./pricing.js";
import type { BenchSource } from "./rankings.js";
import {
  type QueuedRow,
  type SessionBundle,
  type SessionRow,
  SessionStore,
  type StoredEvent,
} from "./store.js";
import { UsageService } from "./usage.js";

export interface SessionManagerOptions {
  config: Config;
  db: Db;
  drivers: Record<string, Driver>;
  notifier?: Notifier;
  now?: () => Date;
  usage?: UsageService;
  /** Live list prices for models with a `price_ref`; the caller starts it. Stopped on shutdown. */
  prices?: PriceBook;
  /** Rankings for models with an `arena` reference, `aa` slug or `tbench` name; the caller starts it. Stopped on shutdown. */
  bench?: BenchSource;
  /** How files for `run_as` and ssh agents are written, and which addresses downloads may reach (tests). */
  attachments?: AttachmentOptions & { sudoPath?: string; sshPath?: string };
}

interface Proc {
  name?: string;
  session?: AgentSession;
  dead: boolean;
  lastText?: string;
  parkTimer?: NodeJS.Timeout;
  nagTimer?: NodeJS.Timeout;
  launch?: LaunchInfo;
  /** What the agent was last asked, kept while the process has shown no sign of life. */
  turnText?: string;
  /** Set while a send-now waits for the interrupted turn to report that it ended. */
  cancelled?: () => void;
}

interface LaunchOptions {
  cwd: string;
  model?: string | undefined;
  resume?: string;
  priorCostUsd?: number;
  appendSystemPrompt?: string | undefined;
}

interface LaunchInfo {
  driver: Driver;
  opts: LaunchOptions;
  startedAt: number;
  started: boolean;
  retried: boolean;
}

type Waiter = () => void;

/** A session changed: what a peer's event stream carries. `attention` marks done, waiting and failed. */
export interface SessionChange {
  name: string;
  state: SessionState;
  updatedAt: string;
  owner?: string;
  attention?: { kind: "done" | "waiting" | "failed"; text: string };
}

const NAME_SHAPE = /^[a-z0-9][a-z0-9-]{0,39}$/;
const IMPORTABLE: SessionState[] = ["parked", "idle", "failed", "closed"];

const NOTE_CHARS = 300;
const LAUNCH_RETRY_WINDOW_MS = 10_000;
const DASHBOARD_CLOSED_SHOWN = 100;
const DASHBOARD_ACTIVITY_EVENTS = 60;
const DASHBOARD_EVENT_CAP = 500;
const DASHBOARD_FINISHED_SUBAGENTS = 20;
const DASHBOARD_TREE_SUBAGENTS = 8;
const NO_SUBAGENTS: SubagentCounts = { running: 0, total: 0 };
const DASHBOARD_QUEUE_CHARS = 300;
/** How long a restart lets running turns finish before interrupting them to continue afterwards. */
export const DRAIN_LIMIT_MS = 10 * 60_000;
const DRAIN_POLL_MS = 200;
const INTERRUPT_GRACE_MS = 10_000;
const CARRY_ON_NOTE =
  "Switchboard restarted while you were working, so your last turn was cut off. Any question or approval request you had pending was cancelled and background tasks may have stopped. Carry on where you left off; check what was already done before repeating steps.";
const REPEAT_NOTE =
  'Switchboard restarted before you acted on the message below, so it is sent again. As far as switchboard knows, nothing has been done for it yet; a reply such as "No response requested." above was added automatically. Do what it asks now, and check first if doing something twice would cause harm.';
const STATES: SessionState[] = ["starting", "working", "waiting", "idle", "parked", "failed", "closed"];

function isExecuting(state: SessionState, subagents: SubagentCounts): boolean {
  return state === "working" || state === "starting" || subagents.running > 0;
}

function carryOnLead(unanswered: string | undefined): string {
  if (unanswered === undefined) return CARRY_ON_NOTE;
  if (unanswered.startsWith(CARRY_ON_NOTE) || unanswered.startsWith(REPEAT_NOTE)) return unanswered;
  return `${REPEAT_NOTE}\n\n${unanswered}`;
}

function composeTurn(lead: string | undefined, messages: string[]): string {
  const body = messages.join("\n\n");
  if (lead) {
    return messages.length ? `${lead}\n\nMessages that arrived in the meantime, in order:\n\n${body}` : lead;
  }
  if (messages.length <= 1) return body;
  return `${messages.length} messages arrived while you were busy, in order:\n\n${body}`;
}

function truncate(text: string, max: number): string {
  return text.length > max ? `${text.slice(0, max - 1)}…` : text;
}

function unref(t: NodeJS.Timeout): NodeJS.Timeout {
  t.unref?.();
  return t;
}

export class SessionManager implements SessionManagerApi, DashboardApi {
  private readonly config: Config;
  private readonly drivers: Record<string, Driver>;
  private readonly notifier: Notifier;
  private readonly now: () => Date;
  private readonly attachmentOptions: NonNullable<SessionManagerOptions["attachments"]>;
  private readonly store: SessionStore;
  readonly usage: UsageService;
  readonly prices?: PriceBook;
  readonly bench?: BenchSource;
  readonly archive?: ArchiveService;
  /** Present only when `[archive]` is configured, so the `history` tool stays opt-in. */
  readonly history?: (input: HistoryQuery, caller?: Caller) => Promise<HistoryResult>;
  private readonly historyService: HistoryService;
  private readonly live = new Map<string, Proc>();
  private readonly waiters = new Map<string, Set<Waiter>>();
  private draining = false;
  private readonly changeListeners = new Set<(change: SessionChange) => void>();
  private readonly recovered: Promise<void>;

  private leftoversEnded: Promise<void> = Promise.resolve();
  /** Sessions recovery has yet to continue: messages to them are queued for it. Closing one takes it out. */
  private readonly recovering = new Set<string>();

  constructor(options: SessionManagerOptions) {
    this.config = options.config;
    this.drivers = options.drivers;
    this.notifier = options.notifier ?? nullNotifier;
    this.now = options.now ?? (() => new Date());
    this.attachmentOptions = { now: this.now, ...options.attachments };
    this.store = new SessionStore(options.db);
    this.store.onWrite = (name) => this.changed(name);
    this.prices = options.prices;
    this.bench = options.bench;
    this.usage = options.usage ?? new UsageService({ config: options.config, db: options.db, now: this.now });
    this.historyService = new HistoryService(options.config, options.db);
    if (options.config.archive) {
      this.archive = new ArchiveService({
        config: options.config,
        db: options.db,
        drivers: options.drivers,
        notifier: this.notifier,
        now: this.now,
        isLive: (name) => !!this.live.get(name)?.session,
      });
      this.history = (input, caller) => this.historyService.find(input, resolveAccess(this.config, caller));
    }
    this.recovered = this.recover();
  }

  /** Resolves once sessions cut off by the last stop have been continued (or could not be). */
  whenRecovered(): Promise<void> {
    return this.recovered;
  }

  get isDraining(): boolean {
    return this.draining;
  }

  /** Calls `listener` whenever a session's row changes, and with `attention` when it needs someone. Returns the unsubscribe. */
  onChange(listener: (change: SessionChange) => void): () => void {
    this.changeListeners.add(listener);
    return () => this.changeListeners.delete(listener);
  }

  private changed(name: string, attention?: SessionChange["attention"]): void {
    if (this.changeListeners.size === 0) return;
    const row = this.store.get(name);
    if (!row) return;
    const change: SessionChange = {
      name,
      state: row.state,
      updatedAt: row.updatedAt,
      ...(row.owner && { owner: row.owner }),
      ...(attention && { attention }),
    };
    for (const listener of [...this.changeListeners]) listener(change);
  }

  /** Every open session, as the control socket's status needs it. */
  statusRows(): StatusRow[] {
    return this.store
      .list()
      .filter((r) => r.state !== "closed")
      .map((r) => ({
        name: r.name,
        title: r.title,
        agent: r.agent,
        state: r.state,
        since: r.stateSince ?? r.updatedAt,
        ...(r.pending && { pending: r.pending }),
      }));
  }

  /** Every session as the dashboard lists it, owners included; for a peer's front door, which applies its own access rules. */
  dashboardSessions(): DashboardSession[] {
    const access = resolveAccess(this.config, {});
    const counts = this.store.subagentCounts();
    const queues = this.store.queueCounts();
    const rows = this.store.list();
    const shown = rows.filter((r) => r.state !== "closed");
    const closed = rows.filter((r) => r.state === "closed").slice(-DASHBOARD_CLOSED_SHOWN);
    return [...shown, ...closed].map((row) =>
      this.dashboardSession(row, access, row.state !== "closed", counts, queues),
    );
  }

  /** Search past work with the visibility of `restrictTo` (an owner's email), or of everyone when omitted. */
  async historyFor(input: HistoryQuery, restrictTo?: string): Promise<HistoryResult> {
    const access = restrictTo
      ? { ...resolveAccess(this.config, {}), restricted: true, email: restrictTo }
      : resolveAccess(this.config, {});
    return this.historyService.find(input, access);
  }

  exportSession(name: string): SessionBundle | undefined {
    return this.store.bundle(name);
  }

  /**
   * Adopts a session moved from another switchboard: parked, idle, failed or closed ones only. The agent and
   * workspace must be configured here; the session resumes on its next send with the same conversation.
   */
  importSession(bundle: SessionBundle): SessionView {
    const { row } = bundle;
    const text = (v: unknown) => typeof v === "string" && v.length > 0;
    if (
      !row ||
      !["name", "agent", "workspace", "title", "createdAt", "updatedAt"].every((k) =>
        text((row as never)[k]),
      ) ||
      !Array.isArray(bundle.events) ||
      !Array.isArray(bundle.queue)
    ) {
      throw new SwitchboardError("That is not a session bundle.", "bad_input");
    }
    if (!IMPORTABLE.includes(row.state)) {
      throw new SwitchboardError(
        `${row.name} is ${row.state}; only idle, parked, failed or closed sessions move.`,
      );
    }
    if (!NAME_SHAPE.test(row.name)) throw new SwitchboardError(`${row.name} is not a valid session name.`);
    if (this.store.get(row.name)) {
      throw new SwitchboardError(`A session called ${row.name} already exists here.`, "name_taken");
    }
    if (!this.config.agents[row.agent]) {
      throw new SwitchboardError(`This machine has no agent called ${row.agent}.`, "not_found");
    }
    const workspace = configWorkspaces(this.config).find((w) => w.id === row.workspace && !w.host);
    if (!workspace) {
      throw new SwitchboardError(`This machine has no workspace called ${row.workspace}.`, "not_found");
    }
    const { carryOn: _carryOn, ...rest } = row;
    this.store.insertBundle({
      ...bundle,
      row: { ...rest, cwd: workspace.path, state: row.state === "idle" ? "parked" : row.state },
    });
    return this.view(row.name);
  }

  agents(caller?: Caller): AgentInfo[] {
    const access = resolveAccess(this.config, caller);
    const overrides = this.store.agentDefaults();
    const allowedWorkspaces = new Set(this.workspaces(caller).map((w) => w.id));
    return Object.entries(this.config.agents)
      .filter(([id]) => access.agents.includes(id))
      .map(([id, a]) => {
        const override = overrides.get(id);
        const defaultWorkspace = allowedWorkspaces.has(a.workspace ?? "") ? a.workspace : undefined;
        const model = agentDefaultModel(a, override);
        const models = agentModels(a, {
          ...(override && { override }),
          ...(this.prices && { prices: this.prices }),
          ...(this.bench && { bench: this.bench }),
        });
        return {
          id,
          driver: a.driver,
          ...(model ? { model } : {}),
          ...(a.description ? { description: a.description } : {}),
          ...("host" in a && a.host ? { host: a.host } : {}),
          ...(defaultWorkspace ? { workspace: defaultWorkspace } : {}),
          ...(models.length ? { models } : {}),
          default: id === access.defaultAgent,
        };
      });
  }

  setDefaultModel(agentId: string, model: string | null, caller?: Caller): AgentInfo {
    const access = resolveAccess(this.config, caller);
    if (access.restricted) {
      throw new SwitchboardError(
        "Only an unrestricted user can change an agent's default model.",
        "forbidden",
      );
    }
    const agent = this.config.agents[agentId];
    if (!agent) {
      throw new SwitchboardError(
        `There is no agent called ${agentId}. Available: ${Object.keys(this.config.agents).join(", ")}.`,
        "not_found",
      );
    }
    const catalog = agent.models ?? [];
    if (catalog.length === 0) {
      throw new SwitchboardError(`The ${agentId} agent has no model catalog to choose from.`, "bad_input");
    }
    if (model === null || model === agentDefaultModel(agent)) {
      this.store.clearAgentDefault(agentId);
    } else if (catalog.some((m) => m.id === model)) {
      this.store.setAgentDefault(agentId, model, this.stamp(), access.email);
    } else {
      throw new SwitchboardError(
        `The ${agentId} agent has no model called ${model}. Choose one of: ${catalog.map((m) => m.id).join(", ")}.`,
        "bad_input",
      );
    }
    return this.agents(caller).find((a) => a.id === agentId) as AgentInfo;
  }

  usageHint(caller?: Caller): string | undefined {
    const drivers = this.agents(caller).map((a) => a.driver);
    return this.usage.hint({
      claude: drivers.includes("claude"),
      ollama: drivers.includes("acp"),
    });
  }

  touchUsage(): void {
    this.usage.tick();
  }

  workspaces(caller?: Caller): WorkspaceInfo[] {
    const access = resolveAccess(this.config, caller);
    if (!access.restricted) return configWorkspaces(this.config);
    const allowed = configWorkspaces(this.config).filter((w) => access.workspaces.includes(w.id));
    return withHostDefaults(
      allowed.map((w) => ({ ...w, default: w.host ? w.default : w.id === access.defaultWorkspace })),
    );
  }

  snapshot(caller?: Caller): DashboardSnapshot {
    const access = resolveAccess(this.config, caller);
    const rows = this.store.list().filter((row) => canSee(access, row.owner));
    const byState = Object.fromEntries(STATES.map((s) => [s, 0])) as Record<SessionState, number>;
    for (const row of rows) byState[row.state]++;
    const counts = this.store.subagentCounts();
    const queues = this.store.queueCounts();
    const shown = rows.filter((r) => r.state !== "closed");
    const closed = rows.filter((r) => r.state === "closed").slice(-DASHBOARD_CLOSED_SHOWN);
    const sessions = [...shown, ...closed].map((row) =>
      this.dashboardSession(row, access, row.state !== "closed", counts, queues),
    );
    const visibleAgents = this.agents(caller);
    const catalog: Record<string, ModelInfo[]> = {};
    const agents: DashboardAgent[] = visibleAgents.map((a) => {
      const configured = this.config.agents[a.id];
      const liveSessions = sessions.filter((s) => s.live && s.agent === a.id).map((s) => s.name);
      const runAs =
        !access.restricted && configured && "run_as" in configured ? configured.run_as : undefined;
      const { models, ...info } = a;
      if (models) catalog[a.id] = models;
      const configDefault = configured ? agentDefaultModel(configured) : undefined;
      return {
        ...info,
        ...(runAs && { runAs }),
        ...(configDefault && { configDefault }),
        defaultOverridden: !!a.model && a.model !== configDefault,
        live: liveSessions.length,
        liveSessions,
      };
    });
    const drivers = visibleAgents.map((a) => a.driver);
    const archive = this.historyService.archiveSummary(access);
    return {
      viewer: { ...(access.email && { email: access.email }), restricted: access.restricted },
      agents,
      catalog,
      ...(this.bench && !this.bench.isEmpty && { benchmarks: { boards: this.bench.boards() } }),
      usage: this.usage.snapshot({
        agents: visibleAgents,
        rows,
        includeClaude: drivers.includes("claude"),
        includeOllama: drivers.includes("acp"),
      }),
      workspaces: this.workspaces(caller),
      sessions,
      ...(this.draining && { draining: true }),
      counts: {
        total: rows.length,
        live: sessions.filter((s) => s.live).length,
        maxLive: this.config.max_live_sessions,
        byState,
        executing: sessions.filter((s) => isExecuting(s.state, s.subagents)).length,
        subagentsRunning: sessions.reduce((n, s) => n + s.subagents.running, 0),
      },
      ...(archive && { archive }),
    };
  }

  detail(
    session: string,
    opts: { since?: number; limit?: number } = {},
    caller?: Caller,
  ): DashboardSessionDetail {
    const access = resolveAccess(this.config, caller);
    const row = this.require(session, access);
    const limit = Math.min(Math.max(1, opts.limit ?? DASHBOARD_EVENT_CAP), DASHBOARD_EVENT_CAP);
    const lastSeq = this.store.lastSeq(session);
    const page =
      opts.since === undefined
        ? this.store.lastEvents(session, limit)
        : this.store.eventsPage(session, Math.max(0, opts.since), limit);
    const first = page[0]?.seq;
    const last = page.at(-1)?.seq;
    return {
      session: this.dashboardSession(row, access, true),
      subagents: this.store.subagents(session, DASHBOARD_FINISHED_SUBAGENTS),
      queue: this.store
        .queue(session)
        .map((q) => ({ id: q.id, at: q.at, text: truncate(q.text, DASHBOARD_QUEUE_CHARS) })),
      events: page.map((e) => ({ seq: e.seq, at: e.at, event: e.data })),
      lastSeq,
      hasMore: last !== undefined && last < lastSeq,
      truncated: opts.since === undefined && first !== undefined && first > 1,
    };
  }

  private dashboardSession(
    row: SessionRow,
    access: Access,
    withActivity: boolean,
    counts: Map<string, SubagentCounts> = this.store.subagentCounts(),
    queues: Map<string, number> = this.store.queueCounts(),
  ): DashboardSession {
    const activity = withActivity
      ? condenseActivity(this.store.lastEvents(row.name, DASHBOARD_ACTIVITY_EVENTS).map((e) => e.data))
      : [];
    const { session: name, ...view } = this.viewOf(row, queues.get(row.name) ?? 0);
    const subagents = counts.get(row.name) ?? NO_SUBAGENTS;
    return {
      ...view,
      name,
      cwd: row.cwd,
      ...(row.model && { model: row.model }),
      ...(!access.restricted && row.owner && { owner: row.owner }),
      live: !!this.live.get(row.name)?.session,
      ...(row.stateSince && { stateSince: row.stateSince }),
      ...(row.lastActivity && { lastActivity: row.lastActivity }),
      activity,
      ...(row.pending && { pending: row.pending }),
      subagents,
      ...(subagents.running > 0 && {
        runningSubagents: this.store.subagents(row.name, 0).slice(0, DASHBOARD_TREE_SUBAGENTS),
      }),
    };
  }

  async start(input: StartInput, caller?: Caller): Promise<SessionView> {
    const access = resolveAccess(this.config, caller);
    if (this.draining) {
      throw new SwitchboardError(
        "switchboard is restarting and not starting new sessions. Try again in a minute; messages to existing sessions are queued.",
        "busy",
      );
    }
    const prompt = input.prompt?.trim();
    if (!prompt) throw new SwitchboardError("What should the agent do? The prompt is empty.", "bad_input");
    const agentId = input.agent ?? access.defaultAgent;
    const agent = access.agents.includes(agentId) ? this.config.agents[agentId] : undefined;
    if (!agent) {
      throw new SwitchboardError(
        `There is no agent called ${agentId}. Available: ${access.agents.join(", ")}.`,
        "not_found",
      );
    }
    const workspaces = this.workspaces(caller);
    const host = "host" in agent ? agent.host : undefined;
    const where = host ? `on ${host}` : "on this machine";
    const usable = workspaces.filter((w) => w.host === host);
    const named = input.workspace ? workspaces.find((w) => w.id === input.workspace) : undefined;
    if (input.workspace && !named) {
      throw new SwitchboardError(
        `There is no workspace called ${input.workspace}. Available: ${workspaces.map((w) => w.id).join(", ")}.`,
        "not_found",
      );
    }
    if (named && named.host !== host) {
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
    const driver = this.drivers[agentId];
    if (!driver) throw new SwitchboardError(`The ${agentId} agent is not available.`, "bad_input");
    const catalog = agentModels(agent);
    if (input.model && catalog.length > 0 && !catalog.some((m) => m.id === input.model)) {
      throw new SwitchboardError(
        `The ${agentId} agent has no model called ${input.model}. Choose one of: ${catalog.map((m) => m.id).join(", ")}.`,
        "bad_input",
      );
    }

    if (input.name !== undefined) {
      if (!NAME_SHAPE.test(input.name)) {
        throw new SwitchboardError(`${input.name} is not a valid session name.`, "bad_input");
      }
      if (this.store.get(input.name)) {
        throw new SwitchboardError(`A session called ${input.name} already exists.`, "name_taken");
      }
    }

    await this.ensureCapacity();

    const note = attachmentNote(await this.saveAttachments(agent, workspace.path, input.attachments));
    const name = input.name ?? pickName(this.store.names());
    const model = input.model ?? agentDefaultModel(agent, this.store.agentDefaults().get(agentId));
    const at = this.stamp();
    this.store.create({
      name,
      agent: agentId,
      workspace: workspace.id,
      cwd: workspace.path,
      ...(model && { model }),
      title: input.title?.trim() || prompt.split(/\s+/).slice(0, 6).join(" "),
      ...(access.email && { owner: access.email }),
      state: "starting",
      createdAt: at,
      updatedAt: at,
    });
    const hint = this.agentHint();
    await this.launch(name, driver, {
      cwd: workspace.path,
      model,
      appendSystemPrompt: this.systemPrompt(agent),
    });
    const text = `${prompt}${note}`;
    await this.beginTurn(name, text, agent.driver !== "claude" && hint ? `${hint}\n\n${text}` : text);
    return this.view(name);
  }

  async send(
    session: string,
    message: string,
    caller?: Caller,
    opts: { now?: boolean; attachments?: AttachmentInput[] } = {},
  ): Promise<SendResult> {
    await this.leftoversEnded;
    const access = resolveAccess(this.config, caller);
    const { agent, cwd } = this.require(session, access);
    const typed = message?.trim();
    if (!typed) throw new SwitchboardError("There is no message to send.", "bad_input");
    this.refuseClosed(session);
    const text = `${typed}${attachmentNote(await this.saveAttachments(this.config.agents[agent], cwd, opts.attachments))}`;
    const row = this.require(session, access);
    this.refuseClosed(session);
    if (this.draining || this.recovering.has(session)) return this.queueMessage(session, text);
    const proc = this.live.get(session);
    if (opts.now && (row.state === "working" || row.state === "waiting") && proc?.session) {
      return this.sendNow(session, text, proc);
    }
    const busy = row.state === "working" || row.state === "starting" || row.state === "waiting";
    if (busy || (!opts.now && this.store.runningSubagents(session) > 0))
      return this.queueMessage(session, text);
    if (row.state !== "idle" || !proc?.session) await this.resume(row);
    await this.deliverQueued(session, undefined, [text]);
    return { ...this.view(session), delivery: "sent" };
  }

  private async saveAttachments(
    agent: Config["agents"][string] | undefined,
    cwd: string,
    inputs: AttachmentInput[] | undefined,
  ) {
    if (!inputs?.length) return [];
    const { sudoPath, sshPath, ...options } = this.attachmentOptions;
    const host = agent && "host" in agent ? agent.host : undefined;
    const runAs = agent && "run_as" in agent ? agent.run_as : undefined;
    const target: AttachmentTarget = host
      ? { kind: "ssh", ssh: { host, ...(sshPath ? { sshPath } : {}) } }
      : runAs
        ? { kind: "runAs", run: { user: runAs, ...(sudoPath ? { sudoPath } : {}) } }
        : { kind: "local" };
    return saveAttachments(target, cwd, inputs, options);
  }

  private queueMessage(session: string, text: string): SendResult {
    const position = this.store.enqueue(session, text, this.stamp());
    this.wake(session);
    return { ...this.view(session), delivery: "queued", position };
  }

  private async sendNow(session: string, text: string, proc: Proc): Promise<SendResult> {
    const position = this.store.enqueue(session, text, this.stamp());
    const ended = new Promise<void>((resolve) => {
      proc.cancelled = resolve;
    });
    const state = () => this.store.get(session)?.state;
    try {
      await proc.session?.interrupt();
      if (state() === "working" || state() === "waiting") {
        let timer: NodeJS.Timeout | undefined;
        const grace = new Promise<void>((resolve) => {
          timer = unref(setTimeout(resolve, INTERRUPT_GRACE_MS));
        });
        await Promise.race([ended, grace]);
        clearTimeout(timer);
      }
    } catch (err) {
      this.append(session, { type: "note", text: `could not interrupt: ${messageOf(err)}` });
    } finally {
      proc.cancelled = undefined;
    }
    if (this.store.queueCount(session) === 0) return { ...this.view(session), delivery: "sent" };
    if (state() === "idle" && this.live.get(session)?.session && !this.draining) {
      await this.deliverQueued(session);
      return { ...this.view(session), delivery: "sent" };
    }
    return { ...this.view(session), delivery: "queued", position };
  }

  /** Sends everything queued plus `extra`, in order, as one turn. A failed start puts the queue back. */
  private async deliverQueued(session: string, lead?: string, extra: string[] = []): Promise<void> {
    if (!this.live.get(session)?.session) throw new SwitchboardError(`${session} is not running.`, "busy");
    const rows: QueuedRow[] = this.store.takeQueue(session);
    const messages = [...rows.map((r) => r.text), ...extra];
    if (!lead && messages.length === 0) return;
    try {
      await this.beginTurn(session, composeTurn(lead, messages));
    } catch (err) {
      this.store.restoreQueue(rows);
      throw err;
    }
  }

  private flushQueued(session: string): void {
    if (this.draining || !this.live.get(session)?.session) return;
    if (this.store.queueCount(session) === 0 || this.store.runningSubagents(session) > 0) return;
    if (this.store.get(session)?.state !== "idle") return;
    this.deliverQueued(session).catch((err) => {
      this.append(session, {
        type: "note",
        text: `queued messages could not be delivered: ${messageOf(err)}`,
      });
    });
  }

  async respond(session: string, requestId: string, answer: string, caller?: Caller): Promise<SessionView> {
    const row = this.require(session, resolveAccess(this.config, caller));
    const pending = row.pending;
    if (row.state !== "waiting" || !pending || pending.id !== requestId) {
      throw new SwitchboardError(
        `${session} has no pending request with that id${pending ? `; the current one is ${pending.id}` : ""}.`,
        "no_pending_request",
      );
    }
    const resolved = resolveAnswer(pending, answer);
    const proc = this.live.get(session);
    if (!proc?.session) throw new SwitchboardError(`${session} is not running; the request is gone.`, "busy");
    this.clearNag(proc);
    this.store.update(session, { state: "working", pending: null, updatedAt: this.stamp() });
    this.append(session, { type: "answer", requestId, text: answer });
    try {
      await proc.session.respond(requestId, resolved);
    } catch (err) {
      this.append(session, { type: "note", text: "the answer could not be delivered" });
      this.store.update(session, { state: "waiting", pending });
      throw new SwitchboardError(`Could not deliver the answer: ${messageOf(err)}`, "busy");
    }
    return this.view(session);
  }

  async wait(
    session: string,
    opts: { cursor?: number; maxWaitMs?: number } = {},
    caller?: Caller,
  ): Promise<WaitResult> {
    this.require(session, resolveAccess(this.config, caller));
    const cursor = opts.cursor ?? Math.max(0, (this.store.lastSeqOfKind(session, "prompt") ?? 1) - 1);
    const maxWait = opts.maxWaitMs ?? this.config.max_wait;

    if (!this.ready(session, cursor) && maxWait > 0) {
      await new Promise<void>((resolve) => {
        const set = this.waiters.get(session) ?? new Set<Waiter>();
        this.waiters.set(session, set);
        const timer = unref(setTimeout(finish, maxWait));
        function finish() {
          clearTimeout(timer);
          set.delete(check);
          resolve();
        }
        const check = () => {
          if (this.ready(session, cursor)) finish();
        };
        set.add(check);
      });
    }
    return this.waitResult(session, cursor);
  }

  list(filter: { state?: SessionState } = {}, caller?: Caller): SessionSummary[] {
    const access = resolveAccess(this.config, caller);
    const counts = this.store.subagentCounts();
    const queues = this.store.queueCounts();
    return this.store
      .list(filter.state)
      .filter((row) => canSee(access, row.owner))
      .map((row) => ({
        ...this.viewOf(row, queues.get(row.name) ?? 0),
        ...(row.lastActivity && { lastActivity: row.lastActivity }),
        ...(row.pending && { pending: row.pending }),
        subagents: counts.get(row.name) ?? NO_SUBAGENTS,
      }));
  }

  async stop(session: string, mode: StopMode, caller?: Caller): Promise<SessionView> {
    const row = this.require(session, resolveAccess(this.config, caller));
    const proc = this.live.get(session);
    if (mode === "clear_queue") {
      this.store.clearQueue(session);
      return this.view(session);
    }
    if (mode === "interrupt") {
      if ((row.state === "working" || row.state === "waiting") && proc?.session)
        await proc.session.interrupt();
      return this.view(session);
    }
    if (row.state === "closed") return this.view(session);
    this.recovering.delete(session);
    this.live.delete(session);
    if (proc) await this.retire(proc);
    this.store.clearQueue(session);
    this.store.update(session, { state: "closed", pending: null, carryOn: false, updatedAt: this.stamp() });
    this.append(session, { type: "note", text: "session closed" });
    return this.view(session);
  }

  async refresh(session: string, caller?: Caller): Promise<SessionView> {
    await this.leftoversEnded;
    const row = this.require(session, resolveAccess(this.config, caller));
    if (this.recovering.has(session)) {
      throw new SwitchboardError(
        `${session} is being picked up after a restart. Refresh it after that.`,
        "busy",
      );
    }
    switch (row.state) {
      case "closed":
        throw new SwitchboardError(`${session} is closed. Start a new session instead.`, "closed");
      case "failed":
        throw new SwitchboardError(
          `${session} failed. Send it a message to resume it; there is nothing to refresh.`,
          "bad_input",
        );
      case "working":
      case "starting":
        throw new SwitchboardError(
          `${session} is still working. Wait for it to finish, or interrupt it, then refresh.`,
          "busy",
        );
      case "waiting":
        throw new SwitchboardError(
          `${session} is waiting for an answer. Respond to its request first, then refresh.`,
          "busy",
        );
    }
    if ((this.store.subagentCounts().get(session)?.running ?? 0) > 0) {
      throw new SwitchboardError(
        `${session} still has subagents running. Wait for them to finish, or interrupt it, then refresh.`,
        "busy",
      );
    }
    if (!row.agentSessionId) {
      throw new SwitchboardError(
        `${session} cannot be refreshed: the agent never reported a conversation id. Start a new session instead.`,
        "bad_input",
      );
    }
    const proc = this.live.get(session);
    if (proc?.session) {
      this.store.update(session, { state: "starting", updatedAt: this.stamp() });
      this.live.delete(session);
      await this.retire(proc);
    }
    await this.resume(this.require(session));
    const fresh = this.live.get(session);
    if (fresh && this.store.get(session)?.state === "starting") {
      this.store.update(session, { state: "idle", updatedAt: this.stamp() });
      this.armPark(session, fresh);
    }
    this.append(session, {
      type: "note",
      text: "agent restarted; instructions, skills and MCP servers reloaded",
    });
    return this.view(session);
  }

  async refreshAll(caller?: Caller): Promise<RefreshReport> {
    const access = resolveAccess(this.config, caller);
    const report: RefreshReport = { refreshed: [], skipped: [] };
    for (const row of this.store.list().filter((r) => canSee(access, r.owner))) {
      if (row.state === "closed") continue;
      const skip = (reason: string) => report.skipped.push({ session: row.name, state: row.state, reason });
      if (row.state === "parked") skip("no process running; it starts fresh on the next send");
      else if (row.state !== "idle") skip(row.state === "failed" ? "failed; send resumes it" : "busy");
      else if (!this.live.get(row.name)?.session)
        skip("no process running; it starts fresh on the next send");
      else {
        try {
          report.refreshed.push(await this.refresh(row.name, caller));
        } catch (err) {
          skip(messageOf(err));
        }
      }
    }
    return report;
  }

  async shutdown(): Promise<void> {
    this.usage.stop();
    this.archive?.stop();
    this.prices?.stop();
    this.bench?.stop();
    const procs = [...this.live.values()];
    this.live.clear();
    await Promise.all(procs.map((p) => this.retire(p)));
    for (const set of this.waiters.values()) for (const w of [...set]) w();
  }

  /**
   * Graceful stop for a restart: no new turns start (sends queue, start is refused), running turns get up to
   * `limitMs` to finish, then whatever is still executing is interrupted and marked to continue on the next
   * start. Returns the sessions it had to interrupt. Call `shutdown` afterwards.
   */
  async drain(limitMs = DRAIN_LIMIT_MS): Promise<string[]> {
    this.draining = true;
    const deadline = Date.now() + limitMs;
    while (this.executing().length > 0 && Date.now() < deadline) {
      await new Promise<void>((resolve) => setTimeout(resolve, DRAIN_POLL_MS));
    }
    const left = this.executing();
    for (const row of left) {
      this.store.update(row.name, { carryOn: true });
      this.append(row.name, {
        type: "note",
        text: "switchboard is restarting; this turn was interrupted and continues after the restart",
      });
      const proc = this.live.get(row.name);
      if ((row.state === "working" || row.state === "waiting") && proc?.session) {
        await proc.session.interrupt().catch(() => {});
      }
    }
    return left.map((r) => r.name);
  }

  private executing(): SessionRow[] {
    const counts = this.store.subagentCounts();
    return this.store
      .list()
      .filter((r) => r.state !== "closed" && isExecuting(r.state, counts.get(r.name) ?? NO_SUBAGENTS));
  }

  /**
   * Parks everything left over from the last run. Sessions cut off mid-turn (state still working or waiting
   * after a crash, interrupted by a drain, or with subagents running) are resumed and told to carry on;
   * sessions with queued messages get them delivered.
   */
  private recover(): Promise<void> {
    const launched = this.store.processes();
    const others = this.attendedByOthers(launched);
    const theirs = new Set(others.map((p) => p.session));
    this.leftoversEnded = this.endLeftovers(launched.filter((p) => !others.includes(p))).catch((err) => {
      console.error(`[switchboard] could not check for agents left running: ${messageOf(err)}`);
    });
    const withSubagents = new Set(this.store.sessionsWithRunningSubagents().filter((n) => !theirs.has(n)));
    for (const name of withSubagents) this.store.stopSubagents(this.stamp(), name);
    const queues = this.store.queueCounts();
    const targets: { name: string; cut: boolean }[] = [];
    for (const row of this.store.list()) {
      if (row.state === "closed" || theirs.has(row.name)) continue;
      const live = ["starting", "working", "waiting", "idle"].includes(row.state);
      const midTurn = ["starting", "working", "waiting"].includes(row.state);
      const cut = midTurn || !!row.carryOn || (live && withSubagents.has(row.name));
      if (live) this.store.update(row.name, { state: "parked", pending: null, updatedAt: this.stamp() });
      if (cut) {
        // Kept until the session goes on, so being stopped again before that does not lose its work.
        this.store.update(row.name, { carryOn: true });
        this.append(row.name, {
          type: "note",
          text: "switchboard restarted; the last turn was interrupted",
        });
      }
      if (cut || (row.state !== "failed" && (queues.get(row.name) ?? 0) > 0)) {
        targets.push({ name: row.name, cut });
        this.recovering.add(row.name);
      }
    }
    return (async () => {
      await this.leftoversEnded;
      for (const { name, cut } of targets) {
        if (this.draining) return;
        if (!this.recovering.has(name)) continue;
        try {
          const unanswered = cut ? this.store.unansweredPrompt(name) : undefined;
          const row = this.require(name);
          await this.resume(row, unanswered !== undefined);
          await this.deliverQueued(
            name,
            cut ? (row.agentSessionId ? carryOnLead(unanswered) : unanswered) : undefined,
          );
        } catch (err) {
          if (!this.recovering.has(name)) continue;
          this.append(name, {
            type: "note",
            text: `could not continue after the restart: ${messageOf(err)}`,
          });
        }
        if (this.recovering.delete(name) && cut) this.store.update(name, { carryOn: false });
        this.flushQueued(name);
      }
    })();
  }

  /** Another process on the same state (a `stdio` client, say) may be in the middle of a turn: hands off. */
  private attendedByOthers(launched: AgentProcess[]): AgentProcess[] {
    try {
      return attended(launched);
    } catch {
      return [];
    }
  }

  private async endLeftovers(launched: AgentProcess[]): Promise<void> {
    const left = await endLeftovers(launched);
    for (const { session } of left) {
      if (!this.store.get(session)) continue;
      this.append(session, {
        type: "note",
        text: "the agent from before the restart is still running and could not be stopped",
      });
    }
    for (const p of launched) if (!left.includes(p)) this.store.forgetProcess(p);
  }

  private stamp(): string {
    return this.now().toISOString();
  }

  private require(session: string, access?: Access): SessionRow {
    const found = this.store.get(session);
    const row = found && (!access || canSee(access, found.owner)) ? found : undefined;
    if (!row) {
      const names = access
        ? this.store
            .list()
            .filter((r) => canSee(access, r.owner))
            .map((r) => r.name)
        : this.store.names();
      throw new SwitchboardError(
        `There is no session called ${session}.${names.length ? ` Sessions: ${names.join(", ")}.` : ""}`,
        "not_found",
      );
    }
    return row;
  }

  private viewOf(row: SessionRow, queued = this.store.queueCount(row.name)): SessionView {
    return {
      session: row.name,
      agent: row.agent,
      workspace: row.workspace,
      title: row.title,
      state: row.state,
      createdAt: row.createdAt,
      updatedAt: row.updatedAt,
      ...(queued > 0 && { queued }),
    };
  }

  private view(session: string): SessionView {
    return this.viewOf(this.require(session));
  }

  private async ensureCapacity(): Promise<void> {
    if (this.live.size < this.config.max_live_sessions) return;
    let oldest: { name: string; updatedAt: string } | undefined;
    for (const name of this.live.keys()) {
      const row = this.store.get(name);
      if (row?.state !== "idle" || !this.live.get(name)?.session) continue;
      if (!oldest || row.updatedAt < oldest.updatedAt) oldest = { name, updatedAt: row.updatedAt };
    }
    if (!oldest) {
      throw new SwitchboardError(
        `All ${this.config.max_live_sessions} live session slots are busy. Wait for one to finish or close one first.`,
        "capacity",
      );
    }
    await this.park(oldest.name);
  }

  private async park(name: string): Promise<void> {
    const proc = this.live.get(name);
    this.live.delete(name);
    if (proc) await this.retire(proc);
    this.store.update(name, { state: "parked", pending: null, updatedAt: this.stamp() });
  }

  private async retire(proc: Proc): Promise<void> {
    proc.dead = true;
    if (proc.name) this.store.stopSubagents(this.stamp(), proc.name);
    clearTimeout(proc.parkTimer);
    this.clearNag(proc);
    await proc.session?.close().catch(() => {});
  }

  private clearNag(proc: Proc): void {
    clearTimeout(proc.nagTimer);
    proc.nagTimer = undefined;
  }

  /** Continues the session's conversation; `fresh` allows a new one when the agent never reported any. */
  private async resume(row: SessionRow, fresh = false): Promise<void> {
    if (!row.agentSessionId && !fresh) {
      throw new SwitchboardError(
        `${row.name} cannot be resumed: the agent never reported a conversation id. Start a new session instead.`,
        "bad_input",
      );
    }
    const agent = this.config.agents[row.agent];
    const driver = agent && this.drivers[row.agent];
    if (!agent || !driver) {
      throw new SwitchboardError(
        `The agent ${row.agent} for ${row.name} is no longer configured.`,
        "not_found",
      );
    }
    this.refuseClosed(row.name);
    // Before anything is awaited, so that a second message sees it and queues instead of starting another agent.
    this.store.update(row.name, { state: "starting", updatedAt: this.stamp() });
    try {
      await this.ensureCapacity();
    } catch (err) {
      const state = row.state === "failed" ? "failed" : "parked";
      if (this.store.get(row.name)?.state === "starting") this.store.update(row.name, { state });
      throw err;
    }
    this.refuseClosed(row.name);
    await this.launch(row.name, driver, {
      cwd: row.cwd,
      model: row.model,
      resume: row.agentSessionId,
      priorCostUsd: row.usage?.costUsd ?? 0,
      appendSystemPrompt: this.systemPrompt(agent),
    });
  }

  private agentHint(): string | undefined {
    if (!this.config.archive?.agent_hint) return undefined;
    return `Past sessions are summarized in ${archiveDir(this.config)} (markdown files plus index.jsonl, newest last). Grep them when earlier work matters.`;
  }

  private systemPrompt(agent: Config["agents"][string]): string | undefined {
    if (agent.driver !== "claude") return undefined;
    return [agent.append_system_prompt, this.agentHint()].filter(Boolean).join("\n\n") || undefined;
  }

  private async launch(name: string, driver: Driver, opts: LaunchOptions, retried = false): Promise<Proc> {
    const proc: Proc = {
      name,
      dead: false,
      launch: { driver, opts, startedAt: this.now().getTime(), started: false, retried },
    };
    this.live.set(name, proc);
    try {
      proc.session = await driver.start({
        cwd: opts.cwd,
        ...(opts.model && { model: opts.model }),
        ...(opts.resume && { resume: opts.resume, priorCostUsd: opts.priorCostUsd ?? 0 }),
        ...(opts.appendSystemPrompt && { appendSystemPrompt: opts.appendSystemPrompt }),
        env: { SWITCHBOARD_SESSION: name },
        onEvent: (event) => this.onEvent(name, proc, event),
        onProcess: (pid) =>
          this.store.noteProcess({
            session: name,
            pid,
            server: process.pid,
            startedAt: new Date().toISOString(),
          }),
      });
    } catch (err) {
      proc.dead = true;
      this.live.delete(name);
      this.refuseClosed(name);
      const row = this.store.get(name);
      this.store.update(name, { state: row?.agentSessionId ? "parked" : "failed", updatedAt: this.stamp() });
      throw new SwitchboardError(`Could not start the agent: ${messageOf(err)}`, "bad_input");
    }
    if (this.store.get(name)?.state === "closed") await this.retire(proc);
    this.refuseClosed(name);
    return proc;
  }

  private refuseClosed(session: string): void {
    if (this.store.get(session)?.state !== "closed") return;
    throw new SwitchboardError(`${session} is closed. Start a new session instead.`, "closed");
  }

  private shouldRetryLaunch(proc: Proc): boolean {
    const info = proc.launch;
    return (
      !!info &&
      !info.started &&
      !info.retried &&
      proc.turnText !== undefined &&
      this.now().getTime() - info.startedAt <= LAUNCH_RETRY_WINDOW_MS
    );
  }

  private retryLaunch(name: string, old: Proc): void {
    const { driver, opts } = old.launch as LaunchInfo;
    const text = old.turnText as string;
    old.dead = true;
    this.live.delete(name);
    void this.retire(old);
    this.append(name, { type: "note", text: "agent exited at launch; retried" });
    this.launch(name, driver, opts, true)
      .then((proc) => {
        proc.turnText = text;
        return proc.session?.prompt(text);
      })
      .catch((err) => {
        const message = messageOf(err);
        const state = this.store.get(name)?.state;
        if (state === "working" || state === "starting") {
          this.store.update(name, { state: "failed", pending: null, updatedAt: this.stamp() });
        }
        this.append(name, { type: "error", message, fatal: true });
        this.notify(name, "failed", message);
      });
  }

  private async beginTurn(name: string, text: string, agentText = text): Promise<void> {
    const proc = this.live.get(name);
    if (!proc?.session) throw new SwitchboardError(`${name} is not running.`, "busy");
    clearTimeout(proc.parkTimer);
    proc.lastText = undefined;
    proc.turnText = agentText;
    this.append(name, { type: "prompt", text });
    this.store.update(name, { state: "working", pending: null, updatedAt: this.stamp() });
    try {
      await proc.session.prompt(agentText);
    } catch (err) {
      if (proc.launch) proc.launch.started = true;
      this.onEvent(name, proc, { type: "error", message: messageOf(err), fatal: true });
      throw new SwitchboardError(`The agent did not accept the prompt: ${messageOf(err)}`, "busy");
    }
  }

  private append(name: string, data: Parameters<SessionStore["appendEvent"]>[2]): number {
    const seq = this.store.appendEvent(name, this.stamp(), data);
    this.wake(name);
    return seq;
  }

  private wake(name: string): void {
    for (const check of [...(this.waiters.get(name) ?? [])]) check();
  }

  private onEvent(name: string, proc: Proc, event: DriverEvent): void {
    if (proc.dead) return;
    const at = this.stamp();
    if (event.type === "rate_limit") {
      this.usage.noteRateLimit(event, at);
      return;
    }
    if (event.type === "subagent") {
      this.onSubagent(name, event, at);
      return;
    }
    if (event.type === "error" && event.fatal && this.shouldRetryLaunch(proc)) {
      this.retryLaunch(name, proc);
      return;
    }
    if (proc.launch && event.type !== "error") proc.launch.started = true;
    const waiting = (this.waiters.get(name)?.size ?? 0) > 0;
    let flush = false;
    const line = condenseActivity([event])[0];
    const row =
      event.type === "text" || event.type === "tool" || event.type === "plan"
        ? this.store.get(name)
        : undefined;
    const selfStarted = row?.state === "idle" && this.drivers[row.agent]?.kind !== "acp";
    if (selfStarted) clearTimeout(proc.parkTimer);
    const patch = {
      updatedAt: at,
      ...(line && { lastActivity: line }),
      ...(selfStarted && { state: "working" as const }),
    };
    switch (event.type) {
      case "session":
        this.store.update(name, { ...patch, agentSessionId: event.agentSessionId });
        break;
      case "text":
        proc.lastText = event.text;
        this.store.update(name, patch);
        break;
      case "request": {
        this.store.update(name, { ...patch, state: "waiting", pending: event.request });
        if (!waiting) this.notify(name, "waiting", describeRequest(event.request));
        this.armNag(name, proc, event.request.id);
        break;
      }
      case "turn_end": {
        this.clearNag(proc);
        if (event.stopReason === "cancelled") proc.cancelled?.();
        flush =
          event.stopReason !== "cancelled" &&
          !this.draining &&
          this.store.queueCount(name) > 0 &&
          this.store.runningSubagents(name) === 0;
        this.store.update(name, { ...patch, state: "idle", pending: null });
        this.store.addTurn(name, event);
        if (event.stopReason === "cancelled") this.store.stopSubagents(at, name);
        const agent = this.store.get(name)?.agent;
        if (agent) this.usage.recordTurn({ name, agent }, at, event);
        this.armPark(name, proc);
        const reply = event.result ?? proc.lastText ?? "";
        if (!flush && !waiting && event.stopReason !== "cancelled") {
          this.notify(name, "done", reply.slice(0, NOTE_CHARS) || "finished");
        }
        break;
      }
      case "error":
        if (event.fatal) {
          this.live.delete(name);
          void this.retire(proc);
          this.store.update(name, { ...patch, state: "failed", pending: null });
          if (!waiting) this.notify(name, "failed", event.message);
        } else {
          this.store.update(name, patch);
        }
        break;
      default:
        this.store.update(name, patch);
    }
    this.append(name, event);
    if (flush) this.flushQueued(name);
  }

  private onSubagent(name: string, event: Extract<DriverEvent, { type: "subagent" }>, at: string): void {
    const id = `${name}:${event.id}`;
    if (event.status === "running") {
      this.store.startSubagent({
        id,
        session: name,
        at,
        ...(event.description && { description: event.description }),
        ...(event.agentType && { agentType: event.agentType }),
        ...(event.model && { model: event.model }),
      });
    } else {
      this.store.endSubagent(id, event.status, at);
    }
    this.store.update(name, { updatedAt: at });
    if (event.status !== "running") this.flushQueued(name);
  }

  private armPark(name: string, proc: Proc): void {
    clearTimeout(proc.parkTimer);
    proc.parkTimer = unref(
      setTimeout(() => {
        if (proc.dead || this.store.get(name)?.state !== "idle") return;
        if ((this.store.subagentCounts().get(name)?.running ?? 0) > 0) return this.armPark(name, proc);
        void this.park(name).then(() => this.wake(name));
      }, this.config.idle_park_after),
    );
  }

  private armNag(name: string, proc: Proc, requestId: string): void {
    this.clearNag(proc);
    proc.nagTimer = unref(
      setTimeout(() => {
        const row = this.store.get(name);
        if (proc.dead || row?.state !== "waiting" || row.pending?.id !== requestId) return;
        if ((this.waiters.get(name)?.size ?? 0) > 0) return;
        this.notify(name, "waiting", `still waiting: ${describeRequest(row.pending)}`);
      }, this.config.notify.nag_after),
    );
  }

  private notify(session: string, kind: "done" | "waiting" | "failed", text: string): void {
    this.changed(session, { kind, text });
    const owner = this.store.get(session)?.owner;
    const chat =
      owner && Object.hasOwn(this.config.users, owner) ? this.config.users[owner]?.notify_chat : undefined;
    this.notifier.notify({ session, kind, text, ...(chat && { chat }) }).catch((err) => {
      console.error(`switchboard: notifier failed: ${messageOf(err)}`);
    });
  }

  private attention(row: SessionRow, events: StoredEvent[]): boolean {
    if (row.state === "waiting") return true;
    return events.some((e) => e.data.type === "turn_end" || (e.data.type === "error" && e.data.fatal));
  }

  private ready(session: string, cursor: number): boolean {
    const row = this.store.get(session);
    if (!row) return true;
    const events = this.store.eventsAfter(session, cursor);
    if (this.attention(row, events)) return true;
    return events.length > 0 && row.state !== "working" && row.state !== "starting";
  }

  private waitResult(session: string, cursor: number): WaitResult {
    const row = this.require(session);
    const events = this.store.eventsAfter(session, cursor);
    const turnEnd = [...events].reverse().find((e) => e.data.type === "turn_end");
    let reply: string | undefined;
    if (turnEnd?.data.type === "turn_end") {
      const before = events.filter((e) => e.seq < turnEnd.seq).map((e) => e.data);
      const lastText = [...before].reverse().find((d) => d.type === "text");
      reply = turnEnd.data.result ?? (lastText?.type === "text" ? lastText.text : undefined);
    }
    const fatal = [...events].reverse().find((e) => e.data.type === "error" && e.data.fatal);
    const error = row.state === "failed" && fatal?.data.type === "error" ? fatal.data.message : undefined;
    return {
      session,
      state: row.state,
      cursor: this.store.lastSeq(session),
      activity: condenseActivity(events.map((e) => e.data)),
      ...(row.state === "waiting" && row.pending && { pending: row.pending }),
      ...(reply && { reply }),
      ...(error && { error }),
    };
  }
}

function messageOf(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}
