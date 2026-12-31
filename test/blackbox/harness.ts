import { type ChildProcess, spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createServer, connect as tcp } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { stringify } from "smol-toml";
import { test as base } from "vitest";

const REPO = resolve(import.meta.dirname, "../..");
export const EMAIL = "owner@example.com";
export const CALLBACK = "https://claude.ai/api/mcp/auth_callback";

function program(): [string, ...string[]] {
  const bin = process.env.SWITCHBOARD_BIN?.trim();
  if (!bin) return [process.execPath, join(REPO, "dist/cli.js")];
  const [command, ...args] = bin.split(/\s+/).map((p) => {
    const local = resolve(REPO, p);
    return p.includes("/") || existsSync(local) ? local : p;
  });
  return [command as string, ...args];
}

export async function until<T>(
  what: string,
  check: () => T | Promise<T>,
  ms = 10_000,
): Promise<NonNullable<T>> {
  const end = Date.now() + ms;
  for (;;) {
    const value = await check();
    if (value) return value as NonNullable<T>;
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 25));
  }
}

export function freePort(): Promise<number> {
  return new Promise((done, fail) => {
    const server = createServer();
    server.once("error", fail);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address() as { port: number };
      server.close(() => done(port));
    });
  });
}

const accepting = (port: number) =>
  new Promise<boolean>((done) => {
    const socket = tcp(port, "127.0.0.1");
    const answer = (ok: boolean) => {
      socket.destroy();
      done(ok);
    };
    socket.once("connect", () => answer(true));
    socket.once("error", () => answer(false));
  });

export interface Exit {
  code: number | null;
  signal: NodeJS.Signals | null;
}

export class Proc {
  stdout = "";
  stderr = "";
  result: Exit | undefined;
  readonly exit: Promise<Exit>;
  private readonly child: ChildProcess;

  constructor(
    readonly args: string[],
    cwd: string,
    env: NodeJS.ProcessEnv,
  ) {
    const [command, ...rest] = program();
    this.child = spawn(command, [...rest, ...args], {
      cwd,
      env,
      detached: true,
      stdio: ["ignore", "pipe", "pipe"],
    });
    this.child.stdout?.on("data", (d) => {
      this.stdout += d;
    });
    this.child.stderr?.on("data", (d) => {
      this.stderr += d;
    });
    live.add(this);
    this.exit = new Promise((done, fail) => {
      this.child.once("error", fail);
      this.child.once("close", (code, signal) => {
        this.result = { code, signal };
        done(this.result);
      });
    });
  }

  get output() {
    return this.stdout + this.stderr;
  }

  signal(signal: NodeJS.Signals) {
    this.child.kill(signal);
  }

  exited(ms = 10_000): Promise<Exit> {
    return until(`exit of "${this.args.join(" ")}"`, () => this.result, ms);
  }

  destroy() {
    if (this.child.pid === undefined) return;
    try {
      process.kill(-this.child.pid, "SIGKILL");
    } catch {}
  }
}

const live = new Set<Proc>();
process.on("exit", () => {
  for (const p of live) p.destroy();
});

export type Settings = Record<string, unknown>;

export class Server {
  proc!: Proc;

  constructor(
    private readonly box: Box,
    readonly config: string,
    readonly port: number,
    private readonly probe: () => Promise<boolean>,
  ) {}

  get url() {
    return `http://127.0.0.1:${this.port}`;
  }

  async start(): Promise<this> {
    this.proc = this.box.spawn(["serve", "--config", this.config]);
    await until("the server to listen", async () => {
      if (this.proc.result) {
        throw new Error(`server exited with ${this.proc.result.code} before listening:\n${this.proc.output}`);
      }
      return this.probe();
    });
    return this;
  }

  async stop(signal: NodeJS.Signals = "SIGTERM"): Promise<Exit> {
    this.proc.signal(signal);
    return this.proc.exited();
  }

  async kill9(): Promise<void> {
    await this.stop("SIGKILL");
  }

  async restart(signal: NodeJS.Signals = "SIGTERM"): Promise<void> {
    await this.stop(signal);
    await this.start();
  }

