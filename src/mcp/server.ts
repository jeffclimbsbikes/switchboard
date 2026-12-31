import { createRequire } from "node:module";
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { z } from "zod";
import type { AttachmentInput, Caller, SessionManagerApi } from "../core/api.js";
import { SwitchboardError } from "../core/api.js";
import { MAX_ATTACHMENTS, MAX_INLINE_TOTAL_BYTES, MAX_URL_FILE_BYTES } from "../core/attachments.js";
import type {
  HistoryEntry,
  ModelInfo,
  PendingRequest,
  SendResult,
  SessionState,
  SessionView,
  WaitResult,
} from "../types.js";

export const VERSION: string = createRequire(import.meta.url)("../../package.json").version;

export const INSTRUCTIONS = `switchboard runs real coding agents (Claude Code, OpenCode, …) on the user's machine. Each session is a live agent working in a repository: it reads code, runs commands, edits files, deploys. Treat it like a capable colleague you are pairing with, not a form to fill in.

How to work with it:
- Delegate whole tasks with start, in the user's words plus anything you already know that helps (constraints, names, who it's for). Don't over-specify how.
- Calls return within a few seconds. While a session is working, call wait (pass the cursor you got) and give the user a short, natural update now and then. Never go silent for long in a voice conversation; seconds: 8-10 keeps the conversation flowing.
- When the agent asks a question or wants approval (state "waiting"), answer it yourself only if the user already told you the answer or it is clearly implied. Otherwise ask the user, briefly, reading the options, and pass their answer to respond in their words.
- When a turn ends (state "idle"), tell the user the outcome in a sentence or two: what was done, the URL if there is one, and anything the agent flagged. Follow-ups go to the same session with send; it keeps its context.
- If the user wants to move on, that's fine: the agent keeps working and the user gets a notification when it finishes or needs them. sessions lists everything later.
- To choose an agent or workspace, call agents when the user names a tool or model or you are unsure which fits, and pick by description; otherwise use the defaults. Tell the user which agent you used when it isn't the default. A session keeps its agent: start a new session to switch.
- An agent with a host runs on that other machine, and its workspace must be on the same host (each agent and workspace lists its host, when it has one). To run something on a machine, pick an agent on that host; its default workspace is chosen from that host's workspaces. A machine that is marked unreachable is not answering right now: its sessions keep running there and come back when it does, so tell the user instead of retrying in a loop.
- To give an agent files (screenshots, documents, data), pass attachments to start or send: links as url (switchboard downloads them), small files inline as base64 data with a name. They land in inbox/ in the session's workspace and the agent is told their paths.
- Start sessions on the agent's default model (its strongest). The agent hands heavy lifting to smaller subagents itself and checks their work. Pick a lighter model only when the user asks.
- Use history when the user refers to earlier work ("the thing we built last month"): it searches live and archived sessions, and a session name returns its full summary.
- You can send while a session is busy: the message is queued, any number can be, and they all go out together, in order, as the next turn once the current one ends. If the user wants it handled immediately ("interrupt", "stop and do this instead", "right now"), call send with now: true: it interrupts the current turn and delivers everything queued plus that message at once. Tell the user whether you queued or interrupted. While switchboard restarts, running turns finish and new messages queue; agents cut off by a restart carry on by themselves.
- When the machine's instructions, skills or MCP servers changed, use refresh: it restarts idle sessions with their conversation intact, without sending a message.
- Use stop only when the user asks (interrupt stops the current turn and keeps the queue; clear_queue drops queued messages; close ends the session).`;

const attachmentsArg = z
  .array(
    z.object({
      url: z
        .string()
        .optional()
        .describe(
          "http(s) link switchboard downloads (up to 50 MiB; must be reachable from the public internet, private and local addresses are refused).",
        ),
      data: z.string().optional().describe("Base64 file content, for small files you hold yourself."),
      name: z
        .string()
        .optional()
        .describe("File name. Required with data; with url it defaults to the link's file name."),
      media_type: z.string().optional().describe("MIME type, if you know it (informational)."),
    }),
  )
  .max(MAX_ATTACHMENTS)
  .optional()
  .describe(
    `Files for the agent (up to ${MAX_ATTACHMENTS}), each with exactly one of url or data. Pass links as url; use data only for small files (${MAX_INLINE_TOTAL_BYTES / 1024 / 1024} MiB total inline, ${MAX_URL_FILE_BYTES / 1024 / 1024} MiB per download). Files are saved in inbox/ in the session's workspace on the agent's machine and the agent is told their paths.`,
  );

