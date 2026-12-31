import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { test as base, expect } from "vitest";
import { Box, call, type gate, type Server, type Settings, until } from "../harness.js";

const MODEL_URL = process.env.BLACKBOX_MODEL_URL?.trim() ?? "";
const MODEL = process.env.BLACKBOX_MODEL?.trim() ?? "";
export const configured = MODEL_URL !== "" && MODEL !== "";

export const TURN = 150_000;
const LOOPING = 14;
const SLOW = 60_000;
export const RESTARTED = "switchboard restarted";
const UNUSED_TOOLS = [
  "Agent",
  "AskUserQuestion",
  "CronCreate",
  "CronDelete",
  "CronList",
  "Edit",
  "EnterPlanMode",
  "EnterWorktree",
  "ExitPlanMode",
  "ExitWorktree",
  "Glob",
  "Grep",
  "Monitor",
  "NotebookEdit",
  "Read",
  "ScheduleWakeup",
  "SendMessage",
  "Skill",
  "Task",
  "TaskCreate",
  "TaskGet",
  "TaskList",
  "TaskOutput",
  "TaskStop",
  "TaskUpdate",
  "TodoWrite",
  "ToolSearch",
  "WebFetch",
  "WebSearch",
  "Workflow",
  "Write",
];

const ABOUT = `# Test folder

switchboard's own automated tests run here, in a temporary folder that is deleted afterwards.
The messages come from the test program. They ask for small, harmless shell commands, such as
appending a word to a file or running a gate-*.sh script, which waits until the test lets it go on.
Run the command you are asked for, as written, and nothing else.
`;

export type Gate = ReturnType<typeof gate>;

class AgentBox extends Box {
  readonly claude = join(this.root, "claude");

  constructor() {
    super();
    mkdirSync(this.claude);
    writeFileSync(
      join(this.claude, "settings.json"),
      JSON.stringify({ permissions: { deny: UNUSED_TOOLS } }),
    );
  }

  transcripts(): string {
    const projects = join(this.claude, "projects");
    if (!existsSync(projects)) return "no conversation";
    return readdirSync(projects, { recursive: true, encoding: "utf8" })
      .filter((f) => f.endsWith(".jsonl"))
      .map((f) => `--- ${f}\n${said(join(projects, f)).join("\n")}`)
      .join("\n");
  }

  override env(extra: NodeJS.ProcessEnv = {}): NodeJS.ProcessEnv {
    return super.env({
      ANTHROPIC_BASE_URL: MODEL_URL,
      ANTHROPIC_AUTH_TOKEN: "blackbox",
      ANTHROPIC_SMALL_FAST_MODEL: MODEL,
      ANTHROPIC_DEFAULT_HAIKU_MODEL: MODEL,
      ANTHROPIC_DEFAULT_SONNET_MODEL: MODEL,
      ANTHROPIC_DEFAULT_OPUS_MODEL: MODEL,
      CLAUDE_CONFIG_DIR: this.claude,
      CLAUDE_CODE_TMPDIR: this.dir("tmp"),
      CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
      CLAUDE_CODE_MAX_OUTPUT_TOKENS: "4096",
      MAX_THINKING_TOKENS: "0",
      ...extra,
    });
  }
}

export interface Ps {
  pid: number;
  ppid: number;
  args: string;
}

export function processes(): Ps[] {
  return execFileSync("ps", ["-ww", "-eo", "pid=,ppid=,args="], {
    encoding: "utf8",
    maxBuffer: 32 * 1024 * 1024,
  })
    .split("\n")
    .flatMap((line) => {
      const m = /^\s*(\d+)\s+(\d+)\s+(.*)$/.exec(line);
      return m ? [{ pid: Number(m[1]), ppid: Number(m[2]), args: m[3] as string }] : [];
    });
}

export interface View {
  session: string;
  state: string;
  queued?: number;
  pending?: { id: string; kind: string; summary?: string; tool?: string; input?: { command?: string } };
}

export interface Waited extends View {
  cursor: number;
  activity: string[];
  reply?: string;
}

export class Agent {
  private client!: Client;