  client(token?: string): Promise<Client> {
    return this.box.client(this.url, token);
  }
}

export class Box {
  readonly root = realpathSync(mkdtempSync(join(tmpdir(), "sb-blackbox-")));
  readonly state = join(this.root, "state");
  private readonly procs: Proc[] = [];
  private readonly clients: Client[] = [];
  private configs = 0;
  /** The PATH of everything this box spawns. */
  path = process.env.PATH;

  constructor() {
    mkdirSync(join(this.root, "home"));
  }

  dir(name: string): string {
    const path = join(this.root, name);
    mkdirSync(path, { recursive: true });
    return path;
  }

  file(name: string, content: string): string {
    const path = join(this.root, name);
    writeFileSync(path, content);
    return path;
  }

  settings(port: number, over: Settings = {}): Settings {
    return {
      listen: `127.0.0.1:${port}`,
      state_dir: this.state,
      max_wait: "20s",
      agents: { claude: { driver: "claude" } },
      workspaces: { ws: { path: this.dir("ws"), default: true } },
      ...over,
    };
  }

  writeConfig(settings: Settings): string {
    return this.file(`config-${++this.configs}.toml`, stringify(settings));
  }

  env(extra: NodeJS.ProcessEnv = {}): NodeJS.ProcessEnv {
    return { PATH: this.path, HOME: join(this.root, "home"), ...extra };
  }

  spawn(args: string[], env: NodeJS.ProcessEnv = {}): Proc {
    const proc = new Proc(args, this.root, this.env(env));
    this.procs.push(proc);
    return proc;
  }

  async cli(args: string[], env: NodeJS.ProcessEnv = {}) {
    const proc = this.spawn(args, env);
    const { code } = await proc.exited();
    return { code, stdout: proc.stdout, stderr: proc.stderr };
  }

  async server(over: Settings = {}, port?: number): Promise<Server> {
    const at = port ?? (await freePort());
    const settings = this.settings(at, over);
    const peerListen = (settings.peer_server as { listen?: string } | undefined)?.listen;
    const httpOff = (settings.http as { enabled?: boolean } | undefined)?.enabled === false;
    const probe =
      httpOff && peerListen
        ? () => accepting(Number(peerListen.split(":").pop()))
        : () =>
            fetch(`http://127.0.0.1:${at}/mcp`).then(
              () => true,
              () => false,
            );
    return new Server(this, this.writeConfig(settings), at, probe).start();
  }

  async signInServer(over: Settings = {}): Promise<Server> {
    const port = await freePort();
    return this.server(
      { public_url: `http://127.0.0.1:${port}`, auth: { login: "dev", email: EMAIL }, ...over },
      port,
    );
  }

  async client(url: string, token?: string): Promise<Client> {
    const client = new Client({ name: "blackbox", version: "0.0.0" });
    await client.connect(
      new StreamableHTTPClientTransport(new URL(`${url}/mcp`), {
        ...(token && { requestInit: { headers: { authorization: `Bearer ${token}` } } }),
      }),
    );
    this.clients.push(client);
    return client;
  }

  logs(): string {
    return this.procs
      .map((p) => `--- switchboard ${p.args.join(" ")} → ${JSON.stringify(p.result)}\n${p.output}`)
      .join("\n");
  }

  async dispose(): Promise<void> {
    await Promise.all(this.clients.map((c) => c.close().catch(() => {})));
    for (const p of this.procs) p.destroy();
    await Promise.all(this.procs.map((p) => p.exit.catch(() => {})));
    for (const p of this.procs) live.delete(p);
    rmSync(this.root, { recursive: true, force: true });
  }
}

export const test = base.extend<{ box: Box }>({
  box: async ({ task, onTestFailed }, use) => {
    const box = new Box();
    onTestFailed(() => {
      if (!task.fails) console.log(box.logs());
    });
    await use(box);
    await box.dispose();
  },
});

export interface Answer {
  isError?: boolean;
  structuredContent?: Record<string, unknown>;
  content: { type: string; text: string }[];
}

export async function call(
  client: Client,
  name: string,
  args: Record<string, unknown> = {},
): Promise<Answer> {
  return (await client.callTool({ name, arguments: args })) as unknown as Answer;
}

