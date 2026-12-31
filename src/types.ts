export type SessionState = "starting" | "working" | "waiting" | "idle" | "parked" | "failed" | "closed";

export interface QuestionOption {
  label: string;
  description?: string;
}

export interface Question {
  question: string;
  header?: string;
  options: QuestionOption[];
  multiSelect: boolean;
}

export type ApprovalOptionKind = "allow_once" | "allow_always" | "reject_once" | "reject_always";

export interface ApprovalOption {
  id: string;
  label: string;
  kind: ApprovalOptionKind;
}

export type PendingRequest =
  | { id: string; kind: "question"; questions: Question[] }
  | {
      id: string;
      kind: "approval";
      tool: string;
      summary: string;
      input?: unknown;
      options: ApprovalOption[];
    };

/** Answers are keyed by question text; multi-select questions take an array of labels. */
export type Answer =
  | { kind: "question"; answers: Record<string, string | string[]>; note?: string }
  | { kind: "approval"; optionId: string; message?: string };

export type StopReason = "end_turn" | "cancelled" | "max_tokens" | "refusal" | "error";

export interface SessionView {
  session: string;
  agent: string;
  workspace: string;
  title: string;
  state: SessionState;
  createdAt: string;
  updatedAt: string;
  /** Messages waiting to be delivered with the session's next turn; present only when non-zero. */
  queued?: number;
  /** Set when the machine the session runs on is not answering; the rest is the last state seen. */
  unreachable?: true;
}

/** What `send` did with the message: started a turn with it, or queued it behind the current work. */
export interface SendResult extends SessionView {
  delivery?: "sent" | "queued";
  /** 1-based place in the session's queue, when queued. */
  position?: number;
}

/** A queued message as the dashboard shows it (truncated). */
export interface QueuedMessageInfo {
  id: number;
  at: string;
  text: string;
}

export interface RefreshReport {
  refreshed: SessionView[];
  skipped: { session: string; state: SessionState; reason: string }[];
}

export interface WaitResult {
  session: string;
  state: SessionState;
  cursor: number;
  /** Condensed, speakable lines about what happened since the cursor, oldest first. */
  activity: string[];
  pending?: PendingRequest;
  /** Final assistant text of a turn that ended since the cursor. */
  reply?: string;
  error?: string;
}

export type SubagentStatus = "running" | "completed" | "failed" | "stopped";

export interface SubagentCounts {
  running: number;
  total: number;
}

export interface SubagentInfo {
  id: string;
  description: string;
  agentType?: string;
  model?: string;
  status: SubagentStatus;
  startedAt: string;
  endedAt?: string;
}

export interface SessionSummary extends SessionView {
  lastActivity?: string;
  pending?: PendingRequest;
  /** Present from the session manager; stubs may omit it. */
  subagents?: SubagentCounts;
}

export interface ModelInfo {
  id: string;
  label?: string;
  description?: string;
  /** USD per million tokens, list price for comparison. */
  inputPrice?: number;
  outputPrice?: number;
  /** Where the price comes from: a provider pricing page ("ollama.com/pricing") or "config". */
  priceSource?: string;
  /** When a live price was fetched (ISO). */
  pricedAt?: string;
  notes?: string;
  /** Best matching LMArena rows and the Artificial Analysis row per axis; absent when the model has no reference or no match. */
  bench?: ModelBench;
  /** Rank within this agent's catalog (1 is best, ties share a rank). */
  ranks?: ModelRanks;
  /** Quality above 1000 per blended dollar; present when the model has a rating and both prices. */
  valueScore?: number;
  default: boolean;
}

export interface ModelBenchEntry {
  rating: number;
  /** Rank on the LMArena board itself. */
  arenaRank: number;
  arenaName: string;
}

export interface ModelBench {
  coding?: ModelBenchEntry;
  reasoning?: ModelBenchEntry;
  /** Best Terminal-Bench run of the model's exact `tbench` name: percent of tasks solved, with the agent that ran it. */
  terminal?: { accuracy: number; boardRank: number; name: string; agent: string; effort?: string };
  /** Artificial Analysis Intelligence Index of the model's `aa` slug. */
  intelligence?: { score: number; name: string };
  /** Artificial Analysis mean output speed of the model's `aa` slug. */
  speed?: { tokensPerSecond: number; name: string };
}

export interface ModelRanks {
  coding?: number;
  terminal?: number;
  reasoning?: number;
  intelligence?: number;
  speed?: number;
  /** Rating above 1000 per blended dollar. */
  value?: number;
}

export interface DashboardBenchmarks {
  boards: {
    /** Set on LMArena boards, which each hold one axis; Artificial Analysis lists `axes` only. */
    axis?: "coding" | "reasoning";
    axes: ("coding" | "reasoning" | "terminal" | "intelligence" | "speed")[];
    label: string;
    url: string;
    published?: string;
    fetchedAt: string;
  }[];
}

export interface TokenUsage {
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
}