const sessionArg = z.string().describe("Session name, e.g. “otter”.");

function quickWaitMs(maxWait: number) {
  return Math.min(10_000, maxWait);
}

function describeRequest(p: PendingRequest): string {
  if (p.kind === "question") {
    return p.questions
      .map((q) => {
        const opts = q.options.map(
          (o, i) => `${i + 1}. ${o.label}${o.description ? ` (${o.description})` : ""}`,
        );
        return `${q.question}${opts.length ? `\n${opts.join("\n")}` : ""}${q.multiSelect ? "\n(more than one allowed)" : ""}`;
      })
      .join("\n\n");
  }
  return `${p.tool}: ${p.summary}\nOptions: ${p.options.map((o) => o.label).join(" / ")}`;
}

export function nextStep(
  state: SessionState,
  w?: Pick<WaitResult, "pending" | "reply" | "error" | "cursor">,
): string {
  switch (state) {
    case "starting":
    case "working":
      return `Still working. Give the user a one-line update if it helps, then call wait with cursor ${w?.cursor ?? 0}. If they'd rather move on, tell them they'll get a notification.`;
    case "waiting":
      if (w?.pending?.kind === "approval")
        return "The agent needs approval. Unless the user already approved exactly this, ask them, then call respond with allow, deny or always.";
      return "The agent is asking a question. Answer only if the user already told you; otherwise ask them (read the options), then call respond with their answer.";
    case "idle":
      return "The turn is finished. Tell the user the outcome briefly. Use send for follow-ups in this session.";
    case "failed":
      return `The agent stopped with an error${w?.error ? `: ${w.error}` : ""}. Tell the user; send will try to resume the session.`;
    case "parked":
      return "The session is parked (no process running, context kept). send resumes it.";
    case "closed":
      return "The session is closed. Start a new one for more work.";
  }
}

const money = (n: number) => `$${Number(n.toFixed(4))}`;

function describeModel(m: ModelInfo): string {
  const text = [m.label, m.description].filter(Boolean).join(": ");
  const price =
    m.inputPrice !== undefined && m.outputPrice !== undefined
      ? ` (in/out ${money(m.inputPrice)}/${money(m.outputPrice)} per M)`
      : m.inputPrice !== undefined
        ? ` (in ${money(m.inputPrice)} per M)`
        : m.outputPrice !== undefined
          ? ` (out ${money(m.outputPrice)} per M)`
          : " (no published price)";
  const r = m.ranks;
  const ranks = r
    ? [
        r.coding && `#${r.coding} coding (WebDev)`,
        r.terminal && `#${r.terminal} coding (Terminal-Bench)`,
        r.reasoning && `#${r.reasoning} reasoning`,
        r.intelligence && `#${r.intelligence} intelligence`,
        r.speed && `#${r.speed} speed`,
        r.value && `#${r.value} value`,
      ]
        .filter(Boolean)
        .join(", ")
    : "";
  return `  · ${m.id}${text ? ` — ${text}` : ""}${price}${m.default ? " (default)" : ""}${ranks ? ` [${ranks} in this list]` : ""}`;
}

function describeHistory(e: HistoryEntry): string {
  const date = e.created.slice(0, 10);
  const head = `${e.session} · ${date} · ${e.agent} · ${e.state === "live" ? `live (${e.sessionState})` : "archived"} — ${e.title}`;
  return [head, e.abstract ? `  ${e.abstract}` : undefined, e.path ? `  ${e.path}` : undefined]
    .filter(Boolean)
    .join("\n");
}

function result(text: string, data: Record<string, unknown>) {
  return {
    content: [{ type: "text" as const, text: `${text}\n\n${JSON.stringify(data, null, 2)}` }],
    structuredContent: data,
  };
}

function headline(view: Pick<SessionView, "session" | "state">, w?: WaitResult): string {
  const name = `“${view.session}”`;
  switch (w?.state ?? view.state) {
    case "waiting":
      return w?.pending ? `${name} is waiting on you:\n${describeRequest(w.pending)}` : `${name} is waiting.`;
    case "idle":
      return w?.reply ? `${name} finished:\n${w.reply}` : `${name} is idle.`;
    case "failed":
      return `${name} failed${w?.error ? `: ${w.error}` : "."}`;
    default: {
      const last = w?.activity.at(-1);
      return `${name} is ${w?.state ?? view.state}${last ? ` (${last})` : ""}.`;
    }
  }
}

