import type {
  AgentInfo,
  DashboardSessionDetail,
  DashboardSnapshot,
  HistoryQuery,
  HistoryResult,
  RefreshReport,
  SendResult,
  SessionState,
  SessionSummary,
  SessionView,
  WaitResult,
  WorkspaceInfo,
} from "../types.js";
import type { AttachmentInput } from "./attachments.js";

export type { AttachmentInput };

export type StopMode = "interrupt" | "close" | "clear_queue";

export interface StartInput {
  prompt: string;
  /** Files saved under `inbox/` in the session's workspace before the first turn; the agent is told where. */
  attachments?: AttachmentInput[];
  agent?: string;
  workspace?: string;
  model?: string;
  title?: string;
  /** Fixed session name, for a front door starting a session on a peer. Refused with `name_taken` when in use. */
  name?: string;
}

/** Who is calling. No email (stdio, auth none) means the unrestricted household admin. */
export type Caller = { email?: string };

/** What the MCP tools need from the core. Errors are thrown as `SwitchboardError` with a speakable message. */
export interface SessionManagerApi {
  agents(caller?: Caller): AgentInfo[];
  workspaces(caller?: Caller): WorkspaceInfo[];
  /** Spawns the agent and sends the first prompt; returns as soon as the turn is running. */
  start(input: StartInput, caller?: Caller): Promise<SessionView>;
  /**
   * Next turn. Resumes a parked or failed session first. While the session is working, waiting on a request,
   * running subagents, or switchboard is draining for a restart, the message is queued instead (any number
   * can be); queued messages go out together, in order, as one turn when the current one ends, or with the
   * next send to an idle session. `now` interrupts the current turn (cancelling a pending request) and
   * delivers everything queued plus this message as one turn at once; on an idle session it is a plain send.
   */
  send(
    session: string,
    message: string,
    caller?: Caller,
    opts?: { now?: boolean; attachments?: AttachmentInput[] },
  ): Promise<SendResult>;
  /**
   * Answer the pending request. `answer` is what the user said: an option label (case-insensitive),
   * an option number ("2"), "allow"/"yes"/"deny"/"no"/"always" for approvals, or free text.
   */
  respond(session: string, requestId: string, answer: string, caller?: Caller): Promise<SessionView>;
  /**
   * Long-poll. Resolves as soon as something needs attention (request pending, turn ended, failed) or after
   * maxWaitMs, with everything since `cursor` (default: the start of the current turn).
   */
  wait(session: string, opts?: { cursor?: number; maxWaitMs?: number }, caller?: Caller): Promise<WaitResult>;
  list(filter?: { state?: SessionState }, caller?: Caller): SessionSummary[];
  /** One line about plan usage for the agents the caller can use, when known. */
  usageHint?(caller?: Caller): string | undefined;
  /** Search live and archived sessions, or read one session's summary. Optional: stubs may omit it. */
  history?(input: HistoryQuery, caller?: Caller): Promise<HistoryResult>;
  /**
   * `interrupt` stops the current turn and keeps the queue; `clear_queue` drops the queued messages and
   * leaves the turn alone; `close` ends the session (and drops its queue).
   */
  stop(session: string, mode: StopMode, caller?: Caller): Promise<SessionView>;
  /**
   * Restart an idle (live) session's agent process with the same conversation, so it reloads its
   * instructions, skills and MCP servers; a parked session is resumed now. No turn is started and the
   * session ends idle. Throws `busy` while a turn is running or a request is pending, and `bad_input`
   * for failed sessions or ones without a conversation id.
   */
  refresh(session: string, caller?: Caller): Promise<SessionView>;
  /** `refresh` for every live idle session the caller can see. Busy, parked and failed ones are reported as skipped. */
  refreshAll(caller?: Caller): Promise<RefreshReport>;
  shutdown(): Promise<void>;
}

/** Read-only views for the dashboard; honours the same access policy as the tools. */
export interface DashboardApi {
  snapshot(caller?: Caller): DashboardSnapshot;
  /** Starts a background refresh of stale plan usage; returns immediately. */
  touchUsage?(): void;
  history?(input: HistoryQuery, caller?: Caller): Promise<HistoryResult>;
  /** Answer a pending request from the dashboard; same contract and access policy as the `respond` tool. */
  respond?(session: string, requestId: string, answer: string, caller?: Caller): Promise<SessionView>;
  /**
   * Persist which model an agent starts with (null goes back to the config's). Unrestricted callers only;
   * the model must be in the agent's catalog. Returns the agent as `agents()` lists it.
   */
  setDefaultModel?(agent: string, model: string | null, caller?: Caller): AgentInfo;
  /** Without `since`: the newest `limit` events. With it: events after that seq, oldest first. */
  detail(
    session: string,
    opts?: { since?: number; limit?: number },
    caller?: Caller,
  ): DashboardSessionDetail | Promise<DashboardSessionDetail>;
}

export class SwitchboardError extends Error {
  constructor(
    message: string,
    readonly code:
      | "not_found"
      | "busy"
      | "no_pending_request"
      | "bad_answer"
      | "bad_input"
      | "capacity"
      | "forbidden"
      | "closed"
      | "name_taken"
      | "unreachable" = "bad_input",
  ) {
    super(message);
    this.name = "SwitchboardError";
  }
}