export interface AgentInfo {
  id: string;
  driver: "claude" | "acp" | "fake";
  model?: string;
  description?: string;
  models?: ModelInfo[];
  /** SSH destination the agent runs on; absent for an agent on this machine. */
  host?: string;
  /** The workspace id this agent starts in when none is named (its configured `workspace`). */
  workspace?: string;
  /** Set when the peer machine serving this agent is not answering. */
  unreachable?: true;
  default: boolean;
}

export interface WorkspaceInfo {
  id: string;
  path: string;
  /** SSH destination `path` is on; absent for a path on this machine. */
  host?: string;
  description?: string;
  /** Set when the peer machine this workspace is on is not answering. */
  unreachable?: true;
  default: boolean;
}

export interface DashboardAgent extends Omit<AgentInfo, "models"> {
  runAs?: string;
  /** What the config says the default model is, before any dashboard override. */
  configDefault?: string;
  /** True when a stored override, not the config, decides `model`. */
  defaultOverridden: boolean;
  live: number;
  liveSessions: string[];
}

/** What the control socket's status says about one open session. */
export interface StatusRow {
  name: string;
  title: string;
  agent: string;
  state: SessionState;
  since: string;
  /** The peer the session is on. */
  host?: string;
  pending?: PendingRequest;
}

export interface DashboardSession extends Omit<SessionView, "session"> {
  name: string;
  cwd: string;
  model?: string;
  owner?: string;
  live: boolean;
  /** When the session entered its current state. */
  stateSince?: string;
  lastActivity?: string;
  activity: string[];
  pending?: PendingRequest;
  subagents: SubagentCounts;
  /** The running subagents, oldest first (at most 8; `subagents.running` has the full count); absent when none run. */
  runningSubagents?: SubagentInfo[];
}

export type PlanStatus = "allowed" | "warning" | "rejected";

export interface PlanWindow {
  window: string;
  label: string;
  /** 0..1 */
  utilization?: number;
  resetsAt?: string;
  status: PlanStatus;
  seenAt: string;
  source: "session" | "probe";
}

export interface ClaudePlan {
  subscriptionType?: string;
  windows: PlanWindow[];
  lastSeenAt?: string;
  source?: "session" | "probe";
  /** The probe is enabled in the config. */
  probe: boolean;
  /** A probe found that plan limits do not apply (API key, Bedrock, ...). */
  unavailable?: boolean;
}

export interface UsageTotals extends TokenUsage {
  costUsd: number;
  turns: number;
}

export interface AgentUsage {
  agent: string;
  driver: AgentInfo["driver"];
  today: UsageTotals;
  week: UsageTotals;
  total: UsageTotals;
}

export interface SessionUsage {
  name: string;
  agent: string;
  title: string;
  today: UsageTotals;
  week: UsageTotals;
  total: UsageTotals;
}

export interface OllamaUsage {
  plan?: string;
  days: { date: string; requests: number }[];
  totalRequests?: number;
  fetchedAt?: string;
  error?: string;
}

export interface UsageSnapshot {
  claude?: ClaudePlan;
  ollama?: OllamaUsage;
  agents: AgentUsage[];
  sessions: SessionUsage[];
}

export interface DashboardSnapshot {
  viewer: { email?: string; restricted: boolean };
  agents: DashboardAgent[];
  catalog: Record<string, ModelInfo[]>;
  /** Present when any model has an `arena` reference or an `aa` slug with a key configured. */
  benchmarks?: DashboardBenchmarks;
  usage: UsageSnapshot;
  workspaces: WorkspaceInfo[];
  sessions: DashboardSession[];
  /** True while switchboard is draining for a restart: running turns finish, new work queues. */
  draining?: boolean;
  counts: {
    total: number;
    live: number;
    maxLive: number;
    byState: Record<SessionState, number>;
    /** Sessions doing work right now: a turn running, or subagents still running. */
    executing: number;
    /** Subagents running right now across the visible sessions. */
    subagentsRunning: number;
  };
  archive?: DashboardArchive;
}

export interface DashboardEvent {
  seq: number;
  at: string;
  event: unknown;
}

export interface DashboardSessionDetail {
  session: DashboardSession;
  /** Running first (oldest start first), then the most recently finished. */
  subagents: SubagentInfo[];
  /** Messages queued for the next turn, oldest first, each truncated. */
  queue: QueuedMessageInfo[];
  events: DashboardEvent[];
  lastSeq: number;
  hasMore: boolean;
  truncated: boolean;
}

export interface HistoryQuery {
  query?: string;
  session?: string;
  limit?: number;
}

export interface HistoryEntry {
  /** Session name for live sessions; the archive file name (no extension) for archived ones. */
  id: string;
  session: string;
  agent: string;
  title: string;
  created: string;
  updated: string;
  state: "live" | "archived";
  /** Live sessions: the session's own state. */
  sessionState?: SessionState;
  abstract?: string;
  /** Archived summary file; only for unrestricted callers. */
  path?: string;
}

export interface HistoryResult {
  entries: HistoryEntry[];
  /** Peers that could not be searched (not answering), by id. */
  unreachable?: string[];
  /** With `session`: the full archived summary, or a line about the live session. */
  summary?: string;
}

export interface DashboardArchive {
  count: number;
  recent: HistoryEntry[];
}
