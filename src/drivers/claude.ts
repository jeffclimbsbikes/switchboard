import { type ChildProcessWithoutNullStreams, spawn } from "node:child_process";
import { createInterface } from "node:readline";
import type { Config } from "../config.js";
import type { Answer } from "../types.js";
import { driverBinary } from "./claude-executable.js";
import type { AgentSession, Driver, DriverEvent, DriverStartOptions } from "./driver.js";

type PermissionMode = Extract<Config["agents"][string], { driver: "claude" }>["permission_mode"];

export interface ClaudeDriverOptions {
  executable?: string;
  model?: string;
  permissionMode?: PermissionMode;
  appendSystemPrompt?: string;
  env?: Record<string, string>;
  runAs?: string;
  sudoPath?: string;
  /** SSH destination: Claude Code runs there, in a workspace path on that host. */
  host?: string;
  sshPath?: string;
}

const SUMMARY_KEYS = ["command", "file_path", "path", "pattern", "url", "query", "description", "prompt"];

export function summarizeTool(name: string, input: unknown): string {
  if (input && typeof input === "object") {
    for (const key of SUMMARY_KEYS) {
      const v = (input as Record<string, unknown>)[key];
      if (typeof v === "string" && v.trim()) {
        const line = v.trim().split("\n")[0] ?? "";
        return `${name}: ${line.length > 100 ? `${line.slice(0, 97)}...` : line}`;
      }
    }
  }
  return name;
}

/** What `switchboard-claude` says besides driver events; see docs/claude-driver.md. */
type PipeEvent =
  | DriverEvent
  | { type: "process"; pid: number }
  | { type: "accepted"; requestId: string }
  | { type: "refused"; command: string; requestId?: string; message: string };

interface Waiter {
  resolve: () => void;
  reject: (err: Error) => void;
}

const STDERR_TAIL = 2_000;
const ORPHAN_GRACE_MS = 3_000;

function running(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch (err) {
    return (err as NodeJS.ErrnoException).code === "EPERM";
  }
}

/** For a claude whose driver died under it: a successor must not start while it still runs. */
async function endOrphan(pid: number): Promise<void> {
  for (const signal of ["SIGTERM", "SIGKILL"] as const) {
    try {
      process.kill(pid, signal);
    } catch {}
    const deadline = Date.now() + ORPHAN_GRACE_MS;
    while (running(pid) && Date.now() < deadline) await new Promise((r) => setTimeout(r, 25));
    if (!running(pid)) return;
  }
}

class ClaudeSession implements AgentSession {
  private readonly child: ChildProcessWithoutNullStreams;
  private readonly waiting = new Map<string, Waiter[]>();
  private readonly exited: Promise<void>;
  private claudePid: number | undefined;
  private stderr = "";
  private closed = false;
  private gone = false;
  private reported = false;

  constructor(
    driver: ClaudeDriverOptions,
    private readonly opts: DriverStartOptions,
  ) {
    this.child = spawn(driverBinary(), [], { cwd: "/", stdio: ["pipe", "pipe", "pipe"] });
    this.child.stdin.on("error", () => {});
    this.child.stderr.on("data", (chunk) => {
      process.stderr.write(chunk);
      this.stderr = (this.stderr + chunk).slice(-STDERR_TAIL);
    });
    createInterface({ input: this.child.stdout }).on("line", (line) => this.receive(line));
    let failure: Error | undefined;
    this.child.on("error", (err) => {
      failure = err;
    });
    this.exited = new Promise((resolve) => {
      this.child.on("close", (code, signal) => {
        const how = failure?.message ?? signal ?? `code ${code}`;
        void this.ended(`the claude driver exited (${how})`).then(resolve);
      });
    });
    this.send(startCommand(driver, opts));
  }

  private send(command: object) {
    if (!this.gone) this.child.stdin.write(`${JSON.stringify(command)}\n`);
  }

  private emit(event: DriverEvent) {
    if (!this.closed) this.opts.onEvent(event);
  }

  private receive(line: string) {
    let event: PipeEvent;
    try {
      event = JSON.parse(line) as PipeEvent;
    } catch {
      console.error("[switchboard] unreadable line from switchboard-claude");
      return;
    }
    if (event.type === "process") {
      this.claudePid = event.pid;
      this.opts.onProcess?.(event.pid);
    } else if (event.type === "accepted") {
      this.waiting.get(event.requestId)?.shift()?.resolve();
    } else if (event.type === "refused") {
      this.waiting
        .get(event.requestId ?? "")
        ?.shift()
        ?.reject(new Error(event.message));
    } else {
      if (event.type === "error" && event.fatal) this.reported = true;
      this.emit(event);
    }
  }

  private async ended(message: string) {
    this.gone = true;
    for (const [id, waiters] of this.waiting)
      for (const w of waiters) w.reject(new Error(`no pending request ${id}`));
    this.waiting.clear();
    if (this.reported || (this.closed && this.child.exitCode === 0)) return;
    if (this.claudePid !== undefined && this.child.exitCode !== 0) await endOrphan(this.claudePid);
    const tail = this.stderr.trim();
    this.emit({ type: "error", message: tail ? `${message}: ${tail}` : message, fatal: true });
  }

  async prompt(text: string) {
    if (this.closed) throw new Error("session is closed");
    this.send({ type: "prompt", text });
  }

  async respond(requestId: string, answer: Answer) {
    if (this.closed || this.gone) throw new Error(`no pending request ${requestId}`);
    await new Promise<void>((resolve, reject) => {
      const waiters = this.waiting.get(requestId) ?? [];
      waiters.push({ resolve, reject });
      this.waiting.set(requestId, waiters);
      this.send({ type: "respond", requestId, answer });
    });
  }

  async interrupt() {
    if (!this.closed) this.send({ type: "interrupt" });
  }

  /** Resolves once claude is gone, so a successor for the same conversation can start. */
  async close() {
    if (!this.closed) {
      this.send({ type: "close" });
      this.child.stdin.end();
      this.closed = true;
    }
    await this.exited;
  }
}

function startCommand(driver: ClaudeDriverOptions, opts: DriverStartOptions) {
  const explicitEnv = { ...driver.env, ...opts.env };
  const append = [driver.appendSystemPrompt, opts.appendSystemPrompt].filter(Boolean).join("\n\n");
  const model = opts.model ?? driver.model;
  return {
    type: "start",
    executable: driver.executable ?? "claude",
    cwd: opts.cwd,
    env: { ...process.env, ...explicitEnv },
    explicitEnv,
    permissionMode: driver.permissionMode ?? "default",
    ...(model && { model }),
    ...(opts.resume && { resume: opts.resume, priorCostUsd: opts.priorCostUsd ?? 0 }),
    ...(append && { appendSystemPrompt: append }),
    ...(driver.runAs && {
      runAs: { user: driver.runAs, ...(driver.sudoPath && { sudoPath: driver.sudoPath }) },
    }),
    ...(driver.host && {
      ssh: { host: driver.host, ...(driver.sshPath && { sshPath: driver.sshPath }) },
    }),
  };
}

export class ClaudeDriver implements Driver {
  readonly kind = "claude" as const;

  constructor(private readonly options: ClaudeDriverOptions = {}) {}

  async start(options: DriverStartOptions): Promise<AgentSession> {
    return new ClaudeSession(this.options, options);
  }
}