function report(view: SessionView, w: WaitResult) {
  return result(headline(view, w), {
    session: view.session,
    agent: view.agent,
    workspace: view.workspace,
    title: view.title,
    state: w.state,
    cursor: w.cursor,
    activity: w.activity,
    ...(w.pending ? { pending: w.pending } : {}),
    ...(w.reply ? { reply: w.reply } : {}),
    ...(w.error ? { error: w.error } : {}),
    next: nextStep(w.state, w),
  });
}

function queuedResult(sent: SendResult) {
  const where = sent.position && sent.position > 1 ? `number ${sent.position} in line` : "next in line";
  const why =
    sent.state === "waiting"
      ? "is waiting on an answer"
      : sent.state === "parked" || sent.state === "idle"
        ? "is busy or switchboard is restarting"
        : "is still working";
  return result(
    `“${sent.session}” ${why}. The message is queued (${where}) and goes out with its next turn, together with anything queued before it. To interrupt instead, send again with now: true.`,
    {
      ...sent,
      next: "The message is queued. Tell the user it will be delivered when the agent finishes its current turn; keep following with wait if they want updates.",
    },
  );
}

function failure(err: unknown) {
  const message = err instanceof Error ? err.message : String(err);
  const code = err instanceof SwitchboardError ? err.code : "internal";
  return {
    isError: true,
    content: [{ type: "text" as const, text: message }],
    structuredContent: { error: code, message },
  };
}

interface ToolExtra {
  authInfo?: { extra?: Record<string, unknown> };
}

function callerOf(extra: ToolExtra | undefined): Caller {
  const email = extra?.authInfo?.extra?.email;
  return typeof email === "string" && email ? { email } : {};
}

function wrap<A>(fn: (args: A, caller: Caller) => Promise<ReturnType<typeof result>>) {
  return async (args: A, extra?: ToolExtra) => {
    try {
      return await fn(args, callerOf(extra));
    } catch (err) {
      return failure(err);
    }
  };
}