  private constructor(
    readonly box: AgentBox,
    readonly server: Server,
    readonly ws: string,
  ) {}

  static async create(box: AgentBox, permissionMode: string, over: Settings = {}): Promise<Agent> {
    const server = await box.server({
      max_wait: "200ms",
      agents: { claude: { driver: "claude", model: MODEL, permission_mode: permissionMode } },
      ...over,
    });
    const agent = new Agent(box, server, box.dir("ws"));
    writeFileSync(join(agent.ws, "CLAUDE.md"), ABOUT);
    await agent.connect();
    return agent;
  }

  private async connect() {
    this.client = await this.server.client();
  }

  async boot(): Promise<void> {
    await this.server.start();
    await this.connect();
  }

  async kill9(): Promise<void> {
    await this.server.kill9();
  }

  async tool<T = View>(name: string, args: Record<string, unknown>): Promise<T> {
    const answer = await call(this.client, name, args);
    if (answer.isError) throw new Error(`${name}: ${answer.content[0]?.text}`);
    return answer.structuredContent as T;
  }

  async start(prompt: string): Promise<string> {
    return (await this.tool("start", { prompt })).session;
  }

  send(session: string, message: string, now = false) {
    return this.tool<View & { delivery: string; position?: number }>("send", {
      session,
      message,
      ...(now && { now }),
    });
  }

  async info(session: string): Promise<View> {
    const { sessions } = await this.tool<{ sessions: View[] }>("sessions", {});
    const found = sessions.find((s) => s.session === session);
    if (!found) throw new Error(`${session} is not listed`);
    return found;
  }

  read(session: string, cursor = 0): Promise<Waited> {
    return this.tool<Waited>("wait", { session, cursor, seconds: 0 });
  }

  state(session: string, state: string, ms = TURN): Promise<View> {
    return until(
      `${session} to be ${state}`,
      async () => {
        const view = await this.info(session);
        if (view.state === "failed" && state !== "failed") {
          throw new Error(`${session} failed: ${(await this.read(session)).activity.join(" | ")}`);
        }
        return view.state === state ? view : undefined;
      },
      ms,
    );
  }

  async ran(file: string, words: string[]): Promise<void> {
    await until(
      `${words.join(", ")} in ${file}`,
      () => words.every((word) => this.file(file).includes(word)),
      TURN,
    );
  }

  private async leash(session: string): Promise<() => Promise<void>> {
    const from = (await this.read(session)).cursor;
    const began = Date.now();
    let interrupted = false;
    return async () => {
      if (interrupted) return;
      if (Date.now() - began < SLOW && (await this.read(session)).cursor - from <= LOOPING) return;
      interrupted = true;
      console.log(`the model has not ended its turn in ${session}; interrupting it`);
      await this.tool("stop", { session, mode: "interrupt" });
    };
  }

  async askedOrEnded(session: string): Promise<View> {
    const rein = await this.leash(session);
    return until(
      `${session} to ask or end its turn`,
      async () => {
        const view = await this.info(session);
        if (view.state === "waiting" || view.state === "idle") return view;
        await rein();
        return undefined;
      },
      TURN,
    );
  }

  async finished(session: string, ms = TURN): Promise<View> {
    const rein = await this.leash(session);
    return until(
      `${session} to finish its turns`,
      async () => {
        const view = await this.info(session);
        if (view.state === "idle") {
          await new Promise((r) => setTimeout(r, 750));
          const later = await this.info(session);
          return later.state === "idle" && !later.queued ? later : undefined;
        }
        if (view.state === "failed") throw new Error(`${session} failed`);
        await rein();
        return undefined;
      },
      ms,
    );
  }

  async startAtGate(gate: Gate): Promise<string> {
    const prompt = run(gate.command, "It waits for a while, let it finish.");
    const session = await this.start(prompt);
    await this.reach(session, gate, prompt);
    return session;
  }