export const pkce = () => {
  const verifier = randomBytes(32).toString("base64url");
  return { verifier, challenge: createHash("sha256").update(verifier).digest("base64url") };
};

export async function register(url: string): Promise<string> {
  const res = await fetch(`${url}/register`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      client_name: "Claude",
      redirect_uris: [CALLBACK],
      token_endpoint_auth_method: "none",
    }),
  });
  if (res.status !== 201) throw new Error(`register: ${res.status} ${await res.text()}`);
  return ((await res.json()) as { client_id: string }).client_id;
}

export async function authorize(url: string, clientId: string, challenge: string, state = "st") {
  const query = new URLSearchParams({
    response_type: "code",
    client_id: clientId,
    redirect_uri: CALLBACK,
    code_challenge: challenge,
    code_challenge_method: "S256",
    state,
    scope: "mcp offline_access",
    resource: `${url}/mcp`,
  });
  const page = await fetch(`${url}/authorize?${query}`, { redirect: "manual" });
  const html = await page.text();
  const field = (name: string) => new RegExp(`name="${name}" value="([^"]+)"`).exec(html)?.[1];
  const pending = field("pending");
  const csrf = field("csrf");
  if (!pending || !csrf) throw new Error(`no consent form: ${page.status} ${html}`);
  const res = await fetch(`${url}/authorize`, {
    method: "POST",
    redirect: "manual",
    body: new URLSearchParams({ pending, csrf, decision: "allow" }),
  });
  const location = res.headers.get("location");
  if (res.status !== 302 || !location) throw new Error(`consent: ${res.status} ${await res.text()}`);
  return new URL(location);
}

export async function token(url: string, params: Record<string, string>) {
  const res = await fetch(`${url}/token`, { method: "POST", body: new URLSearchParams(params) });
  return { status: res.status, body: (await res.json()) as Record<string, string> };
}

export const codeGrant = (clientId: string, code: string, verifier: string) => ({
  grant_type: "authorization_code",
  client_id: clientId,
  code,
  code_verifier: verifier,
  redirect_uri: CALLBACK,
});

export const refreshGrant = (clientId: string, refresh: string) => ({
  grant_type: "refresh_token",
  client_id: clientId,
  refresh_token: refresh,
});

export async function signIn(url: string) {
  const clientId = await register(url);
  const { verifier, challenge } = pkce();
  const code = (await authorize(url, clientId, challenge)).searchParams.get("code") as string;
  const { status, body } = await token(url, codeGrant(clientId, code, verifier));
  if (status !== 200) throw new Error(`token: ${status} ${JSON.stringify(body)}`);
  return { clientId, access: body.access_token as string, refresh: body.refresh_token as string };
}

export const mcpStatus = async (url: string, access?: string) =>
  (
    await fetch(`${url}/mcp`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        accept: "application/json, text/event-stream",
        ...(access && { authorization: `Bearer ${access}` }),
      },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list", params: {} }),
    })
  ).status;

export function gate(workspace: string) {
  const id = `gate-${randomBytes(4).toString("hex")}`;
  const word = `word-${randomBytes(6).toString("hex")}`;
  const path = (suffix: string) => join(workspace, `${id}.${suffix}`);
  const count = (suffix: string) =>
    existsSync(path(suffix)) ? readFileSync(path(suffix), "utf8").split("\n").length - 1 : 0;
  writeFileSync(
    path("sh"),
    `cd "$(dirname "$0")" || exit 1
echo reached >> ${id}.reached
i=0
while [ ! -f ${id}.open ]; do
  i=$((i + 1))
  { [ "$i" -lt 6000 ] && [ -f ${id}.sh ]; } || exit 1
  sleep 0.1
done
echo passed >> ${id}.passed
echo ${word}
`,
  );
  return {
    command: `sh ${id}.sh`,
    word,
    reached: () => count("reached"),
    passed: () => count("passed"),
    waitReached: (ms = 60_000, times = 1) =>
      until(`the agent to reach ${id}`, () => count("reached") >= times, ms),
    open: () => writeFileSync(path("open"), ""),
  };
}