export function createMcpServer(manager: SessionManagerApi, opts: { maxWaitMs: number }): McpServer {
  const server = new McpServer({ name: "switchboard", version: VERSION }, { instructions: INSTRUCTIONS });
  const quick = quickWaitMs(opts.maxWaitMs);
  const maxSeconds = Math.max(1, Math.floor(opts.maxWaitMs / 1000));

  async function settle(view: SessionView, caller: Caller, waitMs = quick) {
    return report(view, await manager.wait(view.session, { maxWaitMs: waitMs }, caller));
  }

  server.registerTool(
    "agents",
    {
      title: "What can run",
      description:
        "List the coding agents and workspaces (repositories) this switchboard can use, with what each is for. An agent's host is the machine it runs on, and its workspace must be on that host; an agent may have its own default workspace. Call it to choose which agent or workspace fits a task.",
      inputSchema: {},
      annotations: { readOnlyHint: true },
    },
    wrap(async (_args: unknown, caller) => {
      const agents = manager.agents(caller);
      const workspaces = manager.workspaces(caller);
      const line = (id: string, isDefault: boolean, description?: string, detail?: string) =>
        `${id}${isDefault ? " (default)" : ""}${description ? ` — ${description}` : ""}${detail ? ` · ${detail}` : ""}`;
      const agentLines = agents.flatMap((a) => [
        line(
          a.id,
          a.default,
          a.description,
          [
            a.model ? `model ${a.model}` : "",
            a.host ? `runs on ${a.host}` : "",
            a.unreachable ? "NOT ANSWERING right now" : "",
          ]
            .filter(Boolean)
            .join(" · ") || undefined,
        ),
        ...(a.models ?? []).map(describeModel),
      ]);
      const workspaceLines = workspaces.map((w) =>
        line(
          w.id,
          w.default,
          w.description,
          `${w.host ? `${w.path} on ${w.host}` : w.path}${w.unreachable ? " · NOT ANSWERING right now" : ""}`,
        ),
      );
      const usage = manager.usageHint?.(caller);
      return result(
        `Agents:\n${agentLines.join("\n")}\n\nWorkspaces:\n${workspaceLines.join("\n")}${usage ? `\n\n${usage}` : ""}`,
        { agents, workspaces, ...(usage ? { usage } : {}) },
      );
    }),
  );

  server.registerTool(
    "start",
    {
      title: "Start a session",
      description:
        "Start a new coding-agent session on a task, optionally choosing the agent and workspace (see agents). Returns within ~10 s with the session name and its state: working, waiting (the agent has a question), or idle (already done).",
      inputSchema: {
        prompt: z.string().min(1).describe("The task, in plain words, with any context that helps."),
        agent: z.string().optional().describe("Agent id from the agents tool (default if omitted)."),
        workspace: z
          .string()
          .optional()
          .describe(
            "Workspace id from the agents tool, on the agent's host (the agent's own default workspace, else that host's default, if omitted).",
          ),
        model: z.string().optional().describe("Model id from the agents tool for the chosen agent."),
        title: z.string().optional().describe("Short title for the session list."),
        attachments: attachmentsArg,
      },
    },
    wrap(
      async (
        args: {
          prompt: string;
          agent?: string;
          workspace?: string;
          model?: string;
          title?: string;
          attachments?: AttachmentInput[];
        },
        caller,
      ) => settle(await manager.start(args, caller), caller),
    ),
  );

  server.registerTool(
    "send",
    {
      title: "Send a follow-up",
      description:
        "Send the next message to a session (a follow-up, a correction, more context). Resumes parked sessions with their context. If the session is busy (working, waiting on an answer, or running subagents) the message is queued and the result says so with its position: queued messages are delivered together, in order, as the next turn when the current one ends. Set now to true to interrupt the current turn instead and deliver all queued messages plus this one immediately (a pending question is cancelled); on an idle session it is a normal send. Returns within ~10 s.",
      inputSchema: {
        session: sessionArg,
        message: z.string().min(1),
        now: z
          .boolean()
          .optional()
          .describe("Interrupt the current turn and deliver this (with anything queued) right away."),
        attachments: attachmentsArg,
      },
    },
    wrap(
      async (
        {
          session,
          message,
          now,
          attachments,
        }: { session: string; message: string; now?: boolean; attachments?: AttachmentInput[] },
        caller,
      ) => {
        const opts = {
          ...(now ? { now: true } : {}),
          ...(attachments?.length ? { attachments } : {}),
        };
        const sent = await manager.send(
          session,
          message,
          caller,
          Object.keys(opts).length ? opts : undefined,
        );
        return sent.delivery === "queued" ? queuedResult(sent) : settle(sent, caller);
      },
    ),
  );

  server.registerTool(
    "wait",
    {
      title: "Check on a session",
      description:
        "Wait for progress on a session and get what happened since the cursor: activity lines, a pending question, or the final reply. Returns early when something needs attention.",
      inputSchema: {
        session: sessionArg,
        cursor: z.number().int().nonnegative().optional().describe("Cursor from the previous result."),
        seconds: z
          .number()
          .int()
          .min(0)
          .max(maxSeconds)
          .optional()
          .describe(`How long to wait at most (0-${maxSeconds}). Use 8-10 in voice conversations.`),
      },
      annotations: { readOnlyHint: true },
    },
    wrap(
      async (
        { session, cursor, seconds }: { session: string; cursor?: number; seconds?: number },
        caller,
      ) => {
        const w = await manager.wait(
          session,
          {
            ...(cursor !== undefined ? { cursor } : {}),
            maxWaitMs: seconds !== undefined ? seconds * 1000 : opts.maxWaitMs,
          },
          caller,
        );
        const sessions = manager.list(undefined, caller);
        const view =
          sessions.find((s) => s.session === w.session) ?? sessions.find((s) => s.session === session);
        if (!view) throw new SwitchboardError(`No session named “${session}”.`, "not_found");
        return report(view, w);
      },
    ),
  );

  server.registerTool(
    "respond",
    {
      title: "Answer the agent",
      description:
        "Answer a session's pending question or approval. answer is what the user said: an option label or number, allow / deny / always for approvals, or free text.",
      inputSchema: {
        session: sessionArg,
        request: z.string().describe("The pending request id."),
        answer: z.string().min(1),
      },
    },
    wrap(async ({ session, request, answer }: { session: string; request: string; answer: string }, caller) =>
      settle(await manager.respond(session, request, answer, caller), caller),
    ),
  );

  server.registerTool(
    "sessions",
    {
      title: "List sessions",
      description:
        "List sessions with their state, how many subagents each has running, how many messages are queued for them, and latest activity, newest first.",
      inputSchema: {
        state: z.enum(["starting", "working", "waiting", "idle", "parked", "failed", "closed"]).optional(),
      },
      annotations: { readOnlyHint: true },
    },
    wrap(async ({ state }: { state?: SessionState }, caller) => {
      const list = manager.list(state ? { state } : undefined, caller);
      const line = list.length
        ? list
            .map(
              (s) =>
                `${s.session}: ${s.state}${s.pending ? " (needs you)" : ""}${s.subagents?.running ? ` · ${s.subagents.running} subagent${s.subagents.running === 1 ? "" : "s"} running` : ""}${s.queued ? ` · ${s.queued} queued` : ""}${s.unreachable ? " · its machine is not answering (last known state)" : ""} · ${s.agent} — ${s.title}`,
            )
            .join("\n")
        : "No sessions.";
      return result(line, { sessions: list });
    }),
  );

  if (manager.history) {
    const find = manager.history.bind(manager);
    server.registerTool(
      "history",
      {
        title: "Search past work",
        description:
          "Find earlier sessions, including old ones that were summarized into the archive. Pass query (all words must match) to search, or session (a name from the results) to read that session's full summary. Newest first. Use it when the user refers to earlier work.",
        inputSchema: {
          query: z.string().optional().describe("Words to look for in titles, activity and summaries."),
          session: z
            .string()
            .optional()
            .describe("A session name or id from the results: returns its summary."),
          limit: z.number().int().min(1).max(50).optional().describe("How many results (default 10)."),
        },
        annotations: { readOnlyHint: true },
      },
      wrap(async (args: { query?: string; session?: string; limit?: number }, caller) => {
        const found = await find(args, caller);
        const text = found.summary
          ? found.summary
          : found.entries.length
            ? found.entries.map(describeHistory).join("\n\n")
            : "Nothing found.";
        const down = found.unreachable?.length
          ? `\n\nNot searched (not answering): ${found.unreachable.join(", ")}.`
          : "";
        return result(`${text}${down}`, {
          entries: found.entries,
          ...(found.unreachable?.length ? { unreachable: found.unreachable } : {}),
        });
      }),
    );
  }

  server.registerTool(
    "stop",
    {
      title: "Stop a session",
      description:
        "interrupt stops the current turn (the session stays usable and its queued messages are kept for the next send); clear_queue drops the messages queued for the session without touching the turn; close ends the session.",
      inputSchema: {
        session: sessionArg,
        mode: z.enum(["interrupt", "close", "clear_queue"]).default("interrupt"),
      },
      annotations: { destructiveHint: true },
    },
    wrap(
      async ({ session, mode }: { session: string; mode: "interrupt" | "close" | "clear_queue" }, caller) => {
        const view = await manager.stop(session, mode, caller);
        const text =
          mode === "clear_queue"
            ? `Cleared the queue for “${view.session}”; it is ${view.state}.`
            : `“${view.session}” is ${view.state}.`;
        return result(text, { ...view, next: nextStep(view.state) });
      },
    ),
  );

  server.registerTool(
    "refresh",
    {
      title: "Refresh sessions",
      description:
        "Restart a session's agent process with its conversation intact, so it reloads its instructions (AGENTS.md / CLAUDE.md), skills, plugins and MCP servers from disk. No message is sent and no turn starts; the session ends idle. Only works on an idle or parked session; refuses while it is working or waiting on a request (finish or interrupt first). Omit session to refresh every idle session you can see; sessions that are parked already start fresh on their next send.",
      inputSchema: {
        session: z.string().optional().describe("Session name. Omit to refresh all idle sessions."),
      },
    },
    wrap(async ({ session }: { session?: string }, caller) => {
      if (session) {
        const view = await manager.refresh(session, caller);
        return result(`“${view.session}” was refreshed and is ${view.state}.`, {
          ...view,
          next: nextStep(view.state),
        });
      }
      const report = await manager.refreshAll(caller);
      const names = report.refreshed.map((s) => s.session);
      const lines = [
        names.length ? `Refreshed: ${names.join(", ")}.` : "No idle sessions to refresh.",
        ...report.skipped.map((s) => `Skipped ${s.session} (${s.state}): ${s.reason}`),
      ];
      return result(lines.join("\n"), { ...report });
    }),
  );

  return server;
}