  async reach(session: string, gate: Gate, prompt: string, times = 1): Promise<void> {
    for (let attempt = 1; ; attempt++) {
      await until(
        "the agent to reach the gate or give up",
        async () => gate.reached() >= times || (await this.info(session)).state === "idle",
        TURN,
      );
      if (gate.reached() >= times) return;
      if (attempt === 3) throw new Error(`the model never ran ${gate.command}`);
      console.log(`model ended its turn without running ${gate.command}; asking again (${attempt})`);
      await this.send(session, prompt);
    }
  }

  serverPid(): number {
    const found = processes().find((p) => p.args.includes(`serve --config ${this.server.config}`));
    if (!found) throw new Error("server process not found");
    return found.pid;
  }

  /** The claude processes themselves: each is the child of a `switchboard-claude` of this server. */
  agentProcesses(): Ps[] {
    const all = this.descendants();
    const drivers = all.filter((p) => p.args.endsWith("/switchboard-claude")).map((p) => p.pid);
    return all.filter((p) => drivers.includes(p.ppid));
  }

  shells(gate: Gate): Ps[] {
    return this.descendants().filter((p) => p.args === gate.command);
  }

  descendants(): Ps[] {
    const all = processes();
    const found: Ps[] = [];
    const queue = [this.serverPid()];
    for (let pid = queue.shift(); pid !== undefined; pid = queue.shift()) {
      for (const p of all.filter((p) => p.ppid === pid)) {
        found.push(p);
        queue.push(p.pid);
      }
    }
    return found;
  }

  conversations(): { id: string; told: string[] }[] {
    const projects = join(this.box.claude, "projects");
    if (!existsSync(projects)) return [];
    return readdirSync(projects).flatMap((dir) =>
      readdirSync(join(projects, dir))
        .filter((f) => f.endsWith(".jsonl"))
        .map((f) => ({ id: f.slice(0, -6), told: told(join(projects, dir, f)) })),
    );
  }

  conversation(): { id: string; told: string[] } {
    const all = this.conversations();
    expect(all).toHaveLength(1);
    return all[0] as { id: string; told: string[] };
  }

  exists(name: string): boolean {
    return existsSync(join(this.ws, name));
  }

  file(name: string): string {
    const path = join(this.ws, name);
    return existsSync(path) ? readFileSync(path, "utf8") : "";
  }
}

function said(path: string): string[] {
  return readFileSync(path, "utf8")
    .split("\n")
    .filter((l) => /"type":"(user|assistant|system)"/.test(l))
    .map((l) => {
      const { timestamp, message, ...entry } = JSON.parse(l);
      return `${timestamp} ${JSON.stringify(message?.content ?? entry).slice(0, 600)}`;
    });
}

function told(path: string): string[] {
  return readFileSync(path, "utf8")
    .split("\n")
    .flatMap((line) => {
      let entry: {
        type?: string;
        isMeta?: boolean;
        message?: { content?: string | { type: string; text?: string }[] };
      };
      try {
        entry = JSON.parse(line);
      } catch {
        return [];
      }
      const content = entry.message?.content;
      if (entry.type !== "user" || entry.isMeta || content === undefined) return [];
      if (typeof content === "string") return [content];
      return content.flatMap((b) => (b.type === "text" && b.text ? [b.text] : []));
    });
}

export const run = (command: string, note = "") =>
  `Use the Bash tool to run exactly this command once: ${command}\n${note} After the tool has returned its result, reply OK.`;

export const distinct = (text: string) => [...new Set(text.split("\n").filter(Boolean))];

export const occurrences = (conversation: { told: string[] }, text: string) =>
  conversation.told.join("\n").split(text).length - 1;

export async function gone(before: Ps[], ms = 15_000): Promise<void> {
  const left = () => {
    const now = processes();
    return before.filter((b) => now.some((p) => p.pid === b.pid && p.args === b.args));
  };
  try {
    await until("the old server's processes to end", () => left().length === 0, ms);
  } catch {
    expect(left()).toEqual([]);
  }
}

export const test = base.extend<{ box: AgentBox }>({
  box: async ({ task }, use) => {
    const box = new AgentBox();
    await use(box);
    if (task.result?.errors?.length && !task.fails)
      console.log(box.logs(), box.transcripts(), `failed at ${new Date().toISOString()}`);
    await box.dispose();
  },
});
