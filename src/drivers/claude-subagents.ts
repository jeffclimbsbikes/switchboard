import type {
  SDKTaskNotificationMessage,
  SDKTaskProgressMessage,
  SDKTaskStartedMessage,
  SDKTaskUpdatedMessage,
} from "@anthropic-ai/claude-agent-sdk";
import type { SubagentStatus } from "../types.js";
import type { DriverEvent } from "./driver.js";

type SubagentEvent = Extract<DriverEvent, { type: "subagent" }>;
type Ended = Exclude<SubagentStatus, "running">;

const SUBAGENT_TOOLS = new Set(["Agent", "Task"]);
const DESCRIPTION_CHARS = 120;

interface Known {
  background: boolean;
  /** The CLI reported this one through task_* system messages, which are authoritative over tool results. */
  tasked: boolean;
  description: string;
  agentType?: string;
  model?: string;
}

function str(v: unknown): string | undefined {
  return typeof v === "string" && v.trim() ? v.trim() : undefined;
}

function oneLine(text: string): string {
  const line = text.split("\n")[0] ?? "";
  return line.length > DESCRIPTION_CHARS ? `${line.slice(0, DESCRIPTION_CHARS - 3)}...` : line;
}

/**
 * Derives subagent start/end from a Claude Code message stream.
 *
 * A top-level `Agent` (newer) or `Task` (older) tool_use starts one, and its tool_result ends a
 * foreground one. A background subagent gets a "launched" tool_result straight away and keeps
 * running, so the CLI's task_started / task_notification system messages decide its lifetime
 * whenever they are present. Messages from inside a subagent (parent_tool_use_id) are dropped by
 * the caller and never reach here.
 */
export class SubagentTracker {
  private readonly known = new Map<string, Known>();
  private readonly byTask = new Map<string, string>();
  private readonly ended = new Set<string>();

  constructor(private readonly emit: (event: SubagentEvent) => void) {}

  toolUse(block: { id: string; name: string; input: unknown }): void {
    if (!SUBAGENT_TOOLS.has(block.name)) return;
    const input = (block.input ?? {}) as Record<string, unknown>;
    const agentType = str(input.subagent_type);
    const model = str(input.model);
    const entry: Known = {
      background: input.run_in_background === true,
      tasked: false,
      description: str(input.description) ?? oneLine(str(input.prompt) ?? block.name),
      ...(agentType && { agentType }),
      ...(model && { model }),
    };
    this.known.set(block.id, entry);
    this.start(block.id, entry);
  }

  toolResult(toolUseId: string, isError: boolean): void {
    const entry = this.known.get(toolUseId);
    if (!entry || entry.tasked || entry.background) return;
    this.end(toolUseId, isError ? "failed" : "completed");
  }

  started(msg: SDKTaskStartedMessage): void {
    if (msg.ambient || msg.skip_transcript) return;
    if (msg.task_type ? msg.task_type !== "local_agent" : !msg.subagent_type) return;
    const id = msg.tool_use_id ?? msg.task_id;
    this.byTask.set(msg.task_id, id);
    if (this.ended.has(id)) return;
    const prior = this.known.get(id);
    const agentType = str(msg.subagent_type) ?? prior?.agentType;
    const entry: Known = {
      background: msg.is_backgrounded ?? prior?.background ?? false,
      tasked: true,
      description: str(msg.description) ?? prior?.description ?? "subagent",
      ...(agentType && { agentType }),
      ...(prior?.model && { model: prior.model }),
    };
    this.known.set(id, entry);
    const unchanged = prior && prior.description === entry.description && prior.agentType === entry.agentType;
    if (!unchanged) this.start(id, entry);
  }

  progress(msg: SDKTaskProgressMessage): void {
    if (this.byTask.has(msg.task_id) || !msg.subagent_type) return;
    this.started({
      type: "system",
      subtype: "task_started",
      task_id: msg.task_id,
      description: msg.description,
      subagent_type: msg.subagent_type,
      task_type: "local_agent",
      ...(msg.tool_use_id && { tool_use_id: msg.tool_use_id }),
    } as SDKTaskStartedMessage);
  }

  updated(msg: SDKTaskUpdatedMessage): void {
    const id = this.byTask.get(msg.task_id);
    if (!id) return;
    const entry = this.known.get(id);
    if (entry && msg.patch.is_backgrounded) entry.background = true;
    const status = msg.patch.status;
    if (status === "completed") this.end(id, "completed");
    else if (status === "failed") this.end(id, "failed");
    else if (status === "killed") this.end(id, "stopped");
  }

  notified(msg: SDKTaskNotificationMessage): void {
    const id = this.byTask.get(msg.task_id) ?? msg.tool_use_id;
    if (id) this.end(id, msg.status);
  }

  private start(id: string, entry: Known): void {
    this.emit({
      type: "subagent",
      id,
      status: "running",
      description: entry.description,
      ...(entry.agentType && { agentType: entry.agentType }),
      ...(entry.model && { model: entry.model }),
    });
  }

  private end(id: string, status: Ended): void {
    if (this.ended.has(id) || !this.known.has(id)) return;
    this.ended.add(id);
    this.emit({ type: "subagent", id, status });
  }
}
